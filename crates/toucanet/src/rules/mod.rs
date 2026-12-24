//! Conditional reactions: "change this message to this if this message changes
//! to that".
//!
//! A rule watches signals and, when its condition becomes true, performs
//! actions. Rules are independent, so any number of them can react to the same
//! frame. A rule can also watch a signal we are sending, letting one rule's
//! action satisfy another rule's condition. Together those give a graph of
//! reactions rather than a list, and [`MAX_PASSES`] bounds a cycle in it.
//!
//! A rule can also start on a message arriving, once per frame, which is what
//! mirroring one network onto another and passing values along are made of.
//! Names carry the channel (network) they belong to; no channel means the
//! first one, which is all a front end with a single bus has.

pub mod engine;
pub mod host;
pub mod load;
pub mod save;
pub mod ship;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::dbc::Database;

/// How many times a single evaluation may cascade before we stop and say so.
/// A rule that re-arms its own condition would otherwise never return.
pub const MAX_PASSES: usize = 8;

/// Where a condition reads its value from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// A signal on a message arriving from the bus.
    #[default]
    Rx,
    /// A signal on a message we are sending, which is how rules chain.
    Tx,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    #[default]
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// True on any change of value, whatever it changed to.
    Changed,
}

impl Op {
    pub const ALL: [Op; 7] = [Op::Eq, Op::Ne, Op::Lt, Op::Le, Op::Gt, Op::Ge, Op::Changed];

    pub fn symbol(self) -> &'static str {
        match self {
            Op::Eq => "==",
            Op::Ne => "!=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::Changed => "changed",
        }
    }
}

/// Floating point equality on decoded signals needs a tolerance: a value that
/// went through scale and offset rarely lands exactly on the number you typed.
const EPSILON: f64 = 1e-9;

/// In [`MessageRef::message`]: whatever arrives on that channel.
pub const EVERY: &str = "*";

/// Reads a signal as it stands: source, channel, message, signal.
pub type Read<'a> = dyn Fn(Source, &str, &str, &str) -> Option<f64> + 'a;

/// `Body/Lights`, or just the message on the only channel.
fn scoped(channel: &str, message: &str) -> String {
    if channel.is_empty() {
        message.to_string()
    } else {
        format!("{channel}/{message}")
    }
}

/// A message on one channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageRef {
    pub channel: String,
    pub message: String,
}

/// What a signal we send is set to.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Fixed(f64),
    /// The last received value of another signal, `x * scale + offset`.
    From {
        channel: String,
        message: String,
        signal: String,
        scale: f64,
        offset: f64,
    },
}

