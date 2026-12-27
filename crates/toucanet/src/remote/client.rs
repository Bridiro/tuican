//! The app's end of a remote link. [`run`] takes the bus thread's place while
//! a remote interface is in use: same commands in, same events out, with the
//! real bus thread on the server.
//!
//! When the network drops, the server stops everything it was sending. This
//! end keeps the periodic sends, reconnects, and arms them again, which is
//! what the local bus thread does when an adapter is unplugged.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{Receiver, Sender, bounded, never, select, unbounded};
use embedded_can::Id;

use super::channel::{self, Outgoing, PING_EVERY, SILENCE};
use super::wire::{self, CAP_FLASH, CAP_RULES, MAX_MESSAGE, MIN_MESSAGE, Reply, Request};
use super::{servers, short};
use crate::bus::command::Command;
use crate::bus::event::{Event, Stats};
use crate::bus::log::Log;
use crate::bus::{FIRST_RETRY, MAX_RETRY};
use crate::flash::{self, SeedKey};
use crate::transport::discover::Candidate;
use crate::transport::{Frame, Payload, TransportSpec};

const CONNECT_TIME: Duration = Duration::from_secs(5);
/// How long to let the server take its adapter off the bus before we hang up.
const CLOSE_TIME: Duration = Duration::from_secs(2);
/// Firmware bytes per record, where the server's buffer allows.
const FLASH_CHUNK: usize = 4096;
/// A rules record without its text: the length and type, the bench, the flag
/// and the longest name.
const RULES_HEAD: usize = 3 + 8 + 1 + 256;

/// Why [`run`] ended.
pub(crate) enum Exit {
    Quit,
    /// Disconnected, or never connected.
    Idle,
    Connect(TransportSpec),
}

/// A session with a server: the pipe, and a thread reading it into `replies`.
struct Link {
    out: Outgoing,
    /// The reader's last word is an `Err` saying why it stopped.
    replies: Receiver<Result<Reply, String>>,
    last_sent: Instant,
    name: String,
    caps: u32,
    max_message: usize,
    max_cyclic: usize,
}

