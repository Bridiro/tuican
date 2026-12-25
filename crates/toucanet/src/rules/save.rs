//! Writing rules back to TOML, in the same inline style the documentation and
//! the example file use, so a file written here reads like one written by hand.

use std::path::Path;

use anyhow::Context;

use super::{Act, Condition, Do, Op, Rule, Source, Value};
use crate::trim;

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

/// A number that reads back as exactly the same one.
fn number(v: f64) -> String {
    let short = trim(v);
    if short.parse() == Ok(v) {
        short
    } else {
        toml::Value::Float(v).to_string()
    }
}

/// `channel = "Body", `, left out for the first channel.
fn channel(name: &str) -> String {
    if name.is_empty() {
        String::new()
    } else {
        format!("channel = {}, ", quote(name))
    }
}

fn value(v: &Value) -> String {
    match v {
        Value::Fixed(v) => number(*v),
        Value::From {
            channel: ch,
            message,
            signal,
            scale,
            offset,
        } => {
            let mut out = format!(
                "{{ {}message = {}, signal = {}",
                channel(ch),
                quote(message),
                quote(signal)
            );
            if *scale != 1.0 {
                out.push_str(&format!(", scale = {}", number(*scale)));
            }
            if *offset != 0.0 {
                out.push_str(&format!(", offset = {}", number(*offset)));
            }
            out + " }"
        }
    }
}

fn condition(c: &Condition) -> String {
    let source = match c.source {
        Source::Rx => String::new(),
        Source::Tx => "source = \"tx\", ".into(),
    };
    let value = match c.op {
        Op::Changed => String::new(),
        _ => format!(", value = {}", number(c.value)),
    };
    format!(
        "{{ {source}{}message = {}, signal = {}, op = \"{}\"{value} }}",
        channel(&c.channel),
        quote(&c.message),
        quote(&c.signal),
        op_name(c.op)
    )
}

fn action(a: &Act) -> String {
    let (name, extra) = match a.what {
        Do::Set => ("set", String::new()),
        Do::Send => ("send", String::new()),
        Do::Cyclic(ms) => ("cyclic", format!(", period_ms = {}", number(ms))),
        Do::Stop => ("stop", String::new()),
        Do::Mirror => ("mirror", String::new()),
    };
    let mut out = format!("{{ action = \"{name}\", {}", channel(&a.channel));
    if a.what == Do::Mirror {
        out.truncate(out.len() - 2); // no message to come after the comma
    } else {
        out.push_str(&format!("message = {}", quote(&a.message)));
    }
    out.push_str(&extra);
    match a.set.as_slice() {
        [] => {}
        [(signal, v)] if a.what == Do::Set => out.push_str(&format!(
            ", signal = {}, value = {}",
            quote(signal),
            value(v)
        )),
        set => {
            let set: Vec<String> = set
                .iter()
                .map(|(s, v)| format!("{} = {}", quote(s), value(v)))
                .collect();
            out.push_str(&format!(", set = {{ {} }}", set.join(", ")));
        }
    }
    out + " }"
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
        "# Reaction rules, edited in tuican (F6) or Pelican (Rules tab); see\n\
         # examples/demo.rules.toml in the repository for the full syntax.\n",
    );
    for rule in rules {
        out.push_str(&format!("\n[[rule]]\nname = {}\n", quote(&rule.name)));
        if !rule.enabled {
            out.push_str("enabled = false\n");
        }
        let on = |m: &super::MessageRef| {
            format!(
                "{{ {}message = {} }}",
                channel(&m.channel),
                quote(&m.message)
            )
        };
        list(&mut out, "on", rule.on.iter().map(on).collect());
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
    use crate::rules::MessageRef;

    /// Whatever the editor writes must load back as the same rules.
    #[test]
    fn written_rules_load_back_unchanged() {
        let dir = std::env::temp_dir().join(format!("tuican-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.toml");
        std::fs::write(&path, "# my comments\n").unwrap();

        let from = Value::From {
            channel: "Body".into(),
            message: "N".into(),
            signal: "t".into(),
            scale: 0.1,
            offset: -1.0 / 3.0,
        };
        let act = |what, set: &[(&str, Value)]| Act {
            set: set
                .iter()
                .map(|(s, v)| (s.to_string(), v.clone()))
                .collect(),
            ..Act::new(what, "Body", if what == Do::Mirror { "" } else { "M" })
        };
        let mut old = Rule::new("old style");
        old.enabled = false;
        old.all = vec![Condition {
            source: Source::Tx,
            message: "M".into(),
            signal: "s".into(),
            op: Op::Ge,
            value: 2.5,
            ..Default::default()
        }];
        old.any = vec![Condition {
            channel: "Body".into(),
            message: "N".into(),
            signal: "t".into(),
            op: Op::Changed,
            ..Default::default()
        }];
        old.then = vec![
            Act {
                set: vec![("s".into(), Value::Fixed(-1.0))],
                ..Act::new(Do::Set, "", "M")
            },
            Act::new(Do::Send, "", "M"),
            Act::new(Do::Cyclic(10.0), "", "M"),
            Act::new(Do::Stop, "", "M"),
        ];
        let mut new = Rule::new("a \"quoted\" name");
        new.on = vec![
            MessageRef {
                channel: String::new(),
                message: super::super::EVERY.into(),
            },
            MessageRef {
                channel: "Body".into(),
                message: "N".into(),
            },
        ];
        new.then = vec![
            act(Do::Mirror, &[]),
            act(Do::Mirror, &[("odd name", Value::Fixed(1e-9))]),
            act(Do::Set, &[("s", from.clone())]),
            act(Do::Send, &[("s", from), ("u", Value::Fixed(3.0))]),
        ];
        let rules = vec![old, new];
        write(&path, &rules).unwrap();
        let back = super::super::load::load(&path, &[("", &Database::default())]).unwrap();
        let backup = std::fs::read_to_string(dir.join("r.toml.bak")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(backup, "# my comments\n", "the old file is kept");
        for (back, rule) in back.rules.iter().zip(&rules) {
            assert_eq!(back.name, rule.name);
            assert_eq!(back.enabled, rule.enabled);
            assert_eq!(back.on, rule.on);
            assert_eq!(back.then, rule.then);
            assert_eq!(back.summary(), rule.summary());
        }
        assert_eq!(back.rules.len(), rules.len());
    }

    /// Files written before channels existed mean what they did.
    #[test]
    fn the_example_file_loads_as_before() {
        let text = include_str!("../../../../examples/demo.rules.toml");
        let rules = super::super::load::parse(text).unwrap();
        assert_eq!(
            rules[0].summary(),
            "when MotorStatus.ready == 1 then set MotorCommand.enable = 1, \
             cyclic MotorCommand every 10 ms"
        );
        assert!(rules.iter().all(|r| r.channels() == [""]));
    }
}
