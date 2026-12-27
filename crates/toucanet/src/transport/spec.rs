//! A serialisable description of "how to connect", so the picker, the config
//! file and the CLI all speak the same language.

use serde::{Deserialize, Serialize};

use super::{Transport, TransportError};

/// Offered in the picker; the first is the default for a fresh install.
pub const COMMON_BITRATES: &[u32] = &[1_000_000, 500_000, 250_000, 125_000];

/// CAN FD data-phase rates offered after the nominal one.
pub const DATA_BITRATES: &[u32] = &[1_000_000, 2_000_000, 4_000_000, 5_000_000, 8_000_000];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransportSpec {
    /// candleLight and friends. `bus`/`address` locate the device; `vid`/`pid`
    /// are kept only so the label survives a replug onto a different address.
    GsUsb {
        bus: u8,
        address: u8,
        vid: u16,
        pid: u16,
        /// Which CAN channel of a multi-channel adapter. Old configs have none.
        #[serde(default)]
        channel: u8,
        bitrate: u32,
        /// CAN FD data-phase rate; `None` is classic CAN.
        #[serde(default)]
        data_bitrate: Option<u32>,
    },
    #[cfg(target_os = "linux")]
    SocketCan {
        iface: String,
    },
    Slcan {
        port: String,
        bitrate: u32,
        #[serde(default)]
        data_bitrate: Option<u32>,
    },
    Virtual,
    /// Play a recorded log back as receive traffic, at its original pace.
    Replay {
        path: std::path::PathBuf,
    },
    /// An interface of a telecan server. The bus thread runs it through
    /// [`crate::remote`]; the server's key is not kept here.
    Remote {
        /// `host:port`.
        server: String,
        /// The server's own id for it.
        interface: String,
        /// `None` when the interface sets its own.
        bitrate: Option<u32>,
        #[serde(default)]
        data_bitrate: Option<u32>,
        #[serde(default)]
        fd: bool,
    },
    /// Drops the link once, to exercise reconnect. Test builds only.
    #[cfg(test)]
    Flaky,
    /// A locked bootloader to flash. Test builds only.
    #[cfg(test)]
    Target,
}

impl TransportSpec {
    /// Whether the picker should ask for a bitrate before connecting.
    pub fn needs_bitrate(&self) -> bool {
        match self {
            Self::GsUsb { .. } | Self::Slcan { .. } => true,
            Self::Remote { bitrate, .. } => bitrate.is_some(),
            #[cfg(target_os = "linux")]
            Self::SocketCan { .. } => false, // set with `ip link`, not by us
            Self::Virtual | Self::Replay { .. } => false,
            #[cfg(test)]
            Self::Flaky | Self::Target => false,
        }
    }

    /// The interface column of a log file, as candump would name it.
    pub fn log_name(&self) -> String {
        match self {
            #[cfg(target_os = "linux")]
            Self::SocketCan { iface } => iface.clone(),
            Self::GsUsb { channel, .. } => format!("can{channel}"),
            Self::Remote { interface, .. } => match interface.rsplit(':').next() {
                Some(name) if name.contains("can") && !name.contains(char::is_whitespace) => {
                    name.into()
                }
                _ => "can0".into(),
            },
            _ => "can0".into(),
        }
    }

    pub fn with_bitrate(mut self, rate: u32) -> Self {
        match &mut self {
            Self::GsUsb { bitrate, .. } | Self::Slcan { bitrate, .. } => *bitrate = rate,
            Self::Remote {
                bitrate: Some(bitrate),
                ..
            } => *bitrate = rate,
            _ => {}
        }
        self
    }

    /// Whether the picker should offer a CAN FD data rate. Whether the adapter
    /// really does FD is only known once it is open, and it says so then.
    pub fn may_do_fd(&self) -> bool {
        matches!(
            self,
            Self::GsUsb { .. } | Self::Slcan { .. } | Self::Remote { fd: true, .. }
        )
    }

    pub fn with_data_bitrate(mut self, rate: Option<u32>) -> Self {
        match &mut self {
            Self::GsUsb { data_bitrate, .. }
            | Self::Slcan { data_bitrate, .. }
            | Self::Remote { data_bitrate, .. } => *data_bitrate = rate,
            _ => {}
        }
        self
    }

    pub fn data_bitrate(&self) -> Option<u32> {
        match self {
            Self::GsUsb { data_bitrate, .. }
            | Self::Slcan { data_bitrate, .. }
            | Self::Remote { data_bitrate, .. } => *data_bitrate,
            _ => None,
        }
    }

    pub fn bitrate(&self) -> Option<u32> {
        match self {
            Self::GsUsb { bitrate, .. } | Self::Slcan { bitrate, .. } => Some(*bitrate),
            Self::Remote { bitrate, .. } => *bitrate,
            _ => None,
        }
    }

    /// Whether what is sent comes back as if another node had sent it.
    pub fn loops_back(&self) -> bool {
        match self {
            TransportSpec::Virtual => true,
            TransportSpec::Remote { interface, .. } => interface == "virtual",
            _ => false,
        }
    }

    /// Identity ignoring the bitrate, for "is this the one I used last time?".
    pub fn same_device(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::GsUsb {
                    bus: a,
                    address: b,
                    channel: x,
                    ..
                },
                Self::GsUsb {
                    bus: c,
                    address: d,
                    channel: y,
                    ..
                },
            ) => a == c && b == d && x == y,
            #[cfg(target_os = "linux")]
            (Self::SocketCan { iface: a }, Self::SocketCan { iface: b }) => a == b,
            (Self::Slcan { port: a, .. }, Self::Slcan { port: b, .. }) => a == b,
            (
                Self::Remote {
                    server: a,
                    interface: x,
                    ..
                },
                Self::Remote {
                    server: b,
                    interface: y,
                    ..
                },
            ) => a == b && x == y,
            (Self::Virtual, Self::Virtual) => true,
            (Self::Replay { path: a }, Self::Replay { path: b }) => a == b,
            #[cfg(test)]
            (Self::Flaky, Self::Flaky) => true,
            _ => false,
        }
    }
}

/// Build the one live transport. The caller drops the previous one first.
pub fn open(spec: &TransportSpec) -> Result<Box<dyn Transport>, TransportError> {
    Ok(match spec {
        TransportSpec::GsUsb {
            bus,
            address,
            vid,
            pid,
            channel,
            bitrate,
            data_bitrate,
        } => super::gs_usb::open(
            *bus,
            *address,
            *vid,
            *pid,
            *channel,
            *bitrate,
            *data_bitrate,
        )?,
        #[cfg(target_os = "linux")]
        TransportSpec::SocketCan { iface } => Box::new(super::socketcan::SocketCan::open(iface)?),
        TransportSpec::Slcan {
            port,
            bitrate,
            data_bitrate,
        } => Box::new(super::slcan::Slcan::open(port, *bitrate, *data_bitrate)?),
        TransportSpec::Remote { .. } => {
            return Err(TransportError::Other(
                "a remote interface is opened by the bus thread".into(),
            ));
        }
        TransportSpec::Virtual => Box::new(super::virt::Loopback::new()),
        TransportSpec::Replay { path } => Box::new(super::replay::Replay::open(path)?),
        #[cfg(test)]
        TransportSpec::Flaky => Box::new(super::virt::flaky::Flaky::default()),
        #[cfg(test)]
        TransportSpec::Target => {
            let mut target = crate::flash::target::Target::new(8, false);
            target.seed = Some(vec![5, 6, 7]);
            Box::new(target)
        }
    })
}
