//! Rules, edited as a patch bay. On the left of the editor what starts a rule
//! and the messages it reads, on the right what it does; drag from a signal
//! onto another to copy its value there. The list holds every rule, the map
//! shows them all at once.
//!
//! What runs follows every edit at once, so numbers count only when their
//! field is left. New rules start switched off. The file is written on Save.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, Hsla, MouseButton, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels,
    Point, SharedString, Stateful, Subscription, Window, anchored, canvas, deferred, div, point,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Disableable, Selectable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    switch::Switch,
    tab::{Tab, TabBar},
    tooltip::Tooltip,
};
use gpui_kit_assets::IconName;
use toucanet::dbc::{SignalDef, mux};
use toucanet::rules::{Act, Condition, Do, EVERY, MessageRef, Op, Rule, Source, Value, save};

use crate::bench::{Bench, BenchEvent, Channel, Listed, Place, gist};
use crate::menu::{Choice, Picker};
use crate::theme::pal;
use crate::traffic::{new_rule, value_text};
use crate::ui;
use crate::{DeleteSelected, PickClose, SaveRules, SelectNext, SelectPrev, map};

/// How long a rule stays lit after firing.
const GLOW: Duration = Duration::from_millis(500);
/// How long a dot takes along a wire, and how often one sets off at most.
const TRAVEL: Duration = Duration::from_millis(650);
const TRAVEL_EVERY: Duration = Duration::from_millis(900);
/// Dropping a wire this close to where it began means nothing.
const DROP_DISTANCE: f32 = 60.;

const LEFT_W: f32 = 320.;
const RIGHT_W: f32 = 400.;

/// A signal of a message on a channel.
type SignalRef = (MessageRef, String);

/// Shows a message in the traffic, or just its channel.
pub struct ShowMessage(pub u32, pub String);

/// A field that holds a number of the selected rule.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Field {
    /// The value of a condition: from `any` rather than `all`, and which.
    Condition(bool, usize),
    Period(usize),
    /// Of the signal whose source is open.
    Fixed,
    Scale,
    Offset,
}

/// A place wires end at.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Port {
    When,
    From(String, String, String),
    Act(usize),
    To(usize, String),
}

/// Where each port was last drawn.
type Ports = Rc<RefCell<HashMap<Port, Bounds<Pixels>>>>;

/// Where a value comes from, being chosen: which action and signal.
struct Pop {
    at: Point<Pixels>,
    act: usize,
    signal: String,
}

struct Wire {
    from: Port,
    to: Port,
    color: Hsla,
    dashed: bool,
}

pub struct RulesView {
    bench: Entity<Bench>,
    focus: FocusHandle,
    map: bool,
    file: bool,
    selected: Option<u16>,
    /// Messages opened to read from that no wire uses yet.
    reads: Vec<MessageRef>,
    name: Entity<InputState>,
    fields: HashMap<Field, (Entity<InputState>, Subscription)>,
    pop: Option<Pop>,
    picker: Option<Entity<Picker>>,
    drag: Option<(SignalRef, Point<Pixels>)>,
    ports: Ports,
    /// The last rule deleted, until something else is done.
    deleted: Option<(usize, Listed)>,
    /// When the dots set off, and the count that made them.
    pulse: Option<Instant>,
    fired: u64,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ShowMessage> for RulesView {}

// ---- what there is to choose from ------------------------------------------

pub fn unique<T: PartialEq>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut out: Vec<T> = Vec::new();
    for i in items {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

fn message_ref(bench: &Bench, c: &Channel, message: &str) -> MessageRef {
    MessageRef {
        channel: bench.name_for_rules(c),
        message: message.to_string(),
    }
}

/// Every message of every channel, and what each choice stands for.
pub fn message_choices(bench: &Bench) -> (Vec<Choice>, Vec<MessageRef>) {
    let mut out = (Vec::new(), Vec::new());
    for c in &bench.channels {
        for m in &c.session.db.messages {
            out.0.push(Choice {
                group: if bench.several() {
                    c.cfg.name.clone().into()
                } else {
                    SharedString::default()
                },
                label: m.name.clone().into(),
                detail: toucanet::canid::display(m.id).into(),
                color: bench.several().then(|| c.color()),
                disabled: false,
            });
            out.1.push(message_ref(bench, c, &m.name));
        }
    }
    out
}

/// Every signal, under its message.
fn signal_choices(bench: &Bench) -> (Vec<Choice>, Vec<SignalRef>) {
    let mut out = (Vec::new(), Vec::new());
    for c in &bench.channels {
        for m in &c.session.db.messages {
            for s in &m.signals {
                out.0.push(Choice {
                    group: if bench.several() {
                        format!("{}  {}", c.cfg.name, m.name).into()
                    } else {
                        m.name.clone().into()
                    },
                    label: s.name.clone().into(),
                    detail: s.unit.clone().into(),
                    color: bench.several().then(|| c.color()),
                    disabled: false,
                });
                out.1.push((message_ref(bench, c, &m.name), s.name.clone()));
            }
        }
    }
    out
}

fn from_signal((m, signal): &SignalRef) -> Value {
    Value::From {
        channel: m.channel.clone(),
        message: m.message.clone(),
        signal: signal.clone(),
        scale: 1.0,
        offset: 0.0,
    }
}

/// Fill the signals of `to` that go by the same name in one of `from`.
pub fn automap(bench: &Bench, from: &[MessageRef], to: &MessageRef) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for s in signals(bench, to) {
        let same = from.iter().find_map(|m| {
            let named = signals(bench, m)
                .iter()
                .find(|x| x.name.eq_ignore_ascii_case(&s.name))?;
            Some((m.clone(), named.name.clone()))
        });
        out.extend(same.map(|x| (s.name.clone(), from_signal(&x))));
    }
    out
}

fn signals<'a>(bench: &'a Bench, m: &MessageRef) -> &'a [SignalDef] {
    bench
        .named(&m.channel)
        .and_then(|c| c.session.message(&m.message))
        .map_or(&[], |m| &m.signals)
}

fn signal<'a>(bench: &'a Bench, (m, name): &SignalRef) -> Option<&'a SignalDef> {
    signals(bench, m).iter().find(|s| s.name == *name)
}

fn read(bench: &Bench, source: Source, channel: &str, message: &str, sig: &str) -> Option<f64> {
    bench.named(channel)?.session.reading(source, message, sig)
}

/// The messages a rule can take values from: what starts it, what its wires
/// use, and what was opened to read.
fn sources(rule: &Rule, reads: &[MessageRef]) -> Vec<MessageRef> {
    let wired = rule.then.iter().flat_map(|a| &a.set);
    let wired = wired.filter_map(|(_, v)| match v {
        Value::From {
            channel, message, ..
        } => Some(MessageRef {
            channel: channel.clone(),
            message: message.clone(),
        }),
        Value::Fixed(_) => None,
    });
    let on = rule.on.iter().filter(|m| m.message != EVERY).cloned();
    unique(
        on.chain(wired)
            .chain(reads.iter().cloned())
            .filter(|m| !m.message.is_empty()),
    )
}

/// The one message a mirror carries, when its signals can be changed.
fn mirrored(rule: &Rule) -> Option<&MessageRef> {
    match rule.on.as_slice() {
        [m] if m.message != EVERY && !m.message.is_empty() => Some(m),
        _ => None,
    }
}

/// The message an action's signals belong to.
fn target(rule: &Rule, act: &Act) -> Option<MessageRef> {
    match act.what {
        Do::Mirror => mirrored(rule).cloned(),
        Do::Stop => None,
        _ => (!act.message.is_empty()).then(|| MessageRef {
            channel: act.channel.clone(),
            message: act.message.clone(),
        }),
    }
}

pub fn glows(rule: &Rule) -> bool {
    rule.last_fired.is_some_and(|t| t.elapsed() < GLOW)
}

// ---- wires -----------------------------------------------------------------

fn bend(from: Point<Pixels>, to: Point<Pixels>) -> Point<Pixels> {
    point(((to.x - from.x) * 0.5).max(px(30.)), px(0.))
}

