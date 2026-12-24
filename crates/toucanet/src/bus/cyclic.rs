//! The periodic-send table.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use embedded_can::Id;

use crate::transport::Payload;

struct Entry {
    id: Id,
    data: Payload,
    period: Duration,
    next: Instant,
    count: u64,
}

#[derive(Default)]
pub struct Cyclic {
    entries: BTreeMap<String, Entry>,
}

impl Cyclic {
    /// Start a periodic send, or give a running one new bytes. One that keeps
    /// its period keeps its beat too: edits go out with the next frame.
    pub fn set(&mut self, key: String, id: Id, data: Payload, period: Duration) {
        let old = self.entries.get(&key);
        let count = old.map_or(0, |e| e.count);
        let next = old
            .filter(|e| e.period == period)
            .map_or_else(Instant::now, |e| e.next);
        self.entries.insert(
            key,
            Entry {
                id,
                data,
                period,
                next,
                count,
            },
        );
    }

    pub fn remove(&mut self, key: &str) {
        self.entries.remove(key);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Restart every schedule from `now`. Used when a dropped link comes back:
    /// the stale deadlines would otherwise all fire at once.
    pub fn rearm(&mut self, now: Instant) {
        for entry in self.entries.values_mut() {
            entry.next = now;
        }
    }

    pub fn next_due(&self) -> Option<Instant> {
        self.entries.values().map(|e| e.next).min()
    }

    /// Everything due at `now`. The next deadline counts from the previous one,
    /// so waking a little late does not add up to a lower rate. After a stall
    /// of a whole period it counts from `now`: no burst catching up on what was
    /// missed.
    pub fn take_due(&mut self, now: Instant) -> Vec<(Id, Payload)> {
        let mut due = Vec::new();
        for entry in self.entries.values_mut() {
            if entry.next <= now {
                entry.next += entry.period;
                if entry.next <= now {
                    entry.next = now + entry.period;
                }
                entry.count += 1;
                due.push((entry.id, entry.data));
            }
        }
        due
    }

    pub fn counts(&self) -> Vec<(String, u64)> {
        self.entries
            .iter()
            .map(|(k, e)| (k.clone(), e.count))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_wakeups_do_not_add_up_and_a_stall_does_not_burst() {
        let ms = Duration::from_millis;
        let mut table = Cyclic::default();
        let id = crate::canid::make(1, false).unwrap();
        table.set("M".into(), id, Payload::new(&[1]), ms(10));
        let start = table.next_due().unwrap();

        // Always 3 ms late, still every 10 ms.
        for n in 0..5 {
            assert_eq!(table.take_due(start + ms(10 * n + 3)).len(), 1);
            assert_eq!(table.next_due(), Some(start + ms(10 * (n + 1))));
        }

        // Five periods missed: one frame, and the next a full period later.
        let late = start + ms(100);
        assert_eq!(table.take_due(late).len(), 1);
        assert_eq!(table.next_due(), Some(late + ms(10)));
    }
}
