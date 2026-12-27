//! One session per connection, each with a bus thread of its own: exactly what
//! a local app has, reached over the network. Several clients can therefore
//! use different adapters at once, under the same rules as several local apps.
//!
//! One client with several channels opens a connection for each. When it sends
//! rules, its connections say they belong together, and the rules then act on
//! all of them here, without the frames crossing the network.

use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, select, unbounded};
use toucanet::bus::command::Command;
use toucanet::bus::event::Event;
use toucanet::flash::{Firmware, SeedKey, srec::Segment};
use toucanet::remote::Key;
use toucanet::remote::channel::{self, Incoming, Outgoing, PING_EVERY};
use toucanet::remote::wire::{
    self, CAP_FLASH, CAP_RULES, Interface, MAX_CYCLIC, MAX_MESSAGE, Reply, Request,
};
use toucanet::rules::MIN_PERIOD;
use toucanet::rules::host::{Host, Seat, Shared};
use toucanet::rules::ship;
use toucanet::transport::{TransportSpec, discover};

/// Connections at once, counting those that have not proved they have the key.
const MAX_CONNECTIONS: usize = 16;
/// Send what has piled up once it reaches this size.
const BATCH: usize = 16 * 1024;
/// The smallest message a client may insist on; every reply but a very long
/// periodic-send count fits.
const MIN_CLIENT_MESSAGE: usize = 1024;
/// Events waiting on a slow network before received frames are dropped: a few
/// seconds of a full 1 Mbit/s bus.
const BACKLOG: usize = 30_000;
const MAX_FIRMWARE: u64 = 64 << 20;
/// Slots from here on are for periodic sends that rules started.
const RULE_SLOTS: u16 = 0x8000;

/// The rules of each client that has some here, by the number it goes by.
type Benches = Arc<Mutex<HashMap<u64, Weak<Mutex<Host>>>>>;
/// Message name to slot, for the counts and the periodic sends of rules.
type Slots = Arc<Mutex<HashMap<String, u16>>>;

/// Serve until the process ends.
pub fn serve(listener: TcpListener, key: Key, name: String) {
    let live = Arc::new(AtomicUsize::new(0));
    let benches = Benches::default();
    for tcp in listener.incoming() {
        let tcp = match tcp {
            Ok(tcp) => tcp,
            Err(e) => {
                // Out of descriptors, most likely; do not spin on it.
                tracing::warn!("accept: {e}");
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if live.fetch_add(1, Ordering::Relaxed) >= MAX_CONNECTIONS {
            live.fetch_sub(1, Ordering::Relaxed);
            continue;
        }
        let guard = Guard(live.clone());
        let (key, name, benches) = (key.clone(), name.clone(), benches.clone());
        std::thread::spawn(move || {
            let _guard = guard;
            let peer = tcp
                .peer_addr()
                .map_or_else(|_| "?".into(), |a| a.ip().to_canonical().to_string());
            match channel::accept(tcp, &key) {
                Ok((out, incoming)) => {
                    tracing::info!("{peer} connected");
                    let why = match session(out, incoming, &name, &benches) {
                        Ok(()) => "gone".into(),
                        Err(e) => e.to_string(),
                    };
                    tracing::info!("{peer} disconnected: {why}");
                }
                Err(e) => tracing::info!("{peer} refused, it does not have the key: {e}"),
            }
        });
    }
}

/// Gives a connection's place back, even if its thread panics.
struct Guard(Arc<AtomicUsize>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn session(
    mut out: Outgoing,
    mut incoming: Incoming,
    name: &str,
    benches: &Benches,
) -> io::Result<()> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let limit = greet(&mut out, &mut incoming, name)?;
    let start = Instant::now();
    // On its own until rules say which others it belongs with.
    let alone = Shared::default();
    let hosted = Seat::spawn(&alone, NEXT.fetch_add(1, Ordering::Relaxed));
    let slots = Slots::default();
    let (replies_tx, replies) = unbounded();
    let reader = std::thread::spawn({
        let (benches, slots) = (benches.clone(), slots.clone());
        let (seat, commands) = (hosted.seat, hosted.commands);
        move || {
            let result = read(
                &mut incoming,
                &seat,
                &commands,
                replies_tx,
                &slots,
                &benches,
            );
            // The client is gone, so nothing may go on being sent in its name.
            // Shutting the bus thread down stops it all and frees the adapter.
            seat.leave();
            let _ = commands.send(Command::CancelFlash);
            let _ = commands.send(Command::Shutdown);
            result
        }
    });
    let written = write(&mut out, limit, start, &hosted.events, &replies, &slots);
    drop(out); // hangs up, which is what ends the reader
    let read = reader.join().unwrap_or(Ok(()));
    let _ = hosted.bus.join();
    match read {
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => written,
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            Err(io::Error::new(ErrorKind::TimedOut, "nothing heard from it"))
        }
        other => other.and(written),
    }
}

/// Exchange hellos. Returns the largest message the client takes.
fn greet(out: &mut Outgoing, incoming: &mut Incoming, name: &str) -> io::Result<usize> {
    let hello = requests(incoming.recv()?)?.into_iter().next();
    let Some(Request::Hello {
        version,
        max_message,
        name: client,
    }) = hello
    else {
        return Err(invalid("no hello"));
    };
    let mut msg = Vec::new();
    Reply::Hello {
        version: wire::VERSION,
        max_message: MAX_MESSAGE as u16,
        max_cyclic: MAX_CYCLIC,
        caps: CAP_FLASH | CAP_RULES,
        name: name.into(),
    }
    .encode(&mut msg);
    out.send(&msg)?;
    // Sent our own first, so the client can tell its user what is wrong.
    if version != wire::VERSION {
        return Err(invalid("it speaks another protocol version"));
    }
    if (max_message as usize) < MIN_CLIENT_MESSAGE {
        return Err(invalid("its buffer is too small"));
    }
    tracing::info!("client is {client}");
    Ok((max_message as usize).min(MAX_MESSAGE))
}

fn invalid(why: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, why)
}

