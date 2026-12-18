//! Adapters. Everything here turns bytes on a wire into [`Frame`]s and back.
//! Nothing here knows what a DBC is.

pub mod candump;
pub mod discover;
pub mod gs_usb;
pub mod replay;
pub mod slcan;
pub mod spec;
pub mod virt;

#[cfg(unix)]
pub mod share;

#[cfg(target_os = "linux")]
pub mod socketcan;

use std::fmt;
use std::ops::Deref;
use std::time::Duration;

use embedded_can::Id;

pub use spec::TransportSpec;

/// A CAN payload, inline. 64 bytes so classic and FD frames share one type and
/// the receive path allocates nothing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Payload {
    bytes: [u8; 64],
    len: u8,
}

impl Payload {
    pub const MAX: usize = 64;

    pub fn new(src: &[u8]) -> Self {
        let len = src.len().min(Self::MAX);
        let mut bytes = [0u8; Self::MAX];
        bytes[..len].copy_from_slice(&src[..len]);
        Self {
            bytes,
            len: len as u8,
        }
    }

    pub fn hex(&self) -> String {
        self.iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

impl Deref for Payload {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

impl fmt::Debug for Payload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}]", self.hex())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub id: Id,
    pub data: Payload,
    /// The adapter handing us back a frame *we* transmitted.
    ///
    /// gs_usb does this for every send. Without the distinction, everything you
    /// transmit shows up in the receive table as though the bus had answered.
    pub echo: bool,
    /// A CAN FD frame, and whether its data phase switched to the data bitrate.
    pub fd: bool,
    pub brs: bool,
}

impl Frame {
    /// A frame to transmit. Anything longer than 8 bytes can only be FD; it is
    /// sent with bit rate switching and padded up to the next length FD allows.
    ///
    /// shortcut: a message of 8 bytes or less always goes out as classic CAN,
    /// even if the DBC marks it FD. Upgrade if a bus ever needs FD-only short
    /// frames (FD controllers accept classic ones, so none has so far).
    pub fn new(id: Id, data: Payload) -> Self {
        let fd = data.len() > 8;
        let data = if fd {
            let mut padded = [0u8; Payload::MAX];
            padded[..data.len()].copy_from_slice(&data);
            Payload::new(&padded[..dlc_to_len(len_to_dlc(data.len()))])
        } else {
            data
        };
        Self {
            id,
            data,
            echo: false,
            fd,
            brs: fd,
        }
    }
}

/// The lengths a CAN FD DLC can encode, indexed by DLC.
const FD_LENS: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 12, 16, 20, 24, 32, 48, 64];

pub fn dlc_to_len(dlc: u8) -> usize {
    FD_LENS[(dlc & 0xF) as usize]
}

/// The smallest DLC whose length holds `len` bytes.
pub fn len_to_dlc(len: usize) -> u8 {
    FD_LENS.iter().position(|&l| l >= len).unwrap_or(15) as u8
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("device not found: {0}")]
    NotFound(String),
    /// Carries the remedy, not just the errno. See `gs_usb::PERMISSION_HINT`.
    #[error("{0}")]
    Permission(String),
    #[error("this adapter cannot do {0} bit/s")]
    Bitrate(u32),
    #[error("link is down")]
    Disconnected,
    #[error("{0}")]
    Other(String),
}

impl From<anyhow::Error> for TransportError {
    fn from(e: anyhow::Error) -> Self {
        Self::Other(format!("{e:#}"))
    }
}

/// One adapter, driven exclusively by the bus thread.
///
/// `Send` but deliberately not `Sync` or `Clone`. The bus thread owns the only
/// handle, so "exactly one interface is live" holds by construction rather than
/// by a runtime check.
pub trait Transport: Send {
    fn send(&mut self, frame: &Frame) -> Result<(), TransportError>;

    /// `Ok(None)` on timeout. That is the normal quiet-bus case, not an error.
    fn recv(&mut self, timeout: Duration) -> Result<Option<Frame>, TransportError>;

    /// One line for the header bar, e.g. `candleLight 1d50:606f @ 1 Mbit/s`.
    fn describe(&self) -> String;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fd_lengths_round_up_to_what_a_dlc_can_say() {
        assert_eq!(len_to_dlc(8), 8);
        assert_eq!(len_to_dlc(9), 9);
        assert_eq!(dlc_to_len(len_to_dlc(9)), 12);
        assert_eq!(dlc_to_len(len_to_dlc(33)), 48);
        assert_eq!(len_to_dlc(64), 15);
        for len in 0..=64 {
            assert!(dlc_to_len(len_to_dlc(len)) >= len);
        }
    }

    #[test]
    fn long_payloads_become_padded_fd_frames() {
        let id = crate::canid::make(0x10, false).unwrap();
        let classic = Frame::new(id, Payload::new(&[1; 8]));
        assert!(!classic.fd && !classic.brs);
        let fd = Frame::new(id, Payload::new(&[7; 10]));
        assert!(fd.fd && fd.brs);
        assert_eq!(fd.data.len(), 12);
        assert_eq!(&fd.data[..10], &[7; 10]);
        assert_eq!(&fd.data[10..], &[0, 0]);
    }
}
