//! Everything a front end shows that is not about how it shows it.
//!
//! A [`Session`] holds the loaded DBC, the values we send, what was received,
//! the periodic sends, the rules, the plotted series and a running flash, and
//! it is the only thing that talks to the bus thread. tuican and Pelican each
//! keep one and add their own cursors, panels and dialogs around it, so a rule
//! or a cyclic send behaves the same in both.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};

use crate::bus::command::Command;
use crate::bus::event::{Event, Stats};
use crate::dbc::{self, Database, MessageDef, codec, mux};
use crate::flash::{Firmware, Options, Phase, Progress};
use crate::plot::Plot;
use crate::rules::engine::{self, Net};
use crate::rules::host::{Seat, Shared};
use crate::rules::{self, RuleSet, Source};
use crate::rx_table::RxTable;
use crate::transport::{Frame, Payload, TransportSpec};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Link {
    Down,
    /// Dropped, and the bus is reopening it on its own.
    Retrying,
    Up,
}

/// A periodic send as we armed it. The bus thread owns the real timer.
#[derive(Clone, Debug)]
pub struct CyclicEntry {
    pub id: embedded_can::Id,
    pub period: Duration,
    pub data: Payload,
}

/// A flash in progress, or the last one until it is dismissed.
pub struct FlashRun {
    pub file: String,
    pub started: Instant,
    pub progress: Option<Progress>,
    pub total: u64,
    /// How it ended, and how long it took.
    pub result: Option<(Result<(), String>, Duration)>,
    pub cancelling: bool,
}

impl FlashRun {
    pub fn new(file: String, total: u64) -> Self {
        Self {
            file,
            started: Instant::now(),
            progress: None,
            total,
            result: None,
            cancelling: false,
        }
    }

    /// One line on what it is doing, and how far along it is (0..=1) when
    /// that is known.
    pub fn summary(&self) -> (String, Option<f64>) {
        let elapsed = self
            .result
            .as_ref()
            .map_or(self.started.elapsed(), |(_, t)| *t)
            .as_secs_f64();
        if let Some((result, _)) = &self.result {
            return match result {
                Ok(()) => (format!("done in {elapsed:.1} s"), Some(1.0)),
                Err(e) => (format!("failed after {elapsed:.1} s: {e}"), None),
            };
        }
        let Some(p) = self.progress else {
            return ("starting…".into(), None);
        };
        match p.phase {
            Phase::Connecting => (
                format!(
                    "waiting for the bootloader (attempt {}), reset the board if it does not answer",
                    p.done + 1
                ),
                None,
            ),
            Phase::Unlocking => ("unlocking with seed/key".into(), None),
            Phase::Finishing => ("finishing".into(), Some(1.0)),
            Phase::Erasing | Phase::Programming => {
                let ratio = if p.total == 0 {
                    0.0
                } else {
                    p.done as f64 / p.total as f64
                };
                (
                    format!(
                        "{} {} / {}  {elapsed:.1} s",
                        p.phase.label(),
                        kib(p.done),
                        kib(self.total)
                    ),
                    Some(ratio),
                )
            }
        }
    }
}

pub fn kib(bytes: u64) -> String {
    format!("{:.1} KiB", bytes as f64 / 1024.0)
}

pub struct Session {
    pub db: Arc<Database>,
    /// message name → signal name → physical value.
    pub values: HashMap<String, HashMap<String, f64>>,
    pub rx: RxTable,
    pub stats: Stats,
    pub link: Link,
    pub link_label: String,
    pub spec: Option<TransportSpec>,
    /// Message name → what we armed. Ordered so a list does not reshuffle.
    pub cyclic: BTreeMap<String, CyclicEntry>,
    pub rules: RuleSet,
    pub plot: Plot,
    pub flash: Option<FlashRun>,
    /// The file the bus thread is logging to, as it last reported.
    pub logging: Option<PathBuf>,
    /// One line on what last happened, for a status bar.
    pub status: String,
    pub last_error: Option<String>,
    /// What rules running next to the bus threads sent here.
    pub by_rules: RxTable,
    /// Whether the server this channel is on can run rules itself.
    pub runs_rules: bool,
    commands: Sender<Command>,
    /// Those rules, told of everything we send. `None` where the session runs
    /// its own ([`Self::rules`]).
    seat: Option<Seat>,
}

