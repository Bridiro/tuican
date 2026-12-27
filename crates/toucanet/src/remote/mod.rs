//! Using an adapter plugged into another machine.
//!
//! A telecan server runs the same bus thread as a local app, next to the
//! adapter, and this module carries [`Command`](crate::bus::command::Command)s
//! and [`Event`](crate::bus::event::Event)s to and from it. Periodic sends,
//! timestamps, retries and flashing therefore keep the timing they have
//! locally, whatever the network does in between.

pub mod channel;
pub(crate) mod client;
pub mod servers;
pub mod wire;

use std::fmt;
use std::str::FromStr;

pub use client::scan;

/// The port a server listens on unless told otherwise.
pub const PORT: u16 = 4226;

const SCHEME: &str = "telecan://";

/// The secret a server and its clients share. Whoever has it has the bus.
#[derive(Clone, PartialEq, Eq)]
pub struct Key([u8; 32]);

impl Key {
    pub fn generate() -> Self {
        let params = "Noise_NN_25519_ChaChaPoly_SHA256";
        // A fresh private key is 32 bytes from the system's random source.
        let pair = snow::Builder::new(params.parse().expect("a valid pattern"))
            .generate_keypair()
            .expect("the system has a random source");
        Self(pair.private.try_into().expect("32 bytes"))
    }

    pub(crate) fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 64 hex digits. Deliberately not `Display`: a key is only ever written
    /// out on purpose.
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl FromStr for Key {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let mut out = [0; 32];
        if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("a telecan key is 64 hex digits".into());
        }
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("checked above");
        }
        Ok(Self(out))
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Key(..)")
    }
}

/// What the server prints and the user pastes: `telecan://KEY@HOST:PORT`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    /// `host:port`, always with the port.
    pub server: String,
    pub key: Key,
}

impl FromStr for Address {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let s = s.trim().trim_end_matches('/');
        let s = s.strip_prefix(SCHEME).unwrap_or(s);
        let Some((key, host)) = s.split_once('@') else {
            return Err("an address looks like telecan://KEY@HOST".into());
        };
        Ok(Self {
            server: with_port(host)?,
            key: key.parse()?,
        })
    }
}

/// `host` with the default port unless it names one. IPv6 needs brackets.
pub fn with_port(host: &str) -> Result<String, String> {
    let host = host.trim();
    let bad = || format!("{host:?} is not a host name");
    if host.is_empty() || host.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return Err(bad());
    }
    let name_end = if host.starts_with('[') {
        host.find(']').ok_or_else(bad)? + 1
    } else {
        host.find(':').unwrap_or(host.len())
    };
    let (name, port) = host.split_at(name_end);
    match port.strip_prefix(':') {
        None if port.is_empty() => Ok(format!("{name}:{PORT}")),
        Some(p) if !name.is_empty() && p.parse::<u16>().is_ok_and(|p| p != 0) => Ok(host.into()),
        _ => Err(bad()),
    }
}

/// `server` without the port when it is the usual one, for showing.
pub fn short(server: &str) -> &str {
    server
        .strip_suffix(&PORT.to_string())
        .and_then(|s| s.strip_suffix(':'))
        .unwrap_or(server)
}

impl Address {
    /// The form to paste. It holds the key.
    pub fn to_url(&self) -> String {
        format!("{SCHEME}{}@{}", self.key.to_hex(), short(&self.server))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_reads_back_with_and_without_the_extras() {
        let key = Key::generate();
        let hex = key.to_hex();
        for (text, server) in [
            (
                format!("telecan://{hex}@pi.example.org"),
                "pi.example.org:4226",
            ),
            (format!(" {hex}@10.0.0.2:5000/ "), "10.0.0.2:5000"),
            (format!("{hex}@[fe80::1]"), "[fe80::1]:4226"),
            (format!("{hex}@[fe80::1]:99"), "[fe80::1]:99"),
        ] {
            let a: Address = text.parse().unwrap();
            assert_eq!((a.server.as_str(), &a.key), (server, &key));
            assert_eq!(a.to_url().parse::<Address>().unwrap(), a);
        }
        for bad in [
            "pi.example.org".to_string(),
            "1234@pi".into(),
            format!("{hex}@"),
            format!("{hex}@pi:port"),
            format!("{hex}@fe80::1"),
            format!("{}é@pi", "a".repeat(62)),
        ] {
            assert!(bad.parse::<Address>().is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn a_key_does_not_leak_through_debug() {
        let key = Key::generate();
        assert!(!format!("{key:?}").contains(&key.to_hex()[..8]));
        assert_ne!(key, Key::generate());
    }
}
