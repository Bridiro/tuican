//! Bus → UI. Note there is no "decoded" anything here: the bus never sees a DBC.

use std::time::Instant;

use crate::transport::{Frame, TransportSpec};

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub tx: u64,
    pub tx_errors: u64,
    /// Frames the adapter handed back to us as our own. Counted, not shown as traffic.
    pub tx_echo: u64,
    pub rx: u64,
    /// Message name → frames sent, for the cyclic strip.
    pub cyclic: Vec<(String, u64)>,
    /// Frames written to the log since it started.
    pub logged: u64,
}

#[derive(Clone, Debug)]
pub enum Event {
    Rx(Frame, Instant),
    /// A frame `Rx` leaves out: one we sent, or any during a flash. Only while
    /// [`Command::Trace`](super::command::Command::Trace) is on, so whoever
    /// relays these events can still keep a complete log.
    Trace {
        frame: Frame,
        at: Instant,
        tx: bool,
    },
    Connected {
        spec: TransportSpec,
        who: String,
        /// True when this is the link coming back by itself, not a fresh
        /// connect. The periodic sends were kept and are already running again.
        resumed: bool,
    },
    ConnectFailed(String),
    Disconnected {
        /// True while the bus is retrying on its own, so the UI can say so and
        /// keep showing the periodic sends that will resume.
        retrying: bool,
    },
    /// A retry attempt that did not succeed.
    Reconnecting {
        attempt: u32,
    },
    BusError(String),
    /// The log file now being written, or `None` once it is closed.
    Logging(Option<std::path::PathBuf>),
    Stats(Stats),
    /// How a flash job is getting on, a few times a second.
    Flash(crate::flash::Progress),
    /// A flash with [`SeedKey::Ask`](crate::flash::SeedKey::Ask) needs the key
    /// for this seed; it waits for `Command::Key`.
    Seed {
        resource: u8,
        seed: Vec<u8>,
    },
    /// The flash job ended: `Err` carries what went wrong.
    FlashDone(Result<(), String>),
}
