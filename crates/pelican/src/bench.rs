//! The one model every view reads: a toucanet [`Session`] plus what pelican
//! remembers, fed by the bus thread.
//!
//! Bus events arrive on a channel and are applied in batches, at most once a
//! frame, so a busy bus costs one re-render per frame rather than one per CAN
//! frame. Views observe this entity and re-render when it notifies.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{Context, EventEmitter, Task};
use toucanet::bus::event::Event;
use toucanet::session::{Link, Session};
use toucanet::transport::{TransportSpec, discover};

use crate::settings::Settings;

/// How often bus events are applied: about one display frame.
const TICK: Duration = Duration::from_millis(16);
/// Re-render this often even on a silent bus, so ages and plots move on.
const IDLE_REFRESH: Duration = Duration::from_millis(250);

/// Things views react to beyond "something changed".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchEvent {
    /// A new DBC: message lists, selections and pickers must start over.
    DbcLoaded,
    /// The rules on disk were (re)loaded; the graph rebuilds from them.
    RulesLoaded,
}

pub struct Bench {
    pub session: Session,
    pub settings: Settings,
    /// Frames per second, received and sent, over the last second or so.
    pub rates: (f64, f64),
    /// Messages sent once by hand, per name; periodic sends count in the stats.
    pub sent_once: HashMap<String, u64>,
    /// When the current log started, for the elapsed time on the record button.
    pub log_started: Option<Instant>,
    /// The counters the rates were last measured from.
    rate_mark: (u64, u64, Instant),
    _pump: Task<()>,
}

impl EventEmitter<BenchEvent> for Bench {}

