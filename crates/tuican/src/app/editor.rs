//! Writing and changing rules without leaving the app.
//!
//! The editor is a form of rows: the name, the conditions, the actions. Every
//! message, signal and operator is chosen from a picker built from the loaded
//! DBC, so a rule can no longer name something that does not exist. Saving
//! writes the rules file and reloads it.

use std::path::PathBuf;

use super::action::{Action, Pane};
use super::{App, Mode, Picker, PickerKind, PickerRow, PromptKind, trim};
use crate::rules::{self, Act, Condition, Do, Op, Rule, Source, Value};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    All,
    Any,
}

/// One selectable line of the form.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Row {
    Name,
    Enabled,
    Cond(Slot, usize),
    AddCond(Slot),
    Act(usize),
    AddAct,
    Save,
    Discard,
}

/// The pickers a condition or an action is built from, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Source,
    Message,
    Signal,
    Op,
    Kind,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Set,
    Send,
    Cyclic,
    Stop,
}

const OPS: [(Op, &str, &str); 7] = [
    (Op::Eq, "==", "equals"),
    (Op::Ne, "!=", "differs from"),
    (Op::Lt, "<", "below"),
    (Op::Le, "<=", "at most"),
    (Op::Gt, ">", "above"),
    (Op::Ge, ">=", "at least"),
    (Op::Changed, "changed", "any change of value"),
];

const KINDS: [(Kind, &str, &str); 4] = [
    (Kind::Set, "set", "change a signal on a message we send"),
    (Kind::Send, "send", "send a message once"),
    (
        Kind::Cyclic,
        "cyclic",
        "start sending a message periodically",
    ),
    (Kind::Stop, "stop", "stop a periodic send"),
];

/// A condition or action half way through being chosen. Starts from the one
/// being edited, so each picker opens on its current value.
#[derive(Clone, Debug)]
struct Building {
    at: Row,
    source: Source,
    message: String,
    signal: String,
    op: Op,
    kind: Kind,
    value: f64,
}

pub struct Editor {
    pub rule: Rule,
    /// The rule this replaces, or `None` for a new one.
    pub index: Option<usize>,
    pub cursor: usize,
    pub dirty: bool,
    /// Esc was pressed once with unsaved changes; a second one discards.
    discard_armed: bool,
    building: Option<Building>,
}

impl Editor {
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::Name, Row::Enabled];
        for (slot, list) in [(Slot::All, &self.rule.all), (Slot::Any, &self.rule.any)] {
            rows.extend((0..list.len()).map(|i| Row::Cond(slot, i)));
            rows.push(Row::AddCond(slot));
        }
        rows.extend((0..self.rule.then.len()).map(Row::Act));
        rows.extend([Row::AddAct, Row::Save, Row::Discard]);
        rows
    }

    pub fn selected(&self) -> Row {
        let rows = self.rows();
        rows[self.cursor.min(rows.len() - 1)]
    }

    pub fn text(&self, row: Row) -> String {
        match row {
            Row::Name => format!("name     {}", self.rule.name),
            Row::Enabled => format!("enabled  {}", if self.rule.enabled { "yes" } else { "no" }),
            Row::Cond(Slot::All, i) => self.rule.all[i].describe(),
            Row::Cond(Slot::Any, i) => self.rule.any[i].describe(),
            Row::AddCond(_) => "+ add a condition".into(),
            Row::Act(i) => self.rule.then[i].describe(),
            Row::AddAct => "+ add an action".into(),
            Row::Save => "save".into(),
            Row::Discard => "discard".into(),
        }
    }

    fn conditions(&mut self, slot: Slot) -> &mut Vec<Condition> {
        match slot {
            Slot::All => &mut self.rule.all,
            Slot::Any => &mut self.rule.any,
        }
    }
}

fn blank_rule(name: String) -> Rule {
    Rule::new(name)
}