impl Session {
    pub fn new(commands: Sender<Command>) -> Self {
        Self {
            db: Arc::new(Database::default()),
            values: HashMap::new(),
            rx: RxTable::default(),
            stats: Stats::default(),
            link: Link::Down,
            link_label: "not connected".into(),
            spec: None,
            cyclic: BTreeMap::new(),
            rules: RuleSet::default(),
            plot: Plot::default(),
            flash: None,
            logging: None,
            status: "ready".into(),
            last_error: None,
            by_rules: RxTable::default(),
            runs_rules: false,
            commands,
            seat: None,
        }
    }

    /// Run a bus thread of its own, with `host` answering its frames as they
    /// arrive. Returns the session and the events to feed it.
    pub fn hosted(host: &Shared, id: u32) -> (Self, Receiver<Event>) {
        let hosted = Seat::spawn(host, id);
        let mut session = Self::new(hosted.commands);
        session.seat = Some(hosted.seat);
        (session, hosted.events)
    }

    pub fn send(&self, cmd: Command) {
        if let Some(seat) = &self.seat {
            seat.on_command(&cmd);
        }
        let _ = self.commands.send(cmd);
    }

    pub fn on_event(&mut self, event: Event) {
        match event {
            Event::Rx(frame, at) => {
                self.rx.record(&frame, at, &self.db);
                self.plot.heard(at);
                if !self.plot.series.is_empty()
                    && let Some(row) = self.rx.get(crate::canid::key(frame.id))
                {
                    self.plot.record(&row.name, &row.values, at);
                }
                if self.rules.rules.iter().any(|r| !r.on.is_empty()) {
                    self.react(Some(&frame));
                }
            }
            Event::Sent(frame, at) => self.by_rules.record(&frame, at, &self.db),
            Event::Value {
                message,
                signal,
                value,
            } => {
                if self.message(&message).is_some() {
                    self.values_for(&message).insert(signal, value);
                }
            }
            Event::Cyclic { message, armed } => match armed {
                Some((id, data, period)) => {
                    self.cyclic
                        .insert(message, CyclicEntry { id, period, data });
                }
                None => {
                    self.cyclic.remove(&message);
                }
            },
            Event::Fired { .. } => {}
            Event::Connected {
                spec,
                who,
                resumed,
                rules,
            } => {
                self.runs_rules = rules;
                self.link = Link::Up;
                self.link_label = who.clone();
                self.status = if resumed {
                    format!("link restored: {who}")
                } else {
                    format!("connected to {who}")
                };
                self.last_error = None;
                let replaying = matches!(spec, TransportSpec::Replay { .. });
                self.spec = Some(spec);
                // A resumed link kept its periodic sends; a fresh one did not.
                if !resumed {
                    self.plot.restart(replaying, Instant::now());
                    self.cyclic.clear();
                }
            }
            Event::ConnectFailed(e) => {
                self.plot.restart(false, Instant::now());
                self.link = Link::Down;
                self.link_label = "not connected".into();
                self.last_error = Some(e.clone());
                self.status = e;
            }
            Event::Disconnected { retrying } => {
                if retrying {
                    self.link = Link::Retrying;
                    self.link_label = "link lost, reconnecting".into();
                    self.status = "link lost, retrying. Periodic sends held".into();
                } else {
                    self.plot.restart(false, Instant::now());
                    self.link = Link::Down;
                    self.link_label = "not connected".into();
                    self.cyclic.clear();
                    self.status = "disconnected".into();
                }
            }
            Event::Reconnecting { attempt } => {
                self.link = Link::Retrying;
                self.link_label = "link lost, reconnecting".into();
                self.status = format!("reconnecting… (attempt {attempt})");
            }
            Event::BusError(e) => self.last_error = Some(e),
            Event::Logging(path) => {
                self.status = match (&path, &self.logging) {
                    (Some(p), _) => format!("logging to {}", p.display()),
                    (None, Some(old)) => format!(
                        "log saved: {} ({} frames)",
                        old.display(),
                        self.stats.logged
                    ),
                    (None, None) => "logging stopped".into(),
                };
                self.logging = path;
            }
            Event::Stats(s) => self.stats = s,
            Event::Flash(p) => {
                if let Some(run) = self.flash.as_mut() {
                    run.progress = Some(p);
                }
            }
            Event::FlashDone(result) => self.flash_done(result),
            // For a server relaying a bus; a front end asks for neither.
            Event::Trace { .. } | Event::Seed { .. } => {}
        }
    }