impl Link {
    /// Reach the server, prove we hold its key, and exchange greetings.
    fn dial(server: &str) -> Result<Self, String> {
        let key = servers::key(server)?;
        let host = short(server);
        let addrs = server
            .to_socket_addrs()
            .map_err(|_| format!("cannot find {host}"))?;
        let mut tcp = Err(format!("{host} has no address"));
        for addr in addrs {
            tcp = TcpStream::connect_timeout(&addr, CONNECT_TIME)
                .map_err(|e| format!("cannot reach {host}: {e}"));
            if tcp.is_ok() {
                break;
            }
        }
        let (out, mut incoming) = channel::connect(tcp?, &key).map_err(|e| match e.kind() {
            // A server says nothing to someone without the key.
            ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::InvalidData => {
                format!("{host} turned us away: is its key still the same?")
            }
            _ => format!("{host}: {e}"),
        })?;

        let (tx, replies) = unbounded();
        std::thread::Builder::new()
            .name("remote-reader".into())
            .spawn(move || {
                loop {
                    let got = incoming.recv().map_err(|e| match e.kind() {
                        ErrorKind::WouldBlock | ErrorKind::TimedOut => {
                            format!("nothing heard for {} s", SILENCE.as_secs())
                        }
                        _ => e.to_string(),
                    });
                    let decoded = got.and_then(|m| {
                        wire::records(m)?
                            .into_iter()
                            .filter_map(|(kind, body)| Reply::decode(kind, body).transpose())
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(String::from)
                    });
                    let (list, end) = match decoded {
                        Ok(list) => (list, None),
                        Err(e) => (Vec::new(), Some(e)),
                    };
                    for r in list.into_iter().map(Ok).chain(end.clone().map(Err)) {
                        if tx.send(r).is_err() {
                            return;
                        }
                    }
                    if end.is_some() {
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let mut link = Self {
            out,
            replies,
            last_sent: Instant::now(),
            name: String::new(),
            caps: 0,
            max_message: MIN_MESSAGE,
            max_cyclic: 0,
        };
        link.send(&Request::Hello {
            version: wire::VERSION,
            max_message: MAX_MESSAGE as u16,
            name: format!("toucanet {}", env!("CARGO_PKG_VERSION")),
        })?;
        match link.next(Instant::now() + CONNECT_TIME)? {
            Reply::Hello { version, .. } if version != wire::VERSION => Err(format!(
                "{host} speaks protocol {version}, we speak {}: update the older one",
                wire::VERSION
            )),
            Reply::Hello {
                max_message,
                max_cyclic,
                caps,
                name,
                ..
            } => {
                link.max_message = (max_message as usize).max(MIN_MESSAGE);
                link.max_cyclic = max_cyclic as usize;
                link.caps = caps;
                link.name = name;
                Ok(link)
            }
            _ => Err(format!("{host} did not say hello")),
        }
    }

    fn send(&mut self, request: &Request) -> Result<(), String> {
        let mut plain = Vec::new();
        request.encode(&mut plain);
        self.last_sent = Instant::now();
        self.out.send(&plain).map_err(|e| e.to_string())
    }

    /// The next reply that is not a ping.
    fn next(&mut self, deadline: Instant) -> Result<Reply, String> {
        loop {
            match self.replies.recv_deadline(deadline) {
                Ok(Ok(Reply::Ping)) => {}
                Ok(reply) => return reply,
                Err(_) => return Err("the server did not answer".into()),
            }
        }
    }
}

impl From<wire::Malformed> for String {
    fn from(_: wire::Malformed) -> Self {
        "the server sent something unreadable".into()
    }
}

/// The interfaces a known server offers. Blocks for a few seconds at worst,
/// so not for a UI thread.
pub fn scan(server: &str) -> Result<Vec<Candidate>, String> {
    let mut link = Link::dial(server)?;
    link.send(&Request::Scan)?;
    let deadline = Instant::now() + CONNECT_TIME;
    let mut found = Vec::new();
    loop {
        match link.next(deadline)? {
            Reply::Interface(i) => found.push(Candidate {
                spec: TransportSpec::Remote {
                    server: server.into(),
                    interface: i.id,
                    bitrate: i.needs_bitrate.then_some(500_000),
                    data_bitrate: None,
                    fd: i.may_do_fd,
                },
                label: i.label,
                detail: i.detail,
            }),
            Reply::ScanDone => return Ok(found),
            _ => {}
        }
    }
}

/// Server time to ours, so gaps between frames are the ones the server saw
/// and not what the network made of them.
#[derive(Default)]
struct Clock {
    /// When the server's clock read zero, by the least delayed message so far,
    /// and when we worked that out.
    zero: Option<(Instant, Instant)>,
}

impl Clock {
    fn local(&mut self, at: u64, now: Instant) -> Instant {
        let since = Duration::from_micros(at);
        let Some(sample) = now.checked_sub(since) else {
            return now;
        };
        let zero = match self.zero {
            // Two crystals drift apart by less than 100 ppm, so let the
            // estimate move that much rather than hold on to an old one.
            Some((zero, then)) => sample.min(zero + (now - then) / 10_000),
            None => sample,
        };
        self.zero = Some((zero, now));
        zero + since
    }
}

struct Slot {
    slot: u16,
    id: Id,
    data: Payload,
    period: Duration,
    /// Frames sent in earlier sessions, then in this one.
    before: u64,
    count: u64,
}

struct Remote<'a> {
    spec: TransportSpec,
    server: String,
    events: &'a Sender<Event>,
    log: &'a mut Log,
    stats: &'a mut Stats,
    /// The counters when this session began; the server's start from zero.
    before: Stats,
    link: Option<Link>,
    /// The interface is open at the server.
    open: bool,
    /// It has been open at least once, so a failure means retry.
    was_open: bool,
    retry_at: Option<Instant>,
    backoff: Duration,
    attempt: u32,
    clock: Clock,
    cyclic: BTreeMap<String, Slot>,
    /// A flash is running, with this library for its key.
    flashing: Option<Option<PathBuf>>,
}

enum Input {
    Command(Option<Command>),
    Reply(Result<Reply, String>),
    Dialled(Result<Link, String>),
    Tick,
}

pub(crate) fn run(
    spec: TransportSpec,
    commands: &Receiver<Command>,
    events: &Sender<Event>,
    log: &mut Log,
    stats: &mut Stats,
) -> Exit {
    let TransportSpec::Remote { server, .. } = &spec else {
        return Exit::Connect(spec);
    };
    let mut r = Remote {
        server: server.clone(),
        spec,
        events,
        log,
        stats,
        before: Stats::default(),
        link: None,
        open: false,
        was_open: false,
        retry_at: None,
        backoff: FIRST_RETRY,
        attempt: 0,
        clock: Clock::default(),
        cyclic: BTreeMap::new(),
        flashing: None,
    };
    let mut dialling = dial(&r.server);
    loop {
        let replies = r.link.as_ref().map_or_else(never, |l| l.replies.clone());
        let now = Instant::now();
        let wake = match (&r.link, r.retry_at) {
            (Some(l), _) => (l.last_sent + PING_EVERY).saturating_duration_since(now),
            (None, Some(at)) => at.saturating_duration_since(now),
            (None, None) => PING_EVERY,
        };
        let input = select! {
            recv(commands) -> c => Input::Command(c.ok()),
            recv(replies) -> m => Input::Reply(m.unwrap_or_else(|_| Err("connection closed".into()))),
            recv(dialling) -> l => Input::Dialled(l.unwrap_or_else(|_| Err("cannot connect".into()))),
            default(wake) => Input::Tick,
        };
        let failed = match input {
            Input::Command(None | Some(Command::Shutdown)) => {
                r.leave();
                return Exit::Quit;
            }
            Input::Command(Some(Command::Connect(next))) => {
                r.leave();
                return Exit::Connect(next);
            }
            Input::Command(Some(Command::Disconnect)) => {
                r.leave();
                r.emit(Event::Disconnected { retrying: false });
                return Exit::Idle;
            }
            Input::Command(Some(cmd)) => r.command(cmd),
            Input::Reply(reply) => reply.and_then(|m| r.reply(m)),
            Input::Dialled(link) => {
                dialling = never();
                link.and_then(|l| r.greet(l))
            }
            Input::Tick => match r.link.as_mut() {
                Some(link) => link.send(&Request::Ping),
                None => {
                    if r.retry_at.is_some_and(|at| at <= Instant::now()) {
                        r.retry_at = None;
                        dialling = dial(&r.server);
                    }
                    Ok(())
                }
            },
        };
        if let Err(e) = failed
            && !r.failed(e)
        {
            return Exit::Idle;
        }
    }
}

/// Dial on a thread of its own, so commands are still answered meanwhile. If
/// nobody waits for the result any more, dropping it hangs up.
fn dial(server: &str) -> Receiver<Result<Link, String>> {
    let (tx, rx) = bounded(1);
    let server = server.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(Link::dial(&server));
    });
    rx
}

impl Remote<'_> {
    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// Send if the interface is open; what matters otherwise is sent on open.
    fn send(&mut self, request: &Request) -> Result<(), String> {
        match self.link.as_mut() {
            Some(link) if self.open => link.send(request),
            _ => Ok(()),
        }
    }

