//! Sharing one USB adapter between tuican instances, one CAN channel each.
//!
//! Only one process can claim a USB interface. The instance that does becomes
//! the owner and listens on a Unix socket; another instance wanting a different
//! channel of the same adapter connects to it instead of to USB. When the owner
//! quits, the socket closes, the clients see their link drop, and the bus
//! thread's ordinary reconnect makes one of them the new owner.
//!
//! The protocol is lines of text, frames in candump form:
//!
//! ```text
//! client → owner   open <channel> <bitrate> <data bitrate, 0 for classic>
//!                  tx <frame>
//!                  info
//! owner → client   ok <description> | err <reason>
//!                  rx <frame> | echo <frame>
//!                  channels <count>
//! ```

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{Frame, Transport, TransportError, candump};

/// A client this far behind is not reading; drop it rather than buffer forever.
const MAX_BACKLOG: usize = 1 << 20;

/// One socket per physical adapter, named by where it sits on the USB bus.
fn socket_path(bus: u8, address: u8, vid: u16, pid: u16) -> PathBuf {
    std::env::temp_dir().join(format!("tuican-{vid:04x}{pid:04x}-{bus}-{address}.sock"))
}

/// Take one complete line out of a receive buffer.
fn take_line(buf: &mut Vec<u8>) -> Option<String> {
    let end = buf.iter().position(|&b| b == b'\n')?;
    let line: Vec<u8> = buf.drain(..=end).take(end).collect();
    Some(String::from_utf8_lossy(&line).into_owned())
}

/// What a client asked the owner for. The owner holds the USB handle, so it is
/// the one that acts on these.
pub enum Request {
    Open {
        client: u64,
        channel: u8,
        bitrate: u32,
        data_bitrate: Option<u32>,
    },
    Send {
        channel: u8,
        frame: Frame,
    },
    /// A client went away; its channel should come off the bus.
    Closed {
        channel: u8,
    },
}

struct Conn {
    id: u64,
    stream: UnixStream,
    inbox: Vec<u8>,
    outbox: Vec<u8>,
    /// Asked for, not yet granted.
    wants: Option<u8>,
    channel: Option<u8>,
    dead: bool,
}

impl Conn {
    fn queue(&mut self, line: &str) {
        self.outbox.extend_from_slice(line.as_bytes());
        self.outbox.push(b'\n');
        if self.outbox.len() > MAX_BACKLOG {
            self.dead = true;
        }
    }