pub fn curve(
    from: Point<Pixels>,
    to: Point<Pixels>,
    color: Hsla,
    dashed: bool,
    window: &mut Window,
) {
    let mut path = PathBuilder::stroke(px(1.6));
    if dashed {
        path = path.dash_array(&[px(4.), px(4.)]);
    }
    let bend = bend(from, to);
    path.move_to(from);
    path.cubic_bezier_to(to, from + bend, to - bend);
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// A point of the same curve, `t` of the way along.
fn along(from: Point<Pixels>, to: Point<Pixels>, t: f32) -> Point<Pixels> {
    let bend = bend(from, to);
    let (a, b) = (from + bend, to - bend);
    let u = 1. - t;
    let w = [u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t];
    let mix = |f: fn(&Point<Pixels>) -> Pixels| {
        f(&from) * w[0] + f(&a) * w[1] + f(&b) * w[2] + f(&to) * w[3]
    };
    point(mix(|p| p.x), mix(|p| p.y))
}

/// Notes where the element around it is drawn.
fn note(ports: &Ports, port: Port) -> impl IntoElement + use<> {
    let ports = ports.clone();
    canvas(
        move |bounds, _, _| {
            ports.borrow_mut().insert(port, bounds);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

impl RulesView {
    pub fn new(bench: Entity<Bench>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let subs = vec![
            cx.observe_in(&bench, window, |this, _, window, cx| {
                this.note_firing(cx);
                this.sync(window, cx);
                cx.notify();
            }),
            cx.subscribe_in(&bench, window, |this, _, ev: &BenchEvent, window, cx| {
                if *ev == BenchEvent::RulesLoaded {
                    this.deleted = None;
                    let first = this.bench.read(cx).rules.first().map(|r| r.id);
                    this.open(first, window, cx);
                }
            }),
            cx.subscribe(&name, |this, name, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let name = name.read(cx).value().to_string();
                    let changed = this.rule(cx).is_some_and(|r| r.rule.name != name);
                    if changed {
                        this.edit(cx, |r| r.name = name);
                    }
                }
            }),
        ];
        let first = bench.read(cx).rules.first().map(|r| r.id);
        let mut this = Self {
            bench,
            focus: cx.focus_handle(),
            map: false,
            file: false,
            selected: None,
            reads: Vec::new(),
            name,
            fields: HashMap::new(),
            pop: None,
            picker: None,
            drag: None,
            ports: Ports::default(),
            deleted: None,
            pulse: None,
            fired: 0,
            _subs: subs,
        };
        this.open(first, window, cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    /// Open a rule in the editor.
    pub fn select(&mut self, id: u16, window: &mut Window, cx: &mut Context<Self>) {
        self.map = false;
        self.open(Some(id), window, cx);
    }

    fn open(&mut self, id: Option<u16>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_pop(cx);
        self.selected = id;
        self.reads.clear();
        self.fields.clear();
        self.picker = None;
        self.drag = None;
        self.pulse = None;
        let rule = self.rule(cx);
        self.fired = rule.map_or(0, |r| r.rule.fired);
        let name = rule.map_or(String::new(), |r| r.rule.name.clone());
        self.name.update(cx, |i, cx| i.set_value(name, window, cx));
        self.sync(window, cx);
        cx.notify();
    }

    fn rule<'a>(&self, cx: &'a App) -> Option<&'a Listed> {
        self.bench.read(cx).rule(self.selected?)
    }

    fn edit(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Rule)) {
        self.deleted = None;
        if let Some(id) = self.selected {
            self.bench.update(cx, |b, cx| b.edit_rule(id, edit, cx));
        }
    }

    fn edit_act(&mut self, i: usize, cx: &mut Context<Self>, edit: impl FnOnce(&mut Act)) {
        self.edit(cx, |r| {
            r.then.get_mut(i).map(edit);
        });
    }

    fn set_value(&mut self, act: usize, signal: &str, v: Option<Value>, cx: &mut Context<Self>) {
        self.edit_act(act, cx, |a| {
            let at = a.set.iter().position(|(s, _)| s == signal);
            match (at, v) {
                (Some(i), Some(v)) => a.set[i].1 = v,
                (Some(i), None) => {
                    a.set.remove(i);
                }
                (None, Some(v)) => a.set.push((signal.to_string(), v)),
                (None, None) => {}
            }
        });
    }

    fn add(&mut self, rule: Rule, window: &mut Window, cx: &mut Context<Self>) {
        self.deleted = None;
        let id = self.bench.update(cx, |b, cx| b.add_rule(rule, cx));
        self.select(id, window, cx);
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected.filter(|_| !self.map) else {
            return;
        };
        let taken = self.bench.update(cx, |b, cx| b.take_rule(id, cx));
        let Some((at, rule)) = taken else {
            return;
        };
        let rules = &self.bench.read(cx).rules;
        let next = rules.get(at).or(rules.last()).map(|r| r.id);
        self.open(next, window, cx);
        self.deleted = Some((at, rule));
    }

    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((at, rule)) = self.deleted.take() {
            let id = rule.id;
            self.bench.update(cx, |b, cx| b.put_rule(at, rule, cx));
            self.select(id, window, cx);
        }
    }

    fn step(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let bench = self.bench.read(cx);
        let shown: Vec<u16> = bench
            .rules
            .iter()
            .filter(|r| bench.shows_rule(&r.rule))
            .map(|r| r.id)
            .collect();
        let at = shown.iter().position(|id| Some(*id) == self.selected);
        let next = at.map_or(0, |i| i.saturating_add_signed(by));
        if let Some(id) = shown.get(next.min(shown.len().saturating_sub(1))) {
            self.select(*id, window, cx);
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.commit_all(cx);
        self.bench.update(cx, |b, cx| b.save_rules(cx));
    }

    /// Send a dot along the wires when the rule fires.
    fn note_firing(&mut self, cx: &App) {
        let fired = self.rule(cx).map_or(0, |r| r.rule.fired);
        if fired != self.fired {
            self.fired = fired;
            if self.pulse.is_none_or(|t| t.elapsed() > TRAVEL_EVERY) {
                self.pulse = Some(Instant::now());
            }
        }
    }

    // ---- number fields -------------------------------------------------------

    /// The numbers on show, as the rule has them.
    fn numbers(&self, cx: &App) -> Vec<(Field, f64)> {
        let Some(r) = self.rule(cx) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (any, list) in [(false, &r.rule.all), (true, &r.rule.any)] {
            for (i, c) in list.iter().enumerate() {
                if c.op != Op::Changed {
                    out.push((Field::Condition(any, i), c.value));
                }
            }
        }
        for (i, act) in r.rule.then.iter().enumerate() {
            if let Do::Cyclic(ms) = act.what {
                out.push((Field::Period(i), ms));
            }
        }
        match self.pop_value(cx) {
            Some(Value::Fixed(v)) => out.push((Field::Fixed, v)),
            Some(Value::From { scale, offset, .. }) => {
                out.extend([(Field::Scale, scale), (Field::Offset, offset)]);
            }
            None => {}
        }
        out
    }

    /// Bring the fields in line with the rule, leaving alone one being typed in.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let numbers = self.numbers(cx);
        self.fields
            .retain(|f, _| numbers.iter().any(|(n, _)| n == f));
        for (field, v) in numbers {
            let text = toucanet::trim(v);
            if let Some((input, _)) = self.fields.get(&field) {
                let state = input.read(cx);
                let editing = state.focus_handle(cx).is_focused(window);
                if !editing && state.value().as_ref() != text {
                    input.update(cx, |i, cx| i.set_value(text, window, cx));
                }
                continue;
            }
            let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
            let f = field.clone();
            let sub = cx.subscribe(&input, move |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.commit(&f, cx);
                }
            });
            self.fields.insert(field, (input, sub));
        }
    }

    fn commit_all(&mut self, cx: &mut Context<Self>) {
        let fields: Vec<Field> = self.fields.keys().cloned().collect();
        fields.iter().for_each(|f| self.commit(f, cx));
    }

    /// Take over what a field says, if it says a number.
    fn commit(&mut self, field: &Field, cx: &mut Context<Self>) {
        let Some((input, _)) = self.fields.get(field) else {
            return;
        };
        let text = input.read(cx).value().trim().to_string();
        let now = self.numbers(cx).into_iter().find(|(f, _)| f == field);
        let Some((_, now)) = now.filter(|(_, v)| toucanet::trim(*v) != text) else {
            return;
        };
        let Some(v) = text.parse::<f64>().ok().filter(|v| v.is_finite()) else {
            self.bench.update(cx, |b, cx| {
                b.say(format!(
                    "{text:?} is not a number, still {}",
                    toucanet::trim(now)
                ));
                cx.notify();
            });
            return;
        };
        match field {
            Field::Condition(any, i) => self.edit(cx, |r| {
                let list = if *any { &mut r.any } else { &mut r.all };
                if let Some(c) = list.get_mut(*i) {
                    c.value = v;
                }
            }),
            Field::Period(i) => self.edit_act(*i, cx, |a| a.what = Do::Cyclic(v)),
            Field::Fixed | Field::Scale | Field::Offset => {
                let Some((pop, mut value)) = self.pop.as_ref().zip(self.pop_value(cx)) else {
                    return;
                };
                match (&mut value, field) {
                    (Value::Fixed(x), Field::Fixed) => *x = v,
                    (Value::From { scale, .. }, Field::Scale) => *scale = v,
                    (Value::From { offset, .. }, Field::Offset) => *offset = v,
                    _ => return,
                }
                let (act, signal) = (pop.act, pop.signal.clone());
                self.set_value(act, &signal, Some(value), cx);
            }
        }
    }

    fn field(&self, field: Field, w: f32, cx: &App) -> Div {
        let input = self.fields.get(&field).map(|(i, _)| Input::new(i).small());
        div()
            .flex_none()
            .w(px(w))
            .font_family(cx.theme().mono_font_family.clone())
            .children(input)
    }

    // ---- choosing ------------------------------------------------------------

    fn pick(
        &mut self,
        at: Point<Pixels>,
        title: Option<SharedString>,
        choices: Vec<Choice>,
        then: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let on_pick = move |i: Option<usize>, window: &mut Window, cx: &mut App| {
            this.update(cx, |this, cx| {
                this.picker = None;
                this.focus.focus(window, cx);
                if let Some(i) = i {
                    then(this, i, window, cx);
                }
                cx.notify();
            })
            .ok();
        };
        self.picker = Some(Picker::open(at, title, choices, on_pick, window, cx));
        cx.notify();
    }

    fn pick_message(
        &mut self,
        at: Point<Pixels>,
        every: bool,
        then: impl Fn(&mut Self, MessageRef, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bench = self.bench.read(cx);
        let (mut choices, mut refs) = message_choices(bench);
        if every {
            // Each network's own line, first under its heading.
            for c in bench.channels.iter().rev() {
                let m = message_ref(bench, c, EVERY);
                let at = refs.iter().position(|r| r.channel == m.channel);
                let at = at.unwrap_or(0);
                choices.insert(
                    at,
                    Choice {
                        group: m.channel.clone().into(),
                        label: "every message".into(),
                        color: bench.several().then(|| c.color()),
                        ..Default::default()
                    },
                );
                refs.insert(at, m);
            }
        }
        let then = move |this: &mut Self, i: usize, _: &mut Window, cx: &mut Context<Self>| {
            then(this, refs[i].clone(), cx)
        };
        self.pick(at, None, choices, then, window, cx);
    }

    fn pick_signal(
        &mut self,
        at: Point<Pixels>,
        title: Option<SharedString>,
        then: impl Fn(&mut Self, SignalRef, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (choices, refs) = signal_choices(self.bench.read(cx));
        let then = move |this: &mut Self, i: usize, _: &mut Window, cx: &mut Context<Self>| {
            then(this, refs[i].clone(), cx)
        };
        self.pick(at, title, choices, then, window, cx);
    }

    /// The three rules people make, each with the blanks to fill in.
    fn new_menu(&mut self, ev: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let several = self.bench.read(cx).several();
        let choice = |label: &'static str, detail: &'static str, disabled| Choice {
            label: label.into(),
            detail: detail.into(),
            disabled,
            ..Default::default()
        };
        let choices = vec![
            choice(
                "Mirror messages",
                if several {
                    "onto another network"
                } else {
                    "needs a second channel"
                },
                !several,
            ),
            choice("Copy values", "into another message", false),
            choice("React to a value", "send or stop a message", false),
        ];
        let blank = MessageRef {
            channel: String::new(),
            message: String::new(),
        };
        let then = move |this: &mut Self, i: usize, w: &mut Window, cx: &mut Context<Self>| {
            let mut rule = new_rule(["Mirror messages", "Copy values", "React to a value"][i]);
            if i == 2 {
                rule.all = vec![Condition {
                    value: 1.0,
                    ..Default::default()
                }];
            } else {
                rule.on = vec![blank.clone()];
            }
            rule.then = vec![Act::new([Do::Mirror, Do::Send, Do::Send][i], "", "")];
            this.add(rule, w, cx);
        };
        self.pick(ev.position(), None, choices, then, window, cx);
    }

    // ---- the list ------------------------------------------------------------

    fn list(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let mono = cx.theme().mono_font_family.clone();
        let bench = self.bench.read(cx);
        let rows: Vec<_> = bench
            .rules
            .iter()
            .filter(|r| bench.shows_rule(&r.rule))
            .map(|r| {
                let id = r.id;
                let on = Some(id) == self.selected && !self.map;
                let problem = bench.problem(&r.rule);
                let bad = problem.is_some();
                let dots: Vec<Hsla> = r
                    .rule
                    .channels()
                    .iter()
                    .filter(|c| !c.is_empty()) // still to be chosen
                    .filter_map(|c| Some(bench.named(c)?.color()))
                    .collect();
                div()
                    .id(("rule", id as usize))
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .border_b_1()
                    .border_color(p.line)
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.accent_soft))
                    .when(!on, |d| d.hover(|d| d.bg(p.p2)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .when(!r.rule.enabled, |d| d.text_color(p.muted))
                                    .child(r.rule.name.clone()),
                            )
                            .child(
                                ui::num(
                                    if r.rule.enabled {
                                        short(r.rule.fired)
                                    } else {
                                        "off".into()
                                    },
                                    4,
                                )
                                .text_xs()
                                .text_color(p.dim)
                                .font_family(mono.clone()),
                            )
                            .child(map::light(glows(&r.rule), p.green, p.p3)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .when(bench.several(), |d| {
                                d.children(
                                    unique(dots).into_iter().map(|c| ui::dot(c).size(px(6.))),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(if bad { p.amber } else { p.dim })
                                    .child(problem.unwrap_or_else(|| gist(&r.rule))),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.select(id, window, cx)))
            })
            .collect();
        let empty = rows.is_empty();
        let none = bench.rules.is_empty();
        let several = bench.several();
        let unsaved = bench.unsaved;
        let file = bench
            .rules_path
            .as_deref()
            .map_or("No file yet".to_string(), ui::file_name);

        div()
            .flex_none()
            .w(px(if ui::narrow(window) { 236. } else { 280. }))
            .h_full()
            .flex()
            .flex_col()
            .bg(p.p1)
            .border_r_1()
            .border_color(p.line)
            .child(
                div()
                    .flex_none()
                    .h(px(48.))
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        TabBar::new("rules-view")
                            .segmented()
                            .small()
                            .selected_index(self.map as usize)
                            .child(Tab::new().label("Editor"))
                            .child(Tab::new().label("Map"))
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.close_pop(cx);
                                this.map = *ix == 1;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("new-rule")
                            .small()
                            .primary()
                            .icon(IconName::Plus)
                            .label("New")
                            .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                                this.new_menu(ev, window, cx)
                            })),
                    ),
            )
            .when(several, |d| {
                d.child(
                    div()
                        .flex_none()
                        .p_2()
                        .border_b_1()
                        .border_color(p.line)
                        .child(ui::net_filter(&self.bench, cx)),
                )
            })
            .child(
                div()
                    .id("rule-list")
                    .key_context("Keys")
                    .track_focus(&self.focus)
                    .on_action(cx.listener(|this, _: &SelectPrev, w, cx| this.step(-1, w, cx)))
                    .on_action(cx.listener(|this, _: &SelectNext, w, cx| this.step(1, w, cx)))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(empty, |d| {
                        d.child(
                            div()
                                .p_4()
                                .text_color(p.muted)
                                .line_height(px(19.))
                                .child(if none {
                                    "No rules yet. New makes one: mirror messages, copy values, or react to one."
                                } else {
                                    "No rule uses the networks shown."
                                }),
                        )
                    })
                    .children(rows),
            )
            .children(self.deleted.as_ref().map(|(_, r)| {
                div()
                    .flex_none()
                    .px_3()
                    .h(px(36.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_t_1()
                    .border_color(p.line)
                    .bg(p.p2)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(format!("Deleted “{}”", r.rule.name)),
                    )
                    .child(
                        Button::new("undo")
                            .xsmall()
                            .outline()
                            .label("Undo")
                            .on_click(cx.listener(|this, _, window, cx| this.undo(window, cx))),
                    )
            }))
            .child(
                div()
                    .flex_none()
                    .h(px(44.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_t_1()
                    .border_color(p.line)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(p.dim)
                            .child(file),
                    )
                    .child(
                        Button::new("save")
                            .small()
                            .outline()
                            .disabled(!unsaved)
                            .label(if unsaved { "Save" } else { "Saved" })
                            .tooltip("Write the rules to their file (⌘S)")
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            )
    }

    // ---- the editor: pieces ----------------------------------------------------

    /// A message as a button: its channel's dot and name, then its own.
    fn message_button(
        &self,
        id: impl Into<gpui::ElementId>,
        m: Option<&MessageRef>,
        blank: &'static str,
        cx: &App,
    ) -> Stateful<Div> {
        let bench = self.bench.read(cx);
        let channel = m.map(|m| (m, bench.named(&m.channel)));
        let body = chip(id, m.is_none(), cx);
        match channel {
            None => body.child(blank),
            Some((m, c)) => body.child(self.label(m, c, cx)),
        }
    }

    fn label(&self, m: &MessageRef, c: Option<&Channel>, cx: &App) -> Div {
        let p = pal(cx);
        let name = if m.message == EVERY {
            "every message".to_string()
        } else {
            m.message.clone()
        };
        div()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1p5()
            .when(self.bench.read(cx).several(), |d| {
                let color = c.map_or(p.red, Channel::color);
                let on = c.map_or("removed".to_string(), |c| c.cfg.name.clone());
                d.child(ui::dot(color).size(px(7.))).child(
                    div()
                        .flex_none()
                        .max_w(px(90.))
                        .truncate()
                        .text_color(p.muted)
                        .child(on),
                )
            })
            .child(div().min_w_0().truncate().child(name))
    }

    fn when_card(&self, rule: &Rule, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let arrives = !rule.on.is_empty();
        let header = head(cx)
            .relative()
            .child(note(&self.ports, Port::When))
            .child(title("When"))
            .child(
                TabBar::new("trigger")
                    .segmented()
                    .xsmall()
                    .selected_index(!arrives as usize)
                    .child(Tab::new().label("a message arrives"))
                    .child(Tab::new().label("a value becomes"))
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        let value = *ix == 1;
                        this.edit(cx, |r| start_on(r, value));
                    })),
            );
        let picked = rule
            .on
            .iter()
            .enumerate()
            .filter(|(_, m)| !m.message.is_empty());
        let messages: Vec<_> = picked
            .map(|(i, m)| {
                self.message_button(("on", i), Some(m), "", cx)
                    .child(ui::icon(IconName::X, 11., p.dim))
                    .tooltip(|w, cx| Tooltip::new("Remove").build(w, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit(cx, |r| {
                            r.on.remove(i);
                            if r.on.is_empty() {
                                start_on(r, false);
                            }
                        })
                    }))
            })
            .collect();
        let none = messages.is_empty();
        let add_message = if none {
            chip("on-add", true, cx).child("Choose a message")
        } else {
            quiet("on-add", "or another", cx)
        };
        let conditions = rule.all.len() + rule.any.len();
        let both = !rule.all.is_empty() && !rule.any.is_empty();
        let rows = |list: &[Condition], any: bool, cx: &mut Context<Self>| {
            list.iter()
                .enumerate()
                .map(|(i, c)| self.condition(c, any, i, cx))
                .collect::<Vec<_>>()
        };
        let (all, any) = (rows(&rule.all, false, cx), rows(&rule.any, true, cx));
        let mode = |text: &'static str| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_color(p.muted)
                .children(arrives.then_some("but only if"))
                .when(conditions > 1 && !both, |d| {
                    d.child(
                        TabBar::new("mode")
                            .segmented()
                            .xsmall()
                            .selected_index(!rule.any.is_empty() as usize)
                            .child(Tab::new().label("all"))
                            .child(Tab::new().label("any"))
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                let any = *ix == 1;
                                this.edit(cx, |r| {
                                    let (all, one) = (&mut r.all, &mut r.any);
                                    let (from, to) = if any { (all, one) } else { (one, all) };
                                    to.append(from);
                                })
                            })),
                    )
                    .child(text)
                })
        };
        card(cx).child(header).child(
            div()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .when(arrives, |d| {
                    d.child(div().flex().flex_wrap().gap_1p5().children(messages).child(
                        add_message.on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                            let then = |this: &mut Self, m: MessageRef, cx: &mut Context<Self>| {
                                this.edit(cx, |r| listen(r, m));
                            };
                            this.pick_message(ev.position(), true, then, window, cx);
                        })),
                    ))
                })
                .when(conditions > 0 && (arrives || conditions > 1), |d| {
                    d.child(mode(if arrives { "hold" } else { "of these" }))
                })
                .children(all)
                .when(both, |d| {
                    d.child(div().text_color(p.muted).child("and any of these"))
                })
                .children(any)
                .child(
                    div().flex().child(
                        quiet(
                            "cond-add",
                            if arrives { "only if…" } else { "condition" },
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.edit(cx, |r| {
                                let list = if r.all.is_empty() && !r.any.is_empty() {
                                    &mut r.any
                                } else {
                                    &mut r.all
                                };
                                list.push(Condition {
                                    value: 1.0,
                                    ..Default::default()
                                });
                            })
                        })),
                    ),
                ),
        )
    }

    fn condition(
        &self,
        c: &Condition,
        any: bool,
        i: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = pal(cx);
        let bench = self.bench.read(cx);
        let id = |what: &str| SharedString::from(format!("{what}-{any}-{i}"));
        let at = (
            MessageRef {
                channel: c.channel.clone(),
                message: c.message.clone(),
            },
            c.signal.clone(),
        );
        let def = signal(bench, &at);
        let now = read(bench, c.source, &c.channel, &c.message, &c.signal);
        let holds = now.and_then(|v| c.compare(v)).unwrap_or(false);
        let named = def.and_then(|d| {
            let raw = ((c.value - d.offset) / d.factor).round() as i64;
            d.choice(raw).map(str::to_string)
        });
        let hint = now
            .zip(def)
            .map_or("not received yet".to_string(), |(v, d)| {
                format!("Now {} {}", value_text(d, v), d.unit)
            });
        let button = if c.signal.is_empty() {
            chip(id("cond"), true, cx).child("Choose a signal")
        } else {
            let from = if c.source == Source::Tx {
                format!("{} as we send it", c.message)
            } else {
                c.message.clone()
            };
            let color = bench.named(&c.channel).map_or(p.red, Channel::color);
            chip(id("cond"), false, cx)
                .h(px(38.))
                .flex_1()
                .when(bench.several(), |d| d.child(ui::dot(color).size(px(7.))))
                .child(
                    div()
                        .min_w_0()
                        .child(div().truncate().child(c.signal.clone()))
                        .child(div().text_xs().truncate().text_color(p.muted).child(from)),
                )
        };
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .id(id("light"))
                    .flex_none()
                    .child(map::light(holds, p.green, p.p3))
                    .tooltip(move |w, cx| Tooltip::new(hint.clone()).build(w, cx)),
            )
            .child(
                button.on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                    let then = move |this: &mut Self,
                                     (m, signal): SignalRef,
                                     cx: &mut Context<Self>| {
                        this.edit(cx, |r| {
                            let list = if any { &mut r.any } else { &mut r.all };
                            if let Some(c) = list.get_mut(i) {
                                c.source = Source::Rx;
                                (c.channel, c.message, c.signal) = (m.channel, m.message, signal);
                            }
                        })
                    };
                    this.pick_signal(ev.position(), None, then, window, cx);
                })),
            )
            .child(
                chip(id("op"), false, cx)
                    .flex_none()
                    .child(ui::op(c.op))
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        let choices = Op::ALL
                            .iter()
                            .map(|o| Choice {
                                label: ui::op(*o).into(),
                                ..Default::default()
                            })
                            .collect();
                        let then =
                            move |this: &mut Self,
                                  o: usize,
                                  _: &mut Window,
                                  cx: &mut Context<Self>| {
                                this.edit(cx, |r| {
                                    let list = if any { &mut r.any } else { &mut r.all };
                                    if let Some(c) = list.get_mut(i) {
                                        c.op = Op::ALL[o];
                                    }
                                })
                            };
                        this.pick(ev.position(), None, choices, then, window, cx);
                    })),
            )
            .when(c.op != Op::Changed, |d| {
                d.child(self.field(Field::Condition(any, i), 58., cx))
            })
            .children(named.map(|n| {
                div()
                    .max_w(px(70.))
                    .truncate()
                    .text_xs()
                    .text_color(p.muted)
                    .child(n)
            }))
            .child(
                remove(id("rm-cond"), "Remove this condition").on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.edit(cx, |r| {
                            let list = if any { &mut r.any } else { &mut r.all };
                            if i < list.len() {
                                list.remove(i);
                            }
                        })
                    },
                )),
            )
    }

    /// A message to take values from, one port per signal.
    fn source_card(
        &self,
        i: usize,
        m: &MessageRef,
        rule: &Rule,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = pal(cx);
        let mono = cx.theme().mono_font_family.clone();
        let bench = self.bench.read(cx);
        let c = bench.named(&m.channel);
        let color = c.map_or(p.red, Channel::color);
        let starts = rule.on.contains(m);
        let used: HashSet<&str> = rule
            .then
            .iter()
            .flat_map(|a| &a.set)
            .filter_map(|(_, v)| match v {
                Value::From {
                    channel,
                    message,
                    signal,
                    ..
                } if *channel == m.channel && *message == m.message => Some(&**signal),
                _ => None,
            })
            .collect();
        let rows: Vec<_> = signals(bench, m)
            .iter()
            .enumerate()
            .map(|(j, s)| {
                let v = read(bench, Source::Rx, &m.channel, &m.message, &s.name);
                let from: SignalRef = (m.clone(), s.name.clone());
                let port = Port::From(m.channel.clone(), m.message.clone(), s.name.clone());
                div()
                    .relative()
                    .h(px(30.))
                    .pl_3()
                    .pr_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_t_1()
                    .border_color(p.line)
                    .child(div().flex_1().min_w_0().truncate().child(s.name.clone()))
                    .child(live(v.map(|v| value_text(s, v)), &s.unit, &mono, cx))
                    .child(
                        // Easier to hit than it looks, and half outside the card.
                        div()
                            .id(SharedString::from(format!("port-{i}-{j}")))
                            .absolute()
                            .right(px(-11.))
                            .top(px(4.))
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_grab()
                            .child(note(&self.ports, port))
                            .child(
                                div()
                                    .size(px(11.))
                                    .rounded_full()
                                    .border_2()
                                    .border_color(color)
                                    .bg(if used.contains(&*s.name) { color } else { p.p1 }),
                            )
                            .tooltip(|w, cx| {
                                Tooltip::new("Drag onto a signal to copy it").build(w, cx)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                                    this.drag = Some((from.clone(), ev.position));
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ),
                    )
            })
            .collect();
        let gone = m.clone();
        card(cx)
            .child(
                head(cx)
                    .child(
                        self.label(m, c, cx)
                            .flex_1()
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(p.dim)
                            .child(if starts { "as it arrives" } else { "latest values" }),
                    )
                    .when(!starts, |d| {
                        d.child(
                            remove(format!("rm-read-{i}"), "Stop reading it").on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.reads.retain(|r| *r != gone);
                                    this.edit(cx, |r| {
                                        for a in &mut r.then {
                                            a.set.retain(|(_, v)| !matches!(v, Value::From { channel, message, .. } if *channel == gone.channel && *message == gone.message));
                                        }
                                    })
                                }),
                            ),
                        )
                    }),
            )
            .children(rows)
    }

    /// One thing a rule does.
    fn act_card(
        &self,
        i: usize,
        act: &Act,
        rule: &Rule,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = pal(cx);
        let bench = self.bench.read(cx);
        let several = bench.several();
        let what = act.what;
        let button = if what == Do::Mirror {
            let c = bench
                .named(&act.channel)
                .filter(|_| !act.channel.is_empty());
            match c {
                Some(c) => chip(("act", i), false, cx)
                    .child(ui::dot(c.color()).size(px(7.)))
                    .child(c.cfg.name.clone()),
                None => chip(("act", i), true, cx).child("Choose a channel"),
            }
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                this.pick_mirror(i, ev, window, cx)
            }))
        } else {
            let m = MessageRef {
                channel: act.channel.clone(),
                message: act.message.clone(),
            };
            let m = (!act.message.is_empty()).then_some(&m);
            self.message_button(("act", i), m, "Choose a message", cx)
                .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                    let then = move |this: &mut Self, m: MessageRef, cx: &mut Context<Self>| {
                        this.retarget(i, m, cx)
                    };
                    this.pick_message(ev.position(), false, then, window, cx);
                }))
        };
        let label = match what {
            Do::Mirror => "Mirror to",
            Do::Stop => "Stop",
            Do::Set => "Set",
            _ => "Send",
        };
        let cyclic = matches!(what, Do::Cyclic(_));
        let how = matches!(what, Do::Send | Do::Cyclic(_)).then(|| {
            div()
                .px_3()
                .pb_2()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    TabBar::new(("how", i))
                        .segmented()
                        .xsmall()
                        .selected_index(cyclic as usize)
                        .child(Tab::new().label(if rule.on.is_empty() {
                            "once"
                        } else {
                            "each time"
                        }))
                        .child(Tab::new().label("repeat every"))
                        .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                            let ms = this.usual_period(i, cx);
                            let every = *ix == 1;
                            this.edit_act(i, cx, |a| {
                                a.what = match a.what {
                                    Do::Cyclic(ms) if every => Do::Cyclic(ms),
                                    _ if every => Do::Cyclic(ms),
                                    _ => Do::Send,
                                }
                            })
                        })),
                )
                .when(cyclic, |d| {
                    d.child(self.field(Field::Period(i), 62., cx))
                        .child(div().text_color(p.muted).child("ms"))
                })
        });
        let to = target(rule, act);
        let targets: Vec<_> = to
            .iter()
            .flat_map(|m| signals(bench, m).iter().map(move |s| (m, s.clone())))
            .collect();
        let targets: Vec<_> = targets
            .iter()
            .enumerate()
            .map(|(j, (m, s))| self.target(i, j, act, m, s, cx))
            .collect();
        let explain = match what {
            Do::Mirror if to.is_none() => Some(if rule.on.len() > 1 {
                "Same id, same bytes, as each arrives. Mirror one message alone to change its values on the way."
            } else {
                "Same id, same bytes, as it arrives."
            }),
            Do::Mirror if !several => Some("Mirroring needs a second channel."),
            Do::Set => Some("Changes the values, for whatever sends the message."),
            _ => None,
        };
        card(cx)
            .child(
                head(cx)
                    .relative()
                    .child(note(&self.ports, Port::Act(i)))
                    .child(title(label))
                    .child(button)
                    .child(div().flex_1())
                    .child(
                        remove(format!("rm-act-{i}"), "Remove").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.close_pop(cx);
                                this.edit(cx, |r| {
                                    if i < r.then.len() {
                                        r.then.remove(i);
                                    }
                                })
                            },
                        )),
                    ),
            )
            .children(how)
            .children(explain.map(|t| {
                div()
                    .px_3()
                    .pb_2()
                    .text_xs()
                    .line_height(px(17.))
                    .text_color(p.dim)
                    .child(t)
            }))
            .children(targets)
    }

    /// A signal on its way out: where its value comes from, and the value.
    fn target(
        &self,
        i: usize,
        j: usize,
        act: &Act,
        m: &MessageRef,
        s: &SignalDef,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = pal(cx);
        let mono = cx.theme().mono_font_family.clone();
        let bench = self.bench.read(cx);
        let set = act.set.iter().find(|(n, _)| *n == s.name).map(|(_, v)| v);
        let reader = |src: Source, c: &str, m: &str, s: &str| read(bench, src, c, m, s);
        let untouched = || match act.what {
            Do::Mirror => read(bench, Source::Rx, &m.channel, &m.message, &s.name),
            _ => {
                let c = bench.named(&m.channel)?;
                c.session.values_of(&m.message).get(&s.name).copied()
            }
        };
        let v = match set {
            Some(v) => v.now(&reader),
            None => untouched(),
        };
        let (lo, hi) = mux::effective_range(s);
        let outside = v.is_some_and(|v| v < lo || v > hi);
        let mut mismatch = None;
        let mut color = None;
        let (text, extra) = match set {
            None if act.what == Do::Mirror => ("as received".to_string(), String::new()),
            None => ("as last set".to_string(), String::new()),
            Some(Value::Fixed(v)) => (format!("fixed {}", value_text(s, *v)), String::new()),
            Some(Value::From {
                channel,
                message,
                signal: from,
                scale,
                offset,
            }) => {
                color = bench.named(channel).map(Channel::color);
                let at = (
                    MessageRef {
                        channel: channel.clone(),
                        message: message.clone(),
                    },
                    from.clone(),
                );
                let unit = signal(bench, &at).map(|d| d.unit.clone());
                if *scale == 1.0 && *offset == 0.0 {
                    mismatch = unit.filter(|u| *u != s.unit).map(|u| {
                        let or = |u: &str| if u.is_empty() { "no unit" } else { u }.to_string();
                        format!("{} → {}", or(&u), or(&s.unit))
                    });
                }
                (from.clone(), math(*scale, *offset))
            }
        };
        let hovered = self.drag.as_ref().is_some_and(|(_, at)| {
            let ports = self.ports.borrow();
            let port = ports.get(&Port::To(i, s.name.clone()));
            port.is_some_and(|b| b.contains(at))
        });
        let name = s.name.clone();
        let open = cx.listener(move |this, ev: &ClickEvent, window, cx| {
            this.open_pop(i, &name, ev.position(), window, cx)
        });
        div()
            .relative()
            .h(px(32.))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .border_t_1()
            .border_color(p.line)
            .when(hovered, |d| d.bg(p.accent_soft))
            .child(note(&self.ports, Port::To(i, s.name.clone())))
            .children(color.map(|c| div().absolute().left_0().top_0().bottom_0().w(px(2.)).bg(c)))
            // Beside the wire's end, so a value in the wrong unit stands out.
            .children(mismatch.map(|t| {
                div()
                    .absolute()
                    .right(gpui::relative(1.))
                    .mr(px(8.))
                    .top(px(6.))
                    .px_1p5()
                    .rounded(px(5.))
                    .bg(p.p2)
                    .border_1()
                    .border_color(p.amber.opacity(0.5))
                    .text_xs()
                    .text_color(p.amber)
                    .whitespace_nowrap()
                    .child(t)
            }))
            .child(div().flex_1().min_w_0().truncate().child(s.name.clone()))
            .child(
                div()
                    .id(SharedString::from(format!("src-{i}-{j}")))
                    .flex_none()
                    .w(px(142.))
                    .h(px(24.))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_1()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|d| d.bg(p.p3))
                    .text_size(px(12.))
                    .when(set.is_none(), |d| d.text_color(p.dim))
                    .child(div().min_w_0().truncate().child(text))
                    .child(div().flex_none().text_color(p.muted).child(extra))
                    .on_click(open),
            )
            .child(
                live(v.map(|v| value_text(s, v)), &s.unit, &mono, cx)
                    .when(outside, |d| d.text_color(p.amber)),
            )
    }

    /// Point an action at another message, filling what has the same name.
    fn retarget(&mut self, i: usize, m: MessageRef, cx: &mut Context<Self>) {
        let Some(r) = self.rule(cx) else {
            return;
        };
        let fills = r.rule.then.get(i).is_some_and(|a| a.what != Do::Stop);
        let set = if fills {
            automap(self.bench.read(cx), &sources(&r.rule, &self.reads), &m)
        } else {
            Vec::new()
        };
        self.edit_act(i, cx, |a| {
            if (&a.channel, &a.message) != (&m.channel, &m.message) {
                a.set = set;
            }
            (a.channel, a.message) = (m.channel, m.message);
        });
    }

    fn pick_mirror(
        &mut self,
        i: usize,
        ev: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bench = self.bench.read(cx);
        let from: Vec<u32> = self
            .rule(cx)
            .into_iter()
            .flat_map(|r| &r.rule.on)
            .filter(|m| !m.message.is_empty())
            .filter_map(|m| Some(bench.named(&m.channel)?.id))
            .collect();
        let choices = bench
            .channels
            .iter()
            .map(|c| Choice {
                label: c.cfg.name.clone().into(),
                color: Some(c.color()),
                disabled: from.contains(&c.id),
                detail: if from.contains(&c.id) {
                    "where it comes from".into()
                } else {
                    SharedString::default()
                },
                ..Default::default()
            })
            .collect();
        let names: Vec<String> = bench.channels.iter().map(|c| c.cfg.name.clone()).collect();
        let then = move |this: &mut Self, n: usize, _: &mut Window, cx: &mut Context<Self>| {
            this.edit_act(i, cx, |a| a.channel = names[n].clone())
        };
        self.pick(ev.position(), None, choices, then, window, cx);
    }

    /// The period the DBC gives the message, else a common one.
    fn usual_period(&self, i: usize, cx: &App) -> f64 {
        let bench = self.bench.read(cx);
        let ms = self.rule(cx).and_then(|r| {
            let a = r.rule.then.get(i)?;
            let c = bench.named(&a.channel)?;
            c.session.message(&a.message)?.cycle_time_ms
        });
        ms.map_or(100.0, f64::from)
    }

    fn add_act(&mut self, ev: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let arrives = self.rule(cx).is_some_and(|r| !r.rule.on.is_empty());
        let mirror = arrives && self.bench.read(cx).several();
        const KINDS: [(&str, Do); 4] = [
            ("Send a message", Do::Send),
            ("Mirror it to another channel", Do::Mirror),
            ("Stop sending a message", Do::Stop),
            ("Set values, send nothing", Do::Set),
        ];
        let choices = KINDS
            .iter()
            .map(|(label, what)| Choice {
                label: (*label).into(),
                disabled: *what == Do::Mirror && !mirror,
                ..Default::default()
            })
            .collect();
        let then = |this: &mut Self, i: usize, _: &mut Window, cx: &mut Context<Self>| {
            this.edit(cx, |r| r.then.push(Act::new(KINDS[i].1, "", "")))
        };
        self.pick(ev.position(), None, choices, then, window, cx);
    }

    // ---- where a value comes from ----------------------------------------------

    fn pop_value(&self, cx: &App) -> Option<Value> {
        let pop = self.pop.as_ref()?;
        let act = self.rule(cx)?.rule.then.get(pop.act)?;
        let set = act.set.iter().find(|(s, _)| *s == pop.signal);
        set.map(|(_, v)| v.clone())
    }

    fn open_pop(
        &mut self,
        act: usize,
        signal: &str,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_pop(cx);
        self.pop = Some(Pop {
            at,
            act,
            signal: signal.to_string(),
        });
        self.focus.focus(window, cx); // so that escape reaches it
        self.sync(window, cx);
        cx.notify();
    }

    /// Close it, keeping what was typed.
    fn close_pop(&mut self, cx: &mut Context<Self>) {
        if self.pop.is_some() {
            self.commit_all(cx);
            self.pop = None;
            for f in [Field::Fixed, Field::Scale, Field::Offset] {
                self.fields.remove(&f);
            }
            cx.notify();
        }
    }

    fn pop_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let pop = self.pop.as_ref()?;
        let bench = self.bench.read(cx);
        let rule = &self.rule(cx)?.rule;
        let act = rule.then.get(pop.act)?;
        let m = target(rule, act)?;
        let def = signal(bench, &(m, pop.signal.clone()))?;
        let value = self.pop_value(cx);
        let (i, name) = (pop.act, pop.signal.clone());
        let reader = |src: Source, c: &str, m: &str, s: &str| read(bench, src, c, m, s);
        let (lo, hi) = mux::effective_range(def);
        let line = |label: &'static str, control: AnyElement| {
            div()
                .h(px(30.))
                .flex()
                .items_center()
                .justify_between()
                .child(div().text_color(p.muted).child(label))
                .child(control)
        };
        let unit = def.unit.clone();
        let with_unit = |field: Div| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(field)
                .child(div().text_color(p.dim).child(unit.clone()))
                .into_any_element()
        };
        let tab = match &value {
            None => 0,
            Some(Value::Fixed(_)) => 1,
            Some(Value::From { .. }) => 2,
        };
        let body: Vec<AnyElement> = match &value {
            None => vec![],
            Some(Value::Fixed(_)) => {
                vec![line("Value", with_unit(self.field(Field::Fixed, 90., cx))).into_any_element()]
            }
            Some(
                from @ Value::From {
                    channel,
                    message,
                    signal: s,
                    ..
                },
            ) => {
                let at = MessageRef {
                    channel: channel.clone(),
                    message: message.clone(),
                };
                let raw = read(bench, Source::Rx, channel, message, s);
                let text = |v: Option<f64>| v.map_or("—".into(), toucanet::trim);
                let theirs = signal(bench, &(at.clone(), s.clone()));
                let theirs = theirs.map_or(String::new(), |d| d.unit.clone());
                vec![
                    self.message_button("pop-from", Some(&at), "", cx)
                        .child(div().min_w_0().truncate().child(format!("· {s}")))
                        .on_click(cx.listener({
                            let name = name.clone();
                            move |this, ev: &ClickEvent, window, cx| {
                                this.pick_source(i, &name, ev.position(), window, cx)
                            }
                        }))
                        .into_any_element(),
                    line(
                        "Multiply by",
                        self.field(Field::Scale, 90., cx).into_any_element(),
                    )
                    .into_any_element(),
                    line(
                        "Then add",
                        self.field(Field::Offset, 90., cx).into_any_element(),
                    )
                    .into_any_element(),
                    line(
                        "Now",
                        div()
                            .child(format!(
                                "{} {theirs} → {} {}",
                                text(raw),
                                text(from.now(&reader)),
                                def.unit
                            ))
                            .into_any_element(),
                    )
                    .into_any_element(),
                ]
            }
        };
        let allowed = if def.choices.is_empty() {
            format!(
                "Allowed {} to {} {}",
                toucanet::trim(lo),
                toucanet::trim(hi),
                def.unit
            )
        } else {
            def.choices
                .iter()
                .map(|(raw, text)| {
                    let v = *raw as f64 * def.factor + def.offset;
                    format!("{} {text}", toucanet::trim(v))
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let untouched = if act.what == Do::Mirror {
            "As received"
        } else {
            "As last set"
        };
        let view = div()
            .id("pop")
            .occlude()
            .w(px(320.))
            .mt_1()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded(px(10.))
            .bg(p.p2)
            .border_1()
            .border_color(p.line2)
            .shadow_lg()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(pop.signal.clone()),
            )
            .child(
                TabBar::new("pop-kind")
                    .segmented()
                    .small()
                    .selected_index(tab)
                    .child(Tab::new().label(untouched))
                    .child(Tab::new().label("Fixed"))
                    .child(Tab::new().label("From a signal"))
                    .on_click(cx.listener(move |this, ix: &usize, window, cx| {
                        this.choose_kind(i, &name, *ix, window, cx)
                    })),
            )
            .children(body)
            .child(
                div()
                    .text_xs()
                    .line_height(px(17.))
                    .text_color(p.dim)
                    .child(allowed),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                // Its own list of signals opens on top of it.
                if this.picker.is_none() {
                    this.close_pop(cx);
                }
            }));
        Some(
            deferred(
                anchored()
                    .position(pop.at)
                    .snap_to_window_with_margin(px(8.))
                    .child(view),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn choose_kind(
        &mut self,
        act: usize,
        name: &str,
        kind: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = self.pop_value(cx);
        match kind {
            0 => self.set_value(act, name, None, cx),
            1 if !matches!(now, Some(Value::Fixed(_))) => {
                // Start from what it is now, so nothing jumps.
                let bench = self.bench.read(cx);
                let reader = |src: Source, c: &str, m: &str, s: &str| read(bench, src, c, m, s);
                let v = now.and_then(|v| v.now(&reader)).unwrap_or_default();
                self.set_value(act, name, Some(Value::Fixed(v)), cx);
            }
            2 if !matches!(now, Some(Value::From { .. })) => {
                let at = self.pop.as_ref().map(|p| p.at).unwrap_or_default();
                self.pick_source(act, name, at, window, cx);
            }
            _ => {}
        }
        self.sync(window, cx);
    }

    fn pick_source(
        &mut self,
        act: usize,
        name: &str,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = name.to_string();
        let title = format!("Fill {name} from");
        let then = move |this: &mut Self, from: SignalRef, cx: &mut Context<Self>| {
            this.set_value(act, &name, Some(from_signal(&from)), cx)
        };
        self.pick_signal(at, Some(title.into()), then, window, cx);
    }

    // ---- dragging a wire ---------------------------------------------------------

    fn on_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.is_none() {
            return;
        }
        if ev.pressed_button == Some(MouseButton::Left) {
            if let Some((_, at)) = &mut self.drag {
                *at = ev.position;
            }
        } else {
            self.drag = None; // let go outside the window
        }
        cx.notify();
    }

    fn on_up(&mut self, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some((from, _)) = self.drag.take() else {
            return;
        };
        cx.notify();
        let port = Port::From(
            from.0.channel.clone(),
            from.0.message.clone(),
            from.1.clone(),
        );
        let (hit, start) = {
            let ports = self.ports.borrow();
            let hit = ports.iter().find_map(|(port, b)| match port {
                Port::To(act, signal) if b.contains(&ev.position) => Some((*act, signal.clone())),
                _ => None,
            });
            (hit, ports.get(&port).map(|b| b.center()))
        };
        if let Some((act, signal)) = hit {
            self.set_value(act, &signal, Some(from_signal(&from)), cx);
            return;
        }
        let far = start.is_some_and(|s| ev.position.x - s.x > px(DROP_DISTANCE));
        if far {
            let title = format!("Copy {} into", from.1);
            let then = move |this: &mut Self, to: SignalRef, cx: &mut Context<Self>| {
                this.edit(cx, |r| copy_to(r, &from, to))
            };
            self.pick_signal(ev.position, Some(title.into()), then, window, cx);
        }
    }

    /// The wires of a rule, by the ports they join.
    fn wires(&self, rule: &Rule, cx: &App) -> Vec<Wire> {
        let bench = self.bench.read(cx);
        let faint: Hsla = gpui::rgba(0xffffff30).into();
        let mut out = Vec::new();
        for (i, act) in rule.then.iter().enumerate() {
            out.push(Wire {
                from: Port::When,
                to: Port::Act(i),
                color: faint,
                dashed: true,
            });
            for (name, v) in &act.set {
                if let Value::From {
                    channel,
                    message,
                    signal,
                    ..
                } = v
                {
                    out.push(Wire {
                        from: Port::From(channel.clone(), message.clone(), signal.clone()),
                        to: Port::To(i, name.clone()),
                        color: bench.named(channel).map_or(faint, Channel::color),
                        dashed: false,
                    });
                }
            }
        }
        out
    }

    fn wires_layer(&self, rule: &Rule, window: &Window, cx: &App) -> impl IntoElement {
        let wires = self.wires(rule, cx);
        let ports = self.ports.clone();
        let drag = self.drag.clone().map(|((m, s), to)| {
            let color = self.bench.read(cx).named(&m.channel).map(Channel::color);
            let from = Port::From(m.channel, m.message, s);
            (from, to, color.unwrap_or_default())
        });
        let pulse = self
            .pulse
            .filter(|t| t.elapsed() < TRAVEL && !cx.reduce_motion());
        if pulse.is_some() {
            window.request_animation_frame();
        }
        let any_value = wires.iter().any(|w| !w.dashed);
        let travelled = pulse.map(|t| {
            let x = t.elapsed().as_secs_f32() / TRAVEL.as_secs_f32();
            // Slow out of the port, slow into the signal.
            let x = x.min(1.);
            x * x * (3. - 2. * x)
        });
        let accent = pal(cx).accent;
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                let ports = ports.borrow();
                let start = |port: &Port| {
                    let b = ports.get(port)?;
                    Some(match port {
                        Port::When => point(b.right(), b.center().y),
                        _ => b.center(),
                    })
                };
                let end = |port: &Port| {
                    let b = ports.get(port)?;
                    Some(point(b.left(), b.center().y))
                };
                for w in &wires {
                    let Some((from, to)) = start(&w.from).zip(end(&w.to)) else {
                        continue;
                    };
                    curve(from, to, w.color, w.dashed, window);
                    // On the values' wires, or if there are none on the others.
                    if let Some(x) = travelled.filter(|_| w.dashed != any_value) {
                        let at =
                            Bounds::centered_at(along(from, to, x), gpui::size(px(8.), px(8.)));
                        let color = if w.dashed { accent } else { w.color };
                        window.paint_quad(gpui::fill(at, color).corner_radii(px(4.)));
                    }
                }
                if let Some((from, to, color)) = &drag
                    && let Some(from) = start(from)
                {
                    curve(from, *to, *color, false, window);
                }
            },
        )
        .absolute()
        .inset_0()
    }

    // ---- the editor ------------------------------------------------------------------

    fn header(&self, r: &Listed, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let bench = self.bench.read(cx);
        let id = r.id;
        let (icon, text, why, warn) = match bench.place(&r.rule) {
            Place::Here => (
                IconName::Activity,
                "Runs on this computer".to_string(),
                "All its channels are connected here.".to_string(),
                false,
            ),
            Place::Server(s) => {
                let s = toucanet::remote::short(&s);
                (
                    IconName::Server,
                    format!("Runs on {s}"),
                    format!(
                        "All its channels are on {s}, so telecan runs it there and the network does not slow it down. It stops when pelican disconnects."
                    ),
                    false,
                )
            }
            Place::Across(s) => {
                let s = toucanet::remote::short(&s);
                (
                    IconName::Server,
                    "Runs here, over the network".to_string(),
                    format!(
                        "It needs a channel on {s} that telecan cannot run it on alone, so every reaction takes a trip over the network."
                    ),
                    true,
                )
            }
        };
        div()
            .flex_none()
            .h(px(48.))
            .px_4()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(p.line)
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(Input::new(&self.name).appearance(false)),
            )
            .children(bench.problem(&r.rule).map(|e| {
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(p.amber)
                    .child(e)
            }))
            .child(
                div()
                    .id("place")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .text_size(px(12.))
                    .text_color(if warn { p.amber } else { p.muted })
                    .child(ui::icon(icon, 13., if warn { p.amber } else { p.muted }))
                    .child(text)
                    .tooltip(move |w, cx| {
                        let why = why.clone();
                        Tooltip::element(move |_, _| {
                            div()
                                .max_w(px(300.))
                                .line_height(px(18.))
                                .child(why.clone())
                        })
                        .build(w, cx)
                    }),
            )
            .child(
                Button::new("file")
                    .small()
                    .ghost()
                    .selected(self.file)
                    .icon(IconName::FileText)
                    .label("File")
                    .tooltip("The rule as it is in the file")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.file = !this.file;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("delete")
                    .small()
                    .ghost()
                    .icon(IconName::Trash)
                    .tooltip("Delete this rule (⌫)")
                    .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
            )
            .child(
                Switch::new("on")
                    .checked(r.rule.enabled)
                    .tooltip(if r.rule.enabled {
                        "Turn it off"
                    } else {
                        "Turn it on"
                    })
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        let on = *on;
                        this.bench
                            .update(cx, |b, cx| b.edit_rule(id, |r| r.enabled = on, cx));
                    })),
            )
    }

    fn editor(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let Some(r) = self.rule(cx) else {
            return ui::empty(
                Some(IconName::Workflow),
                "Rules mirror messages from one network onto another, copy values between messages, or react to what a signal does. New makes one.",
                cx,
            )
            .into_any_element();
        };
        let (id, rule) = (r.id, r.rule.clone());
        let listed = Listed::copy(r);
        let takes_values = rule.then.iter().any(|a| match a.what {
            Do::Stop => false,
            Do::Mirror => mirrored(&rule).is_some(),
            _ => true,
        });
        let sources = if takes_values {
            sources(&rule, &self.reads)
        } else {
            Vec::new()
        };
        self.ports.borrow_mut().clear();
        let cards: Vec<_> = sources
            .iter()
            .enumerate()
            .map(|(i, m)| self.source_card(i, m, &rule, cx))
            .collect();
        let acts: Vec<_> = rule
            .then
            .iter()
            .enumerate()
            .map(|(i, a)| self.act_card(i, a, &rule, cx))
            .collect();
        let more = if acts.is_empty() {
            "Then…"
        } else {
            "Also…"
        };
        let known = sources.clone();
        let left =
            div()
                .flex_none()
                .w(px(LEFT_W))
                .flex()
                .flex_col()
                .gap_3()
                .child(self.when_card(&rule, cx))
                .children(cards)
                .when(takes_values, |d| {
                    d.child(div().flex().child(
                        quiet("read-add", "Read another message", cx).on_click(cx.listener(
                            move |this, ev: &ClickEvent, window, cx| {
                                let known = known.clone();
                                let then = move |this: &mut Self,
                                                 m: MessageRef,
                                                 cx: &mut Context<Self>| {
                                    if !known.contains(&m) {
                                        this.reads.push(m);
                                    }
                                    cx.notify();
                                };
                                this.pick_message(ev.position(), false, then, window, cx);
                            },
                        )),
                    ))
                });
        let right = div()
            .flex_none()
            .w(px(RIGHT_W))
            .flex()
            .flex_col()
            .gap_3()
            .children(acts)
            .child(div().flex().child(quiet("act-add", more, cx).on_click(
                cx.listener(|this, ev: &ClickEvent, window, cx| this.add_act(ev, window, cx)),
            )));
        let file = self.file.then(|| {
            div()
                .id("file-view")
                .flex_none()
                .max_h(px(220.))
                .overflow_scroll()
                .p_4()
                .border_t_1()
                .border_color(p.line)
                .bg(p.p1)
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(11.5))
                .line_height(px(18.))
                .text_color(p.muted)
                .children(
                    save::to_toml(std::slice::from_ref(&rule))
                        .lines()
                        .skip_while(|l| l.is_empty() || l.starts_with('#'))
                        .map(|l| div().whitespace_nowrap().child(l.to_string())),
                )
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.header(&listed, cx))
            .child(
                div()
                    .id(("patch", id as usize))
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .child(
                        div()
                            .relative()
                            .min_w_full()
                            .w(px(LEFT_W + RIGHT_W + 48. + 90.))
                            .p_6()
                            .flex()
                            .items_start()
                            .justify_between()
                            .child(self.wires_layer(&rule, window, cx))
                            .child(left)
                            .child(right),
                    ),
            )
            .children(file)
            .into_any_element()
    }

    fn map_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let this = cx.entity().downgrade();
        let on_rule = {
            let this = this.clone();
            Rc::new(move |id: u16, window: &mut Window, cx: &mut App| {
                this.update(cx, |this, cx| this.select(id, window, cx)).ok();
            })
        };
        let on_message = Rc::new(
            move |channel: u32, message: &str, _: &mut Window, cx: &mut App| {
                let show = ShowMessage(channel, message.to_string());
                this.update(cx, |_, cx| cx.emit(show)).ok();
            },
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .h(px(48.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Everything that reacts"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(p.dim)
                            .child("Click a rule to edit it, a message to see its traffic. Dashed: stops it."),
                    ),
            )
            .child(
                div()
                    .id("map")
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .child(map::view(self.bench.read(cx), on_rule, on_message, cx)),
            )
            .into_any_element()
    }
}