fn requests(message: &[u8]) -> io::Result<Vec<Request>> {
    wire::records(message)
        .and_then(|records| {
            records
                .into_iter()
                .filter_map(|(kind, body)| Request::decode(kind, body).transpose())
                .collect()
        })
        .map_err(|_| invalid("it sent something unreadable"))
}

/// Client to bus thread, until the client goes away.
fn read(
    incoming: &mut Incoming,
    seat: &Seat,
    commands: &Sender<Command>,
    replies: Sender<Reply>,
    slots: &Slots,
    benches: &Benches,
) -> io::Result<()> {
    let mut firmware = Upload::default();
    let mut rules = Vec::new();
    // This connection's bench, so its rules live as long as it does.
    let mut bench: Option<(u64, Shared)> = None;
    let reply = |r| {
        let _ = replies.send(r);
    };
    loop {
        for request in requests(incoming.recv()?)? {
            let command = match request {
                Request::Ping | Request::Hello { .. } => continue,
                Request::Scan => {
                    for (i, _) in interfaces() {
                        reply(Reply::Interface(i));
                    }
                    reply(Reply::ScanDone);
                    continue;
                }
                Request::Open {
                    interface,
                    bitrate,
                    data_bitrate,
                } => {
                    let found = interfaces().into_iter().find(|(i, _)| i.id == interface);
                    let Some((_, spec)) = found else {
                        reply(Reply::OpenFailed(format!(
                            "{interface} is not there (any more)"
                        )));
                        continue;
                    };
                    lock(slots).clear();
                    Command::Connect(
                        spec.with_bitrate(bitrate)
                            .with_data_bitrate((data_bitrate != 0).then_some(data_bitrate)),
                    )
                }
                Request::Close => Command::Disconnect,
                Request::Send { id, data } => Command::Send { id, data },
                Request::Forward(frame) => Command::Forward(frame),
                Request::SetCyclic {
                    slot,
                    name,
                    period,
                    id,
                    data,
                } => {
                    let key = key(slot, name);
                    let mut slots = lock(slots);
                    if !slots.contains_key(&key) && slots.len() >= MAX_CYCLIC as usize {
                        reply(Reply::Error("too many periodic sends".into()));
                        continue;
                    }
                    slots.insert(key.clone(), slot);
                    Command::SetCyclic {
                        key,
                        id,
                        data,
                        period: period.max(MIN_PERIOD),
                    }
                }
                Request::ClearCyclic { slot, name } => {
                    let key = key(slot, name);
                    lock(slots).remove(&key);
                    Command::ClearCyclic(key)
                }
                Request::ClearAllCyclic => {
                    lock(slots).clear();
                    Command::ClearAllCyclic
                }
                Request::Trace(on) => Command::Trace(on),
                Request::FlashData { addr, data } => {
                    firmware.add(addr, data);
                    continue;
                }
                Request::Flash { total, mut options } => match firmware.finish(total) {
                    Ok(firmware) => {
                        options.seed_key = Some(SeedKey::Ask);
                        Command::Flash {
                            firmware,
                            options: Box::new(options),
                        }
                    }
                    Err(e) => {
                        reply(Reply::FlashDone(Err(e.into())));
                        continue;
                    }
                },
                Request::CancelFlash => Command::CancelFlash,
                Request::Key(key) => Command::Key(key),
                Request::Value {
                    message,
                    signal,
                    value,
                } => Command::Value {
                    message,
                    signal,
                    value,
                },
                Request::Rules {
                    bench: number,
                    last,
                    channel,
                    text,
                } => {
                    if rules.len() + text.len() > ship::MAX_DOC {
                        return Err(invalid("its rules are too long"));
                    }
                    rules.extend(text);
                    if last {
                        let text = String::from_utf8(std::mem::take(&mut rules));
                        let doc = text.map_err(|e| e.to_string()).and_then(|t| ship::read(&t));
                        match doc {
                            Ok(doc) => {
                                let host = join(&mut bench, number, benches);
                                seat.rename(&channel);
                                seat.move_to(&host);
                                tracing::info!("running {} rules", doc.rules.len());
                                host.lock().take(doc);
                            }
                            Err(e) => reply(Reply::Error(format!("the rules do not work: {e}"))),
                        }
                    }
                    continue;
                }
            };
            seat.on_command(&command);
            let _ = commands.send(command);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the bus thread knows a periodic send by.
fn key(slot: u16, name: String) -> String {
    if name.is_empty() {
        format!("#{slot}")
    } else {
        name
    }
}

/// The host all connections of one client share. It is gone with the last of
/// them: nothing here acts for a client that left.
fn join(mine: &mut Option<(u64, Shared)>, number: u64, benches: &Benches) -> Shared {
    if let Some((n, host)) = mine
        && *n == number
    {
        return host.clone();
    }
    let mut benches = lock(benches);
    benches.retain(|_, host| host.strong_count() > 0);
    let host = benches
        .get(&number)
        .and_then(Shared::upgrade)
        .unwrap_or_default();
    benches.insert(number, host.downgrade());
    *mine = Some((number, host.clone()));
    host
}

/// Firmware arriving in pieces, in address order.
#[derive(Default)]
struct Upload {
    segments: Vec<Segment>,
    size: u64,
    broken: bool,
}

impl Upload {
    fn add(&mut self, addr: u32, data: Vec<u8>) {
        let end = self
            .segments
            .last()
            .map_or(0, |s| s.addr as u64 + s.data.len() as u64);
        self.size += data.len() as u64;
        let fits = addr as u64 + data.len() as u64 <= 1 << 32;
        if self.broken || (addr as u64) < end || !fits || self.size > MAX_FIRMWARE {
            // Remembered, not kept: `finish` reports it.
            self.broken = true;
            self.segments.clear();
            return;
        }
        match self.segments.last_mut() {
            Some(last) if end == addr as u64 => last.data.extend(data),
            _ => self.segments.push(Segment { addr, data }),
        }
    }

    /// The whole of it, leaving this empty for the next one.
    fn finish(&mut self, total: u32) -> Result<Firmware, &'static str> {
        let Self {
            segments,
            size,
            broken,
        } = std::mem::take(self);
        if broken || segments.is_empty() || size != total as u64 {
            return Err("the firmware did not arrive whole");
        }
        Ok(Firmware { segments })
    }
}

/// What this machine offers, with ids that survive a replug.
fn interfaces() -> Vec<(Interface, TransportSpec)> {
    let mut seen: HashMap<String, u32> = HashMap::new();
    discover::scan(500_000)
        .into_iter()
        .filter_map(|c| {
            let mut id = match &c.spec {
                TransportSpec::GsUsb {
                    vid, pid, channel, ..
                } => format!("gs_usb:{vid:04x}:{pid:04x}:can{channel}"),
                #[cfg(target_os = "linux")]
                TransportSpec::SocketCan { iface } => format!("socketcan:{iface}"),
                TransportSpec::Slcan { port, .. } => format!("slcan:{port}"),
                TransportSpec::Virtual => "virtual".into(),
                // Logs are this machine's files, not its interfaces.
                _ => return None,
            };
            // shortcut: two identical adapters are told apart by USB order,
            // which a replug can swap; use serial numbers if that ever bites.
            let n = seen.entry(id.clone()).or_default();
            *n += 1;
            if *n > 1 {
                id = format!("{id}#{n}");
            }
            Some((
                Interface {
                    id,
                    label: c.label,
                    detail: c.detail,
                    needs_bitrate: c.spec.needs_bitrate(),
                    may_do_fd: c.spec.may_do_fd(),
                },
                c.spec,
            ))
        })
        .collect()
}

/// Bus thread to client, until either is gone.
fn write(
    out: &mut Outgoing,
    limit: usize,
    start: Instant,
    events: &Receiver<Event>,
    replies: &Receiver<Reply>,
    slots: &Slots,
) -> io::Result<()> {
    let translate = |e, start| translate(e, start, slots);
    let mut batch = Vec::new();
    let mut one = Vec::new();
    loop {
        let mut next = select! {
            recv(replies) -> r => match r {
                Ok(r) => Some(r),
                Err(_) => return Ok(()),
            },
            recv(events) -> e => match e {
                Ok(e) => translate(e, start),
                Err(_) => return Ok(()),
            },
            default(PING_EVERY) => Some(Reply::Ping),
        };
        if events.len() > BACKLOG {
            let dropped = shed(events, start, slots, &mut |r| {
                push(out, &mut batch, &mut one, limit, &r)
            })?;
            let text = format!("the network is too slow: {dropped} received frames dropped");
            tracing::warn!("{text}");
            push(out, &mut batch, &mut one, limit, &Reply::Error(text))?;
        }
        // Whatever else is ready goes in the same message: on a busy bus that
        // is one packet for many frames.
        loop {
            if let Some(r) = next.take() {
                push(out, &mut batch, &mut one, limit, &r)?;
            }
            if batch.len() >= BATCH {
                break;
            }
            next = match (replies.try_recv(), events.is_empty()) {
                (Ok(r), _) => Some(r),
                (Err(_), false) => events.try_recv().ok().and_then(|e| translate(e, start)),
                (Err(_), true) => break,
            };
        }
        if !batch.is_empty() {
            out.send(&batch)?;
            batch.clear();
        }
    }
}

/// Add a reply to the batch, sending the batch first if both do not fit.
fn push(
    out: &mut Outgoing,
    batch: &mut Vec<u8>,
    one: &mut Vec<u8>,
    limit: usize,
    reply: &Reply,
) -> io::Result<()> {
    one.clear();
    reply.encode(one);
    if one.len() > limit {
        return Ok(()); // only a stats record can be, and another follows
    }
    if batch.len() + one.len() > limit {
        out.send(batch)?;
        batch.clear();
    }
    batch.append(one);
    Ok(())
}

/// Empty the queue, passing on all but the received frames. Returns how many
/// of those there were.
fn shed(
    events: &Receiver<Event>,
    start: Instant,
    slots: &Slots,
    keep: &mut dyn FnMut(Reply) -> io::Result<()>,
) -> io::Result<u64> {
    let mut dropped = 0;
    for event in events.try_iter().take(events.len()) {
        match event {
            Event::Rx(..) | Event::Sent(..) | Event::Trace { .. } => dropped += 1,
            other => {
                if let Some(r) = translate(other, start, slots) {
                    keep(r)?;
                }
            }
        }
    }
    Ok(dropped)
}

fn translate(event: Event, start: Instant, slots: &Slots) -> Option<Reply> {
    let micros = |at: Instant| at.saturating_duration_since(start).as_micros() as u64;
    Some(match event {
        Event::Rx(frame, at) => Reply::Rx {
            at: micros(at),
            frame,
        },
        Event::Trace { frame, at, tx } => Reply::Trace {
            at: micros(at),
            tx,
            frame,
        },
        Event::Connected { who, resumed, .. } => Reply::Opened { resumed, who },
        Event::ConnectFailed(e) => Reply::OpenFailed(e),
        Event::Disconnected { retrying } => Reply::Closed { retrying },
        Event::Reconnecting { attempt } => Reply::Retrying(attempt),
        Event::BusError(e) => Reply::Error(e),
        Event::Stats(s) => Reply::Stats {
            tx: s.tx,
            tx_errors: s.tx_errors,
            tx_echo: s.tx_echo,
            rx: s.rx,
            cyclic: {
                let slots = lock(slots);
                s.cyclic
                    .iter()
                    .filter_map(|(name, n)| Some((*slots.get(name)?, *n)))
                    .collect()
            },
        },
        Event::Sent(frame, at) => Reply::Sent {
            at: micros(at),
            frame,
        },
        Event::Value {
            message,
            signal,
            value,
        } => Reply::Value {
            message,
            signal,
            value,
        },
        Event::Cyclic { message, armed } => {
            let mut slots = lock(slots);
            let known = slots.get(&message).copied();
            // The client counts up from 0, so these do not meet.
            let slot = known.unwrap_or_else(|| {
                let taken = |n| slots.values().any(|s| *s == n);
                (RULE_SLOTS..u16::MAX)
                    .find(|n| !taken(*n))
                    .unwrap_or(u16::MAX)
            });
            if armed.is_some() {
                slots.insert(message.clone(), slot);
            } else {
                slots.remove(&message);
            }
            Reply::Cyclic {
                slot,
                name: message,
                armed,
            }
        }
        Event::Fired { rule, count } => Reply::Fired { rule, count },
        Event::Flash(p) => Reply::Flash(p),
        Event::FlashDone(r) => {
            tracing::info!("flash finished: {r:?}");
            Reply::FlashDone(r)
        }
        Event::Seed { resource, seed } => Reply::Seed { resource, seed },
        Event::Logging(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{Shutdown, SocketAddr, TcpStream};
    use std::sync::Mutex;
    use std::thread::JoinHandle;

    use embedded_can::{Id, StandardId};
    use toucanet::remote::{Address, servers};
    use toucanet::transport::Payload;

    use super::*;

    /// Start a server and return its address, with its key already known.
    fn start(known: Option<Key>) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let key = Key::generate();
        know(addr, known.unwrap_or(key.clone()));
        std::thread::spawn(move || serve(listener, key, "bench".into()));
        addr
    }

    fn know(addr: SocketAddr, key: Key) {
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        let _guard = ONE_AT_A_TIME.lock().unwrap();
        servers::use_file(
            std::env::temp_dir().join(format!("telecan-test-{}.toml", std::process::id())),
        );
        servers::add(&Address {
            server: addr.to_string(),
            key,
        })
        .unwrap();
    }

    /// The bus thread an app runs, pointed at the server.
    struct App {
        commands: Sender<Command>,
        events: Receiver<Event>,
        bus: Option<JoinHandle<()>>,
    }

    impl App {
        fn connect(server: SocketAddr) -> Self {
            let (commands, rx) = unbounded();
            let (tx, events) = unbounded();
            let bus = Some(toucanet::bus::spawn(rx, tx));
            let app = Self {
                commands,
                events,
                bus,
            };
            app.send(Command::Connect(TransportSpec::Remote {
                server: server.to_string(),
                interface: "virtual".into(),
                bitrate: None,
                data_bitrate: None,
                fd: false,
            }));
            app
        }

        fn send(&self, c: Command) {
            self.commands.send(c).unwrap();
        }

        fn wait<T>(&self, what: &str, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match self.events.recv_deadline(deadline) {
                    Ok(e) => {
                        if let Some(t) = pick(&e) {
                            return t;
                        }
                    }
                    Err(_) => panic!("never saw {what}"),
                }
            }
        }

        fn wait_open(&self) -> bool {
            self.wait("the connection", |e| match e {
                Event::Connected { resumed, who, .. } => {
                    assert!(who.ends_with("on bench"), "{who}");
                    Some(*resumed)
                }
                Event::ConnectFailed(e) => panic!("{e}"),
                _ => None,
            })
        }
    }

    impl Drop for App {
        fn drop(&mut self) {
            let _ = self.commands.send(Command::Shutdown);
            self.bus.take().unwrap().join().unwrap();
        }
    }

    fn id(raw: u16) -> Id {
        StandardId::new(raw).unwrap().into()
    }

    fn cyclic(ms: u64) -> Command {
        Command::SetCyclic {
            key: "Motor".into(),
            id: id(0x100),
            data: Payload::new(&[1, 2]),
            period: Duration::from_millis(ms),
        }
    }

    fn cyclic_count(e: &Event) -> Option<u64> {
        match e {
            Event::Stats(s) => s.cyclic.first().map(|(name, n)| {
                assert_eq!(name, "Motor");
                *n
            }),
            _ => None,
        }
    }

    #[test]
    fn a_remote_interface_behaves_like_a_local_one() {
        let server = start(None);
        let found = toucanet::remote::scan(&server.to_string()).unwrap();
        assert!(found.iter().any(|c| c.label == "virtual"));

        let app = App::connect(server);
        assert!(!app.wait_open());
        let path = std::env::temp_dir().join(format!("telecan-{}.log", std::process::id()));
        app.send(Command::StartLog(path.clone()));
        // An FD frame, so the length and flags are checked as well.
        app.send(Command::Send {
            id: id(0x123),
            data: Payload::new(&[0xAB; 12]),
        });
        let back = app.wait("the frame looped back", |e| match e {
            Event::Rx(f, _) => Some(*f),
            _ => None,
        });
        assert_eq!((back.id, &*back.data), (id(0x123), &[0xAB; 12][..]));
        assert!(back.fd && back.brs);

        app.send(cyclic(10));
        app.wait("periodic sends", |e| cyclic_count(e).filter(|n| *n > 5));
        app.send(Command::StopLog);
        app.wait("the log closing", |e| {
            matches!(e, Event::Logging(None)).then_some(())
        });
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(path);
        for line in ["123##1ABAB", "100#0102 T", "100#0102 R"] {
            assert!(text.contains(line), "{line} missing:\n{text}");
        }

        app.send(Command::Disconnect);
        app.wait("the disconnect", |e| {
            matches!(e, Event::Disconnected { retrying: false }).then_some(())
        });
        // Back on the local bus thread, which must still work.
        app.send(Command::Connect(TransportSpec::Virtual));
        app.wait("a local connection", |e| {
            matches!(e, Event::Connected { .. }).then_some(())
        });
    }

    /// Two channels of one client: the rules run here, so a frame crosses from
    /// one to the other without going through the client.
    #[test]
    fn rules_across_two_channels_run_at_the_server() {
        let server = start(None);
        let nets = [App::connect(server), App::connect(server)];
        for app in &nets {
            app.wait("a server that runs rules", |e| match e {
                Event::Connected { rules, .. } => rules.then_some(()),
                _ => None,
            });
        }
        let demo = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/demo.dbc");
        let db = toucanet::dbc::load::load(demo.as_ref()).unwrap();
        let text = r#"
            [[rule]]
            name = "mirror"
            on = [{ channel = "A", message = "MotorStatus" }]
            then = [{ action = "mirror", channel = "B" }]

            [[rule]]
            name = "answer"
            on = [{ channel = "B", message = "MotorStatus" }]
            then = [
              { action = "cyclic", channel = "A", message = "MotorCommand", period_ms = 10, set = { speedLimit = { channel = "B", message = "MotorStatus", signal = "speed", scale = 2 } } },
            ]
        "#;
        let mut rules = toucanet::rules::load::parse(text).unwrap();
        // The second is about what reached B, which the mirror's own frame does
        // on a loopback; that one is an echo, so ask for the value instead.
        rules[1].on.clear();
        rules[1].all = vec![toucanet::rules::Condition {
            channel: "B".into(),
            message: "MotorStatus".into(),
            signal: "speed".into(),
            value: 21.0,
            ..Default::default()
        }];
        let ship = |rev, count: usize| {
            let values = Default::default();
            let list = rules.iter().take(count).enumerate();
            let list: Vec<_> = list.map(|(i, r)| (i as u16 + 5, r)).collect();
            let doc = ship::write(rev, &[("A", &db, &values), ("B", &db, &values)], &list);
            for (app, name) in nets.iter().zip(["A", "B"]) {
                app.send(Command::Rules {
                    bench: 99,
                    channel: name.into(),
                    doc: doc.as_str().into(),
                });
            }
        };
        ship(2, 2);
        ship(1, 0); // overtaken on the way: ignored

        let mut values = HashMap::from([("speed".to_string(), 21.0)]);
        let msg = db
            .messages
            .iter()
            .find(|m| m.name == "MotorStatus")
            .unwrap();
        for s in &msg.signals {
            values.entry(s.name.clone()).or_insert(0.0);
        }
        let data = toucanet::dbc::codec::encode(msg, &values).unwrap();
        // Until both have joined, nothing answers; so say it more than once.
        let frame = Command::Send {
            id: msg.id,
            data: Payload::new(&data),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "never mirrored");
            nets[0].send(frame.clone());
            let got = nets[1].events.recv_timeout(Duration::from_millis(100));
            if matches!(got, Ok(Event::Sent(..))) {
                break;
            }
        }
        nets[1].wait("the frame on B", |e| {
            matches!(e, Event::Rx(f, _) if f.id == msg.id).then_some(())
        });
        let (mut fired, mut armed) = (false, false);
        nets[0].wait("what the rules did", |e| {
            match e {
                Event::Fired { rule: 5, count } => fired |= *count > 0,
                Event::Cyclic { message, armed: a } => {
                    armed |= message == "MotorCommand" && a.is_some();
                }
                _ => {}
            }
            (fired && armed).then_some(())
        });
        let command = nets[0].wait("the periodic answer on A", |e| match e {
            Event::Rx(f, _) if f.id == id(0x100) => Some(*f),
            _ => None,
        });
        assert_eq!(command.data[4..6], 42u16.to_le_bytes());

        // A stop from the client reaches what a rule started.
        nets[0].send(Command::ClearCyclic("MotorCommand".into()));
        std::thread::sleep(Duration::from_millis(100));
        while nets[0].events.try_recv().is_ok() {}
        std::thread::sleep(Duration::from_millis(100));
        let still = nets[0]
            .events
            .try_iter()
            .any(|e| matches!(e, Event::Rx(f, _) if f.id == id(0x100)));
        assert!(!still, "the periodic send went on");
    }

    #[test]
    fn without_the_key_nothing_is_served() {
        let app = App::connect(start(Some(Key::generate())));
        let why = app.wait("a refusal", |e| match e {
            Event::ConnectFailed(e) => Some(e.clone()),
            Event::Connected { .. } => panic!("let in with the wrong key"),
            _ => None,
        });
        assert!(why.contains("key"), "{why}");
    }

    /// Forwards to the server until told to cut every connection.
    struct Proxy {
        addr: SocketAddr,
        live: Arc<Mutex<Vec<TcpStream>>>,
    }

    impl Proxy {
        fn to(server: SocketAddr) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let live = Arc::new(Mutex::new(Vec::new()));
            let all = live.clone();
            std::thread::spawn(move || {
                for here in listener.incoming().flatten() {
                    let there = TcpStream::connect(server).unwrap();
                    let pipe = |mut a: TcpStream, mut b: TcpStream| {
                        std::thread::spawn(move || {
                            let mut buf = [0; 4096];
                            while let Ok(n @ 1..) = a.read(&mut buf) {
                                if b.write_all(&buf[..n]).is_err() {
                                    break;
                                }
                            }
                            let _ = b.shutdown(Shutdown::Both);
                        });
                    };
                    pipe(here.try_clone().unwrap(), there.try_clone().unwrap());
                    pipe(there.try_clone().unwrap(), here.try_clone().unwrap());
                    all.lock().unwrap().extend([here, there]);
                }
            });
            Self { addr, live }
        }

        fn cut(&self) {
            for s in self.live.lock().unwrap().drain(..) {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
    }

    #[test]
    fn a_dropped_network_comes_back_with_its_periodic_sends() {
        let server = start(None);
        let proxy = Proxy::to(server);
        know(proxy.addr, servers::key(&server.to_string()).unwrap());
        let app = App::connect(proxy.addr);
        app.wait_open();
        app.send(cyclic(10));
        let before = app.wait("periodic sends", |e| cyclic_count(e).filter(|n| *n > 5));

        proxy.cut();
        app.wait("the drop", |e| {
            matches!(e, Event::Disconnected { retrying: true }).then_some(())
        });
        assert!(app.wait_open(), "came back as a fresh connection");
        let after = app.wait("them again", |e| {
            cyclic_count(e).filter(|n| *n > before + 5)
        });
        assert!(after > before);
    }

    /// The one that matters most: a client that vanishes must not leave the
    /// server driving a bus nobody is watching.
    #[test]
    fn a_vanished_client_stops_everything_it_started() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let key = Key::generate();
        let server_key = key.clone();
        let over = std::thread::spawn(move || {
            let (out, incoming) = channel::accept(listener.accept().unwrap().0, &server_key)?;
            session(out, incoming, "bench", &Benches::default())
        });

        let (mut out, mut incoming) =
            channel::connect(TcpStream::connect(addr).unwrap(), &key).unwrap();
        let mut msg = Vec::new();
        for r in [
            Request::Hello {
                version: wire::VERSION,
                max_message: 4096,
                name: "test".into(),
            },
            Request::Open {
                interface: "virtual".into(),
                bitrate: 0,
                data_bitrate: 0,
            },
            Request::SetCyclic {
                slot: 1,
                name: String::new(),
                period: Duration::from_millis(5),
                id: id(1),
                data: Payload::new(&[1]),
            },
        ] {
            r.encode(&mut msg);
        }
        // The hello travels alone; the rest may share a message.
        let hello = 3 + u16::from_le_bytes([msg[0], msg[1]]) as usize;
        out.send(&msg[..hello]).unwrap();
        out.send(&msg[hello..]).unwrap();
        while !incoming
            .recv()
            .map(|m| wire::records(m).unwrap().iter().any(|(k, _)| *k == 0x88))
            .unwrap()
        {}
        // Say nothing more, but keep the connection open: a pulled cable.
        // `session` joins its bus thread, so once it returns nothing is sent.
        let silent = Instant::now();
        assert!(over.join().unwrap().is_err());
        assert!(silent.elapsed() < channel::SILENCE + Duration::from_secs(2));
    }

    #[test]
    fn a_flash_runs_at_the_server_and_can_be_cancelled() {
        let app = App::connect(start(None));
        app.wait_open();
        let firmware = Firmware {
            segments: vec![
                Segment {
                    addr: 0x0800_0000,
                    data: vec![1; 10_000],
                },
                Segment {
                    addr: 0x0801_0000,
                    data: vec![2; 3],
                },
            ],
        };
        app.send(Command::Flash {
            firmware,
            options: Box::default(),
        });
        // Nothing answers on a loopback, so it waits for a bootloader.
        app.wait("flash progress", |e| {
            matches!(e, Event::Flash(p) if p.done > 2).then_some(())
        });
        app.send(Command::CancelFlash);
        let end = app.wait("the end", |e| match e {
            Event::FlashDone(r) => Some(r.clone()),
            _ => None,
        });
        assert_eq!(end, Err("cancelled".into()));
    }

    #[test]
    fn firmware_with_a_piece_missing_is_refused() {
        let mut up = Upload::default();
        up.add(0x100, vec![0; 4]);
        up.add(0x104, vec![0; 4]);
        up.add(0x200, vec![0; 4]);
        assert_eq!(up.finish(12).unwrap().segments.len(), 2);
        assert!(up.finish(0).is_err(), "starts empty again");
        up.add(0x100, vec![0; 4]);
        assert!(up.finish(8).is_err());
        up.add(0x100, vec![0; 4]);
        up.add(0x102, vec![0; 4]);
        assert!(up.finish(8).is_err(), "overlapping");
        up.add(u32::MAX, vec![0; 4]);
        assert!(up.finish(4).is_err(), "past the end of memory");
    }
}
