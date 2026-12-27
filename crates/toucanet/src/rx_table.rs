//! What the receive pane shows. Decoding happens here, on the UI side, which is
//! what makes swapping the DBC at runtime a pointer swap instead of a reconnect.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use embedded_can::Id;

use crate::canid;
use crate::dbc::{Database, codec};
use crate::transport::{Frame, Payload};

#[derive(Clone)]
pub struct RxRow {
    pub id: Id,
    /// The DBC name, or the hex id when nothing matches.
    pub name: String,
    pub known: bool,
    pub count: u64,
    pub last_seen: Instant,
    /// Smoothed inter-arrival time; 0 until the second frame arrives.
    pub period_ms: f64,
    /// Every inter-arrival time since the row appeared, summarised.
    pub timing: Timing,
    pub data: Payload,
    /// Set when the last frame was CAN FD, and whether it switched bitrate.
    pub fd: bool,
    pub brs: bool,
    pub decoded: String,
    /// The same signals as numbers, for the rules engine to test against.
    pub values: HashMap<String, f64>,
}

impl RxRow {
    /// A node that has stopped talking, judged against its own observed rate.
    pub fn stale(&self, now: Instant) -> bool {
        self.period_ms > 0.0
            && now.duration_since(self.last_seen).as_secs_f64() * 1000.0 > self.period_ms * 3.0
    }
}

/// Inter-arrival times in ms: last, extremes, mean and spread.
#[derive(Clone, Copy, Default, Debug)]
pub struct Timing {
    pub n: u64,
    pub last: f64,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    /// Sum of squared deviations (Welford), for the spread.
    m2: f64,
}

impl Timing {
    fn add(&mut self, ms: f64) {
        self.n += 1;
        self.last = ms;
        (self.min, self.max) = if self.n == 1 {
            (ms, ms)
        } else {
            (self.min.min(ms), self.max.max(ms))
        };
        let d = ms - self.mean;
        self.mean += d / self.n as f64;
        self.m2 += d * (ms - self.mean);
    }

    /// Standard deviation: how much the period wanders around its mean.
    pub fn jitter(&self) -> f64 {
        if self.n < 2 {
            0.0
        } else {
            (self.m2 / (self.n - 1) as f64).sqrt()
        }
    }
}

/// Keyed so that standard `0x123` and extended `0x123` stay distinct, and so
/// iteration is in id order without a sort on every frame.
#[derive(Default)]
pub struct RxTable {
    rows: BTreeMap<u32, RxRow>,
}

impl RxTable {
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn get(&self, key: u32) -> Option<&RxRow> {
        self.rows.get(&key)
    }

    pub fn clear(&mut self) {
        self.rows.clear();
    }

    /// Rows matching a search on name, hex id or decoded text, in pane order.
    pub fn matching(&self, query: &str) -> Vec<&RxRow> {
        if query.is_empty() {
            return self.rows.values().collect();
        }
        let needle = query.to_lowercase();
        self.rows
            .values()
            .filter(|r| {
                r.name.to_lowercase().contains(&needle)
                    || canid::display(r.id).to_lowercase().contains(&needle)
                    || r.decoded.to_lowercase().contains(&needle)
            })
            .collect()
    }

    /// The current value of a signal on a received message, by name.
    pub fn signal(&self, message: &str, signal: &str) -> Option<f64> {
        self.rows
            .values()
            .find(|r| r.name == message)
            .and_then(|r| r.values.get(signal).copied())
    }