// ---- edits ---------------------------------------------------------------------

/// Start a rule on a value, or on a message arriving; what it watched stays
/// useful either way.
fn start_on(rule: &mut Rule, value: bool) {
    if value {
        rule.on.clear();
        if rule.conditions().next().is_none() {
            rule.all.push(Condition {
                value: 1.0,
                ..Default::default()
            });
        }
        return;
    }
    if !rule.on.is_empty() {
        return;
    }
    // Conditions not filled in yet were only there to start it.
    for list in [&mut rule.all, &mut rule.any] {
        list.retain(|c| !c.signal.is_empty());
    }
    let watched = rule.conditions().find(|c| c.source == Source::Rx);
    rule.on = vec![MessageRef {
        channel: watched.map_or(String::new(), |c| c.channel.clone()),
        message: watched.map_or(String::new(), |c| c.message.clone()),
    }];
}

/// Also start on this message. All of a network makes its others redundant.
fn listen(rule: &mut Rule, m: MessageRef) {
    rule.on
        .retain(|o| !o.message.is_empty() && (m.message != EVERY || o.channel != m.channel));
    if !rule.on.contains(&m) {
        rule.on.push(m);
    }
}

/// Copy a signal into another, sending its message if the rule does not yet.
fn copy_to(rule: &mut Rule, from: &SignalRef, (m, signal): SignalRef) {
    let takes = |a: &Act| {
        matches!(a.what, Do::Send | Do::Cyclic(_) | Do::Set)
            && (a.message.is_empty() || (a.channel == m.channel && a.message == m.message))
    };
    let at = rule.then.iter().position(takes).unwrap_or_else(|| {
        rule.then.push(Act::new(Do::Send, "", ""));
        rule.then.len() - 1
    });
    let act = &mut rule.then[at];
    (act.channel, act.message) = (m.channel, m.message);
    act.set.retain(|(s, _)| *s != signal);
    act.set.push((signal, from_signal(from)));
}