    // ---- the database -------------------------------------------------

    /// Swap the loaded file. On failure the old database stays live, so a typo
    /// cannot leave you with nothing loaded. Returns whether it loaded.
    pub fn load_dbc(&mut self, path: &Path) -> bool {
        self.load_dbcs(&[path.to_path_buf()])
    }

    /// The same with several files describing one network.
    pub fn load_dbcs(&mut self, paths: &[PathBuf]) -> bool {
        let files: anyhow::Result<Vec<Database>> =
            paths.iter().map(|p| dbc::load::load(p)).collect();
        match files {
            Ok(files) => {
                let db = Database::merge(files);
                let count = db.messages.len();
                self.values.clear(); // signal edits belonged to the old file
                self.set_db(Arc::new(db));
                // Rule names were validated against the old database.
                if let Some(rules) = self.rules.path.clone() {
                    self.load_rules(&rules);
                }
                self.status = format!("loaded {}, {count} messages", self.db.label());
                true
            }
            Err(e) => {
                self.fail(format!("{e:#}"));
                false
            }
        }
    }

    /// Read everything with another database, keeping the counters.
    pub fn set_db(&mut self, db: Arc<Database>) {
        self.db = db;
        self.rx.redecode(&self.db);
        self.by_rules.redecode(&self.db);
    }

    /// A signal as it stands, received or as we send it.
    pub fn reading(&self, source: Source, message: &str, signal: &str) -> Option<f64> {
        match source {
            Source::Rx => self.rx.signal(message, signal),
            Source::Tx => self.values.get(message)?.get(signal).copied(),
        }
    }

    pub fn message(&self, name: &str) -> Option<&MessageDef> {
        self.db.messages.iter().find(|m| m.name == name)
    }

    /// Values for a message, seeded on first use with something that encodes.
    pub fn values_for(&mut self, name: &str) -> &mut HashMap<String, f64> {
        if !self.values.contains_key(name) {
            let seed = self
                .message(name)
                .map(mux::initial_values)
                .unwrap_or_default();
            self.values.insert(name.to_string(), seed);
        }
        self.values.get_mut(name).expect("just inserted")
    }

    pub fn values_of(&self, name: &str) -> HashMap<String, f64> {
        self.values.get(name).cloned().unwrap_or_else(|| {
            self.message(name)
                .map(mux::initial_values)
                .unwrap_or_default()
        })
    }

    /// Set one signal we send, and push it into a running periodic send.
    pub fn set_signal(&mut self, message: &str, signal: &str, value: f64) {
        self.values_for(message).insert(signal.to_string(), value);
        self.send(Command::Value {
            message: message.to_string(),
            signal: signal.to_string(),
            value,
        });
        self.rearm_cyclic(message);
    }

    /// Encode any message by name with the values we hold for it.
    pub fn encode_named(&mut self, name: &str) -> Option<(embedded_can::Id, Payload)> {
        let msg = self.message(name)?.clone();
        let values = self.values_of(name);
        match codec::encode(&msg, &values) {
            Ok(data) => Some((msg.id, Payload::new(&data))),
            Err(e) => {
                self.status = format!("cannot encode {name}: {e}");
                None
            }
        }
    }

    // ---- sending ------------------------------------------------------

    pub fn connect(&mut self, spec: TransportSpec) {
        self.status = "connecting…".into();
        self.send(Command::Connect(spec));
    }

    /// Send a message once. Returns whether it went out.
    pub fn send_named(&mut self, name: &str) -> bool {
        if self.link != Link::Up {
            self.status = "not connected".into();
            return false;
        }
        let Some((id, data)) = self.encode_named(name) else {
            return false;
        };
        self.send(Command::Send { id, data });
        self.status = format!("sent {name}  {}", data.hex());
        true
    }

    pub fn send_raw(&mut self, id: embedded_can::Id, data: Payload) {
        self.send(Command::Send { id, data });
        self.status = format!("sent {}  {}", crate::canid::display(id), data.hex());
    }

    /// Start (or re-time) a periodic send of a message.
    pub fn start_cyclic(&mut self, name: &str, period: Duration) -> bool {
        if period.is_zero() {
            return false;
        }
        let Some((id, data)) = self.encode_named(name) else {
            return false;
        };
        self.send(Command::SetCyclic {
            key: name.to_string(),
            id,
            data,
            period,
        });
        self.cyclic
            .insert(name.to_string(), CyclicEntry { id, period, data });
        self.status = format!("sending {name} every {} ms", period.as_millis());
        true
    }

