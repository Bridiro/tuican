//! The encrypted, authenticated pipe under a remote link: Noise
//! `NNpsk0_25519_ChaChaPoly_SHA256` over TCP. Both ends prove they hold the
//! server's 32-byte key before either learns anything, each session gets fresh
//! keys, and mbedTLS on an ESP32 has every primitive it takes.
//!
//! On the wire every message is `len: u16 LE` then that many bytes.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use snow::{Builder, HandshakeState, StatelessTransportState};

use super::Key;

const NOISE: &str = "Noise_NNpsk0_25519_ChaChaPoly_SHA256";
const PROLOGUE: &[u8] = b"telecan/1";
/// An ephemeral public key and a tag: both handshake messages are this long.
const HANDSHAKE_LEN: usize = 32 + 16;
const HANDSHAKE_TIME: Duration = Duration::from_secs(5);

/// Each end says something at least this often.
pub const PING_EVERY: Duration = Duration::from_secs(1);
/// And takes the other for gone after this much silence.
pub const SILENCE: Duration = Duration::from_secs(5);

/// The sending half. Dropping it closes the connection for both halves.
pub struct Outgoing {
    tcp: TcpStream,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
    buf: Vec<u8>,
}

pub struct Incoming {
    tcp: TcpStream,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
    sealed: Vec<u8>,
    plain: Vec<u8>,
}

fn noise_err(e: snow::Error) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, e.to_string())
}

fn builder(key: &Key) -> io::Result<Builder<'_>> {
    Builder::new(NOISE.parse().expect("a valid pattern"))
        .prologue(PROLOGUE)
        .and_then(|b| b.psk(0, key.bytes()))
        .map_err(noise_err)
}

/// The client's side of the handshake.
pub fn connect(mut tcp: TcpStream, key: &Key) -> io::Result<(Outgoing, Incoming)> {
    let mut noise = builder(key)?.build_initiator().map_err(noise_err)?;
    tcp.set_write_timeout(Some(SILENCE))?;
    write_step(&mut tcp, &mut noise)?;
    read_step(&mut tcp, &mut noise)?;
    split(tcp, noise)
}

/// The server's side. Fails, having sent nothing, unless the client has the key.
pub fn accept(mut tcp: TcpStream, key: &Key) -> io::Result<(Outgoing, Incoming)> {
    let mut noise = builder(key)?.build_responder().map_err(noise_err)?;
    tcp.set_write_timeout(Some(SILENCE))?;
    read_step(&mut tcp, &mut noise)?;
    write_step(&mut tcp, &mut noise)?;
    split(tcp, noise)
}

fn write_step(tcp: &mut TcpStream, noise: &mut HandshakeState) -> io::Result<()> {
    let mut msg = [0; 2 + HANDSHAKE_LEN];
    msg[..2].copy_from_slice(&(HANDSHAKE_LEN as u16).to_le_bytes());
    noise.write_message(&[], &mut msg[2..]).map_err(noise_err)?;
    tcp.write_all(&msg)
}

/// One deadline for the whole message, so a peer without the key cannot hold
/// a connection open by trickling bytes.
fn read_step(tcp: &mut TcpStream, noise: &mut HandshakeState) -> io::Result<()> {
    let deadline = Instant::now() + HANDSHAKE_TIME;
    let mut msg = [0; 2 + HANDSHAKE_LEN];
    let mut got = 0;
    while got < msg.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        tcp.set_read_timeout(Some(left))?;
        match tcp.read(&mut msg[got..]) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    if msg[..2] != (HANDSHAKE_LEN as u16).to_le_bytes() {
        return Err(io::Error::new(ErrorKind::InvalidData, "not a handshake"));
    }
    noise.read_message(&msg[2..], &mut []).map_err(noise_err)?;
    Ok(())
}

fn split(tcp: TcpStream, noise: HandshakeState) -> io::Result<(Outgoing, Incoming)> {
    let noise = Arc::new(noise.into_stateless_transport_mode().map_err(noise_err)?);
    tcp.set_nodelay(true)?;
    tcp.set_read_timeout(Some(SILENCE))?;
    let incoming = Incoming {
        tcp: tcp.try_clone()?,
        noise: noise.clone(),
        nonce: 0,
        sealed: Vec::new(),
        plain: Vec::new(),
    };
    Ok((
        Outgoing {
            tcp,
            noise,
            nonce: 0,
            buf: Vec::new(),
        },
        incoming,
    ))
}

impl Outgoing {
    /// Seal and send one message of at most [`super::wire::MAX_MESSAGE`] bytes.
    pub fn send(&mut self, plain: &[u8]) -> io::Result<()> {
        self.buf.resize(2 + plain.len() + 16, 0);
        let n = self
            .noise
            .write_message(self.nonce, plain, &mut self.buf[2..])
            .map_err(noise_err)?;
        self.nonce += 1;
        self.buf[..2].copy_from_slice(&(n as u16).to_le_bytes());
        self.tcp.write_all(&self.buf[..2 + n])
    }
}

impl Drop for Outgoing {
    fn drop(&mut self) {
        let _ = self.tcp.shutdown(Shutdown::Both);
    }
}

impl Incoming {
    /// The next message, or an error once the peer is gone, silent for
    /// [`SILENCE`], or sent something the key does not open.
    pub fn recv(&mut self) -> io::Result<&[u8]> {
        let mut len = [0; 2];
        self.tcp.read_exact(&mut len)?;
        let len = u16::from_le_bytes(len) as usize;
        self.sealed.resize(len, 0);
        self.tcp.read_exact(&mut self.sealed)?;
        self.plain.resize(len, 0);
        let n = self
            .noise
            .read_message(self.nonce, &self.sealed, &mut self.plain)
            .map_err(noise_err)?;
        self.nonce += 1;
        Ok(&self.plain[..n])
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    fn pair(client: Key, server: Key) -> (io::Result<Incoming>, io::Result<Incoming>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let there = std::thread::spawn(move || {
            let (mut out, incoming) = accept(listener.accept().unwrap().0, &server)?;
            out.send(b"from the server")?;
            // Keep the connection up until the client has read it.
            std::mem::forget(out);
            Ok(incoming)
        });
        let here = connect(TcpStream::connect(addr).unwrap(), &client).and_then(|(mut o, i)| {
            o.send(b"from the client")?;
            std::mem::forget(o);
            Ok(i)
        });
        (here, there.join().unwrap())
    }

    #[test]
    fn the_same_key_talks_both_ways() {
        let key = Key::generate();
        let (client, server) = pair(key.clone(), key);
        assert_eq!(client.unwrap().recv().unwrap(), b"from the server");
        assert_eq!(server.unwrap().recv().unwrap(), b"from the client");
    }

    #[test]
    fn a_different_key_gets_nowhere() {
        let (client, server) = pair(Key::generate(), Key::generate());
        assert!(client.is_err());
        assert!(server.is_err());
    }
}
