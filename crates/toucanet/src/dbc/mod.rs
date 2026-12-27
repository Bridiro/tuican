//! The database model, plus everything that turns frames into named values.
//!
//! Nothing here does I/O or reads a clock, so it is all directly testable.
//! `can-dbc` types are confined to [`load`] and the rest of the program sees
//! only the types defined here, leaving room for a second parser later.

pub mod codec;
pub mod load;
pub mod mux;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use embedded_can::Id;
use serde::{Deserialize, Serialize};

use crate::canid;

/// How a signal relates to its message's multiplexor, if at all.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mux {
    /// Always present.
    #[default]
    Plain,
    /// This signal *is* the multiplexor (`M` in the DBC).
    Selector,
    /// Present only when the multiplexor holds one of these values (`m3`).
    SelectedBy(Vec<u64>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignalDef {
    pub name: String,
    /// DBC `start_bit`: LSB position for little-endian, MSB position for big-endian.
    pub start: u16,
    pub len: u16,
    pub big_endian: bool,
    pub signed: bool,
    pub factor: f64,
    pub offset: f64,
    /// Declared limits. Frequently wrong or unset in real files; see
    /// [`mux::effective_range`].
    pub min: Option<f64>,
    pub max: Option<f64>,
    #[serde(skip)]
    pub unit: String,
    /// `VAL_` table, keyed by *raw* value.
    #[serde(skip)]
    pub choices: BTreeMap<i64, String>,
    pub mux: Mux,
}

impl SignalDef {
    pub fn choice(&self, raw: i64) -> Option<&str> {
        self.choices.get(&raw).map(String::as_str)
    }
}

#[derive(Clone, Debug)]
pub struct MessageDef {
    pub id: Id,
    pub name: String,
    pub len: usize,
    /// `GenMsgCycleTime`, when the file carries it. Used as the default send period.
    pub cycle_time_ms: Option<u32>,
    pub signals: Vec<SignalDef>,
}

impl MessageDef {
    pub fn is_multiplexed(&self) -> bool {
        self.signals.iter().any(|s| s.mux == Mux::Selector)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Database {
    pub path: PathBuf,
    /// Sorted by name, because that is the order the message pane shows.
    pub messages: Vec<MessageDef>,
    by_id: HashMap<u32, usize>,
}

impl Database {
    pub fn new(path: PathBuf, mut messages: Vec<MessageDef>) -> Self {
        messages.sort_by_key(|m| m.name.to_lowercase());
        let by_id = messages
            .iter()
            .enumerate()
            .map(|(i, m)| (canid::key(m.id), i))
            .collect();
        Self {
            path,
            messages,
            by_id,
        }
    }

    /// Several files describing one network, read as one. Where two define the
    /// same id the earlier file wins; a name used twice for different ids gets
    /// its file's name added the second time, since names must be unique.
    pub fn merge(files: Vec<Database>) -> Self {
        let mut files = files.into_iter();
        let Some(mut all) = files.next() else {
            return Self::default();
        };
        for db in files {
            let stem = db.path.file_stem().unwrap_or_default().to_string_lossy();
            for m in &db.messages {
                if all.by_id(m.id).is_some() {
                    continue;
                }
                let mut m = m.clone();
                if all.messages.iter().any(|o| o.name == m.name) {
                    m.name = format!("{}_{stem}", m.name);
                }
                all.messages.push(m);
            }
            all = Self::new(all.path, all.messages);
        }
        all
    }

    pub fn by_id(&self, id: Id) -> Option<&MessageDef> {
        self.by_id.get(&canid::key(id)).map(|&i| &self.messages[i])
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// What the header shows: the file name alone, not the whole path.
    pub fn label(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "(no dbc)".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_files_read_as_one() {
        let msg = |id, name: &str| MessageDef {
            id: canid::make(id, false).unwrap(),
            name: name.into(),
            len: 8,
            cycle_time_ms: None,
            signals: Vec::new(),
        };
        let a = Database::new("a.dbc".into(), vec![msg(1, "Speed"), msg(2, "Lights")]);
        let b = Database::new("b.dbc".into(), vec![msg(1, "Other"), msg(3, "Lights")]);
        let all = Database::merge(vec![a, b]);
        let name = |id| {
            let m = all.by_id(canid::make(id, false).unwrap()).unwrap();
            m.name.as_str()
        };
        assert_eq!((name(1), name(2), name(3)), ("Speed", "Lights", "Lights_b"));
        assert_eq!(all.messages.len(), 3);
    }
}