    fn greet(&mut self, mut link: Link) -> Result<(), String> {
        let TransportSpec::Remote {
            interface,
            bitrate,
            data_bitrate,
            ..
        } = &self.spec
        else {
            unreachable!("run checked it");
        };
        link.send(&Request::Open {
            interface: interface.clone(),
            bitrate: bitrate.unwrap_or(0),
            data_bitrate: data_bitrate.unwrap_or(0),
        })?;
        self.clock = Clock::default();
        self.link = Some(link);
        Ok(())
    }

    /// The link or the interface is gone. Schedules another try, or returns
    /// `false` if there never was a connection to get back.
    fn failed(&mut self, why: String) -> bool {
        let had_it = self.open;
        self.link = None;
        self.open = false;
        if self.flashing.take().is_some() {
            self.emit(Event::FlashDone(Err(
                "the connection to the server dropped; the board stays in its bootloader".into(),
            )));
        }
        if !self.was_open {
            tracing::warn!("{}: {why}", self.server);
            self.emit(Event::ConnectFailed(why));
            return false;
        }
        if had_it {
            tracing::warn!("{} lost: {why}", self.server);
            // The server counts from zero next time.
            self.before = self.stats.clone();
            for slot in self.cyclic.values_mut() {
                slot.before += std::mem::take(&mut slot.count);
            }
            self.attempt = 0;
            self.backoff = FIRST_RETRY;
            self.emit(Event::BusError(format!("{}: {why}", short(&self.server))));
            self.emit(Event::Disconnected { retrying: true });
        } else {
            tracing::debug!("{}: {why}", self.server);
            self.attempt += 1;
            self.backoff = (self.backoff * 2).min(MAX_RETRY);
            self.emit(Event::Reconnecting {
                attempt: self.attempt,
            });
        }
        self.retry_at = Some(Instant::now() + self.backoff);
        true
    }

