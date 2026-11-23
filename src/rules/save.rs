//! Writing rules back to TOML, in the same inline style the documentation and
//! the example file use, so a file written here reads like one written by hand.

use std::path::Path;

use anyhow::Context;

use super::{Act, Condition, Op, Rule, Source};
use crate::app::trim;

/// TOML string literal, escaped.
fn quote(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

fn op_name(op: Op) -> &'static str {
    match op {
        Op::Eq => "eq",
        Op::Ne => "ne",
        Op::Lt => "lt",
        Op::Le => "le",
        Op::Gt => "gt",
        Op::Ge => "ge",
        Op::Changed => "changed",
    }
}

fn condition(c: &Condition) -> String {
    let source = match c.source {
        Source::Rx => String::new(),
        Source::Tx => "source = \"tx\", ".into(),
    };
    let value = match c.op {
        Op::Changed => String::new(),
        _ => format!(", value = {}", trim(c.value)),
    };
    format!(
        "{{ {source}message = {}, signal = {}, op = \"{}\"{value} }}",
        quote(&c.message),
        quote(&c.signal),
        op_name(c.op)
    )
}

fn action(a: &Act) -> String {
    match a {
        Act::Set {
            message,
            signal,
            value,
        } => format!(
            "{{ action = \"set\", message = {}, signal = {}, value = {} }}",
            quote(message),
            quote(signal),
            trim(*value)
        ),
        Act::Send { message } => format!("{{ action = \"send\", message = {} }}", quote(message)),
        Act::Cyclic { message, period_ms } => format!(
            "{{ action = \"cyclic\", message = {}, period_ms = {} }}",
            quote(message),
            trim(*period_ms)
        ),
        Act::Stop { message } => format!("{{ action = \"stop\", message = {} }}", quote(message)),
    }
}

fn list(out: &mut String, key: &str, items: Vec<String>) {
    if items.is_empty() {
        return;
    }
    out.push_str(&format!("{key} = [\n"));
    for item in items {
        out.push_str(&format!("  {item},\n"));
    }
    out.push_str("]\n");
}

pub fn to_toml(rules: &[Rule]) -> String {
    let mut out = String::from(
        "# tuican reaction rules. Edited in tuican (F6, then a / e / d); see\n\
         # examples/demo.rules.toml in the repository for the full syntax.\n",
    );
    for rule in rules {
        out.push_str(&format!("\n[[rule]]\nname = {}\n", quote(&rule.name)));
        if !rule.enabled {
            out.push_str("enabled = false\n");
        }
        list(&mut out, "all", rule.all.iter().map(condition).collect());
        list(&mut out, "any", rule.any.iter().map(condition).collect());
        list(&mut out, "then", rule.then.iter().map(action).collect());
    }
    out
}

/// Replace the file, keeping the previous one as `<name>.bak`: a hand-written
/// file loses its comments here, and the backup is how you get them back.
pub fn write(path: &Path, rules: &[Rule]) -> anyhow::Result<()> {
    if path.is_file() {
        let mut bak = path.as_os_str().to_owned();
        bak.push(".bak");
        std::fs::copy(path, &bak).with_context(|| format!("cannot back up {}", path.display()))?;
    }
    std::fs::write(path, to_toml(rules)).with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbc::Database;

    /// Whatever the editor writes must load back as the same rules.
    #[test]
    fn written_rules_load_back_unchanged() {
        let dir = std::env::temp_dir().join(format!("tuican-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.toml");
        std::fs::write(&path, "# my comments\n").unwrap();

        let rules = vec![Rule {
            name: "a \"quoted\" name".into(),
            enabled: false,
            all: vec![Condition {
                source: Source::Tx,
                message: "M".into(),
                signal: "s".into(),
                op: Op::Ge,
                value: 2.5,
                seen: None,
            }],
            any: vec![Condition {
                source: Source::Rx,
                message: "N".into(),
                signal: "t".into(),
                op: Op::Changed,
                value: 0.0,
                seen: None,
            }],
            then: vec![
                Act::Set {
                    message: "M".into(),
                    signal: "s".into(),
                    value: -1.0,
                },
                Act::Send {
                    message: "M".into(),
                },
                Act::Cyclic {
                    message: "M".into(),
                    period_ms: 10.0,
                },
                Act::Stop {
                    message: "M".into(),
                },
            ],
            fired: 3,
            last_fired: None,
            warning: None,
            holding: false,
        }];
        write(&path, &rules).unwrap();
        let back = super::super::load::load(&path, &Database::default()).unwrap();
        let backup = std::fs::read_to_string(dir.join("r.toml.bak")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(backup, "# my comments\n", "the old file is kept");
        let r = &back.rules[0];
        assert_eq!(r.name, rules[0].name);
        assert!(!r.enabled);
        assert_eq!(r.all[0].describe(), rules[0].all[0].describe());
        assert_eq!(r.any[0].describe(), rules[0].any[0].describe());
        let acts = |r: &Rule| r.then.iter().map(Act::describe).collect::<Vec<_>>();
        assert_eq!(acts(r), acts(&rules[0]));
    }
}
