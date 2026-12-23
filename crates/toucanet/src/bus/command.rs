//! UI → bus. Everything the user can ask the adapter to do.

use std::time::Duration;

use embedded_can::Id;

use crate::transport::{Payload, TransportSpec};

#[derive(Clone, Debug)]
pub enum Command {
    /// Switch interfaces. Implies disconnecting whatever is live.
    Connect(TransportSpec),
    /// Take the adapter off the bus and stop retrying.
    Disconnect,
    Send {
        id: Id,
        data: Payload,
    },
    /// `key` is the message name, so re-arming the same message replaces it
    /// rather than stacking a second sender.
    SetCyclic {
        key: String,
        id: Id,
        data: Payload,
        period: Duration,
    },
    ClearCyclic(String),
    ClearAllCyclic,
    /// Write every frame, both directions, to this file until `StopLog`.
    StartLog(std::path::PathBuf),
    StopLog,
    /// Flash a board running the OpenBLT bootloader. Periodic sends pause and
    /// received frames are not reported until it ends.
    Flash {
        firmware: crate::flash::Firmware,
        options: Box<crate::flash::Options>,
    },
    CancelFlash,
    /// The answer to [`Event::Seed`](super::event::Event::Seed).
    Key(Result<Vec<u8>, String>),
    /// Report frames as [`Event::Trace`](super::event::Event::Trace) too.
    Trace(bool),
    Shutdown,
}
