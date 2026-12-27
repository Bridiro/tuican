//! UI → bus. Everything the user can ask the adapter to do.

use std::time::Duration;

use embedded_can::Id;

use crate::transport::{Frame, Payload, TransportSpec};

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
    /// Send this exact frame once, whatever kind of frame it is.
    Forward(Frame),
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
    /// A signal of a message we send was set. The bus has no use for it; rules
    /// that run elsewhere do.
    Value {
        message: String,
        signal: String,
        value: f64,
    },
    /// Rules for the other end to run, if there is one that can. `bench` ties
    /// together the channels one front end has there, each with its name in
    /// the rules; `doc` comes from [`crate::rules::ship`].
    Rules {
        bench: u64,
        channel: String,
        doc: std::sync::Arc<str>,
    },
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
