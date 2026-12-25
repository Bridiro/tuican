//! What Pelican remembers between runs: its channels (adapter, DBC files,
//! transmit list), the rules file, and the flash form. Its own file, so it
//! never fights tuican's.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toucanet::transport::TransportSpec;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub rules: Option<PathBuf>,
    pub flash: toucanet::flash::Settings,
    pub channels: Vec<ChannelSettings>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelSettings {
    pub name: String,
    /// An index into [`crate::theme::CHANNELS`].
    pub color: usize,
    pub bitrate: u32,
    pub data_bitrate: Option<u32>,
    /// The files describing this network, read as one.
    pub dbc: Vec<PathBuf>,
    /// Messages on the transmit list, by name.
    pub transmit: Vec<String>,
    pub interface: Option<TransportSpec>,
}

impl Default for ChannelSettings {
    fn default() -> Self {
        Self {
            name: "CAN 1".into(),
            color: 0,
            bitrate: 500_000,
            data_bitrate: None,
            dbc: Vec::new(),
            transmit: Vec::new(),
            interface: None,
        }
    }
}

/// The settings of a Pelican that had one channel, all at the top level.
#[derive(Default, Deserialize)]
#[serde(default)]
struct OneChannel {
    interface: Option<TransportSpec>,
    bitrate: Option<u32>,
    data_bitrate: Option<u32>,
    dbc: Option<PathBuf>,
    transmit: Vec<String>,
}

impl Settings {
    fn path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "pelican")
            .map(|d| d.config_dir().join("settings.toml"))
    }

    pub fn load() -> Self {
        let text = Self::path().and_then(|p| std::fs::read_to_string(p).ok());
        Self::parse(&text.unwrap_or_default())
    }

    /// Always with at least one channel.
    fn parse(text: &str) -> Self {
        let mut s: Self = toml::from_str(text).unwrap_or_default();
        if s.channels.is_empty() {
            let old: OneChannel = toml::from_str(text).unwrap_or_default();
            let new = ChannelSettings::default();
            s.channels.push(ChannelSettings {
                interface: old.interface,
                bitrate: old.bitrate.unwrap_or(new.bitrate),
                data_bitrate: old.data_bitrate,
                dbc: old.dbc.into_iter().collect(),
                transmit: old.transmit,
                ..new
            });
        }
        s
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

    /// Where a new rules file goes: beside the first DBC, where discovery looks.
    pub fn default_rules_path(&self) -> PathBuf {
        let name = toucanet::rules::load::DEFAULT_NAME;
        self.channels
            .iter()
            .find_map(|c| c.dbc.first()?.parent())
            .map_or_else(|| PathBuf::from(name), |d: &Path| d.join(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_before_channels_still_count() {
        let s = Settings::parse(
            "bitrate = 250000\ndbc = \"/x/car.dbc\"\nrules = \"/x/r.toml\"\ntransmit = [\"Motor\"]\n[interface]\nkind = \"virtual\"\n",
        );
        assert_eq!(s.rules, Some("/x/r.toml".into()));
        let c = &s.channels[0];
        assert_eq!((c.bitrate, &*c.dbc), (250_000, &["/x/car.dbc".into()][..]));
        assert_eq!(c.transmit, ["Motor"]);
        assert_eq!(c.interface, Some(TransportSpec::Virtual));
        assert_eq!(s.channels.len(), 1);
    }

    #[test]
    fn several_channels_come_back() {
        let s = Settings {
            channels: vec![
                ChannelSettings {
                    interface: Some(TransportSpec::Virtual),
                    ..Default::default()
                },
                ChannelSettings {
                    name: "Body".into(),
                    color: 1,
                    dbc: vec!["a.dbc".into(), "b.dbc".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let text = toml::to_string_pretty(&s).unwrap();
        assert_eq!(Settings::parse(&text).channels, s.channels);
    }
}