    pub fn record(&mut self, frame: &Frame, at: Instant, db: &Database) {
        let (name, known, decoded, values) = describe(frame, db);
        match self.rows.get_mut(&canid::key(frame.id)) {
            Some(row) => {
                let delta = at.duration_since(row.last_seen).as_secs_f64() * 1000.0;
                // Light smoothing, so the number does not jitter on every frame.
                row.period_ms = if row.period_ms == 0.0 {
                    delta
                } else {
                    row.period_ms * 0.8 + delta * 0.2
                };
                row.timing.add(delta);
                row.last_seen = at;
                row.count += 1;
                row.data = frame.data;
                row.fd = frame.fd;
                row.brs = frame.brs;
                row.decoded = decoded;
                row.values = values;
                row.name = name;
                row.known = known;
            }
            None => {
                self.rows.insert(
                    canid::key(frame.id),
                    RxRow {
                        id: frame.id,
                        name,
                        known,
                        count: 1,
                        last_seen: at,
                        period_ms: 0.0,
                        timing: Timing::default(),
                        data: frame.data,
                        fd: frame.fd,
                        brs: frame.brs,
                        decoded,
                        values,
                    },
                );
            }
        }
    }

    /// Inject a decoded signal value without a frame, for tests that exercise
    /// the rules engine rather than the codec.
    #[cfg(test)]
    pub fn set_for_test(&mut self, message: &str, signal: &str, value: f64) {
        let key = self.rows.len() as u32;
        let existing = self.rows.values_mut().find(|r| r.name == message);
        match existing {
            Some(row) => {
                row.values.insert(signal.into(), value);
            }
            None => {
                let id = crate::canid::make(0x100 + key, false).expect("test id");
                let mut values = HashMap::new();
                values.insert(signal.to_string(), value);
                self.rows.insert(
                    crate::canid::key(id),
                    RxRow {
                        id,
                        name: message.into(),
                        known: true,
                        count: 1,
                        last_seen: Instant::now(),
                        period_ms: 0.0,
                        timing: Timing::default(),
                        data: Payload::new(&[]),
                        fd: false,
                        brs: false,
                        decoded: String::new(),
                        values,
                    },
                );
            }
        }
    }

    /// Re-run every row against a newly loaded database, keeping the counters.
    /// Losing the rate history on a DBC swap would be a needless annoyance.
    pub fn redecode(&mut self, db: &Database) {
        for row in self.rows.values_mut() {
            let frame = Frame::new(row.id, row.data);
            let (name, known, decoded, values) = describe(&frame, db);
            row.name = name;
            row.known = known;
            row.decoded = decoded;
            row.values = values;
        }
    }
}

fn describe(frame: &Frame, db: &Database) -> (String, bool, String, HashMap<String, f64>) {
    match db.by_id(frame.id) {
        Some(msg) => {
            let signals = codec::decode_message(msg, &frame.data);
            let decoded = signals
                .iter()
                .map(|d| format!("{}={}", d.name, d.text))
                .collect::<Vec<_>>()
                .join("  ");
            let values = signals.iter().map(|d| (d.name.clone(), d.value)).collect();
            (msg.name.clone(), true, decoded, values)
        }
        // An unknown id is still traffic worth seeing; show the bytes.
        None => (
            canid::display(frame.id),
            false,
            frame.data.hex(),
            HashMap::new(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_name_id_and_decoded_text() {
        let mut t = RxTable::default();
        t.set_for_test("MotorStatus", "ready", 1.0);
        t.set_for_test("BatteryStatus", "soc", 80.0);
        t.rows.values_mut().next().unwrap().decoded = "ready=Ready (1)".into();

        assert_eq!(t.matching("").len(), 2);
        assert_eq!(t.matching("motor").len(), 1);
        assert_eq!(t.matching("0x10").len(), 2, "hex id search");
        assert_eq!(t.matching("READY").len(), 1, "decoded text, any case");
        assert_eq!(t.matching("nothing").len(), 0);
    }

    #[test]
    fn cycle_time_stats_cover_every_gap() {
        let mut t = Timing::default();
        for ms in [10.0, 12.0, 8.0, 10.0] {
            t.add(ms);
        }
        assert_eq!((t.n, t.last, t.min, t.max), (4, 10.0, 8.0, 12.0));
        assert!((t.mean - 10.0).abs() < 1e-9);
        assert!((t.jitter() - (8.0f64 / 3.0).sqrt()).abs() < 1e-9);
    }
}