/// ` × 0.1 + 3`, or nothing for a plain copy.
fn math(scale: f64, offset: f64) -> String {
    let mut out = String::new();
    if scale != 1.0 {
        out.push_str(&format!("× {}", toucanet::trim(scale)));
    }
    if offset != 0.0 {
        let sign = if offset < 0.0 { '−' } else { '+' };
        out.push_str(&format!(" {sign} {}", toucanet::trim(offset.abs())));
    }
    out
}

/// `9999`, then `10k`, so it keeps to its slot.
fn short(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{}k", n / 1_000),
        _ => format!("{}M", n / 1_000_000),
    }
}

// ---- small pieces ----------------------------------------------------------------

fn card(cx: &App) -> Div {
    let p = pal(cx);
    div()
        .flex()
        .flex_col()
        .rounded(px(10.))
        .border_1()
        .border_color(p.line2)
        .bg(p.p1)
}

fn head(_: &App) -> Div {
    div().min_h(px(42.)).px_3().flex().items_center().gap_2()
}

fn title(text: &'static str) -> Div {
    div()
        .flex_none()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

/// Something chosen, or an empty place for it.
fn chip(id: impl Into<gpui::ElementId>, blank: bool, cx: &App) -> Stateful<Div> {
    let p = pal(cx);
    div()
        .id(id)
        .min_w_0()
        .h(px(26.))
        .px_2()
        .flex()
        .items_center()
        .gap_1p5()
        .rounded(px(7.))
        .border_1()
        .cursor_pointer()
        .text_size(px(12.5))
        .when(blank, |d| {
            d.border_dashed()
                .border_color(p.accent.opacity(0.6))
                .text_color(p.accent)
                .hover(|d| d.bg(p.accent_soft))
        })
        .when(!blank, |d| {
            d.border_color(p.line).bg(p.p2).hover(|d| d.bg(p.p3))
        })
}

/// `+ or another`: an offer that does not ask for attention.
fn quiet(id: &'static str, text: &'static str, cx: &App) -> Stateful<Div> {
    let p = pal(cx);
    div()
        .id(id)
        .h(px(26.))
        .px_1p5()
        .flex()
        .items_center()
        .gap_1()
        .rounded(px(7.))
        .cursor_pointer()
        .text_size(px(12.5))
        .text_color(p.muted)
        .hover(|d| d.bg(p.p2).text_color(p.text))
        .child(ui::icon(IconName::Plus, 12., p.muted))
        .child(text)
}

fn remove(id: impl Into<SharedString>, why: &'static str) -> Button {
    Button::new(id.into())
        .xsmall()
        .ghost()
        .icon(IconName::X)
        .tooltip(why)
}

/// A live value in a slot of its own, so it can change without moving anything.
fn live(text: Option<String>, unit: &str, mono: &SharedString, cx: &App) -> Div {
    let p = pal(cx);
    div()
        .flex_none()
        .w(px(104.))
        .flex()
        .justify_end()
        .gap_1()
        .text_size(px(12.))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(mono.clone())
                .child(text.unwrap_or_else(|| "—".into())),
        )
        .child(
            div()
                .flex_none()
                .min_w(px(24.))
                .text_color(p.dim)
                .child(unit.to_string()),
        )
}