impl App {
    /// `a`: start a new rule. Shows the rules panel, where it will land.
    pub(super) fn new_rule(&mut self) {
        if self.session.db.is_empty() {
            self.session.status = "load a DBC first (F3): rules are built from its messages".into();
            return;
        }
        let name = format!("rule {}", self.session.rules.rules.len() + 1);
        self.open_editor(blank_rule(name), None);
    }

    /// `e`: edit the rule under the cursor in the rules panel.
    pub(super) fn edit_rule(&mut self) {
        if self.pane != Pane::Rules {
            self.session.status =
                "e edits the rule under the cursor in the rules panel (F6)".into();
            return;
        }
        let Some(rule) = self.session.rules.rules.get(self.rules_index).cloned() else {
            return;
        };
        if self.session.db.is_empty() {
            self.session.status = "load a DBC first (F3): rules are built from its messages".into();
            return;
        }
        self.open_editor(rule, Some(self.rules_index));
    }

    fn open_editor(&mut self, rule: Rule, index: Option<usize>) {
        self.show_rules_panel = true;
        self.editor = Some(Editor {
            rule,
            index,
            cursor: 0,
            dirty: false,
            discard_armed: false,
            building: None,
        });
        self.mode = Mode::Editor;
    }

    /// Back to the form from a picker or prompt, dropping what was half built.
    pub(super) fn editor_back(&mut self) {
        if let Some(ed) = self.editor.as_mut() {
            ed.building = None;
        }
        self.mode = Mode::Editor;
    }

    pub(super) fn update_editor(&mut self, action: Action) {
        let Some(ed) = self.editor.as_mut() else {
            self.mode = Mode::Normal;
            return;
        };
        if !matches!(action, Action::Cancel | Action::None) {
            ed.discard_armed = false;
        }
        let last = ed.rows().len() - 1;
        match action {
            Action::Move(step) => {
                ed.cursor = (ed.cursor as i32 + step).clamp(0, last as i32) as usize;
            }
            Action::Home => ed.cursor = 0,
            Action::End => ed.cursor = last,
            Action::PickerAccept | Action::PromptSubmit => self.activate_row(),
            Action::DeleteSelected => {
                let removed = match ed.selected() {
                    Row::Cond(slot, i) => {
                        ed.conditions(slot).remove(i);
                        true
                    }
                    Row::Act(i) => {
                        ed.rule.then.remove(i);
                        true
                    }
                    _ => false,
                };
                ed.dirty |= removed;
            }
            Action::Cancel => {
                if ed.dirty && !ed.discard_armed {
                    ed.discard_armed = true;
                    self.session.status =
                        "unsaved changes: esc again discards them, or choose save".into();
                } else {
                    self.close_editor("rule discarded");
                }
            }
            _ => {}
        }
    }

    fn close_editor(&mut self, status: &str) {
        self.editor = None;
        self.mode = Mode::Normal;
        self.session.status = status.into();
    }