    pub fn stop_cyclic(&mut self, name: &str) -> bool {
        if self.cyclic.remove(name).is_none() {
            return false;
        }
        self.send(Command::ClearCyclic(name.to_string()));
        self.status = format!("stopped {name}");
        true
    }

    pub fn stop_all_cyclic(&mut self) {
        self.send(Command::ClearAllCyclic);
        self.cyclic.clear();
        self.status = "stopped every periodic send".into();
    }

    /// Push new bytes into a periodic send that is already running.
    pub fn rearm_cyclic(&mut self, message: &str) {
        let Some(period) = self.cyclic.get(message).map(|e| e.period) else {
            return;
        };
        if let Some((id, data)) = self.encode_named(message) {
            self.cyclic
                .insert(message.to_string(), CyclicEntry { id, period, data });
            self.send(Command::SetCyclic {
                key: message.to_string(),
                id,
                data,
                period,
            });
        }
    }

    /// Start logging to `path`, or stop if a log is running.
    pub fn toggle_log(&mut self, path: impl FnOnce() -> PathBuf) {
        if self.logging.is_some() {
            self.send(Command::StopLog);
        } else {
            self.send(Command::StartLog(path()));
        }
    }

    pub fn shutdown(&self) {
        self.send(Command::ClearAllCyclic);
        self.send(Command::Shutdown);
        if let Some(seat) = &self.seat {
            seat.leave();
        }
    }

    // ---- rules --------------------------------------------------------

    /// Load a rules file, replacing whatever was loaded. A failure leaves the
    /// previous set in place. Returns whether it loaded.
    pub fn load_rules(&mut self, path: &Path) -> bool {
        match rules::load::load(path, &[("", &self.db)]) {
            Ok(set) => {
                let count = set.rules.len();
                let warnings = set.warnings.clone();
                self.rules = set;
                self.status = format!("loaded {count} rules from {}", self.rules.label());
                self.last_error = warnings.first().map(|w| {
                    if warnings.len() > 1 {
                        format!("{w} (and {} more)", warnings.len() - 1)
                    } else {
                        w.clone()
                    }
                });
                true
            }
            Err(e) => {
                self.fail(format!("{e:#}"));
                false
            }
        }
    }

    /// Write a rule set to `path` and load it back, so names are checked
    /// against the DBC exactly as for a hand-written file. Rules that did not
    /// change keep their state, so saving one rule does not re-fire the others.
    pub fn store_rules(&mut self, path: &Path, rules: Vec<rules::Rule>) -> bool {
        if let Err(e) = rules::save::write(path, &rules) {
            self.fail(format!("{e:#}"));
            return false;
        }
        let old = std::mem::take(&mut self.rules.rules);
        if !self.load_rules(path) {
            return false;
        }
        self.rules.keep_state(&old);
        self.status = format!(
            "saved {} rules to {}",
            self.rules.rules.len(),
            self.rules.label()
        );
        true
    }

    pub fn toggle_rule(&mut self, index: usize) {
        let Some(rule) = self.rules.rules.get_mut(index) else {
            return;
        };
        rule.enabled = !rule.enabled;
        // A rule re-enabled mid-run must not fire on a condition that was
        // already true before it was switched back on.
        rule.holding = false;
        self.status = format!(
            "rule {} {}",
            rule.name,
            if rule.enabled { "enabled" } else { "disabled" }
        );
    }

    /// Evaluate the rules waiting for a value, and do what they say.
    pub fn run_rules(&mut self) {
        self.react(None);
    }

    fn react(&mut self, arrived: Option<&Frame>) {
        let mut set = std::mem::take(&mut self.rules);
        let mut nets = [Net {
            name: "",
            session: self,
        }];
        for (_, event) in engine::run(&mut set, &mut nets, arrived.map(|f| (0, f))) {
            // The rest the session already did itself.
            if matches!(event, Event::Sent(..)) {
                self.on_event(event);
            }
        }
        self.rules = set;
    }

    // ---- flashing -----------------------------------------------------

    pub fn flashing(&self) -> bool {
        self.flash.as_ref().is_some_and(|r| r.result.is_none())
    }