impl Bench {
    /// `files` are what pelican was opened with: a DBC, a rules file, a
    /// candump `.log` to replay. They win over what the last run left.
    pub fn new(files: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let (commands, bus_commands) = crossbeam_channel::unbounded();
        let (bus_events, events) = crossbeam_channel::unbounded();
        toucanet::bus::spawn(bus_commands, bus_events);

        let pump = cx.spawn(async move |this, cx| {
            let mut last_notify = Instant::now();
            loop {
                cx.background_executor().timer(TICK).await;
                let batch: Vec<Event> = events.try_iter().collect();
                let due = last_notify.elapsed() >= IDLE_REFRESH;
                if batch.is_empty() && !due {
                    continue;
                }
                last_notify = Instant::now();
                let alive = this.update(cx, |bench, cx| {
                    for event in batch {
                        bench.on_event(event);
                    }
                    bench.session.run_rules();
                    bench.measure_rates();
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        cx.on_app_quit(|bench, _cx| {
            bench.session.shutdown();
            bench.settings.save();
            async {}
        })
        .detach();

        let mut bench = Self {
            session: Session::new(commands),
            settings: Settings::load(),
            rates: (0.0, 0.0),
            sent_once: HashMap::new(),
            log_started: None,
            rate_mark: (0, 0, Instant::now()),
            _pump: pump,
        };
        bench.restore(&files);
        bench
    }

    /// Pick up where the last run left off: its DBC, its rules, and its
    /// adapter if that adapter is plugged in.
    fn restore(&mut self, files: &[PathBuf]) {
        let by_ext = |ext: &str| {
            files
                .iter()
                .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)))
                .cloned()
        };
        let dbc = by_ext("dbc").or_else(|| self.settings.dbc.clone().filter(|p| p.is_file()));
        if let Some(dbc) = dbc
            && self.session.load_dbc(&dbc)
        {
            self.settings.dbc = Some(dbc);
        }
        let rules = by_ext("toml")
            .or_else(|| self.settings.rules.clone().filter(|p| p.is_file()))
            .or_else(|| toucanet::rules::load::discover(self.settings.dbc.as_deref()));
        if let Some(rules) = rules {
            self.session.load_rules(&rules);
        }
        if let Some(path) = by_ext("log") {
            self.session.connect(TransportSpec::Replay { path });
        } else if let Some(last) = self.settings.interface.clone() {
            // Whether a server is reachable only shows by trying.
            let present = matches!(last, TransportSpec::Virtual | TransportSpec::Remote { .. })
                || discover::scan(self.settings.bitrate)
                    .iter()
                    .any(|c| c.spec.same_device(&last));
            if present {
                self.session.connect(last);
            }
        }
    }

    fn on_event(&mut self, event: Event) {
        if let Event::Connected { spec, .. } = &event
            && !matches!(spec, TransportSpec::Replay { .. })
        {
            self.settings.interface = Some(spec.clone());
            if let Some(b) = spec.bitrate() {
                self.settings.bitrate = b;
            }
            self.settings.data_bitrate = spec.data_bitrate();
            self.settings.save();
        }
        self.session.on_event(event);
    }

    fn measure_rates(&mut self) {
        match (&self.session.logging, self.log_started) {
            (Some(_), None) => self.log_started = Some(Instant::now()),
            (None, Some(_)) => self.log_started = None,
            _ => {}
        }
        let (rx, tx, at) = self.rate_mark;
        let dt = at.elapsed().as_secs_f64();
        if dt < 1.0 {
            return;
        }
        let s = &self.session.stats;
        self.rates = (
            s.rx.saturating_sub(rx) as f64 / dt,
            s.tx.saturating_sub(tx) as f64 / dt,
        );
        self.rate_mark = (s.rx, s.tx, Instant::now());
    }

    /// How busy the bus is, 0..1, estimated from the rows' periods and
    /// lengths (bits on the wire for a standard frame, plus stuffing).
    /// None when the link has no bit rate to measure against (a replay).
    // shortcut: assumes 11-bit ids and nominal-rate FD data phases, so FD
    // traffic reads high; good enough for a gauge.
    pub fn bus_load(&self) -> Option<f64> {
        let s = &self.session;
        if s.link != Link::Up {
            return Some(0.0);
        }
        let bitrate = s.spec.as_ref().and_then(TransportSpec::bitrate)?;
        let bits = |len: usize, per_s: f64| (47.0 + 8.0 * len as f64) * 1.2 * per_s;
        let now = Instant::now();
        let rx: f64 =
            s.rx.matching("")
                .into_iter()
                .filter(|r| r.period_ms > 0.0 && !r.stale(now))
                .map(|r| bits(r.data.len(), 1000.0 / r.period_ms))
                .sum();
        let tx: f64 = s
            .cyclic
            .values()
            .map(|c| bits(c.data.len(), 1.0 / c.period.as_secs_f64().max(1e-3)))
            .sum();
        Some(((rx + tx) / bitrate as f64).clamp(0.0, 1.0))
    }

    /// Frames of a message we sent: once by hand plus periodically.
    pub fn sent_count(&self, name: &str) -> u64 {
        let cyclic = self
            .session
            .stats
            .cyclic
            .iter()
            .find(|(n, _)| n == name)
            .map_or(0, |(_, c)| *c);
        cyclic + self.sent_once.get(name).copied().unwrap_or(0)
    }

    pub fn send_once(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.session.send_named(name) {
            *self.sent_once.entry(name.to_string()).or_default() += 1;
        }
        cx.notify();
    }

    /// Put a message on the transmit list (remembered per run).
    pub fn add_transmit(&mut self, name: &str, cx: &mut Context<Self>) {
        if !self.settings.transmit.iter().any(|n| n == name) {
            self.settings.transmit.push(name.to_string());
            self.settings.save();
        }
        cx.notify();
    }

    pub fn remove_transmit(&mut self, name: &str, cx: &mut Context<Self>) {
        self.session.stop_cyclic(name);
        self.settings.transmit.retain(|n| n != name);
        self.settings.save();
        cx.notify();
    }

    /// What we send: the transmit list, plus anything a rule started, in
    /// list order. Names the DBC no longer has are left out.
    pub fn transmit(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .settings
            .transmit
            .iter()
            .filter(|n| self.session.message(n).is_some())
            .cloned()
            .collect();
        for name in self.session.cyclic.keys() {
            if !out.contains(name) {
                out.push(name.clone());
            }
        }
        out
    }

    pub fn connect(&mut self, spec: TransportSpec, cx: &mut Context<Self>) {
        self.session.connect(spec);
        cx.notify();
    }

    pub fn load_dbc(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.session.load_dbc(path) {
            self.settings.dbc = Some(path.to_path_buf());
            self.settings.save();
            cx.emit(BenchEvent::DbcLoaded);
            cx.emit(BenchEvent::RulesLoaded);
        }
        cx.notify();
    }

    pub fn load_rules(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.session.load_rules(path) {
            self.settings.rules = Some(path.to_path_buf());
            self.settings.save();
            cx.emit(BenchEvent::RulesLoaded);
        }
        cx.notify();
    }

    /// Write rules to their file (or a new one beside the DBC) and load them
    /// back. The graph that produced them stays as it is.
    pub fn store_rules(
        &mut self,
        rules: Vec<toucanet::rules::Rule>,
        cx: &mut Context<Self>,
    ) -> bool {
        let path = self
            .session
            .rules
            .path
            .clone()
            .unwrap_or_else(|| self.settings.default_rules_path());
        let ok = self.session.store_rules(&path, rules);
        if ok {
            self.settings.rules = Some(path);
            self.settings.save();
        }
        cx.notify();
        ok
    }

    pub fn toggle_log(&mut self, cx: &mut Context<Self>) {
        self.session.toggle_log(log_path);
        cx.notify();
    }
}

/// `pelican-<unix seconds>.log` in the working directory, where the replay
/// picker looks.
// shortcut: Unix time rather than a calendar date, to avoid a date dependency;
// it still sorts by age.
fn log_path() -> PathBuf {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    PathBuf::from(format!("pelican-{secs}.log"))
}