    /// Close the interface and wait for the server to say it is closed, so
    /// that whatever is opened next does not find the adapter still in use.
    fn leave(&mut self) {
        let flashing = self.flashing.take().is_some();
        let Some(mut link) = self.link.take() else {
            return;
        };
        if flashing {
            let _ = link.send(&Request::CancelFlash);
            self.emit(Event::FlashDone(Err("cancelled".into())));
        }
        if link.send(&Request::Close).is_ok() {
            let deadline = Instant::now() + CLOSE_TIME;
            while let Ok(reply) = link.next(deadline) {
                if matches!(reply, Reply::Closed { retrying: false }) {
                    break;
                }
            }
        }
    }

    fn command(&mut self, cmd: Command) -> Result<(), String> {
        match cmd {
            Command::Send { id, data } => {
                if !self.open {
                    self.emit(Event::BusError("not connected".into()));
                }
                self.send(&Request::Send { id, data })
            }
            Command::SetCyclic {
                key,
                id,
                data,
                period,
            } => self.set_cyclic(key, id, data, period),
            Command::ClearCyclic(key) => match self.cyclic.remove(&key) {
                Some(s) => self.send(&Request::ClearCyclic {
                    slot: s.slot,
                    name: key,
                }),
                None => Ok(()),
            },
            Command::ClearAllCyclic => {
                self.cyclic.clear();
                self.send(&Request::ClearAllCyclic)
            }
            // The log is written here, where the user is, from what the
            // server reports; a trace adds the frames `Rx` does not cover.
            Command::StartLog(path) => {
                self.log.start(path);
                self.send(&Request::Trace(self.log.active()))
            }
            Command::StopLog => {
                self.log.stop();
                self.send(&Request::Trace(false))
            }
            Command::Flash { firmware, options } => self.flash(&firmware, *options),
            Command::CancelFlash => self.send(&Request::CancelFlash),
            Command::Forward(frame) => self.send(&Request::Forward(frame)),
            Command::Value {
                message,
                signal,
                value,
            } if self.runs_rules() => self.send(&Request::Value {
                message,
                signal,
                value,
            }),
            Command::Rules {
                bench,
                channel,
                doc,
            } if self.runs_rules() => self.rules(bench, &channel, doc.as_bytes()),
            Command::Value { .. } | Command::Rules { .. } => Ok(()),
            // Between a server and its own bus thread.
            Command::Key(_) | Command::Trace(_) => Ok(()),
            Command::Connect(_) | Command::Disconnect | Command::Shutdown => {
                unreachable!("run handles these")
            }
        }
    }