    pub fn start_flash(&mut self, file: String, firmware: Firmware, options: Options) {
        self.flash = Some(FlashRun::new(file, firmware.total()));
        self.status = "flashing".into();
        self.last_error = None;
        self.send(Command::Flash {
            firmware,
            options: Box::new(options),
        });
    }

    pub fn cancel_flash(&mut self) {
        if let Some(run) = self.flash.as_mut()
            && run.result.is_none()
            && !run.cancelling
        {
            run.cancelling = true;
            self.status = "cancelling the flash…".into();
            self.send(Command::CancelFlash);
        }
    }

    fn flash_done(&mut self, result: Result<(), String>) {
        let Some(run) = self.flash.as_mut() else {
            return;
        };
        let took = run.started.elapsed();
        self.status = match &result {
            Ok(()) => format!("flashed {} in {:.1} s", run.file, took.as_secs_f64()),
            Err(e) if e == "cancelled" => {
                "flash cancelled; the board stays in its bootloader".into()
            }
            Err(e) => {
                self.last_error = Some(format!("flash: {e}"));
                "flash failed".into()
            }
        };
        run.result = Some((result, took));
    }

    fn fail(&mut self, e: String) {
        self.last_error = Some(e.clone());
        self.status = e;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Act, Condition, Do, Rule, Value};

    fn session() -> Session {
        let (tx, _rx) = crossbeam_channel::unbounded();
        Session::new(tx)
    }

    fn flip(name: &str, from: f64, to: f64) -> Rule {
        Rule {
            all: vec![Condition {
                source: Source::Tx,
                message: "M".into(),
                signal: "a".into(),
                value: from,
                ..Default::default()
            }],
            then: vec![Act {
                set: vec![("a".into(), Value::Fixed(to))],
                ..Act::new(Do::Set, "", "M")
            }],
            ..Rule::new(name)
        }
    }

    /// Rules can chain, so they can also form a cycle. Evaluation has to stop
    /// and say so rather than run until the frame budget is gone.
    #[test]
    fn a_rule_cycle_stops_instead_of_spinning() {
        let mut s = session();
        s.rules.rules = vec![flip("up", 0.0, 1.0), flip("down", 1.0, 0.0)];
        s.values
            .insert("M".into(), HashMap::from([("a".to_string(), 0.0)]));

        s.run_rules();

        assert!(s.rules.looped, "a cycle should be reported");
        assert!(
            s.last_error.as_deref().is_some_and(|e| e.contains("loop")),
            "the user should be told: {:?}",
            s.last_error
        );
        // Bounded, not unbounded: each rule fired once per pass, no more.
        let total: u64 = s.rules.rules.iter().map(|r| r.fired).sum();
        assert!(total <= rules::MAX_PASSES as u64 + 1, "fired {total} times");
    }

    /// The ordinary case must not be mistaken for a cycle.
    #[test]
    fn a_settling_chain_does_not_report_a_loop() {
        let mut s = session();
        s.rules.rules = vec![flip("once", 0.0, 1.0)];
        s.values
            .insert("M".into(), HashMap::from([("a".to_string(), 0.0)]));

        s.run_rules();

        assert!(!s.rules.looped);
        assert_eq!(s.rules.rules[0].fired, 1);
        assert_eq!(s.values["M"]["a"], 1.0);
    }

    #[test]
    fn a_periodic_send_follows_signal_edits() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut s = Session::new(tx);
        assert!(s.load_dbc(Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/demo.dbc"
        ))));
        let msg = s.db.messages[0].clone();
        let sig = msg.signals[0].name.clone();
        assert!(s.start_cyclic(&msg.name, Duration::from_millis(100)));
        let before = s.cyclic[&msg.name].data;
        let (lo, hi) = mux::effective_range(&msg.signals[0]);
        let value = if s.values_of(&msg.name)[&sig] == lo {
            hi
        } else {
            lo
        };
        s.set_signal(&msg.name, &sig, value);
        assert_ne!(s.cyclic[&msg.name].data.hex(), before.hex());
        // Armed twice: once on start, once with the new bytes.
        let armed = rx
            .try_iter()
            .filter(|c| matches!(c, Command::SetCyclic { .. }))
            .count();
        assert_eq!(armed, 2);
        assert!(s.stop_cyclic(&msg.name));
        assert!(s.cyclic.is_empty());
    }
}