    fn activate_row(&mut self) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let row = ed.selected();
        let start = |source, message: &str, signal: &str, op, kind, value| Building {
            at: row,
            source,
            message: message.into(),
            signal: signal.into(),
            op,
            kind,
            value,
        };
        match row {
            Row::Name => {
                let name = ed.rule.name.clone();
                self.prompt_with_default(PromptKind::EditorName, "rule name:".into(), name);
            }
            Row::Enabled => {
                ed.rule.enabled = !ed.rule.enabled;
                ed.dirty = true;
            }
            Row::Cond(..) | Row::AddCond(_) => {
                let b = match row {
                    Row::Cond(Slot::All, i) => &ed.rule.all[i],
                    Row::Cond(Slot::Any, i) => &ed.rule.any[i],
                    _ => &Condition::default(),
                };
                ed.building = Some(start(
                    b.source,
                    &b.message,
                    &b.signal,
                    b.op,
                    Kind::Set,
                    b.value,
                ));
                self.editor_step(Step::Source);
            }
            Row::Act(i) => {
                let act = &ed.rule.then[i];
                let (signal, value) = match act.set.first() {
                    Some((s, Value::Fixed(v))) => (s.as_str(), *v),
                    Some((s, Value::From { .. })) => (s.as_str(), 0.0),
                    None => ("", 0.0),
                };
                let (kind, value) = match act.what {
                    Do::Set => (Kind::Set, value),
                    Do::Send => (Kind::Send, 0.0),
                    Do::Cyclic(ms) => (Kind::Cyclic, ms),
                    Do::Stop => (Kind::Stop, 0.0),
                    Do::Mirror => {
                        self.session.status =
                            "a mirror needs several channels: edit it in pelican".into();
                        return;
                    }
                };
                let b = start(Source::Tx, &act.message, signal, Op::Eq, kind, value);
                ed.building = Some(b);
                self.editor_step(Step::Kind);
            }
            Row::AddAct => {
                ed.building = Some(start(Source::Tx, "", "", Op::Eq, Kind::Set, 0.0));
                self.editor_step(Step::Kind);
            }
            Row::Save => self.save_editor(),
            Row::Discard => self.close_editor("rule discarded"),
        }
    }

    /// Show the picker for one step, opened on the current choice.
    fn editor_step(&mut self, step: Step) {
        let Some(b) = self.editor.as_ref().and_then(|e| e.building.clone()) else {
            return;
        };
        let row = |label: &str, detail: &str| PickerRow {
            label: label.into(),
            detail: detail.into(),
        };
        let (title, rows, index, filterable): (&str, Vec<PickerRow>, usize, bool) = match step {
            Step::Source => (
                "watch a signal on",
                vec![
                    row("a message we receive", "from the bus"),
                    row("a message we send", "lets one rule follow another"),
                ],
                (b.source == Source::Tx) as usize,
                false,
            ),
            Step::Kind => (
                "then",
                KINDS.iter().map(|(_, l, d)| row(l, d)).collect(),
                KINDS.iter().position(|(k, ..)| *k == b.kind).unwrap_or(0),
                false,
            ),
            Step::Op => (
                "when the signal is",
                OPS.iter().map(|(_, l, d)| row(l, d)).collect(),
                OPS.iter().position(|(o, ..)| *o == b.op).unwrap_or(0),
                false,
            ),
            Step::Message => (
                "message",
                self.session
                    .db
                    .messages
                    .iter()
                    .map(|m| row(&m.name, &crate::canid::display(m.id)))
                    .collect(),
                self.session
                    .db
                    .messages
                    .iter()
                    .position(|m| m.name == b.message)
                    .unwrap_or(0),
                true,
            ),
            Step::Signal => {
                let Some(msg) = self
                    .session
                    .db
                    .messages
                    .iter()
                    .find(|m| m.name == b.message)
                else {
                    return self.editor_back();
                };
                (
                    "signal",
                    msg.signals.iter().map(|s| row(&s.name, &s.unit)).collect(),
                    msg.signals
                        .iter()
                        .position(|s| s.name == b.signal)
                        .unwrap_or(0),
                    true,
                )
            }
        };
        if rows.is_empty() {
            self.session.status = format!("{} has no signals", b.message);
            return self.editor_back();
        }
        self.mode = Mode::Picker(Picker {
            title: title.into(),
            rows,
            index,
            kind: PickerKind::Editor(step),
            startup: false,
            then_interface: false,
            query: String::new(),
            filterable,
        });
    }

    /// A step's picker was accepted: record the choice, go to the next step.
    pub(super) fn editor_picked(&mut self, step: Step, index: usize) {
        let Some(b) = self.editor.as_mut().and_then(|e| e.building.as_mut()) else {
            return self.editor_back();
        };
        let is_cond = matches!(b.at, Row::Cond(..) | Row::AddCond(_));
        match step {
            Step::Source => {
                b.source = if index == 1 { Source::Tx } else { Source::Rx };
                self.editor_step(Step::Message);
            }
            Step::Kind => {
                b.kind = KINDS[index].0;
                self.editor_step(Step::Message);
            }
            Step::Message => {
                let name = self.session.db.messages[index].name.clone();
                if name != b.message {
                    b.signal.clear();
                }
                b.message = name;
                match (is_cond, b.kind) {
                    (true, _) | (false, Kind::Set) => self.editor_step(Step::Signal),
                    (false, Kind::Cyclic) => {
                        let default = self.session.db.messages[index]
                            .cycle_time_ms
                            .map_or(100.0, f64::from);
                        let default = if b.value > 0.0 { b.value } else { default };
                        let label = format!("send {} every (ms):", b.message);
                        self.prompt_with_default(PromptKind::EditorNumber, label, trim(default));
                    }
                    (false, Kind::Send | Kind::Stop) => self.commit_building(),
                }
            }
            Step::Signal => {
                let Some(sig) = self
                    .session
                    .db
                    .messages
                    .iter()
                    .find(|m| m.name == b.message)
                    .and_then(|m| m.signals.get(index))
                else {
                    return self.editor_back();
                };
                b.signal = sig.name.clone();
                if is_cond {
                    self.editor_step(Step::Op);
                } else {
                    self.prompt_value();
                }
            }
            Step::Op => {
                b.op = OPS[index].0;
                if b.op == Op::Changed {
                    self.commit_building();
                } else {
                    self.prompt_value();
                }
            }
        }
    }

    /// The value prompt, hinting at what the signal can hold.
    fn prompt_value(&mut self) {
        let Some(b) = self.editor.as_ref().and_then(|e| e.building.clone()) else {
            return;
        };
        let hint = self
            .session
            .db
            .messages
            .iter()
            .find(|m| m.name == b.message)
            .and_then(|m| m.signals.iter().find(|s| s.name == b.signal))
            .map(super::prompt::value_hint)
            .unwrap_or_default();
        self.prompt_with_default(
            PromptKind::EditorNumber,
            format!("{}.{}{hint} =", b.message, b.signal),
            trim(b.value),
        );
    }

    /// The name prompt and the number prompt land here.
    pub(super) fn editor_prompted(&mut self, kind: PromptKind, text: &str) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        if kind == PromptKind::EditorName {
            if text.trim().is_empty() {
                self.session.status = "a rule needs a name".into();
            } else {
                ed.rule.name = text.trim().to_string();
                ed.dirty = true;
            }
            return self.editor_back();
        }
        let Some(b) = ed.building.as_mut() else {
            return self.editor_back();
        };
        let sig = self
            .session
            .db
            .messages
            .iter()
            .find(|m| m.name == b.message)
            .and_then(|m| m.signals.iter().find(|s| s.name == b.signal));
        let value = match sig {
            Some(sig)
                if b.kind != Kind::Cyclic || matches!(b.at, Row::Cond(..) | Row::AddCond(_)) =>
            {
                super::prompt::parse_signal_value(sig, text)
            }
            _ => text.parse::<f64>().ok().filter(|v| v.is_finite()),
        };
        match value {
            Some(v)
                if b.kind == Kind::Cyclic
                    && v <= 0.0
                    && matches!(b.at, Row::Act(_) | Row::AddAct) =>
            {
                self.session.status = "the period must be above zero".into();
                self.editor_back();
            }
            Some(v) => {
                b.value = v;
                self.commit_building();
            }
            None => {
                self.session.status = format!("cannot read {text:?} as a number or a value name");
                self.editor_back();
            }
        }
    }

    /// Turn the finished choice into a condition or an action, in its place.
    fn commit_building(&mut self) {
        let Some(ed) = self.editor.as_mut() else {
            return;
        };
        let Some(b) = ed.building.take() else {
            return self.editor_back();
        };
        let cond = || Condition {
            source: b.source,
            message: b.message.clone(),
            signal: b.signal.clone(),
            op: b.op,
            value: b.value,
            ..Default::default()
        };
        let act = || {
            let what = match b.kind {
                Kind::Set => Do::Set,
                Kind::Send => Do::Send,
                Kind::Cyclic => Do::Cyclic(b.value),
                Kind::Stop => Do::Stop,
            };
            let mut act = Act::new(what, "", b.message.clone());
            if what == Do::Set {
                act.set = vec![(b.signal.clone(), Value::Fixed(b.value))];
            }
            act
        };
        match b.at {
            Row::Cond(slot, i) => {
                let old = &mut ed.conditions(slot)[i];
                let mut new = cond();
                if new.message == old.message {
                    new.channel = std::mem::take(&mut old.channel);
                }
                *old = new;
            }
            Row::AddCond(slot) => ed.conditions(slot).push(cond()),
            Row::Act(i) => {
                let old = &mut ed.rule.then[i];
                let mut new = act();
                // What this form does not show must not get lost in it.
                if new.message == old.message {
                    new.channel = std::mem::take(&mut old.channel);
                    if new.set.is_empty() && new.what != Do::Stop {
                        new.set = std::mem::take(&mut old.set);
                    }
                }
                *old = new;
            }
            Row::AddAct => ed.rule.then.push(act()),
            _ => {}
        }
        ed.dirty = true;
        // Leave the cursor on what was just made.
        let made = match b.at {
            Row::AddCond(slot) => Row::Cond(slot, ed.conditions(slot).len() - 1),
            Row::AddAct => Row::Act(ed.rule.then.len() - 1),
            other => other,
        };
        ed.cursor = ed
            .rows()
            .iter()
            .position(|r| *r == made)
            .unwrap_or(ed.cursor);
        self.mode = Mode::Editor;
    }

    fn save_editor(&mut self) {
        let Some(ed) = self.editor.as_ref() else {
            return;
        };
        let rule = &ed.rule;
        let problem = if rule.on.is_empty() && rule.all.is_empty() && rule.any.is_empty() {
            Some("add a condition first: a rule without one never fires")
        } else if rule.then.is_empty() {
            Some("add an action first: a rule without one does nothing")
        } else {
            None
        };
        if let Some(p) = problem {
            self.session.status = p.into();
            return;
        }
        let mut rules = self.session.rules.rules.clone();
        let at = match ed.index {
            Some(i) if i < rules.len() => {
                rules[i] = ed.rule.clone();
                i
            }
            _ => {
                rules.push(ed.rule.clone());
                rules.len() - 1
            }
        };
        let name = ed.rule.name.clone();
        if self.store_rules(rules, at) {
            self.close_editor(&format!(
                "saved rule {name} to {}",
                self.session.rules.label()
            ));
        }
    }

    /// Write the set to the rules file and reload it, so names are checked
    /// against the DBC exactly as for a hand-written file. Rules that did not
    /// change keep their state, so saving one rule does not re-fire the others.
    pub(super) fn store_rules(&mut self, rules: Vec<Rule>, select: usize) -> bool {
        let path = self
            .session
            .rules
            .path
            .clone()
            .unwrap_or_else(|| self.default_rules_path());
        if !self.session.store_rules(&path, rules) {
            return false;
        }
        self.config.rules = Some(path);
        self.rules_index = select.min(self.session.rules.rules.len().saturating_sub(1));
        true
    }

    /// Beside the DBC, where discovery looks first.
    fn default_rules_path(&self) -> PathBuf {
        self.config
            .dbc
            .as_deref()
            .and_then(|d| d.parent())
            .map(|d| d.join(rules::load::DEFAULT_NAME))
            .unwrap_or_else(|| PathBuf::from(rules::load::DEFAULT_NAME))
    }

    /// `d` in the rules panel, pressed twice: a slip of one key costs nothing.
    pub(super) fn delete_selected_rule(&mut self, confirmed: bool) {
        let Some(rule) = self.session.rules.rules.get(self.rules_index) else {
            return;
        };
        let name = rule.name.clone();
        if !confirmed {
            self.confirm_delete = Some(self.rules_index);
            self.session.status = format!("press d again to delete rule {name}");
            return;
        }
        let mut rules = self.session.rules.rules.clone();
        rules.remove(self.rules_index);
        if self.store_rules(rules, self.rules_index) {
            self.session.status = format!("deleted rule {name}; the previous file is kept as .bak");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use super::*;
    use crate::config::Config;
    use crate::dbc::{Database, MessageDef, Mux, SignalDef};

    fn app_with_dbc() -> App {
        let sig = |name: &str| SignalDef {
            name: name.into(),
            start: 0,
            len: 8,
            big_endian: false,
            signed: false,
            factor: 1.0,
            offset: 0.0,
            min: None,
            max: None,
            unit: String::new(),
            choices: BTreeMap::from([(1, "ON".to_string())]),
            mux: Mux::Plain,
        };
        let msg = |name: &str, id: u32| MessageDef {
            id: crate::canid::make(id, false).unwrap(),
            name: name.into(),
            len: 8,
            cycle_time_ms: Some(20),
            signals: vec![sig("a")],
        };
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut app = App::new(tx, Config::default());
        app.session.db = Arc::new(Database::new(
            "t.dbc".into(),
            vec![msg("In", 0x10), msg("Out", 0x20)],
        ));
        app
    }

    fn accept_named(app: &mut App, label: &str) {
        let Mode::Picker(p) = &mut app.mode else {
            panic!("expected a picker, have something else");
        };
        p.query = label.into();
        p.index = p
            .visible()
            .iter()
            .position(|&i| p.rows[i].label == label)
            .unwrap_or_else(|| panic!("{label} not offered"));
        app.update(Action::PickerAccept);
    }

    fn go_to(app: &mut App, row: Row) {
        let ed = app.editor.as_mut().unwrap();
        ed.cursor = ed.rows().iter().position(|r| *r == row).unwrap();
        app.update(Action::PickerAccept);
    }

    fn type_and_submit(app: &mut App, text: &str) {
        for c in text.chars() {
            app.update(Action::PromptChar(c));
        }
        app.update(Action::PromptSubmit);
    }

    /// The whole flow, keys only: build a rule, save it, and find it loaded
    /// and written to disk.
    #[test]
    fn a_rule_built_in_the_editor_is_saved_and_loaded() {
        let dir = std::env::temp_dir().join(format!("tuican-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tuican.rules.toml");
        let mut app = app_with_dbc();
        app.session.rules.path = Some(path.clone());

        app.update(Action::NewRule);
        assert!(matches!(app.mode, Mode::Editor));

        go_to(&mut app, Row::AddCond(Slot::All));
        accept_named(&mut app, "a message we receive");
        accept_named(&mut app, "In");
        accept_named(&mut app, "a");
        accept_named(&mut app, ">=");
        type_and_submit(&mut app, "ON"); // a value name works too

        go_to(&mut app, Row::AddAct);
        accept_named(&mut app, "cyclic");
        accept_named(&mut app, "Out");
        app.update(Action::PromptSubmit); // keeps the DBC cycle time

        go_to(&mut app, Row::Save);
        assert!(matches!(app.mode, Mode::Normal), "{}", app.session.status);

        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(app.session.rules.rules.len(), 1);
        let rule = &app.session.rules.rules[0];
        assert_eq!(rule.all[0].describe(), "In.a >= 1");
        assert_eq!(rule.then[0].describe(), "cyclic Out every 20 ms");
        assert!(text.contains("op = \"ge\""), "{text}");
    }

    #[test]
    fn esc_with_unsaved_changes_asks_once_more() {
        let mut app = app_with_dbc();
        app.update(Action::NewRule);
        go_to(&mut app, Row::Enabled); // toggles, so now dirty
        app.update(Action::Cancel);
        assert!(matches!(app.mode, Mode::Editor), "first esc only warns");
        app.update(Action::Cancel);
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app.editor.is_none());
    }

    #[test]
    fn saving_an_empty_rule_is_refused() {
        let mut app = app_with_dbc();
        app.update(Action::NewRule);
        go_to(&mut app, Row::Save);
        assert!(matches!(app.mode, Mode::Editor));
        assert!(app.session.status.contains("condition"));
    }
}