impl Value {
    /// `None` until the signal it takes from has been received.
    pub fn now(&self, read: &Read) -> Option<f64> {
        match self {
            Value::Fixed(v) => Some(*v),
            Value::From {
                channel,
                message,
                signal,
                scale,
                offset,
            } => read(Source::Rx, channel, message, signal).map(|x| x * scale + offset),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Value::Fixed(v) => crate::trim(*v),
            Value::From {
                channel,
                message,
                signal,
                scale,
                offset,
            } => {
                let mut out = format!("{}.{signal}", scoped(channel, message));
                if *scale != 1.0 {
                    out.push_str(&format!(" × {}", crate::trim(*scale)));
                }
                if *offset != 0.0 {
                    let sign = if *offset < 0.0 { '−' } else { '+' };
                    out.push_str(&format!(" {sign} {}", crate::trim(offset.abs())));
                }
                out
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Condition {
    /// The network the message is on; empty means the first one.
    pub channel: String,
    pub source: Source,
    pub message: String,
    pub signal: String,
    pub op: Op,
    pub value: f64,
    /// Previous reading, for `changed`.
    pub seen: Option<f64>,
}

impl Condition {
    fn holds(&mut self, current: Option<f64>) -> bool {
        let Some(v) = current else {
            // A message we have never received cannot satisfy a condition.
            self.seen = None;
            return false;
        };
        let result = self
            .compare(v)
            .unwrap_or_else(|| self.seen.is_some_and(|p| (v - p).abs() > EPSILON));
        self.seen = Some(v);
        result
    }

    /// Whether `v` satisfies the comparison. `None` for `changed`, which
    /// depends on the previous reading rather than on one value.
    pub fn compare(&self, v: f64) -> Option<bool> {
        Some(match self.op {
            Op::Eq => (v - self.value).abs() <= EPSILON,
            Op::Ne => (v - self.value).abs() > EPSILON,
            Op::Lt => v < self.value,
            Op::Le => v <= self.value,
            Op::Gt => v > self.value,
            Op::Ge => v >= self.value,
            Op::Changed => return None,
        })
    }

    /// The signal this condition watches, as it stands now.
    pub fn reading(&self, read: &Read) -> Option<f64> {
        read(self.source, &self.channel, &self.message, &self.signal)
    }

    pub fn describe(&self) -> String {
        let scope = match self.source {
            Source::Rx => "",
            Source::Tx => "tx:",
        };
        let message = scoped(&self.channel, &self.message);
        if self.op == Op::Changed {
            format!("{scope}{message}.{} changed", self.signal)
        } else {
            format!(
                "{scope}{message}.{} {} {}",
                self.signal,
                self.op.symbol(),
                crate::trim(self.value)
            )
        }
    }
}

/// What an action does with its message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Do {
    /// Only change signals, for whoever sends the message.
    Set,
    /// Send it once. The signals set here last for this frame only.
    Send,
    /// Start (or re-time) a periodic send, every so many ms.
    Cyclic(f64),
    /// Stop a periodic send.
    Stop,
    /// Send the frame that arrived again, on another channel.
    Mirror,
}

/// What a rule does when it fires.
#[derive(Clone, Debug, PartialEq)]
pub struct Act {
    pub what: Do,
    /// The network it acts on; empty means the first one.
    pub channel: String,
    /// Empty for [`Do::Mirror`], which sends what arrived.
    pub message: String,
    /// Signals to change on the way out. The others go as last set, or for a
    /// mirror as they arrived.
    pub set: Vec<(String, Value)>,
}

impl Act {
    pub fn new(what: Do, channel: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            what,
            channel: channel.into(),
            message: message.into(),
            set: Vec::new(),
        }
    }

    pub fn describe(&self) -> String {
        let message = scoped(&self.channel, &self.message);
        let set = self
            .set
            .iter()
            .map(|(s, v)| format!("{s} = {}", v.describe()))
            .collect::<Vec<_>>()
            .join(", ");
        let head = match self.what {
            Do::Set if self.set.len() == 1 => return format!("set {message}.{set}"),
            Do::Set => format!("set {message}"),
            Do::Send => format!("send {message}"),
            Do::Cyclic(ms) => format!("cyclic {message} every {} ms", crate::trim(ms)),
            Do::Stop => return format!("stop {message}"),
            Do::Mirror => format!("mirror to {}", self.channel),
        };
        if set.is_empty() {
            head
        } else {
            format!("{head} with {set}")
        }
    }
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub name: String,
    pub enabled: bool,
    /// Start on any of these arriving, once per frame; the conditions then only
    /// say whether to. Empty: start when the conditions become true.
    pub on: Vec<MessageRef>,
    /// Every one of these must hold.
    pub all: Vec<Condition>,
    /// At least one of these must hold, when the list is not empty.
    pub any: Vec<Condition>,
    pub then: Vec<Act>,
    pub fired: u64,
    pub last_fired: Option<Instant>,
    /// Why this rule cannot work, when the loader found something wrong with
    /// it. Shown in the panel: a rule that silently never fires is the worst
    /// way to spend an hour.
    pub warning: Option<String>,
    /// Whether the condition held last time we looked. Rules fire on the rising
    /// edge; without this a rule watching `state == 2` would fire on every
    /// frame for as long as the state stayed at 2.
    pub holding: bool,
}

impl Rule {
    /// An enabled rule with nothing in it yet.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            enabled: true,
            on: Vec::new(),
            all: Vec::new(),
            any: Vec::new(),
            then: Vec::new(),
            fired: 0,
            last_fired: None,
            warning: None,
            holding: false,
        }
    }

