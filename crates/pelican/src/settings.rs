//! What pelican remembers between runs: the last adapter, DBC and rules
//! file, and the flash form. Its own file, so it never fights tuican's.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toucanet::transport::TransportSpec;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub interface: Option<TransportSpec>,
    pub bitrate: u32,
    pub data_bitrate: Option<u32>,
    pub dbc: Option<PathBuf>,
    pub rules: Option<PathBuf>,
    /// Messages on the transmit list, by name.
    pub transmit: Vec<String>,
    pub flash: toucanet::flash::Settings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            interface: None,
            bitrate: 500_000,
            data_bitrate: None,
            dbc: None,
            rules: None,
            transmit: Vec::new(),
            flash: toucanet::flash::Settings::default(),
        }
    }
}

impl Settings {
    fn path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "pelican")
            .map(|d| d.config_dir().join("settings.toml"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Best effort: losing a remembered path is not worth an error dialog.
    pub fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match toml::to_string_pretty(self) {
            Ok(text) => {
                if let Err(e) = std::fs::write(&path, text) {
                    tracing::warn!("cannot save {}: {e}", path.display());
                }
            }
            Err(e) => tracing::warn!("cannot serialise settings: {e}"),
        }
    }

    /// Where a new rules file goes: beside the DBC, where discovery looks.
    pub fn default_rules_path(&self) -> PathBuf {
        self.dbc
            .as_deref()
            .and_then(Path::parent)
            .map(|d| d.join(toucanet::rules::load::DEFAULT_NAME))
            .unwrap_or_else(|| PathBuf::from(toucanet::rules::load::DEFAULT_NAME))
    }
}
