//! Rules as they travel to a telecan server: the rules file's own format, with
//! the messages they name in front, so the server needs no DBC and sees no more
//! of it than it has to.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{Rule, TxValues, Value, load, save};
use crate::canid;
use crate::dbc::{Database, MessageDef, SignalDef};

/// More text than any real set of rules; a limit for the receiving end.
pub const MAX_DOC: usize = 4 * 1024 * 1024;

pub struct Doc {
    /// Grows with every change, so a late copy of an old set is recognised.
    pub rev: u32,
    /// Each network: name, the messages the rules use, the values we send.
    pub networks: Vec<(String, Arc<Database>, TxValues)>,
    /// Each rule with the number its events carry.
    pub rules: Vec<(u16, Rule)>,
}

#[derive(Serialize, Deserialize)]
struct Head {
    rev: u32,
    ids: Vec<u16>,
    #[serde(default)]
    network: Vec<Network>,
}

#[derive(Serialize, Deserialize)]
struct Network {
    name: String,
    #[serde(default)]
    message: Vec<Message>,
}

#[derive(Serialize, Deserialize)]
struct Message {
    name: String,
    /// The CAN id, bit 31 set for an extended one.
    id: u32,
    len: usize,
    signals: Vec<SignalDef>,
    #[serde(default)]
    values: BTreeMap<String, f64>,
}

/// `networks` in rule order, the first being the one blank names mean.
pub fn write(
    rev: u32,
    networks: &[(&str, &Database, &TxValues)],
    rules: &[(u16, &Rule)],
) -> String {
    let first = networks.first().map_or("", |n| n.0);
    let rules: Vec<(u16, Rule)> = rules
        .iter()
        .map(|(id, rule)| {
            let mut rule = (*rule).clone();
            for channel in rule.channels_mut() {
                // The server may have only some of them, so "the first" is
                // not the same one there.
                if channel.is_empty() {
                    *channel = first.to_string();
                }
            }
            (*id, rule)
        })
        .collect();
    let mut used: BTreeSet<(&str, &str)> = BTreeSet::new();
    for (_, rule) in &rules {
        used.extend(rule.on.iter().map(|m| (&*m.channel, &*m.message)));
        used.extend(rule.conditions().map(|c| (&*c.channel, &*c.message)));
        for act in &rule.then {
            used.insert((&act.channel, &act.message));
            for (_, v) in &act.set {
                if let Value::From {
                    channel, message, ..
                } = v
                {
                    used.insert((channel, message));
                }
            }
        }
    }
    let head = Head {
        rev,
        ids: rules.iter().map(|(id, _)| *id).collect(),
        network: networks
            .iter()
            .map(|(name, db, values)| Network {
                name: name.to_string(),
                message: db
                    .messages
                    .iter()
                    .filter(|m| used.contains(&(*name, &*m.name)))
                    .map(|m| Message {
                        name: m.name.clone(),
                        id: canid::key(m.id),
                        len: m.len,
                        signals: m.signals.clone(),
                        // Only what was set by hand: the rest starts the same.
                        values: values
                            .get(&m.name)
                            .map(|v| v.iter().map(|(k, v)| (k.clone(), *v)).collect())
                            .unwrap_or_else(|| {
                                crate::dbc::mux::initial_values(m).into_iter().collect()
                            }),
                    })
                    .collect(),
            })
            .collect(),
    };
    let head = toml::to_string(&head).expect("plain data always serialises");
    let rules: Vec<Rule> = rules.into_iter().map(|(_, r)| r).collect();
    format!("{head}\n{}", save::to_toml(&rules))
}

/// Read it back, refusing what a codec could not work with.
pub fn read(text: &str) -> Result<Doc, String> {
    let head: Head = toml::from_str(text).map_err(|e| e.to_string())?;
    let rules = load::parse(text)?;
    if head.ids.len() != rules.len() {
        return Err("as many ids as rules, please".into());
    }
    let mut networks = Vec::new();
    for net in head.network {
        let mut messages = Vec::new();
        let mut values = HashMap::new();
        for m in net.message {
            let bad = m.len > 64
                || m.signals.iter().any(|s| {
                    s.len == 0
                        || s.len > 64
                        || s.start > 511
                        || !s.factor.is_normal()
                        || !s.offset.is_finite()
                });
            let id = canid::from_key(m.id).filter(|_| !bad);
            let Some(id) = id else {
                return Err(format!("{}: not a message a bus can carry", m.name));
            };
            values.insert(m.name.clone(), m.values.into_iter().collect());
            messages.push(MessageDef {
                id,
                name: m.name,
                len: m.len,
                cycle_time_ms: None,
                signals: m.signals,
            });
        }
        let db = Arc::new(Database::new(PathBuf::new(), messages));
        networks.push((net.name, db, values));
    }
    Ok(Doc {
        rev: head.rev,
        networks,
        rules: head.ids.into_iter().zip(rules).collect(),
    })
}
