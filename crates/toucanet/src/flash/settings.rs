//! The flash fields a front end remembers between runs, in a form that
//! serialises cleanly (ids as numbers, timeouts in milliseconds).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The flash form's fields, remembered between runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub firmware: Option<PathBuf>,
    /// Ids as `canid::key` gives them: bit 31 marks an extended id.
    pub tx_id: u32,
    pub rx_id: u32,
    pub fd: bool,
    /// Bit rate switching in FD frames.
    pub brs: bool,
    pub connect_mode: u8,
    /// t1, t3, t4, t5, t6 and t7, in milliseconds.
    pub timeouts_ms: [u64; 6],
    pub seed_key: Option<PathBuf>,
    pub start: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let o = super::Options::default();
        let t = &o.timeouts;
        Self {
            firmware: None,
            tx_id: crate::canid::key(o.tx_id),
            rx_id: crate::canid::key(o.rx_id),
            fd: o.fd,
            brs: o.brs,
            connect_mode: o.connect_mode,
            timeouts_ms: [t.t1, t.t3, t.t4, t.t5, t.t6, t.t7].map(|d| d.as_millis() as u64),
            seed_key: None,
            start: o.start,
        }
    }
}

impl Settings {
    pub fn options(&self) -> super::Options {
        let id = |key: u32| {
            let ext = key & crate::canid::EXTENDED_FLAG != 0;
            crate::canid::make(key & !crate::canid::EXTENDED_FLAG, ext)
        };
        let ms = self.timeouts_ms.map(std::time::Duration::from_millis);
        let d = super::Options::default();
        super::Options {
            tx_id: id(self.tx_id).unwrap_or(d.tx_id),
            rx_id: id(self.rx_id).unwrap_or(d.rx_id),
            fd: self.fd,
            brs: self.brs,
            connect_mode: self.connect_mode,
            timeouts: super::Timeouts {
                t1: ms[0],
                t3: ms[1],
                t4: ms[2],
                t5: ms[3],
                t6: ms[4],
                t7: ms[5],
            },
            seed_key: self.seed_key.clone().map(super::SeedKey::Library),
            start: self.start,
        }
    }
}