    /// Whether the conditions hold now. A rule on an arrival needs none.
    fn conditions_hold(&mut self, read: &Read) -> bool {
        // Evaluate every condition, even once the answer is known: `changed`
        // has to see each frame or it would miss transitions.
        let mut all_hold = true;
        for c in &mut self.all {
            let v = c.reading(read);
            if !c.holds(v) {
                all_hold = false;
            }
        }
        let mut any_holds = self.any.is_empty();
        for c in &mut self.any {
            let v = c.reading(read);
            if c.holds(v) {
                any_holds = true;
            }
        }
        let bare = self.all.is_empty() && self.any.is_empty() && self.on.is_empty();
        all_hold && any_holds && !bare
    }

    fn fire(&mut self) {
        self.fired += 1;
        self.last_fired = Some(Instant::now());
    }

    pub fn conditions(&self) -> impl Iterator<Item = &Condition> {
        self.all.iter().chain(&self.any)
    }

    /// Every channel name it reads or writes, blank ones included, unsorted
    /// and repeated.
    pub fn channels_mut(&mut self) -> Vec<&mut String> {
        let mut out: Vec<&mut String> = self.on.iter_mut().map(|m| &mut m.channel).collect();
        out.extend(
            self.all
                .iter_mut()
                .chain(&mut self.any)
                .map(|c| &mut c.channel),
        );
        for act in &mut self.then {
            out.extend(act.set.iter_mut().filter_map(|(_, v)| match v {
                Value::From { channel, .. } => Some(channel),
                Value::Fixed(_) => None,
            }));
            out.push(&mut act.channel);
        }
        out
    }

    /// Each channel once, the way the data flows: read before written.
    pub fn channels(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for name in self.clone().channels_mut() {
            if !names.contains(name) {
                names.push(std::mem::take(name));
            }
        }
        names
    }

    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = self.all.iter().map(Condition::describe).collect();
        if !self.any.is_empty() {
            let any: Vec<String> = self.any.iter().map(Condition::describe).collect();
            parts.push(format!("any({})", any.join(", ")));
        }
        let then: Vec<String> = self.then.iter().map(Act::describe).collect();
        let then = then.join(", ");
        if self.on.is_empty() {
            return format!("when {} then {then}", parts.join(" and "));
        }
        let on: Vec<String> = self
            .on
            .iter()
            .map(|m| match m.message.as_str() {
                EVERY => scoped(&m.channel, "every message"),
                name => scoped(&m.channel, name),
            })
            .collect();
        let only = if parts.is_empty() {
            String::new()
        } else {
            format!(" if {}", parts.join(" and "))
        };
        format!("on {}{only} then {then}", on.join(" or "))
    }

    /// Everything about it that cannot work, checked against each channel's
    /// name and DBC. A channel without a DBC is not checked: rules may be
    /// loaded first, and complaining then would be noise.
    pub fn problems(&self, nets: &[(&str, &Database)]) -> Vec<String> {
        let mut out = Vec::new();
        if self.then.is_empty() {
            out.push("has no actions, so it does nothing".into());
        }
        if self.on.is_empty() && self.conditions().next().is_none() {
            out.push("has no conditions, so it never fires".into());
        }
        let mut check = |channel: &str, message: &str, signals: &mut dyn Iterator<Item = &str>| {
            let db = if channel.is_empty() {
                nets.first()
            } else {
                nets.iter().find(|(n, _)| *n == channel)
            };
            let Some((_, db)) = db else {
                out.push(format!("no channel named {channel}"));
                return;
            };
            if db.is_empty() || message == EVERY || message.is_empty() {
                return;
            }
            let Some(def) = db.messages.iter().find(|m| m.name == message) else {
                out.push(format!("no message named {message} in this DBC"));
                return;
            };
            for signal in signals {
                if !def.signals.iter().any(|s| s.name == signal) {
                    out.push(format!("{message} has no signal named {signal}"));
                }
            }
        };
        for m in &self.on {
            check(&m.channel, &m.message, &mut std::iter::empty());
        }
        for c in self.conditions() {
            check(&c.channel, &c.message, &mut std::iter::once(&*c.signal));
        }
        for act in &self.then {
            let names = &mut act.set.iter().map(|(s, _)| s.as_str());
            // A mirrored frame is described by the DBC of where it came from.
            match (act.what, self.on.as_slice()) {
                (Do::Stop, _) => check(&act.channel, EVERY, names),
                (Do::Mirror, on) => {
                    check(&act.channel, EVERY, &mut std::iter::empty());
                    for from in on.iter().filter(|_| !act.set.is_empty()) {
                        check(&from.channel, &from.message, names);
                    }
                }
                _ => check(&act.channel, &act.message, names),
            }
            for (_, v) in &act.set {
                if let Value::From {
                    channel,
                    message,
                    signal,
                    ..
                } = v
                {
                    check(channel, message, &mut std::iter::once(&**signal));
                }
            }
        }
        let full = |c: &str| match nets.first() {
            Some((first, _)) if c.is_empty() => first.to_string(),
            _ => c.to_string(),
        };
        for act in &self.then {
            match act.what {
                Do::Cyclic(ms) if period(ms).is_none() => {
                    out.push("period must be above zero".into());
                }
                Do::Mirror if self.on.is_empty() => {
                    out.push("only a rule on a message arriving can mirror it".into());
                }
                Do::Mirror
                    if !act.set.is_empty() && !matches!(&*self.on, [m] if m.message != EVERY) =>
                {
                    out.push(
                        "signals can only change on the way when one message is mirrored".into(),
                    );
                }
                Do::Mirror
                    if self
                        .on
                        .iter()
                        .any(|m| full(&m.channel) == full(&act.channel)) =>
                {
                    out.push("mirrors a channel onto itself".into());
                }
                _ => {}
            }
        }
        out
    }

    /// The same rule, whatever state each copy is in.
    fn same_as(&self, other: &Rule) -> bool {
        self.name == other.name
            && self.enabled == other.enabled
            && self.summary() == other.summary()
    }
}