    /// Write what the socket will take now; keep the rest for next time, so a
    /// line is never cut in half.
    fn flush(&mut self) {
        while !self.outbox.is_empty() && !self.dead {
            match self.stream.write(&self.outbox) {
                Ok(0) => self.dead = true,
                Ok(n) => {
                    self.outbox.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => self.dead = true,
            }
        }
    }
}

/// The owner's side.
pub struct Host {
    listener: UnixListener,
    path: PathBuf,
    conns: Vec<Conn>,
    channels: u8,
    next_id: u64,
}

impl Host {
    pub fn bind(bus: u8, address: u8, vid: u16, pid: u16, channels: u8) -> std::io::Result<Self> {
        let path = socket_path(bus, address, vid, pid);
        // We hold the USB claim, so any socket already there is a leftover from
        // an instance that died without cleaning up.
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path,
            conns: Vec::new(),
            channels,
            next_id: 0,
        })
    }

    /// Accept, read and parse. Cheap when nothing is happening.
    pub fn poll(&mut self) -> Vec<Request> {
        while let Ok((stream, _)) = self.listener.accept() {
            if stream.set_nonblocking(true).is_err() {
                continue;
            }
            self.next_id += 1;
            self.conns.push(Conn {
                id: self.next_id,
                stream,
                inbox: Vec::new(),
                outbox: Vec::new(),
                wants: None,
                channel: None,
                dead: false,
            });
        }

        let mut out = Vec::new();
        for conn in &mut self.conns {
            let mut buf = [0u8; 4096];
            loop {
                match conn.stream.read(&mut buf) {
                    Ok(0) => {
                        conn.dead = true;
                        break;
                    }
                    Ok(n) => conn.inbox.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        conn.dead = true;
                        break;
                    }
                }
            }
            while let Some(line) = take_line(&mut conn.inbox) {
                let (verb, rest) = line.split_once(' ').unwrap_or((&line, ""));
                match verb {
                    "info" => conn.queue(&format!("channels {}", self.channels)),
                    "open" => match parse_open(rest) {
                        Some((channel, bitrate, data_bitrate)) => {
                            conn.wants = Some(channel);
                            out.push(Request::Open {
                                client: conn.id,
                                channel,
                                bitrate,
                                data_bitrate,
                            });
                        }
                        None => conn.queue("err malformed open request"),
                    },
                    "tx" => {
                        if let (Some(channel), Some(frame)) = (conn.channel, candump::parse(rest)) {
                            out.push(Request::Send { channel, frame });
                        }
                    }
                    _ => {}
                }
            }
            conn.flush();
        }

        for conn in self.conns.iter().filter(|c| c.dead) {
            if let Some(channel) = conn.channel {
                out.push(Request::Closed { channel });
            }
        }
        self.conns.retain(|c| !c.dead);
        out
    }

    /// Whether a channel is already granted to a client other than `except`.
    pub fn channel_taken(&self, channel: u8, except: u64) -> bool {
        self.conns
            .iter()
            .any(|c| c.id != except && c.channel == Some(channel))
    }

    pub fn reply_open(&mut self, client: u64, result: Result<String, String>) {
        let Some(conn) = self.conns.iter_mut().find(|c| c.id == client) else {
            return;
        };
        match result {
            Ok(who) => {
                conn.channel = conn.wants.take();
                conn.queue(&format!("ok {who}"));
            }
            Err(why) => {
                conn.wants = None;
                conn.queue(&format!("err {why}"));
            }
        }
        conn.flush();
    }

    /// Hand a frame from the adapter to whoever opened its channel.
    pub fn deliver(&mut self, channel: u8, frame: &Frame) {
        let verb = if frame.echo { "echo" } else { "rx" };
        for conn in self.conns.iter_mut().filter(|c| c.channel == Some(channel)) {
            conn.queue(&format!("{verb} {}", candump::format(frame)));
            conn.flush();
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn parse_open(rest: &str) -> Option<(u8, u32, Option<u32>)> {
    let mut parts = rest.split_whitespace();
    let channel = parts.next()?.parse().ok()?;
    let bitrate = parts.next()?.parse().ok()?;
    let data: u32 = parts.next()?.parse().ok()?;
    Some((channel, bitrate, (data > 0).then_some(data)))
}

/// One line, waiting at most `timeout` for it.
fn read_line(stream: &mut UnixStream, buf: &mut Vec<u8>, timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(line) = take_line(buf) {
            return Some(line);
        }
        let left = deadline.checked_duration_since(Instant::now())?;
        stream
            .set_read_timeout(Some(left.max(Duration::from_millis(1))))
            .ok()?;
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return None,
        }
    }
}

/// Ask a running owner how many channels its adapter has, for the picker.
pub fn channel_count(bus: u8, address: u8, vid: u16, pid: u16) -> Option<u8> {
    let mut stream = UnixStream::connect(socket_path(bus, address, vid, pid)).ok()?;
    stream.write_all(b"info\n").ok()?;
    let mut buf = Vec::new();
    let line = read_line(&mut stream, &mut buf, Duration::from_millis(500))?;
    line.strip_prefix("channels ")?.trim().parse().ok()
}

/// A channel borrowed from another instance's adapter.
pub struct Client {
    stream: UnixStream,
    inbox: Vec<u8>,
    who: String,
}

impl Client {
    /// `Ok(None)` when no instance owns the adapter, so the caller opens USB
    /// itself.
    pub fn connect(
        bus: u8,
        address: u8,
        vid: u16,
        pid: u16,
        channel: u8,
        bitrate: u32,
        data_bitrate: Option<u32>,
    ) -> Result<Option<Self>, TransportError> {
        let Ok(mut stream) = UnixStream::connect(socket_path(bus, address, vid, pid)) else {
            return Ok(None);
        };
        let open = format!("open {channel} {bitrate} {}\n", data_bitrate.unwrap_or(0));
        stream
            .write_all(open.as_bytes())
            .map_err(|e| TransportError::Other(e.to_string()))?;
        let mut inbox = Vec::new();
        // Frames cannot arrive before the grant, so the first line is the answer.
        let reply =
            read_line(&mut stream, &mut inbox, Duration::from_secs(2)).ok_or_else(|| {
                TransportError::Other("the instance sharing this adapter did not answer".into())
            })?;
        match reply.split_once(' ') {
            Some(("ok", who)) => Ok(Some(Self {
                stream,
                inbox,
                who: who.to_string(),
            })),
            Some(("err", why)) => Err(TransportError::Other(why.to_string())),
            _ => Err(TransportError::Other(format!("unexpected reply: {reply}"))),
        }
    }
}

