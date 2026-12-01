//! Received signals over time, for the plot under the receive table.
//!
//! Only the data lives here; `ui::plot` draws it. History is kept for the
//! widest window on offer, so zooming out shows what already happened.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use super::action::Pane;
use super::{App, Mode, Picker, PickerKind, PickerRow};

/// The time windows `+` and `-` step through, in seconds.
pub const WINDOWS: &[u64] = &[1, 2, 5, 10, 30, 60, 120];
const DEFAULT_WINDOW: usize = 3;
/// Per series, so a 1 kHz signal cannot grow without bound.
const MAX_POINTS: usize = 20_000;

pub struct Series {
    pub message: String,
    pub signal: String,
    pub unit: String,
    pub points: VecDeque<(Instant, f64)>,
}

pub struct Plot {
    pub series: Vec<Series>,
    pub show: bool,
    window: usize,
}

impl Default for Plot {
    fn default() -> Self {
        Self {
            series: Vec::new(),
            show: false,
            window: DEFAULT_WINDOW,
        }
    }
}

impl Plot {
    pub fn window(&self) -> Duration {
        Duration::from_secs(WINDOWS[self.window])
    }

    /// Positive widens the window, negative narrows it.
    pub fn zoom(&mut self, step: i32) {
        self.window = (self.window as i32 + step).clamp(0, WINDOWS.len() as i32 - 1) as usize;
    }

    pub fn has(&self, message: &str, signal: &str) -> bool {
        self.series
            .iter()
            .any(|s| s.message == message && s.signal == signal)
    }

    /// Add the signal, or remove it if it is already plotted. True if added.
    pub fn toggle(&mut self, message: &str, signal: &str, unit: &str) -> bool {
        if self.has(message, signal) {
            self.series
                .retain(|s| !(s.message == message && s.signal == signal));
            return false;
        }
        self.series.push(Series {
            message: message.into(),
            signal: signal.into(),
            unit: unit.into(),
            points: VecDeque::new(),
        });
        true
    }

    /// A decoded frame arrived: extend every series it carries.
    pub fn record(&mut self, message: &str, values: &HashMap<String, f64>, at: Instant) {
        let keep = Duration::from_secs(*WINDOWS.last().expect("non-empty"));
        for s in self.series.iter_mut().filter(|s| s.message == message) {
            if let Some(&v) = values.get(&s.signal) {
                s.points.push_back((at, v));
            }
            while s.points.len() > MAX_POINTS
                || s.points
                    .front()
                    .is_some_and(|(t, _)| at.duration_since(*t) > keep)
            {
                s.points.pop_front();
            }
        }
    }
}

impl App {
    /// `P`: on a signal, plot it; on a message or a received row, choose
    /// which of its signals to plot.
    pub(super) fn plot_selected(&mut self) {
        match self.pane {
            Pane::Signals => {
                let Some(msg) = self.current_message() else {
                    return;
                };
                let Some(sig) = msg.signals.get(self.sig_index) else {
                    return;
                };
                let (m, s, u) = (msg.name.clone(), sig.name.clone(), sig.unit.clone());
                let added = self.plot.toggle(&m, &s, &u);
                self.plot.show |= added;
                self.status = if added {
                    format!("plotting {m}.{s}, F9 hides the plot")
                } else {
                    format!("{m}.{s} removed from the plot")
                };
            }
            Pane::Messages => {
                if let Some(name) = self.current_message().map(|m| m.name.clone()) {
                    self.open_plot_picker(&name, 0);
                }
            }
            Pane::Rx => {
                let Some(row) = self.visible_rx().get(self.rx_index).copied() else {
                    return;
                };
                if !row.known {
                    self.status = "this id is not in the DBC, so it has no signals to plot".into();
                    return;
                }
                let name = row.name.clone();
                self.open_plot_picker(&name, 0);
            }
            _ => self.status = "P plots signals from the messages, signals or receive pane".into(),
        }
    }

    /// Stays open while you toggle, so picking several takes one visit.
    pub(super) fn open_plot_picker(&mut self, message: &str, index: usize) {
        let Some(msg) = self.db.messages.iter().find(|m| m.name == message) else {
            return;
        };
        let rows = msg
            .signals
            .iter()
            .map(|s| PickerRow {
                label: format!(
                    "{} {}",
                    if self.plot.has(message, &s.name) {
                        "●"
                    } else {
                        "○"
                    },
                    s.name
                ),
                detail: s.unit.clone(),
            })
            .collect();
        self.mode = Mode::Picker(Picker {
            title: format!("plot signals of {message}"),
            rows,
            index,
            kind: PickerKind::Plot(message.to_string()),
            startup: false,
            then_interface: false,
            query: String::new(),
            filterable: false,
        });
    }

    pub(super) fn toggle_plot_signal(&mut self, message: &str, index: usize) {
        let Some(sig) = self
            .db
            .messages
            .iter()
            .find(|m| m.name == message)
            .and_then(|m| m.signals.get(index))
        else {
            return;
        };
        let (s, u) = (sig.name.clone(), sig.unit.clone());
        self.plot.show |= self.plot.toggle(message, &s, &u);
        self.open_plot_picker(message, index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggling_adds_then_removes() {
        let mut p = Plot::default();
        assert!(p.toggle("M", "a", "V"));
        assert!(p.has("M", "a"));
        assert!(!p.toggle("M", "a", "V"));
        assert!(p.series.is_empty());
    }

    #[test]
    fn only_the_plotted_signals_of_the_right_message_are_kept() {
        let mut p = Plot::default();
        p.toggle("M", "a", "V");
        let now = Instant::now();
        let values = HashMap::from([("a".to_string(), 1.0), ("b".to_string(), 2.0)]);
        p.record("M", &values, now);
        p.record("Other", &values, now);
        assert_eq!(p.series[0].points.len(), 1);
        assert_eq!(p.series[0].points[0].1, 1.0);
    }

    #[test]
    fn history_older_than_the_widest_window_is_dropped() {
        let mut p = Plot::default();
        p.toggle("M", "a", "");
        let t0 = Instant::now();
        let values = HashMap::from([("a".to_string(), 0.0)]);
        p.record("M", &values, t0);
        let later = t0 + Duration::from_secs(WINDOWS.last().unwrap() + 1);
        p.record("M", &values, later);
        assert_eq!(p.series[0].points.len(), 1);
    }

    #[test]
    fn zoom_stays_within_the_offered_windows() {
        let mut p = Plot::default();
        p.zoom(-100);
        assert_eq!(p.window(), Duration::from_secs(WINDOWS[0]));
        p.zoom(100);
        assert_eq!(p.window(), Duration::from_secs(*WINDOWS.last().unwrap()));
    }
}
