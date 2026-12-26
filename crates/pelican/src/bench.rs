//! The one model every view reads: the channels, each a toucanet [`Session`]
//! with its own adapter and DBC files, and the rules acting across them.
//!
//! Bus events arrive on a queue per channel and are applied in batches, at most
//! once a frame, so a busy bus costs one re-render per frame rather than one
//! per CAN frame. Views observe this entity and re-render when it notifies.
//!
//! Rules do not run here: a [`Shared`] host next to the bus threads answers
//! frames as they come in, and a telecan server does the same for rules whose
//! channels are all on it. This model hands them out and shows what they did.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use gpui::{AppContext, Context, EventEmitter, Hsla, Task};
use toucanet::bus::command::Command;
use toucanet::bus::event::Event;
use toucanet::dbc::Database;
use toucanet::plot;
use toucanet::rules::host::Shared;
use toucanet::rules::{Do, EVERY, Rule, load, save, ship};
use toucanet::session::{Link, Session};
use toucanet::transport::{TransportSpec, discover};

use crate::settings::{ChannelSettings, Settings};
use crate::theme;

/// How often bus events are applied: about one display frame.
const TICK: Duration = Duration::from_millis(16);
/// Re-render this often even on a silent bus, so ages and plots move on.
const IDLE_REFRESH: Duration = Duration::from_millis(250);
/// Longer names would not fit where they are shown, nor on a telecan link.
const MAX_NAME: usize = 32;

/// Things views react to beyond "something changed".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BenchEvent {
    /// A channel or its DBC files changed: message lists, selections and
    /// pickers must start over.
    DbcLoaded,
    /// The rules on disk were (re)loaded.
    RulesLoaded,
    /// Something went wrong, once per error.
    Failed(String),
}

/// One network: an adapter, the files describing it, and what goes on there.
pub struct Channel {
    /// Stable while Pelican runs, whatever the channel is called.
    pub id: u32,
    pub cfg: ChannelSettings,
    pub session: Session,
    /// Frames per second, received and sent, over the last second or so.
    pub rates: (f64, f64),
    /// Messages sent once by hand, per name; periodic sends count in the stats.
    sent_once: HashMap<String, u64>,
    /// Periodic sends that rules started.
    repeats: HashSet<String>,
    events: Receiver<Event>,
    /// The counters the rates were last measured from.
    rate_mark: (u64, u64, Instant),
    /// The status line and error last passed on.
    said: (String, Option<String>),
    /// The recording being replayed is being read for the plot.
    reading: bool,
}

/// A rule and who it is, whatever is edited or moved.
pub struct Listed {
    pub id: u16,
    pub rule: Rule,
    /// The count its host last reported. A new host starts over.
    counted: u64,
}

impl Listed {
    /// A look at it for drawing, apart from the bench.
    pub fn copy(r: &Self) -> Self {
        Self {
            id: r.id,
            rule: r.rule.clone(),
            counted: r.counted,
        }
    }
}

/// Where a rule runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Here,
    /// On this telecan server, next to the bus.
    Server(String),
    /// Here, though it needs this server's channels: over the network.
    Across(String),
}

pub struct Bench {
    /// Never empty. The first is what a rule means without naming one.
    pub channels: Vec<Channel>,
    pub settings: Settings,
    pub rules: Vec<Listed>,
    pub rules_path: Option<PathBuf>,
    /// The rules differ from their file.
    pub unsaved: bool,
    /// One line on what last happened, for the status bar.
    pub status: String,
    /// The channels traffic and rules are narrowed down to; empty for all.
    pub shown: HashSet<u32>,
    /// The channel the flash page works on.
    pub flash_on: u32,
    /// When the current log started, for the elapsed time on the record button.
    pub log_started: Option<Instant>,
    /// Runs the rules of this computer.
    host: Shared,
    /// What this Pelican goes by on a server, for all its connections.
    number: u64,
    /// Counts what was handed out, so a server ignores what got overtaken.
    rev: u32,
    next_channel: u32,
    next_rule: u16,
    last_notify: Instant,
    _pump: Task<()>,
}