impl Transport for Client {
    fn send(&mut self, frame: &Frame) -> Result<(), TransportError> {
        let line = format!("tx {}\n", candump::format(frame));
        self.stream
            .write_all(line.as_bytes())
            .map_err(|e| match e.kind() {
                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset => TransportError::Disconnected,
                _ => TransportError::Other(e.to_string()),
            })
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Frame>, TransportError> {
        loop {
            let line = match take_line(&mut self.inbox) {
                Some(line) => line,
                None => {
                    // Linux rounds a socket timeout up to its tick, 4 ms on a
                    // Raspberry Pi, and periodic sends would wait for it. So
                    // look without waiting and sleep, which is precise.
                    let short = timeout < Duration::from_millis(5);
                    if short {
                        self.stream.set_nonblocking(true).ok();
                    } else {
                        self.stream.set_read_timeout(Some(timeout)).ok();
                    }
                    let mut chunk = [0u8; 4096];
                    let read = self.stream.read(&mut chunk);
                    if short {
                        self.stream.set_nonblocking(false).ok();
                    }
                    match read {
                        // The owner quit: report it, and the retry takes over.
                        Ok(0) => return Err(TransportError::Disconnected),
                        Ok(n) => {
                            self.inbox.extend_from_slice(&chunk[..n]);
                            continue;
                        }
                        Err(e)
                            if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                        {
                            if short {
                                std::thread::sleep(timeout.min(Duration::from_millis(1)));
                            }
                            return Ok(None);
                        }
                        Err(_) => return Err(TransportError::Disconnected),
                    }
                }
            };
            let (verb, rest) = line.split_once(' ').unwrap_or((&line, ""));
            let frame = candump::parse(rest);
            match (verb, frame) {
                ("rx", Some(f)) => return Ok(Some(f)),
                ("echo", Some(f)) => return Ok(Some(Frame { echo: true, ..f })),
                _ => {} // anything else is not for the receive path
            }
        }
    }

    fn describe(&self) -> String {
        self.who.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canid;
    use crate::transport::Payload;

    /// Owner and client over a real socket, without USB: the client gets its
    /// grant, its frames reach the owner, and the owner's frames reach it.
    #[test]
    fn a_client_borrows_a_channel_through_the_owner() {
        // A slot no real adapter has, so a running tuican is never disturbed.
        let (bus, addr) = (250, std::process::id() as u8);
        let mut host = Host::bind(bus, addr, 0xFFFF, 0xFFFE, 2).unwrap();

        let owner = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut sent = None;
            while Instant::now() < deadline && sent.is_none() {
                for req in host.poll() {
                    match req {
                        Request::Open {
                            client, channel, ..
                        } => {
                            assert_eq!(channel, 1);
                            host.reply_open(client, Ok("test ch1".into()));
                            let id = canid::make(0x321, false).unwrap();
                            host.deliver(1, &Frame::new(id, Payload::new(&[9])));
                            host.deliver(0, &Frame::new(id, Payload::new(&[0])));
                        }
                        Request::Send { channel, frame } => sent = Some((channel, frame)),
                        Request::Closed { .. } => {}
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            sent
        });

        let mut client = Client::connect(bus, addr, 0xFFFF, 0xFFFE, 1, 500_000, None)
            .unwrap()
            .expect("owner is listening");
        assert_eq!(client.describe(), "test ch1");
        let got = client.recv(Duration::from_secs(1)).unwrap().unwrap();
        assert_eq!(&*got.data, &[9], "only channel 1 traffic reaches us");
        // Short waits take another path: nothing there, and the link still up.
        assert!(client.recv(Duration::from_millis(1)).unwrap().is_none());

        let id = canid::make(0x123, false).unwrap();
        client.send(&Frame::new(id, Payload::new(&[1, 2]))).unwrap();
        let (channel, frame) = owner.join().unwrap().expect("owner saw the send");
        assert_eq!(channel, 1);
        assert_eq!(&*frame.data, &[1, 2]);
    }

    #[test]
    fn nobody_listening_means_open_usb_yourself() {
        assert!(matches!(
            Client::connect(251, 1, 0xFFFF, 0xFFFD, 0, 500_000, None),
            Ok(None)
        ));
    }
}
