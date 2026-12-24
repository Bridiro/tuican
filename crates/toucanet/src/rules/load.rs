//! Reading rules from a TOML file, and checking them against the loaded DBC.
//!
//! A rule naming a signal the DBC does not define would never fire and never
//! explain itself, so every name is checked at load time and anything unknown
//! is reported.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use serde::Deserialize;

use super::{Act, Condition, Do, MessageRef, Op, Rule, RuleSet, Source, Value};
use crate::dbc::Database;

/// Looked for next to the DBC and in the working directory.
pub const DEFAULT_NAME: &str = "tuican.rules.toml";

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    rule: Vec<RuleSpec>,
}

#[derive(Deserialize)]
struct RuleSpec {
    name: String,
    #[serde(default = "enabled_by_default")]
    enabled: bool,
    #[serde(default)]
    on: Vec<OnSpec>,
    #[serde(default)]
    all: Vec<CondSpec>,
    #[serde(default)]
    any: Vec<CondSpec>,
    then: Vec<ActSpec>,
}

fn enabled_by_default() -> bool {
    true
}

#[derive(Deserialize)]
struct OnSpec {
    #[serde(default)]
    channel: String,
    message: String,
}

#[derive(Deserialize)]
struct CondSpec {
    #[serde(default)]
    channel: String,
    message: String,
    signal: String,
    #[serde(default)]
    source: Source,
    #[serde(default)]
    op: Op,
    #[serde(default)]
    value: f64,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ValueSpec {
    Fixed(f64),
    From {
        #[serde(default)]
        channel: String,
        message: String,
        signal: String,
        #[serde(default = "one")]
        scale: f64,
        #[serde(default)]
        offset: f64,
    },
}

fn one() -> f64 {
    1.0
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Set,
    Send,
    Cyclic,
    Stop,
    Mirror,
}

#[derive(Deserialize)]
struct ActSpec {
    action: Action,
    #[serde(default)]
    channel: String,
    message: Option<String>,
    period_ms: Option<f64>,
    /// `set` with one signal has a short form: `signal` and `value`.
    signal: Option<String>,
    value: Option<ValueSpec>,
    #[serde(default)]
    set: BTreeMap<String, ValueSpec>,
}

impl From<ValueSpec> for Value {
    fn from(v: ValueSpec) -> Self {
        match v {
            ValueSpec::Fixed(v) => Value::Fixed(v),
            ValueSpec::From {
                channel,
                message,
                signal,
                scale,
                offset,
            } => Value::From {
                channel,
                message,
                signal,
                scale,
                offset,
            },
        }
    }
}

impl From<CondSpec> for Condition {
    fn from(c: CondSpec) -> Self {
        Condition {
            channel: c.channel,
            source: c.source,
            message: c.message,
            signal: c.signal,
            op: c.op,
            value: c.value,
            seen: None,
        }
    }
}

impl ActSpec {
    fn build(self) -> Result<Act, String> {
        let what = match self.action {
            Action::Set => Do::Set,
            Action::Send => Do::Send,
            Action::Cyclic => Do::Cyclic(self.period_ms.ok_or("a cyclic needs a period_ms")?),
            Action::Stop => Do::Stop,
            Action::Mirror => Do::Mirror,
        };
        let message = match (what, self.message) {
            (Do::Mirror, _) => String::new(),
            (_, Some(m)) => m,
            (_, None) => return Err("an action needs a message".into()),
        };
        let mut set: Vec<(String, Value)> =
            self.set.into_iter().map(|(s, v)| (s, v.into())).collect();
        match (self.signal, self.value) {
            (Some(s), Some(v)) => set.push((s, v.into())),
            (None, None) => {}
            _ => return Err("signal and value go together".into()),
        }
        if what == Do::Set && set.is_empty() {
            return Err("a set needs a signal and a value".into());
        }
        Ok(Act {
            what,
            channel: self.channel,
            message,
            set,
        })
    }
}

/// The rules in a file's text. Names are not checked here.
pub fn parse(text: &str) -> Result<Vec<Rule>, String> {
    let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
    let rule = |spec: RuleSpec| {
        let then: Result<Vec<Act>, String> = spec.then.into_iter().map(ActSpec::build).collect();
        Ok(Rule {
            enabled: spec.enabled,
            on: spec
                .on
                .into_iter()
                .map(|m| MessageRef {
                    channel: m.channel,
                    message: m.message,
                })
                .collect(),
            all: spec.all.into_iter().map(Condition::from).collect(),
            any: spec.any.into_iter().map(Condition::from).collect(),
            then: then.map_err(|e| format!("rule {}: {e}", spec.name))?,
            ..Rule::new(spec.name)
        })
    };
    file.rule.into_iter().map(rule).collect()
}

/// `nets` names every channel with its DBC, the first one being the default.
pub fn load(path: &Path, nets: &[(&str, &Database)]) -> anyhow::Result<RuleSet> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let rules = parse(&text).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    let mut set = RuleSet {
        path: Some(path.to_path_buf()),
        rules,
        ..RuleSet::default()
    };
    set.check(nets);
    Ok(set)
}

impl RuleSet {
    /// Check every name again, after the rules, a DBC or the channels changed.
    pub fn check(&mut self, nets: &[(&str, &Database)]) {
        self.warnings.clear();
        for rule in &mut self.rules {
            // Kept per rule so a front end can point at the one that is broken,
            // not just report a count.
            let mine = rule.problems(nets);
            self.warnings
                .extend(mine.iter().map(|w| format!("{}: {w}", rule.name)));
            rule.warning = mine.into_iter().next();
        }
    }
}

/// Where to look when the user did not pass `--rules`: beside the DBC first,
/// since rules belong to a board, then the working directory.
pub fn discover(dbc: Option<&Path>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = dbc.and_then(|p| p.parent()) {
        candidates.push(dir.join(DEFAULT_NAME));
    }
    candidates.push(PathBuf::from(DEFAULT_NAME));
    candidates.into_iter().find(|p| p.is_file())
}