impl Focusable for RulesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RulesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = if self.map {
            self.map_view(cx)
        } else {
            self.editor(window, cx)
        };
        div()
            .key_context("Rules")
            .on_action(cx.listener(|this, _: &SaveRules, _, cx| this.save(cx)))
            .on_action(cx.listener(|this, _: &DeleteSelected, w, cx| this.delete(w, cx)))
            .on_action(cx.listener(|this, _: &PickClose, window, cx| {
                if this.pop.is_some() {
                    this.close_pop(cx);
                    this.focus.focus(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_mouse_move(cx.listener(Self::on_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_up))
            .size_full()
            .flex()
            .child(self.list(window, cx))
            .child(div().flex_1().min_w_0().h_full().child(main))
            .children(self.pop_view(cx))
            .children(self.picker.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(channel: &str, message: &str) -> MessageRef {
        MessageRef {
            channel: channel.into(),
            message: message.into(),
        }
    }

    #[test]
    fn dropping_a_wire_fills_the_blank_or_the_same_message_first() {
        let mut r = Rule::new("r");
        r.then = vec![Act::new(Do::Stop, "A", "X"), Act::new(Do::Send, "", "")];
        let from = (at("A", "In"), "speed".to_string());
        copy_to(&mut r, &from, (at("B", "Out"), "v".into()));
        copy_to(&mut r, &from, (at("B", "Out"), "w".into()));
        assert_eq!(r.then.len(), 2);
        assert_eq!(r.then[1].set.len(), 2);
        copy_to(&mut r, &from, (at("B", "Other"), "v".into()));
        assert_eq!(r.then.len(), 3);
        assert_eq!(r.then[2].message, "Other");
    }

    #[test]
    fn switching_what_starts_a_rule_keeps_what_it_watched() {
        let mut r = Rule::new("r");
        start_on(&mut r, true);
        assert_eq!(r.all.len(), 1);
        start_on(&mut r, false);
        assert!(r.all.is_empty(), "a blank condition says nothing");
        assert_eq!(r.on, [at("", "")]);
        listen(&mut r, at("A", "M"));
        listen(&mut r, at("A", EVERY));
        listen(&mut r, at("B", "N"));
        assert_eq!(r.on, [at("A", EVERY), at("B", "N")]);

        let mut r = Rule::new("r");
        r.all = vec![Condition {
            channel: "A".into(),
            message: "M".into(),
            signal: "s".into(),
            ..Default::default()
        }];
        start_on(&mut r, false);
        assert_eq!((&*r.on, r.all.len()), (&[at("A", "M")][..], 1));
    }

    #[test]
    fn a_dot_follows_its_wire_from_end_to_end() {
        let (a, b) = (point(px(0.), px(0.)), point(px(200.), px(80.)));
        assert_eq!((along(a, b, 0.), along(a, b, 1.)), (a, b));
        assert_eq!(along(a, b, 0.5), point(px(100.), px(40.)));
    }

    #[test]
    fn counts_keep_to_four_characters() {
        assert_eq!(short(9_999), "9999");
        assert_eq!(short(49_512), "49k");
        assert_eq!(short(12_345_678), "12M");
    }
}