    fn set_cyclic(
        &mut self,
        key: String,
        id: Id,
        data: Payload,
        period: Duration,
    ) -> Result<(), String> {
        let max = self.link.as_ref().map_or(usize::MAX, |l| l.max_cyclic);
        if !self.cyclic.contains_key(&key) && self.cyclic.len() >= max {
            self.emit(Event::BusError(format!(
                "{key} not sent: this server keeps at most {max} periodic sends"
            )));
            return Ok(());
        }
        let free = (0..=u16::MAX).find(|n| self.cyclic.values().all(|s| s.slot != *n));
        let entry = self.cyclic.entry(key.clone()).or_insert(Slot {
            slot: free.unwrap_or(u16::MAX),
            id,
            data,
            period,
            before: 0,
            count: 0,
        });
        (entry.id, entry.data, entry.period) = (id, data, period);
        let request = entry.request(&key);
        self.send(&request)
    }

    fn runs_rules(&self) -> bool {
        self.link.as_ref().is_some_and(|l| l.caps & CAP_RULES != 0)
    }

    fn rules(&mut self, bench: u64, channel: &str, doc: &[u8]) -> Result<(), String> {
        let max = self.link.as_ref().map_or(MIN_MESSAGE, |l| l.max_message);
        // Never empty, so there is always a last piece.
        let mut pieces = doc.chunks((max - RULES_HEAD).min(FLASH_CHUNK)).peekable();
        while let Some(piece) = pieces.next() {
            self.send(&Request::Rules {
                bench,
                last: pieces.peek().is_none(),
                channel: channel.to_string(),
                text: piece.to_vec(),
            })?;
        }
        Ok(())
    }

    fn flash(&mut self, fw: &flash::Firmware, options: flash::Options) -> Result<(), String> {
        let refused = match self.link.as_ref().filter(|_| self.open) {
            None => Some("not connected"),
            Some(l) if l.caps & CAP_FLASH == 0 => Some("this server cannot flash boards"),
            Some(_) => None,
        };
        if let Some(why) = refused {
            self.emit(Event::FlashDone(Err(why.into())));
            return Ok(());
        }
        self.flashing = Some(match &options.seed_key {
            Some(SeedKey::Library(lib)) => Some(lib.clone()),
            _ => None,
        });
        // Room for the record's own header.
        let max = self.link.as_ref().map_or(MIN_MESSAGE, |l| l.max_message);
        let chunk = FLASH_CHUNK.min(max - 7);
        for seg in &fw.segments {
            for (i, piece) in seg.data.chunks(chunk).enumerate() {
                self.send(&Request::FlashData {
                    addr: seg.addr.wrapping_add((i * chunk) as u32),
                    data: piece.to_vec(),
                })?;
            }
        }
        self.send(&Request::Flash {
            total: fw.total() as u32,
            options,
        })
    }

