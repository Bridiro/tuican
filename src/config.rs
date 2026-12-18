//! Remembers the last session, so the second launch is `tuican` and two Enters.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::transport::TransportSpec;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub interface: Option<TransportSpec>,
    pub bitrate: u32,
    pub dbc: Option<PathBuf>,
    pub rules: Option<PathBuf>,
    pub mouse: bool,
    pub flash: FlashSettings,
}

/// The flash form's fields, remembered between runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct FlashSettings {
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

impl Default for FlashSettings {
    fn default() -> Self {
        let o = crate::flash::Options::default();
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

impl FlashSettings {
    pub fn options(&self) -> crate::flash::Options {
        let id = |key: u32| {
            let ext = key & crate::canid::EXTENDED_FLAG != 0;
            crate::canid::make(key & !crate::canid::EXTENDED_FLAG, ext)
        };
        let ms = self.timeouts_ms.map(std::time::Duration::from_millis);
        let d = crate::flash::Options::default();
        crate::flash::Options {
            tx_id: id(self.tx_id).unwrap_or(d.tx_id),
            rx_id: id(self.rx_id).unwrap_or(d.rx_id),
            fd: self.fd,
            brs: self.brs,
            connect_mode: self.connect_mode,
            timeouts: crate::flash::Timeouts {
                t1: ms[0],
                t3: ms[1],
                t4: ms[2],
                t5: ms[3],
                t6: ms[4],
                t7: ms[5],
            },
            seed_key: self.seed_key.clone(),
            start: self.start,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            interface: None,
            bitrate: 500_000,
            dbc: None,
            rules: None,
            mouse: true,
            flash: FlashSettings::default(),
        }
    }
}

impl Config {
    pub fn path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "tuican").map(|d| d.config_dir().join("config.toml"))
    }

    /// A corrupt or old config must never stop the tool starting; fall back.
    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        toml::from_str(&text).unwrap_or_else(|e| {
            tracing::warn!(error = %e, ?path, "ignoring unreadable config");
            Self::default()
        })
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match toml::to_string_pretty(self) {
            Ok(text) => {
                if let Err(e) = std::fs::write(&path, text) {
                    tracing::warn!(error = %e, ?path, "could not save config");
                }
            }
            Err(e) => tracing::warn!(error = %e, "could not serialise config"),
        }
    }

    /// Only remember a DBC we can actually still find next time.
    pub fn remember_dbc(&mut self, path: &Path) {
        self.dbc = path
            .canonicalize()
            .ok()
            .or_else(|| Some(path.to_path_buf()));
    }
}