impl EventEmitter<BenchEvent> for Bench {}

impl Channel {
    fn open(host: &Shared, id: u32, cfg: ChannelSettings) -> Self {
        let (session, events) = Session::hosted(host, id);
        Self {
            id,
            cfg,
            session,
            rates: (0.0, 0.0),
            sent_once: HashMap::new(),
            repeats: HashSet::new(),
            events,
            rate_mark: (0, 0, Instant::now()),
            said: ("ready".into(), None),
            reading: false,
        }
    }

    pub fn color(&self) -> Hsla {
        theme::channel(self.cfg.color)
    }

    fn measure_rates(&mut self) {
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

    pub fn send_once(&mut self, name: &str) {
        if self.session.send_named(name) {
            *self.sent_once.entry(name.to_string()).or_default() += 1;
        }
    }

    /// What we send: the transmit list, plus anything a rule started, in
    /// list order. Names the DBC no longer has are left out.
    pub fn transmit(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .cfg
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

    /// Whether a rule keeps this message going.
    pub fn repeated_by_rule(&self, name: &str) -> bool {
        self.repeats.contains(name) && self.session.cyclic.contains_key(name)
    }

    /// The server it is on, if it is on one.
    fn server(&self) -> Option<&str> {
        match self.session.spec.as_ref().or(self.cfg.interface.as_ref())? {
            TransportSpec::Remote { server, .. } => Some(server),
            _ => None,
        }
    }

    /// Read the files in `cfg.dbc`, keeping the values set by hand.
    fn read_dbcs(&mut self) -> bool {
        let kept = self.session.values.clone();
        if !self.session.load_dbcs(&self.cfg.dbc) {
            return false;
        }
        for (message, values) in kept {
            let Some(def) = self.session.message(&message).cloned() else {
                continue;
            };
            let now = self.session.values_for(&message);
            now.extend(
                values
                    .into_iter()
                    .filter(|(s, _)| def.signals.iter().any(|d| d.name == *s)),
            );
        }
        true
    }
}

impl Bench {
    /// `files` are what Pelican was opened with: DBC files, a rules file, a
    /// candump `.log` to replay. They win over what the last run left.
    pub fn new(files: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let pump = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |bench, cx| bench.pump(cx)).is_err() {
                    break;
                }
            }
        });
        cx.on_app_quit(|bench, _cx| {
            bench.channels.iter().for_each(|c| c.session.shutdown());
            bench.save();
            async {}
        })
        .detach();

        let settings = Settings::load();
        let host = Shared::default();
        let channels: Vec<Channel> = (0..)
            .zip(settings.channels.clone())
            .map(|(id, cfg)| Channel::open(&host, id, cfg))
            .collect();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let mut bench = Self {
            next_channel: channels.len() as u32,
            channels,
            settings,
            rules: Vec::new(),
            rules_path: None,
            unsaved: false,
            status: "ready".into(),
            shown: HashSet::new(),
            flash_on: 0,
            log_started: None,
            host,
            number: now ^ (u64::from(std::process::id()) << 32),
            rev: 0,
            next_rule: 0,
            last_notify: Instant::now(),
            _pump: pump,
        };
        bench.restore(&files);
        bench
    }

    /// Pick up where the last run left off: the DBC files, the rules, and each
    /// adapter that is plugged in.
    fn restore(&mut self, files: &[PathBuf]) {
        let by_ext = |ext: &str| {
            files
                .iter()
                .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)))
                .cloned()
                .collect::<Vec<_>>()
        };
        let given = by_ext("dbc");
        if !given.is_empty() {
            self.channels[0].cfg.dbc = given;
        }
        for c in &mut self.channels {
            c.cfg.dbc.retain(|p| p.is_file());
            if !c.cfg.dbc.is_empty() && !c.read_dbcs() {
                c.cfg.dbc.clear();
            }
        }
        let rules = by_ext("toml")
            .pop()
            .or_else(|| self.settings.rules.clone().filter(|p| p.is_file()))
            .or_else(|| {
                let dbc = self.channels.iter().find_map(|c| c.cfg.dbc.first());
                load::discover(dbc.map(PathBuf::as_path))
            });
        if let Some(rules) = rules {
            self.read_rules(&rules);
        }
        let log = by_ext("log").pop();
        let replaying = log.is_some();
        if let Some(path) = log {
            self.channels[0]
                .session
                .connect(TransportSpec::Replay { path });
        }
        let mut found = None;
        for c in self.channels.iter_mut().skip(replaying as usize) {
            let Some(last) = c.cfg.interface.clone() else {
                continue;
            };
            // Whether a server is reachable only shows by trying.
            let present = matches!(last, TransportSpec::Virtual | TransportSpec::Remote { .. })
                || found
                    .get_or_insert_with(|| discover::scan(c.cfg.bitrate))
                    .iter()
                    .any(|f| f.spec.same_device(&last));
            if present {
                c.session.connect(last);
            }
        }
        self.deploy();
    }

    fn save(&mut self) {
        self.settings.channels = self.channels.iter().map(|c| c.cfg.clone()).collect();
        self.settings.save();
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.status = text.into();
    }

    // ---- events ----------------------------------------------------------

    fn pump(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        let mut links = false;
        for i in 0..self.channels.len() {
            let batch: Vec<Event> = self.channels[i].events.try_iter().collect();
            changed |= !batch.is_empty();
            for event in batch {
                links |= matches!(
                    event,
                    Event::Connected { .. } | Event::Disconnected { .. } | Event::ConnectFailed(_)
                );
                self.on_event(i, event);
            }
        }
        if links {
            self.deploy();
        }
        self.read_ahead(cx);
        let several = self.several();
        for c in &mut self.channels {
            let s = &c.session;
            let named = |text: &str| {
                if several {
                    format!("{}: {text}", c.cfg.name)
                } else {
                    text.to_string()
                }
            };
            if s.status != c.said.0 {
                self.status = named(&s.status);
                changed = true;
            }
            if s.last_error != c.said.1
                && let Some(e) = &s.last_error
            {
                cx.emit(BenchEvent::Failed(named(e)));
            }
            c.said = (s.status.clone(), s.last_error.clone());
        }
        if !changed && self.last_notify.elapsed() < IDLE_REFRESH {
            return;
        }
        self.last_notify = Instant::now();
        self.channels.iter_mut().for_each(Channel::measure_rates);
        match (self.logging(), self.log_started) {
            (true, None) => self.log_started = Some(Instant::now()),
            (false, Some(_)) => self.log_started = None,
            _ => {}
        }
        cx.notify();
    }

    /// Look plotted signals up in the recordings being replayed, so the plot
    /// knows what is still to come.
    fn read_ahead(&mut self, cx: &mut Context<Self>) {
        for c in self.channels.iter_mut().filter(|c| !c.reading) {
            let (wanted, share) = (c.session.plot.unread(), c.session.plot.share());
            let Some(TransportSpec::Replay { path }) = &c.session.spec else {
                continue;
            };
            if wanted.is_empty() {
                continue;
            }
            c.reading = true;
            let (id, path, db) = (c.id, path.clone(), c.session.db.clone());
            let start = c.session.plot.recording.and_then(|r| r.start);
            let scan = cx.background_spawn(async move { plot::scan(&path, &db, &wanted, share) });
            cx.spawn(async move |this, cx| {
                let found = scan.await;
                this.update(cx, |this, cx| {
                    let Some(c) = this.channel_mut(id) else {
                        return;
                    };
                    c.reading = false;
                    let plot = &mut c.session.plot;
                    // Another replay may have started since.
                    if plot.recording.and_then(|r| r.start) != start {
                        return;
                    }
                    match found {
                        Ok(found) => plot.fill(found),
                        Err(e) => {
                            plot.restart(false, Instant::now());
                            cx.emit(BenchEvent::Failed(format!("reading the recording: {e}")));
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    fn on_event(&mut self, i: usize, event: Event) {
        match &event {
            Event::Connected { spec, .. } if !matches!(spec, TransportSpec::Replay { .. }) => {
                let cfg = &mut self.channels[i].cfg;
                cfg.interface = Some(spec.clone());
                cfg.bitrate = spec.bitrate().unwrap_or(cfg.bitrate);
                cfg.data_bitrate = spec.data_bitrate();
                self.save();
            }
            Event::Fired { rule, count } => {
                if let Some(r) = self.rules.iter_mut().find(|r| r.id == *rule) {
                    let since = if *count < r.counted { 0 } else { r.counted };
                    r.rule.fired += count - since;
                    r.rule.last_fired = Some(Instant::now());
                    r.counted = *count;
                }
            }
            Event::Cyclic {
                message,
                armed: Some(_),
            } => {
                self.channels[i].repeats.insert(message.clone());
            }
            _ => {}
        }
        self.channels[i].session.on_event(event);
    }

    // ---- channels --------------------------------------------------------

    pub fn several(&self) -> bool {
        self.channels.len() > 1
    }

    pub fn channel(&self, id: u32) -> Option<&Channel> {
        self.channels.iter().find(|c| c.id == id)
    }

    pub fn channel_mut(&mut self, id: u32) -> Option<&mut Channel> {
        self.channels.iter_mut().find(|c| c.id == id)
    }

    /// The channel a rule means by this name; none at all means the first.
    pub fn named(&self, name: &str) -> Option<&Channel> {
        if name.is_empty() {
            return self.channels.first();
        }
        self.channels.iter().find(|c| c.cfg.name == name)
    }

    /// What to call a channel in a rule: nothing while it is the only one, so
    /// the file stays readable by tuican.
    pub fn name_for_rules(&self, c: &Channel) -> String {
        if self.several() {
            c.cfg.name.clone()
        } else {
            String::new()
        }
    }

    /// Whether the network filter lets a channel through.
    pub fn shows(&self, id: u32) -> bool {
        self.shown.is_empty() || self.shown.contains(&id)
    }

    /// Whether a rule has anything to do with the channels shown. One that is
    /// not filled in yet always does, or making it would hide it.
    pub fn shows_rule(&self, rule: &Rule) -> bool {
        self.shown.is_empty()
            || rule.channels().iter().any(|c| {
                let c = self.named(c).filter(|_| !c.is_empty());
                c.is_none_or(|c| self.shown.contains(&c.id))
            })
    }

    /// Show only this channel, or all again if it was the only one; with
    /// `several`, add it to or take it from those shown.
    pub fn show_net(&mut self, id: u32, several: bool) {
        if several {
            if !self.shown.remove(&id) {
                self.shown.insert(id);
            }
        } else if self.shown.len() == 1 && self.shown.contains(&id) {
            self.shown.clear();
        } else {
            self.shown = HashSet::from([id]);
        }
        if self.shown.len() == self.channels.len() {
            self.shown.clear();
        }
    }

    /// The channel the flash page works on.
    pub fn flash(&self) -> &Channel {
        self.channel(self.flash_on).unwrap_or(&self.channels[0])
    }

    pub fn flash_mut(&mut self) -> &mut Session {
        let i = self.channels.iter().position(|c| c.id == self.flash_on);
        &mut self.channels[i.unwrap_or(0)].session
    }

    /// The name of the channel that has this adapter open, `except` aside.
    pub fn user_of(&self, spec: &TransportSpec, except: Option<u32>) -> Option<&str> {
        // Everyone gets a loopback bus of their own, and any file can be read twice.
        if spec.loops_back() || matches!(spec, TransportSpec::Replay { .. }) {
            return None;
        }
        self.channels
            .iter()
            .filter(|c| Some(c.id) != except && c.session.link != Link::Down)
            .find(|c| c.session.spec.as_ref().is_some_and(|s| s.same_device(spec)))
            .map(|c| &*c.cfg.name)
    }

    pub fn add_channel(&mut self, cx: &mut Context<Self>) -> u32 {
        let name = (1..)
            .map(|n| format!("CAN {n}"))
            .find(|n| self.named(n).is_none())
            .expect("some number is free");
        let color = (0..theme::CHANNELS.len())
            .find(|k| self.channels.iter().all(|c| c.cfg.color != *k))
            .unwrap_or(self.channels.len());
        // Rules did not have to say which channel they meant until now.
        let first = self.channels[0].cfg.name.clone();
        for r in &mut self.rules {
            self.unsaved |= name_blanks(&mut r.rule, &first);
        }
        let id = self.next_channel;
        self.next_channel += 1;
        let cfg = ChannelSettings {
            name,
            color,
            ..Default::default()
        };
        let mut c = Channel::open(&self.host, id, cfg);
        let window = self.channels[0].session.plot.window();
        c.session.plot.set_window(window.as_secs());
        self.channels.push(c);
        self.changed_channels(cx);
        id
    }

    pub fn remove_channel(&mut self, id: u32, cx: &mut Context<Self>) {
        if !self.several() {
            return;
        }
        if let Some(i) = self.channels.iter().position(|c| c.id == id) {
            self.channels.remove(i).session.shutdown();
            self.shown.remove(&id);
            self.changed_channels(cx);
        }
    }

    fn changed_channels(&mut self, cx: &mut Context<Self>) {
        self.save();
        self.deploy();
        cx.emit(BenchEvent::DbcLoaded);
        cx.notify();
    }

    /// Rename a channel and every rule that mentions it.
    pub fn rename_channel(
        &mut self,
        id: u32,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let name: String = name.trim().chars().take(MAX_NAME).collect();
        if name.is_empty() {
            return Err("a channel needs a name".into());
        }
        if self
            .channels
            .iter()
            .any(|c| c.id != id && c.cfg.name == name)
        {
            return Err(format!("there is a channel called {name} already"));
        }
        let Some(c) = self.channel_mut(id) else {
            return Ok(());
        };
        if c.cfg.name == name {
            return Ok(());
        }
        let old = std::mem::replace(&mut c.cfg.name, name.clone());
        for r in &mut self.rules {
            for channel in r.rule.channels_mut() {
                if *channel == old {
                    *channel = name.clone();
                    self.unsaved = true;
                }
            }
        }
        self.save();
        cx.notify();
        Ok(())
    }

    pub fn set_color(&mut self, id: u32, color: usize, cx: &mut Context<Self>) {
        if let Some(c) = self.channel_mut(id) {
            c.cfg.color = color;
            self.save();
        }
        cx.notify();
    }

    pub fn connect(&mut self, id: u32, spec: TransportSpec, cx: &mut Context<Self>) {
        if let Some(c) = self.channel_mut(id) {
            c.session.connect(spec);
        }
        cx.notify();
    }

    pub fn disconnect(&mut self, id: u32, cx: &mut Context<Self>) {
        if let Some(c) = self.channel_mut(id) {
            c.session.send(Command::Disconnect);
        }
        cx.notify();
    }

    pub fn add_dbc(&mut self, id: u32, path: &Path, cx: &mut Context<Self>) {
        let Some(c) = self.channel_mut(id) else {
            return;
        };
        // Choosing a loaded file again reads it again.
        let new = !c.cfg.dbc.iter().any(|p| p == path);
        if new {
            // First, since that one wins where two describe the same id.
            c.cfg.dbc.insert(0, path.to_path_buf());
        }
        if c.read_dbcs() {
            self.changed_channels(cx);
        } else if new {
            c.cfg.dbc.remove(0);
        }
        cx.notify();
    }

    pub fn remove_dbc(&mut self, id: u32, path: &Path, cx: &mut Context<Self>) {
        let Some(c) = self.channel_mut(id) else {
            return;
        };
        c.cfg.dbc.retain(|p| p != path);
        c.read_dbcs();
        self.changed_channels(cx);
    }

    /// Put a message on a transmit list (remembered per run).
    pub fn add_transmit(&mut self, id: u32, name: &str, cx: &mut Context<Self>) {
        if let Some(c) = self.channel_mut(id)
            && !c.cfg.transmit.iter().any(|n| n == name)
        {
            c.cfg.transmit.push(name.to_string());
            self.save();
        }
        cx.notify();
    }

    pub fn remove_transmit(&mut self, id: u32, name: &str, cx: &mut Context<Self>) {
        if let Some(c) = self.channel_mut(id) {
            c.session.stop_cyclic(name);
            c.cfg.transmit.retain(|n| n != name);
            self.save();
        }
        cx.notify();
    }

    pub fn logging(&self) -> bool {
        self.channels.iter().any(|c| c.session.logging.is_some())
    }

    /// Record every connected channel, each in a file of its own.
    pub fn toggle_log(&mut self, cx: &mut Context<Self>) {
        let on = !self.logging();
        let several = self.several();
        let any_up = self.channels.iter().any(|c| c.session.link != Link::Down);
        for c in &mut self.channels {
            let wanted = on && (c.session.link != Link::Down || !any_up);
            if c.session.logging.is_some() != wanted {
                let name = several.then_some(&*c.cfg.name);
                c.session.toggle_log(|| log_path(name));
            }
        }
        cx.notify();
    }

    // ---- rules -----------------------------------------------------------

    pub fn rule(&self, id: u16) -> Option<&Listed> {
        self.rules.iter().find(|r| r.id == id)
    }

    /// Change a rule. What runs follows at once; the file waits for a save.
    pub fn edit_rule(&mut self, id: u16, edit: impl FnOnce(&mut Rule), cx: &mut Context<Self>) {
        if let Some(r) = self.rules.iter_mut().find(|r| r.id == id) {
            edit(&mut r.rule);
            self.unsaved = true;
            self.deploy();
        }
        cx.notify();
    }

    fn listed(&mut self, rule: Rule) -> Listed {
        let id = self.next_rule;
        self.next_rule = self.next_rule.wrapping_add(1);
        Listed {
            id,
            rule,
            counted: 0,
        }
    }

    /// Put a new rule first in the list.
    pub fn add_rule(&mut self, rule: Rule, cx: &mut Context<Self>) -> u16 {
        let r = self.listed(rule);
        let id = r.id;
        self.put_rule(0, r, cx);
        id
    }

    /// Put a rule back where it was.
    pub fn put_rule(&mut self, at: usize, rule: Listed, cx: &mut Context<Self>) {
        self.rules.insert(at.min(self.rules.len()), rule);
        self.unsaved = true;
        self.deploy();
        cx.notify();
    }

    pub fn take_rule(&mut self, id: u16, cx: &mut Context<Self>) -> Option<(usize, Listed)> {
        let at = self.rules.iter().position(|r| r.id == id)?;
        let r = self.rules.remove(at);
        self.unsaved = true;
        self.deploy();
        cx.notify();
        Some((at, r))
    }

    fn nets(&self) -> Vec<(&str, &Database)> {
        self.channels
            .iter()
            .map(|c| (&*c.cfg.name, &*c.session.db))
            .collect()
    }

    /// What stops a rule from working, if anything does.
    pub fn problem(&self, rule: &Rule) -> Option<String> {
        if rule.channels().iter().any(|c| self.named(c).is_none()) {
            return Some("Uses a channel that was removed".into());
        }
        if rule.on.iter().any(|m| m.message.is_empty()) {
            return Some("Choose the message to wait for".into());
        }
        if rule.conditions().any(|c| c.signal.is_empty()) {
            return Some("Choose the signal to watch".into());
        }
        if rule.on.is_empty() && rule.conditions().next().is_none() {
            return Some("Choose what starts it".into());
        }
        if rule.then.is_empty() {
            return Some("Add what to do".into());
        }
        let blank = rule
            .then
            .iter()
            .find(|a| a.what != Do::Mirror && a.message.is_empty());
        if let Some(act) = blank {
            return Some(match act.what {
                Do::Stop => "Choose the message to stop".into(),
                _ => "Choose the message to send".into(),
            });
        }
        let nowhere = |a: &toucanet::rules::Act| a.what == Do::Mirror && a.channel.is_empty();
        if rule.then.iter().any(nowhere) {
            return Some("Choose where to mirror to".into());
        }
        let problem = rule.problems(&self.nets()).into_iter().next()?;
        let mut chars = problem.chars();
        Some(chars.next()?.to_uppercase().chain(chars).collect())
    }

    /// Where a rule runs as things stand.
    pub fn place(&self, rule: &Rule) -> Place {
        let used: Vec<&Channel> = rule
            .channels()
            .iter()
            .filter_map(|c| self.named(c))
            .collect();
        let servers: HashSet<Option<&str>> = used.iter().map(|c| c.server()).collect();
        let Some(server) = servers.iter().flatten().next() else {
            return Place::Here;
        };
        let runs = |c: &&Channel| c.session.link == Link::Up && c.session.runs_rules;
        if servers.len() == 1 && used.iter().all(runs) {
            Place::Server(server.to_string())
        } else {
            Place::Across(server.to_string())
        }
    }

    /// Hand every rule that works to whoever runs it. Called whenever a rule, a
    /// channel, a DBC or a link changed.
    fn deploy(&mut self) {
        self.rev += 1;
        let key = |c: &Channel| c.id.to_string();
        let mut here = Vec::new();
        let mut away: HashMap<String, Vec<(u16, Rule)>> = HashMap::new();
        for r in &self.rules {
            if !r.rule.enabled || self.problem(&r.rule).is_some() {
                continue;
            }
            let mut rule = r.rule.clone();
            // Numbers, so a new name does not make it look like a new rule,
            // which would fire again.
            rule.name = r.id.to_string();
            for channel in rule.channels_mut() {
                *channel = self.named(channel).map_or(String::new(), key);
            }
            rule.fired = 0;
            match self.place(&r.rule) {
                Place::Server(s) => away.entry(s).or_default().push((r.id, rule)),
                _ => here.push((r.id, rule)),
            }
        }
        {
            let mut host = self.host.lock();
            for c in &self.channels {
                host.describe(c.id, &key(c), &c.session.db, &c.session.values);
            }
            let order: Vec<u32> = self.channels.iter().map(|c| c.id).collect();
            host.arrange(&order);
            host.set_rules(here);
        }
        let mut servers: HashMap<&str, Vec<&Channel>> = HashMap::new();
        for c in &self.channels {
            if c.session.link == Link::Up
                && c.session.runs_rules
                && let Some(server) = c.server()
            {
                servers.entry(server).or_default().push(c);
            }
        }
        for (server, channels) in servers {
            let keys: Vec<String> = channels.iter().map(|c| key(c)).collect();
            let nets: Vec<_> = channels
                .iter()
                .zip(&keys)
                .map(|(c, key)| (&**key, &*c.session.db, &c.session.values))
                .collect();
            let rules: Vec<(u16, &Rule)> = away
                .get(server)
                .into_iter()
                .flatten()
                .map(|(id, r)| (*id, r))
                .collect();
            let doc = ship::write(self.rev, &nets, &rules);
            if doc.len() > ship::MAX_DOC {
                self.status = format!("these rules are too large for {server}");
                continue;
            }
            for c in channels {
                c.session.send(Command::Rules {
                    bench: self.number,
                    channel: key(c),
                    doc: doc.as_str().into(),
                });
            }
        }
    }

    fn read_rules(&mut self, path: &Path) -> bool {
        match load::load(path, &self.nets()) {
            Ok(set) => {
                self.rules = set.rules.into_iter().map(|r| self.listed(r)).collect();
                if self.several() {
                    let first = self.channels[0].cfg.name.clone();
                    for r in &mut self.rules {
                        name_blanks(&mut r.rule, &first);
                    }
                }
                self.status = format!("loaded {} rules", self.rules.len());
                self.rules_path = Some(path.to_path_buf());
                self.settings.rules = Some(path.to_path_buf());
                self.unsaved = false;
                true
            }
            Err(e) => {
                self.status = format!("{e:#}");
                false
            }
        }
    }

    pub fn load_rules(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.read_rules(path) {
            self.save();
            self.deploy();
            cx.emit(BenchEvent::RulesLoaded);
        } else {
            cx.emit(BenchEvent::Failed(self.status.clone()));
        }
        cx.notify();
    }

    /// Write the rules to their file, or a new one beside the DBC.
    pub fn save_rules(&mut self, cx: &mut Context<Self>) {
        self.save(); // a new file's place follows the channels
        let path = self
            .rules_path
            .clone()
            .unwrap_or_else(|| self.settings.default_rules_path());
        let rules: Vec<Rule> = self.rules.iter().map(|r| r.rule.clone()).collect();
        match save::write(&path, &rules) {
            Ok(()) => {
                self.status = format!("saved {} rules to {}", rules.len(), path.display());
                self.unsaved = false;
                self.settings.rules = Some(path.clone());
                self.rules_path = Some(path);
                self.save();
            }
            Err(e) => {
                self.status = format!("{e:#}");
                cx.emit(BenchEvent::Failed(self.status.clone()));
            }
        }
        cx.notify();
    }
}

/// Say which channel a rule means where it left it open. Whether it did.
fn name_blanks(rule: &mut Rule, first: &str) -> bool {
    let blank: Vec<&mut String> = rule
        .channels_mut()
        .into_iter()
        .filter(|c| c.is_empty())
        .collect();
    let any = !blank.is_empty();
    blank.into_iter().for_each(|c| *c = first.to_string());
    any
}

/// A rule in one line: `BatteryStatus → DashInfo`.
pub fn gist(rule: &Rule) -> String {
    let message = |m: &str| match m {
        EVERY => "every message".to_string(),
        m => m.to_string(),
    };
    let when = if rule.on.is_empty() {
        let join = if rule.any.is_empty() { " and " } else { " or " };
        rule.conditions()
            .filter(|c| !c.signal.is_empty())
            .map(|c| match c.compare(0.0) {
                None => format!("{} changes", c.signal),
                Some(_) => format!(
                    "{} {} {}",
                    c.signal,
                    crate::ui::op(c.op),
                    toucanet::trim(c.value)
                ),
            })
            .collect::<Vec<_>>()
            .join(join)
    } else {
        let on: Vec<String> = rule.on.iter().map(|m| message(&m.message)).collect();
        on.join(", ")
    };
    let then: Vec<String> = rule
        .then
        .iter()
        .map(|a| match a.what {
            Do::Mirror if a.channel.is_empty() => String::new(),
            Do::Mirror => format!("mirror to {}", a.channel),
            Do::Stop => format!("stop {}", a.message),
            _ => a.message.clone(),
        })
        .filter(|s| !s.trim().is_empty())
        .collect();
    let or = |s: String| if s.is_empty() { "…".into() } else { s };
    format!("{} → {}", or(when), or(then.join(", ")))
}

/// `pelican-<unix seconds>.log` in the working directory, where the replay
/// picker looks; with the channel's name when there are several.
// shortcut: Unix time rather than a calendar date, to avoid a date dependency;
// it still sorts by age.
fn log_path(channel: Option<&str>) -> PathBuf {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let channel: String = channel
        .map(|c| format!("-{c}"))
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    PathBuf::from(format!("pelican-{secs}{channel}.log"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_name_never_leaves_the_folder() {
        let p = log_path(Some("../Body 1"));
        assert_eq!(p.components().count(), 1);
        assert!(p.to_string_lossy().ends_with("----Body-1.log"));
    }

    #[test]
    fn blanks_are_the_first_channel() {
        let text = r#"
            [[rule]]
            name = "r"
            on = [{ message = "A" }]
            then = [{ action = "mirror", channel = "Body" }]
        "#;
        let mut rule = load::parse(text).unwrap().remove(0);
        assert!(name_blanks(&mut rule, "Main"));
        assert_eq!(rule.channels(), ["Main", "Body"]);
        assert!(!name_blanks(&mut rule, "Main"));
        assert_eq!(gist(&rule), "A → mirror to Body");
    }
}