    fn reply(&mut self, reply: Reply) -> Result<(), String> {
        let now = Instant::now();
        match reply {
            Reply::Rx { at, frame } => {
                let at = self.clock.local(at, now);
                self.write_log(at, now, &frame, false);
                self.emit(Event::Rx(frame, at));
            }
            Reply::Trace { at, tx, frame } => {
                let at = self.clock.local(at, now);
                self.write_log(at, now, &frame, tx);
            }
            Reply::Opened { resumed, who } => self.opened(resumed, who)?,
            Reply::OpenFailed(e) => return Err(e),
            Reply::Closed { retrying: true } => {
                self.emit(Event::Disconnected { retrying: true });
            }
            // We hang up ourselves when we close, so this is not our doing.
            Reply::Closed { retrying: false } => return Err("closed by the server".into()),
            Reply::Retrying(attempt) => self.emit(Event::Reconnecting { attempt }),
            Reply::Error(e) => self.emit(Event::BusError(e)),
            Reply::Stats {
                tx,
                tx_errors,
                tx_echo,
                rx,
                cyclic,
            } => {
                for slot in self.cyclic.values_mut() {
                    if let Some((_, n)) = cyclic.iter().find(|(s, _)| *s == slot.slot) {
                        slot.count = *n;
                    }
                }
                self.log.flush();
                *self.stats = Stats {
                    tx: self.before.tx + tx,
                    tx_errors: self.before.tx_errors + tx_errors,
                    tx_echo: self.before.tx_echo + tx_echo,
                    rx: self.before.rx + rx,
                    cyclic: self
                        .cyclic
                        .iter()
                        .map(|(k, s)| (k.clone(), s.before + s.count))
                        .collect(),
                    logged: self.log.frames,
                };
                self.emit(Event::Stats(self.stats.clone()));
            }
            Reply::Flash(p) => self.emit(Event::Flash(p)),
            Reply::FlashDone(result) => {
                self.flashing = None;
                self.emit(Event::FlashDone(result));
            }
            Reply::Seed { resource, seed } => {
                let key = match self.flashing.as_ref().and_then(Option::as_ref) {
                    Some(lib) => {
                        flash::compute_key(lib, resource, &seed).map_err(|e| e.to_string())
                    }
                    None => Err("the target is locked and needs a seed/key library".into()),
                };
                self.send(&Request::Key(key))?;
            }
            Reply::Sent { at, frame } => {
                let at = self.clock.local(at, now);
                self.emit(Event::Sent(frame, at));
            }
            Reply::Value {
                message,
                signal,
                value,
            } => self.emit(Event::Value {
                message,
                signal,
                value,
            }),
            Reply::Cyclic { slot, name, armed } => {
                match armed {
                    // Kept like our own, so it survives a reconnect too.
                    Some((id, data, period)) => {
                        let s = self.cyclic.entry(name.clone()).or_insert(Slot {
                            slot,
                            id,
                            data,
                            period,
                            before: 0,
                            count: 0,
                        });
                        (s.slot, s.id, s.data, s.period) = (slot, id, data, period);
                    }
                    None => {
                        self.cyclic.remove(&name);
                    }
                }
                self.emit(Event::Cyclic {
                    message: name,
                    armed,
                });
            }
            Reply::Fired { rule, count } => self.emit(Event::Fired { rule, count }),
            Reply::Ping | Reply::Hello { .. } | Reply::Interface(_) | Reply::ScanDone => {}
        }
        Ok(())
    }

    fn opened(&mut self, adapter_back: bool, who: String) -> Result<(), String> {
        let resumed = self.was_open;
        self.open = true;
        self.was_open = true;
        let name = self.link.as_ref().map_or("", |l| l.name.as_str());
        self.emit(Event::Connected {
            spec: self.spec.clone(),
            who: format!("{who} on {name}"),
            resumed,
            rules: self.runs_rules(),
        });
        if adapter_back {
            return Ok(()); // the server kept everything
        }
        let mut arm: Vec<Request> = self.cyclic.iter().map(|(k, s)| s.request(k)).collect();
        if self.log.active() {
            arm.push(Request::Trace(true));
        }
        arm.iter().try_for_each(|r| self.send(r))
    }

    fn write_log(&mut self, at: Instant, now: Instant, frame: &Frame, tx: bool) {
        if self.log.active() {
            let when = SystemTime::now() - now.saturating_duration_since(at);
            self.log.write(when, &self.spec.log_name(), frame, tx);
        }
    }
}

impl Slot {
    fn request(&self, name: &str) -> Request {
        Request::SetCyclic {
            slot: self.slot,
            name: name.to_string(),
            period: self.period,
            id: self.id,
            data: self.data,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_jitter_does_not_reach_the_timestamps() {
        let start = Instant::now() + Duration::from_secs(100);
        let ms = Duration::from_millis;
        let mut clock = Clock::default();
        // Frames 10 ms apart at the server, delayed 20 ms to 90 ms on the way.
        let seen: Vec<Instant> = [20, 90, 40, 70, 25]
            .iter()
            .enumerate()
            .map(|(i, delay)| {
                let sent = ms(10) * i as u32;
                clock.local(sent.as_micros() as u64, start + sent + ms(*delay))
            })
            .collect();
        for pair in seen.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(gap >= ms(10) && gap < ms(11), "{gap:?}");
        }
    }

    #[test]
    fn an_absurd_timestamp_is_taken_as_now() {
        let now = Instant::now();
        assert_eq!(Clock::default().local(u64::MAX, now), now);
    }
}