/// A shorter period would keep the bus thread from doing anything else.
pub const MIN_PERIOD: Duration = Duration::from_micros(100);

/// A period in ms, if it is one a timer can keep.
pub fn period(ms: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(ms / 1000.0)
        .ok()
        .filter(|d| !d.is_zero())
        .map(|d| d.max(MIN_PERIOD))
}

pub type TxValues = HashMap<String, HashMap<String, f64>>;

#[derive(Default)]
pub struct RuleSet {
    pub path: Option<PathBuf>,
    pub rules: Vec<Rule>,
    /// Names in the file that the loaded DBC does not define. Shown rather than
    /// silently never matching, which is the failure mode that wastes an hour.
    pub warnings: Vec<String>,
    /// Set when a cascade hit [`MAX_PASSES`], so the UI can say the graph loops.
    pub looped: bool,
}

impl RuleSet {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn label(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "(no rules)".into())
    }

    /// One pass: every enabled rule whose condition just became true, by index.
    /// Rules on an arrival are not its business. `only` leaves out the rules it
    /// says no to, for when they cannot have changed.
    ///
    /// Applying their actions is the caller's job, because the caller owns the
    /// transmit values and the bus channel.
    pub fn pass(&mut self, read: &Read, only: &dyn Fn(&Rule) -> bool) -> Vec<usize> {
        let mut fired = Vec::new();
        for (i, rule) in self.rules.iter_mut().enumerate() {
            if !rule.on.is_empty() || !only(rule) {
                continue;
            }
            if !rule.enabled {
                rule.holding = false;
                continue;
            }
            let holds = rule.conditions_hold(read);
            if holds && !rule.holding {
                rule.fire();
                fired.push(i);
            }
            rule.holding = holds;
        }
        fired
    }

    /// Take over the state of rules that did not change, so editing one rule
    /// does not fire the others again.
    pub fn keep_state(&mut self, old: &[Rule]) {
        for r in &mut self.rules {
            let Some(o) = old.iter().find(|o| o.same_as(r)) else {
                continue;
            };
            r.fired = o.fired;
            r.last_fired = o.last_fired;
            r.holding = o.holding;
            let seen: Vec<_> = o.conditions().map(|c| c.seen).collect();
            for (c, seen) in r.all.iter_mut().chain(&mut r.any).zip(seen) {
                c.seen = seen;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rx_table::RxTable;

    fn pass(set: &mut RuleSet, rx: &RxTable, tx: &TxValues) -> usize {
        let read = |source: Source, _: &str, m: &str, s: &str| match source {
            Source::Rx => rx.signal(m, s),
            Source::Tx => tx.get(m)?.get(s).copied(),
        };
        set.pass(&read, &|_| true).len()
    }

    fn cond(message: &str, signal: &str, op: Op, value: f64) -> Condition {
        Condition {
            source: Source::Rx,
            message: message.into(),
            signal: signal.into(),
            op,
            value,
            ..Default::default()
        }
    }

    fn rule(name: &str, all: Vec<Condition>) -> Rule {
        Rule {
            all,
            then: vec![Act::new(Do::Send, "", "Out")],
            ..Rule::new(name)
        }
    }

    #[test]
    fn a_rule_fires_on_the_edge_not_on_every_frame() {
        let mut set = RuleSet {
            rules: vec![rule("r", vec![cond("In", "state", Op::Eq, 2.0)])],
            ..Default::default()
        };
        let tx = TxValues::new();
        let mut rx = RxTable::default();

        rx.set_for_test("In", "state", 1.0);
        assert!(pass(&mut set, &rx, &tx) == 0);

        rx.set_for_test("In", "state", 2.0);
        assert_eq!(
            pass(&mut set, &rx, &tx),
            1,
            "should fire when it becomes true"
        );
        assert!(
            pass(&mut set, &rx, &tx) == 0,
            "must not fire again while it stays true"
        );

        // Falling and rising again arms it once more.
        rx.set_for_test("In", "state", 0.0);
        assert!(pass(&mut set, &rx, &tx) == 0);
        rx.set_for_test("In", "state", 2.0);
        assert_eq!(pass(&mut set, &rx, &tx), 1);
        assert_eq!(set.rules[0].fired, 2);
    }

    #[test]
    fn changed_fires_on_any_transition() {
        let mut set = RuleSet {
            rules: vec![rule("r", vec![cond("In", "counter", Op::Changed, 0.0)])],
            ..Default::default()
        };
        let tx = TxValues::new();
        let mut rx = RxTable::default();

        rx.set_for_test("In", "counter", 5.0);
        assert!(
            pass(&mut set, &rx, &tx) == 0,
            "first sighting is not a change"
        );
        rx.set_for_test("In", "counter", 6.0);
        assert_eq!(pass(&mut set, &rx, &tx), 1);
    }

    #[test]
    fn a_message_never_received_never_fires() {
        let mut set = RuleSet {
            rules: vec![rule("r", vec![cond("Absent", "x", Op::Ne, 99.0)])],
            ..Default::default()
        };
        assert!(pass(&mut set, &RxTable::default(), &TxValues::new()) == 0);
    }

    #[test]
    fn every_matching_rule_fires_from_one_frame() {
        let mut set = RuleSet {
            rules: vec![
                rule("a", vec![cond("In", "state", Op::Eq, 2.0)]),
                rule("b", vec![cond("In", "state", Op::Ge, 1.0)]),
                rule("c", vec![cond("In", "state", Op::Eq, 9.0)]),
            ],
            ..Default::default()
        };
        let mut rx = RxTable::default();
        rx.set_for_test("In", "state", 2.0);
        let fired = pass(&mut set, &rx, &TxValues::new());
        assert_eq!(fired, 2, "parallel branches both fire: {fired:?}");
    }

    #[test]
    fn a_disabled_rule_does_not_fire_and_rearms_when_enabled() {
        let mut set = RuleSet {
            rules: vec![rule("r", vec![cond("In", "state", Op::Eq, 1.0)])],
            ..Default::default()
        };
        set.rules[0].enabled = false;
        let mut rx = RxTable::default();
        rx.set_for_test("In", "state", 1.0);
        assert!(pass(&mut set, &rx, &TxValues::new()) == 0);

        set.rules[0].enabled = true;
        assert_eq!(pass(&mut set, &rx, &TxValues::new()), 1);
    }

    #[test]
    fn a_tx_condition_lets_one_rule_follow_another() {
        let mut set = RuleSet {
            rules: vec![Rule {
                all: vec![Condition {
                    source: Source::Tx,
                    ..cond("Out", "enable", Op::Eq, 1.0)
                }],
                ..rule("follower", vec![])
            }],
            ..Default::default()
        };
        let mut tx = TxValues::new();
        assert!(pass(&mut set, &RxTable::default(), &tx) == 0);
        tx.entry("Out".into())
            .or_default()
            .insert("enable".into(), 1.0);
        assert_eq!(pass(&mut set, &RxTable::default(), &tx), 1);
    }
}
