//! The rules tab: reaction rules edited as a graph.
//!
//! Drag a node by its body, drag the canvas to pan, and drag from a node's
//! right-hand port onto another node to wire them (onto a rule's lower half
//! for ANY, upper half for ALL). Each condition shows the value it watches
//! and lights up while it holds; each rule shows how often it fired. Dashed
//! wires are the chains the engine makes by itself: an action setting a
//! signal we send feeds every `tx:` condition on it.
//!
//! Nothing is written until Save; the file stays plain TOML.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, Focusable, FontWeight, Hsla,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point,
    SharedString, Subscription, Window, canvas, div, point, prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Disableable, IndexPath, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
    switch::Switch,
};
use gpui_kit_assets::IconName;
use toucanet::rules::{Act, Condition, Op, Source};

use crate::bench::{Bench, BenchEvent};
use crate::graph::{ALL_AT, ANY_AT, Edge, Graph, Kind, NODE_W, NodeId, Port};
use crate::theme::{Pal, pal};
use crate::ui;
use crate::{DeleteSelected, SaveRules};

type Names = SelectState<Vec<SharedString>>;
/// A wire in graph coordinates: from, to, colour, dashed.
type Wire = ((f32, f32), (f32, f32), Hsla, bool);

/// How long a rule stays lit after firing.
const FIRED_GLOW: Duration = Duration::from_millis(700);
/// Where the graph sits when opened or tidied.
const HOME: Point<Pixels> = Point {
    x: px(24.),
    y: px(56.),
};
/// The dot grid's pitch.
const GRID: f32 = 24.;

enum Drag {
    Node {
        id: NodeId,
        grab: Point<Pixels>,
    },
    Pan {
        from: Point<Pixels>,
        pan: Point<Pixels>,
    },
    Wire {
        from: NodeId,
        to: Point<Pixels>,
    },
}

/// The editing widgets for the selected node, rebuilt when it changes.
#[derive(Default)]
struct Inspector {
    name: Option<Entity<InputState>>,
    source: Option<Entity<Names>>,
    kind: Option<Entity<Names>>,
    message: Option<Entity<Names>>,
    signal: Option<Entity<Names>>,
    op: Option<Entity<Names>>,
    value: Option<Entity<InputState>>,
    subs: Vec<Subscription>,
}

pub struct RulesView {
    bench: Entity<Bench>,
    focus: FocusHandle,
    graph: Graph,
    /// The graph differs from the file.
    dirty: bool,
    selected: Option<NodeId>,
    pan: Point<Pixels>,
    drag: Option<Drag>,
    /// Where the canvas sits in the window, as last painted.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    inspector: Inspector,
    _subs: Vec<Subscription>,
}

impl RulesView {
    pub fn new(bench: Entity<Bench>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let graph = Graph::from_rules(&bench.read(cx).session.rules.rules);
        let subs = vec![
            cx.observe(&bench, |_, _, cx| cx.notify()),
            cx.subscribe_in(&bench, window, |this, _, ev: &BenchEvent, window, cx| {
                if *ev == BenchEvent::RulesLoaded {
                    if this.dirty {
                        this.status(
                            "rules reloaded from disk; Revert to see them, Save to overwrite",
                            cx,
                        );
                    } else {
                        this.revert(window, cx);
                    }
                }
            }),
        ];
        Self {
            bench,
            focus: cx.focus_handle(),
            graph,
            dirty: false,
            selected: None,
            pan: HOME,
            drag: None,
            bounds: Rc::new(Cell::new(Bounds::default())),
            inspector: Inspector::default(),
            _subs: subs,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    fn status(&self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        self.bench.update(cx, |b, cx| {
            b.session.status = text;
            cx.notify();
        });
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        cx.notify();
    }

    fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.graph = Graph::from_rules(&self.bench.read(cx).session.rules.rules);
        self.dirty = false;
        self.select(None, window, cx);
    }

    fn save(&mut self, _: &SaveRules, _: &mut Window, cx: &mut Context<Self>) {
        let problems = self.graph.problems();
        if let Some(first) = problems.first() {
            self.status(
                format!("not saved: {first} ({} problem(s))", problems.len()),
                cx,
            );
            return;
        }
        let rules = self.graph.to_rules();
        if self.bench.update(cx, |b, cx| b.store_rules(rules, cx)) {
            self.dirty = false;
        }
        cx.notify();
    }

    fn delete(&mut self, _: &DeleteSelected, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selected {
            self.graph.remove(id);
            self.select(None, window, cx);
            self.changed(cx);
        }
    }

    // ---- adding nodes ----------------------------------------------------

    fn first_signal(&self, cx: &App) -> Option<(String, String)> {
        let db = &self.bench.read(cx).session.db;
        db.messages
            .iter()
            .find_map(|m| m.signals.first().map(|s| (m.name.clone(), s.name.clone())))
    }

    fn add(&mut self, kind: Kind, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (x, y) = self.graph.free_spot(column);
        let id = self.graph.add(kind, x, y);
        self.select(Some(id), window, cx);
        self.changed(cx);
    }

    fn add_condition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((message, signal)) = self.first_signal(cx) else {
            return self.status("load a DBC first: conditions name its signals", cx);
        };
        let cond = Condition {
            source: Source::Rx,
            message,
            signal,
            op: Op::Eq,
            value: 0.0,
            seen: None,
        };
        self.add(Kind::Cond(cond), 0, window, cx);
    }

    fn add_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let taken: Vec<String> = self
            .graph
            .nodes
            .iter()
            .filter_map(|n| match &n.kind {
                Kind::Rule { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect();
        let name = (1..)
            .map(|i| format!("rule {i}"))
            .find(|n| !taken.contains(n))
            .expect("unbounded");
        self.add(
            Kind::Rule {
                name,
                enabled: true,
            },
            1,
            window,
            cx,
        );
    }

    fn add_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((message, signal)) = self.first_signal(cx) else {
            return self.status("load a DBC first: actions name its messages", cx);
        };
        let act = Act::Set {
            message,
            signal,
            value: 0.0,
        };
        self.add(Kind::Act(act), 2, window, cx);
    }

    // ---- mouse -----------------------------------------------------------

    /// A window position in graph coordinates.
    fn to_graph(&self, p: Point<Pixels>) -> (f32, f32) {
        let origin = self.bounds.get().origin + self.pan;
        (f32::from(p.x - origin.x), f32::from(p.y - origin.y))
    }

    fn on_canvas_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.drag = Some(Drag::Pan {
            from: ev.position,
            pan: self.pan,
        });
        self.focus.focus(window, cx);
        self.select(None, window, cx);
    }

    fn on_node_down(
        &mut self,
        id: NodeId,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let Some(node) = self.graph.node(id) else {
            return;
        };
        let (gx, gy) = self.to_graph(ev.position);
        self.drag = Some(Drag::Node {
            id,
            grab: point(px(gx - node.x), px(gy - node.y)),
        });
        self.focus.focus(window, cx);
        if self.selected != Some(id) {
            self.select(Some(id), window, cx);
        }
    }

    fn on_port_down(&mut self, id: NodeId, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.drag = Some(Drag::Wire {
            from: id,
            to: ev.position,
        });
        cx.notify();
    }

    fn on_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if ev.pressed_button != Some(MouseButton::Left) {
            if self.drag.take().is_some() {
                cx.notify();
            }
            return;
        }
        let (gx, gy) = self.to_graph(ev.position);
        match &mut self.drag {
            Some(Drag::Node { id, grab }) => {
                let (id, grab) = (*id, *grab);
                if let Some(n) = self.graph.node_mut(id) {
                    n.x = gx - f32::from(grab.x);
                    n.y = gy - f32::from(grab.y);
                }
                self.dirty = true;
            }
            Some(Drag::Pan { from, pan }) => self.pan = *pan + (ev.position - *from),
            Some(Drag::Wire { to, .. }) => *to = ev.position,
            None => return,
        }
        cx.notify();
    }

    /// A wire dropped on a node: rules take it on ALL (upper half) or ANY
    /// (lower half), actions on their only input.
    fn on_node_up(&mut self, id: NodeId, ev: &MouseUpEvent, cx: &mut Context<Self>) {
        let Some(Drag::Wire { from, .. }) = self.drag else {
            return;
        };
        cx.stop_propagation();
        self.drag = None;
        let Some(node) = self.graph.node(id) else {
            return;
        };
        let port = match node.kind {
            Kind::Rule { .. } => {
                let (_, gy) = self.to_graph(ev.position);
                if gy - node.y > node.height() * (ALL_AT + ANY_AT) / 2.0 {
                    Port::Any
                } else {
                    Port::All
                }
            }
            _ => Port::Then,
        };
        match self.graph.connect(from, id, port) {
            Ok(()) => self.changed(cx),
            Err(e) => {
                self.status(e, cx);
                cx.notify();
            }
        }
    }

    fn on_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            cx.notify();
        }
    }

    // ---- the inspector ---------------------------------------------------

    fn select(&mut self, id: Option<NodeId>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = id;
        self.inspector = Inspector::default();
        let Some(node) = id.and_then(|id| self.graph.node(id)).cloned() else {
            cx.notify();
            return;
        };
        let names = self.message_names(cx);
        let mut ins = Inspector::default();
        match &node.kind {
            Kind::Rule { name, .. } => {
                let input = cx.new(|cx| InputState::new(window, cx).default_value(name.clone()));
                ins.subs.push(
                    cx.subscribe(&input, move |this, input, ev: &InputEvent, cx| {
                        if matches!(ev, InputEvent::Change) {
                            let text = input.read(cx).value().to_string();
                            if let Some(Kind::Rule { name, .. }) =
                                this.graph.node_mut(node.id).map(|n| &mut n.kind)
                            {
                                *name = text;
                            }
                            this.changed(cx);
                        }
                    }),
                );
                ins.name = Some(input);
            }
            Kind::Cond(c) => {
                let sources: Vec<SharedString> =
                    vec!["received (rx)".into(), "we send (tx)".into()];
                let at = usize::from(c.source == Source::Tx);
                let source =
                    cx.new(|cx| SelectState::new(sources, Some(IndexPath::new(at)), window, cx));
                ins.subs.push(cx.subscribe(
                    &source,
                    |this, s, ev: &SelectEvent<Vec<SharedString>>, cx| {
                        if matches!(ev, SelectEvent::Confirm(_)) {
                            let tx = s.read(cx).selected_index(cx).is_some_and(|i| i.row == 1);
                            this.edit_cond(cx, |c| {
                                c.source = if tx { Source::Tx } else { Source::Rx }
                            });
                        }
                    },
                ));
                ins.source = Some(source);
                let ops: Vec<SharedString> = Op::ALL
                    .iter()
                    .map(|o| SharedString::from(o.symbol()))
                    .collect();
                let at = Op::ALL.iter().position(|o| *o == c.op);
                let op = cx.new(|cx| SelectState::new(ops, at.map(IndexPath::new), window, cx));
                ins.subs.push(cx.subscribe(
                    &op,
                    |this, s, ev: &SelectEvent<Vec<SharedString>>, cx| {
                        if matches!(ev, SelectEvent::Confirm(_))
                            && let Some(i) = s.read(cx).selected_index(cx)
                        {
                            this.edit_cond(cx, |c| c.op = Op::ALL[i.row]);
                        }
                    },
                ));
                ins.op = Some(op);
                self.message_and_signal(&mut ins, names, &c.message, Some(&c.signal), window, cx);
                ins.value = Some(self.number(&mut ins, c.value, window, cx));
            }
            Kind::Act(a) => {
                let kinds: Vec<SharedString> = vec![
                    "set a signal".into(),
                    "send once".into(),
                    "send periodically".into(),
                    "stop periodic send".into(),
                ];
                let (at, message, signal, value) = match a {
                    Act::Set {
                        message,
                        signal,
                        value,
                    } => (0, message, Some(signal.as_str()), *value),
                    Act::Send { message } => (1, message, None, 0.0),
                    Act::Cyclic { message, period_ms } => (2, message, None, *period_ms),
                    Act::Stop { message } => (3, message, None, 0.0),
                };
                let kind =
                    cx.new(|cx| SelectState::new(kinds, Some(IndexPath::new(at)), window, cx));
                ins.subs.push(cx.subscribe_in(
                    &kind,
                    window,
                    move |this, s, ev: &SelectEvent<Vec<SharedString>>, window, cx| {
                        if matches!(ev, SelectEvent::Confirm(_))
                            && let Some(i) = s.read(cx).selected_index(cx)
                        {
                            this.change_act_kind(node.id, i.row, window, cx);
                        }
                    },
                ));
                ins.kind = Some(kind);
                self.message_and_signal(&mut ins, names, message, signal, window, cx);
                if matches!(a, Act::Set { .. } | Act::Cyclic { .. }) {
                    ins.value = Some(self.number(&mut ins, value, window, cx));
                }
            }
        }
        self.inspector = ins;
        cx.notify();
    }

    /// Message picker, and the signal picker that follows it.
    fn message_and_signal(
        &mut self,
        ins: &mut Inspector,
        names: Vec<SharedString>,
        message: &str,
        signal: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = names.iter().position(|n| n.as_ref() == message);
        let msg = cx
            .new(|cx| SelectState::new(names, at.map(IndexPath::new), window, cx).searchable(true));
        ins.subs.push(cx.subscribe_in(
            &msg,
            window,
            |this, _, ev: &SelectEvent<Vec<SharedString>>, window, cx| {
                if let SelectEvent::Confirm(Some(name)) = ev {
                    let name = name.to_string();
                    let first = this
                        .bench
                        .read(cx)
                        .session
                        .message(&name)
                        .and_then(|m| m.signals.first())
                        .map(|s| s.name.clone())
                        .unwrap_or_default();
                    this.edit_node(cx, |kind| match kind {
                        Kind::Cond(c) => {
                            c.message = name.clone();
                            c.signal = first.clone();
                        }
                        Kind::Act(Act::Set {
                            message, signal, ..
                        }) => {
                            *message = name.clone();
                            *signal = first.clone();
                        }
                        Kind::Act(
                            Act::Send { message }
                            | Act::Cyclic { message, .. }
                            | Act::Stop { message },
                        ) => *message = name.clone(),
                        Kind::Rule { .. } => {}
                    });
                    // Rebuild so the signal picker lists the new message's signals.
                    let id = this.selected;
                    this.select(id, window, cx);
                }
            },
        ));
        ins.message = Some(msg);
        let Some(signal) = signal else {
            return;
        };
        let signals = self.signal_names(message, cx);
        let at = signals.iter().position(|n| n.as_ref() == signal);
        let sig = cx.new(|cx| {
            SelectState::new(signals, at.map(IndexPath::new), window, cx).searchable(true)
        });
        ins.subs.push(
            cx.subscribe(&sig, |this, _, ev: &SelectEvent<Vec<SharedString>>, cx| {
                if let SelectEvent::Confirm(Some(name)) = ev {
                    let name = name.to_string();
                    this.edit_node(cx, |kind| match kind {
                        Kind::Cond(c) => c.signal = name.clone(),
                        Kind::Act(Act::Set { signal, .. }) => *signal = name.clone(),
                        _ => {}
                    });
                }
            }),
        );
        ins.signal = Some(sig);
    }

    /// A number input that writes the node's value (or period) on change.
    fn number(
        &mut self,
        ins: &mut Inspector,
        value: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(toucanet::trim(value)));
        ins.subs
            .push(cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                let Ok(v) = input.read(cx).value().trim().parse::<f64>() else {
                    return;
                };
                this.edit_node(cx, |kind| match kind {
                    Kind::Cond(c) => c.value = v,
                    Kind::Act(Act::Set { value, .. }) => *value = v,
                    Kind::Act(Act::Cyclic { period_ms, .. }) => *period_ms = v.max(1.0),
                    _ => {}
                });
            }));
        input
    }

    fn edit_node(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Kind)) {
        if let Some(node) = self.selected.and_then(|id| self.graph.node_mut(id)) {
            f(&mut node.kind);
            self.changed(cx);
        }
    }

    fn edit_cond(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Condition)) {
        self.edit_node(cx, |kind| {
            if let Kind::Cond(c) = kind {
                f(c);
            }
        });
    }

    fn change_act_kind(
        &mut self,
        id: NodeId,
        kind: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first = self.first_signal(cx);
        let Some(node) = self.graph.node_mut(id) else {
            return;
        };
        let Kind::Act(old) = &node.kind else {
            return;
        };
        let message = match old {
            Act::Set { message, .. }
            | Act::Send { message }
            | Act::Cyclic { message, .. }
            | Act::Stop { message } => message.clone(),
        };
        node.kind = Kind::Act(match kind {
            0 => Act::Set {
                signal: self
                    .bench
                    .read(cx)
                    .session
                    .message(&message)
                    .and_then(|m| m.signals.first())
                    .map(|s| s.name.clone())
                    .or(first.map(|f| f.1))
                    .unwrap_or_default(),
                message,
                value: 0.0,
            },
            1 => Act::Send { message },
            2 => Act::Cyclic {
                message,
                period_ms: 100.0,
            },
            _ => Act::Stop { message },
        });
        self.changed(cx);
        self.select(Some(id), window, cx);
    }

    fn message_names(&self, cx: &App) -> Vec<SharedString> {
        self.bench
            .read(cx)
            .session
            .db
            .messages
            .iter()
            .map(|m| SharedString::from(m.name.clone()))
            .collect()
    }

    fn signal_names(&self, message: &str, cx: &App) -> Vec<SharedString> {
        self.bench
            .read(cx)
            .session
            .message(message)
            .map(|m| {
                m.signals
                    .iter()
                    .map(|s| SharedString::from(s.name.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn inspector(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let body = match self.selected.and_then(|id| self.graph.node(id)).cloned() {
            None => self.rule_list(&p, cx),
            Some(node) => self.node_form(node, &p, cx),
        };
        div()
            .flex_none()
            .w(ui::inspector_w(window))
            .h_full()
            .flex()
            .flex_col()
            .bg(p.p1)
            .border_l_1()
            .border_color(p.line)
            .child(body)
    }

    /// With nothing selected: every rule, its state, and how the graph reads.
    fn rule_list(&self, p: &Pal, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.bench.read(cx).session;
        let rules: Vec<_> = s
            .rules
            .rules
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let recent = r
                    .last_fired
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                let led = if !r.enabled {
                    p.dim
                } else if recent {
                    p.green
                } else {
                    p.accent
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .py_2()
                    .border_b_1()
                    .border_color(p.line)
                    .child(ui::dot(led))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .when(!r.enabled, |d| d.line_through().text_color(p.dim))
                                    .child(r.name.clone()),
                            )
                            .child(div().text_xs().text_color(p.dim).child(format!(
                                "fired {}× · {}",
                                r.fired,
                                ui::ago(r.last_fired)
                            ))),
                    )
                    .child(
                        Switch::new(("rule-on", i))
                            .small()
                            .checked(r.enabled)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.bench.update(cx, |b, cx| {
                                    b.session.toggle_rule(i);
                                    cx.notify();
                                })
                            })),
                    )
            })
            .collect();
        let empty = rules.is_empty();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(ui::insp_head(
                "Rules",
                None,
                s.rules
                    .path
                    .as_ref()
                    .map(|_| s.rules.label())
                    .unwrap_or_else(|| "not saved to a file yet".into()),
                cx,
            ))
            .child(
                div()
                    .id("rule-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .pb_4()
                    .flex()
                    .flex_col()
                    .children(rules)
                    .when(empty, |d| {
                        d.child(
                            div()
                                .py_3()
                                .text_sm()
                                .text_color(p.muted)
                                .child("No rules yet. Add a condition, a rule and an action above."),
                        )
                    })
                    .child(
                        div()
                            .pt_4()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .text_xs()
                            .line_height(px(17.))
                            .text_color(p.dim)
                            .child("Drag from a node's right-hand dot onto another to wire them. On a rule, the upper input is ALL (every condition holds), the lower is ANY.")
                            .child("Dashed wires are chains the engine makes itself: an action setting a signal we send feeds every condition on that sent signal.")
                            .child("Select a node to edit it. ⌫ deletes it, ⌘S saves."),
                    ),
            )
            .into_any_element()
    }

    fn node_form(&self, node: crate::graph::Node, p: &Pal, cx: &mut Context<Self>) -> AnyElement {
        let ins = &self.inspector;
        let mut form = div().flex().flex_col().gap_3();
        if let Some(name) = &ins.name {
            form = form.child(ui::field("Name", Input::new(name).small(), cx));
        }
        if let Kind::Rule { enabled, .. } = node.kind {
            let id = node.id;
            form = form.child(
                Switch::new("enabled")
                    .small()
                    .label("Enabled")
                    .checked(enabled)
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        let on = *on;
                        if let Some(Kind::Rule { enabled, .. }) =
                            this.graph.node_mut(id).map(|n| &mut n.kind)
                        {
                            *enabled = on;
                        }
                        this.changed(cx);
                    })),
            );
        }
        if let Some(kind) = &ins.kind {
            form = form.child(ui::field("Does", Select::new(kind).small(), cx));
        }
        if let Some(source) = &ins.source {
            form = form.child(ui::field(
                "Watches a signal",
                Select::new(source).small(),
                cx,
            ));
        }
        if let Some(m) = &ins.message {
            form = form.child(ui::field("Message", Select::new(m).small(), cx));
        }
        if let Some(s) = &ins.signal {
            form = form.child(ui::field("Signal", Select::new(s).small(), cx));
        }
        if let Some(op) = &ins.op {
            form = form.child(ui::field("Test", Select::new(op).small(), cx));
        }
        if let Some(v) = &ins.value {
            let label = match &node.kind {
                Kind::Act(Act::Cyclic { .. }) => "Period (ms)",
                _ => "Value",
            };
            form = form.child(ui::field(label, Input::new(v).small(), cx));
        }
        let (title, tag) = match &node.kind {
            Kind::Rule { .. } => ("Rule", "connects conditions to actions"),
            Kind::Cond(_) => ("Condition", "tested on every frame"),
            Kind::Act(_) => ("Action", "runs when its rule fires"),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(ui::insp_head(
                title,
                None,
                if self.dirty {
                    format!("{tag} · unsaved")
                } else {
                    tag.to_string()
                },
                cx,
            ))
            .child(
                div()
                    .id("node-form")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_5()
                    .child(form)
                    .child(self.wires(node.id, p, cx))
                    .child(
                        Button::new("delete-node")
                            .small()
                            .ghost()
                            .text_color(p.red)
                            .icon(IconName::Delete)
                            .label("Delete node")
                            .tooltip("⌫")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.delete(&DeleteSelected, window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    /// The wires touching a node, each removable, and ALL/ANY switchable.
    fn wires(&self, id: NodeId, p: &Pal, cx: &mut Context<Self>) -> impl IntoElement {
        let edges: Vec<Edge> = self
            .graph
            .edges
            .iter()
            .filter(|e| e.from == id || e.to == id)
            .copied()
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(ui::section(
                if edges.is_empty() {
                    "Not wired"
                } else {
                    "Wired to"
                },
                cx,
            ))
            .children(edges.into_iter().enumerate().map(|(i, e)| {
                let other = if e.from == id { e.to } else { e.from };
                let label = self.graph.node(other).map(title).unwrap_or_default();
                let (port, color) = match e.port {
                    Port::All => ("ALL", p.accent),
                    Port::Any => ("ANY", p.amber),
                    Port::Then => ("THEN", p.green),
                };
                let flip = matches!(e.port, Port::All | Port::Any);
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(
                        Button::new(("port", i))
                            .xsmall()
                            .ghost()
                            .text_color(color)
                            .label(port)
                            .when(flip, |b| b.tooltip("Switch between ALL and ANY"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if flip {
                                    let to = if e.port == Port::All {
                                        Port::Any
                                    } else {
                                        Port::All
                                    };
                                    let _ = this.graph.connect(e.from, e.to, to);
                                    this.changed(cx);
                                }
                            })),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(
                        Button::new(("unwire", i))
                            .xsmall()
                            .ghost()
                            .icon(IconName::X)
                            .tooltip("Remove this wire")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.graph.disconnect(e);
                                this.changed(cx);
                            })),
                    )
            }))
    }

    // ---- drawing ---------------------------------------------------------

    fn node_view(&self, id: NodeId, p: &Pal, cx: &mut Context<Self>) -> Option<AnyElement> {
        let node = self.graph.node(id)?.clone();
        let mono = cx.theme().mono_font_family.clone();
        let session = &self.bench.read(cx).session;
        let selected = self.selected == Some(id);
        let tag = |text: &str, color: Hsla| {
            div()
                .flex_none()
                .px_1p5()
                .py(px(1.))
                .rounded(px(4.))
                .bg(color.opacity(0.14))
                .text_color(color)
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text.to_string())
        };
        let x = self.pan.x + px(node.x);
        let y = self.pan.y + px(node.y);
        let h = node.height();
        let mut glow = None;
        let mut lit = false;
        let (accent, body): (Hsla, AnyElement) = match &node.kind {
            Kind::Cond(c) => {
                let now = c.reading(&session.rx, &session.values);
                lit = now.and_then(|v| c.compare(v)).unwrap_or(false);
                let test = if c.op == Op::Changed {
                    "changes".to_string()
                } else {
                    format!("{} {}", c.op.symbol(), toucanet::trim(c.value))
                };
                (
                    p.accent,
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(tag(
                                    if c.source == Source::Tx {
                                        "SENT"
                                    } else {
                                        "RECEIVED"
                                    },
                                    if c.source == Source::Tx {
                                        p.green
                                    } else {
                                        p.accent
                                    },
                                ))
                                .child(
                                    div().min_w_0().truncate().text_size(px(12.5)).child(
                                        gpui::StyledText::new(format!(
                                            "{}.{}",
                                            c.message, c.signal
                                        ))
                                        .with_highlights(
                                            [(
                                                c.message.len() + 1
                                                    ..c.message.len() + 1 + c.signal.len(),
                                                gpui::HighlightStyle {
                                                    font_weight: Some(FontWeight::SEMIBOLD),
                                                    ..Default::default()
                                                },
                                            )],
                                        ),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .font_family(mono.clone())
                                .text_size(px(11.5))
                                .child(div().text_color(p.text).child(test))
                                .child(div().text_color(if lit { p.accent } else { p.dim }).child(
                                    format!(
                                        "now {}",
                                        now.map(toucanet::trim).unwrap_or_else(|| "—".into())
                                    ),
                                )),
                        )
                        .into_any_element(),
                )
            }
            Kind::Rule { name, enabled } => {
                let live = session.rules.rules.iter().find(|r| &r.name == name);
                let fired = live.map_or(0, |r| r.fired);
                let last = live.and_then(|r| r.last_fired);
                if last.is_some_and(|t| t.elapsed() < FIRED_GLOW) {
                    glow = Some(p.green);
                }
                let enabled = *enabled;
                (
                    p.text,
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .pl_10()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .when(!enabled, |d| d.line_through().text_color(p.dim))
                                .child(name.clone()),
                        )
                        .child(div().text_xs().text_color(p.dim).child(if enabled {
                            format!("fired {fired}× · {}", ui::ago(last))
                        } else {
                            "off".to_string()
                        }))
                        .into_any_element(),
                )
            }
            Kind::Act(a) => {
                let (label, message, detail) = match a {
                    Act::Set {
                        message,
                        signal,
                        value,
                    } => (
                        "SET",
                        message,
                        format!("{signal} ← {}", toucanet::trim(*value)),
                    ),
                    Act::Send { message } => ("SEND", message, "once".to_string()),
                    Act::Cyclic { message, period_ms } => (
                        "REPEAT",
                        message,
                        format!("every {} ms", toucanet::trim(*period_ms)),
                    ),
                    Act::Stop { message } => ("STOP", message, "stop repeating".to_string()),
                };
                (
                    p.green,
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(tag(label, p.green))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .child(message.clone()),
                                ),
                        )
                        .child(
                            div()
                                .font_family(mono.clone())
                                .text_size(px(11.5))
                                .text_color(p.muted)
                                .truncate()
                                .child(detail),
                        )
                        .into_any_element(),
                )
            }
        };
        let is_rule = matches!(node.kind, Kind::Rule { .. });
        let has_out = node.out_port().is_some();
        let port = |color: Hsla| {
            div()
                .size(px(12.))
                .rounded_full()
                .border_2()
                .border_color(color)
                .bg(p.bg)
        };
        let port_label = |text: &'static str, at: f32, color: Hsla| {
            div()
                .absolute()
                .left(px(12.))
                .top(px(h * at - 7.))
                .text_size(px(9.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(text)
        };
        Some(
            div()
                .id(("node", id as usize))
                .absolute()
                .left(x)
                .top(y)
                .w(px(NODE_W))
                .h(px(h))
                .rounded(px(10.))
                .border_1()
                .border_color(match (selected, glow) {
                    (true, _) => p.accent,
                    (false, Some(g)) => g,
                    _ => p.line2,
                })
                .bg(if is_rule { p.p2 } else { p.p1 })
                .when_some(glow, |d, g| {
                    d.shadow(vec![gpui::BoxShadow {
                        color: g.opacity(0.35),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(16.),
                        spread_radius: px(1.),
                        inset: false,
                    }])
                })
                .when(glow.is_none(), |d| d.shadow_md())
                .cursor_grab()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        this.on_node_down(id, ev, window, cx)
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseUpEvent, _, cx| this.on_node_up(id, ev, cx)),
                )
                .when(lit, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(px(3.))
                            .rounded_l(px(10.))
                            .bg(accent),
                    )
                })
                .child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .px_3p5()
                        .child(body),
                )
                .when(is_rule, |d| {
                    d.child(port_label("ALL", ALL_AT, p.accent))
                        .child(port_label("ANY", ANY_AT, p.amber))
                        .child(
                            div()
                                .absolute()
                                .left(px(-6.))
                                .top(px(h * ALL_AT - 6.))
                                .child(port(p.accent)),
                        )
                        .child(
                            div()
                                .absolute()
                                .left(px(-6.))
                                .top(px(h * ANY_AT - 6.))
                                .child(port(p.amber)),
                        )
                })
                .when(matches!(node.kind, Kind::Act(_)), |d| {
                    d.child(
                        div()
                            .absolute()
                            .left(px(-6.))
                            .top(px(h / 2.0 - 6.))
                            .child(port(p.green)),
                    )
                })
                .when(has_out, |d| {
                    let color = if is_rule { p.green } else { p.accent };
                    d.child(
                        div()
                            .id(("out", id as usize))
                            .absolute()
                            .right(px(-8.))
                            .top(px(h / 2.0 - 8.))
                            .size(px(16.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_crosshair()
                            .child(div().size(px(10.)).rounded_full().bg(color))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    this.on_port_down(id, ev, cx)
                                }),
                            ),
                    )
                })
                .into_any_element(),
        )
    }

    fn canvas_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let mut wires: Vec<Wire> = Vec::new();
        for e in &self.graph.edges {
            let (Some(a), Some(b)) = (self.graph.node(e.from), self.graph.node(e.to)) else {
                continue;
            };
            let (Some(p0), Some(p1)) = (a.out_port(), b.in_port(e.port)) else {
                continue;
            };
            let color = match e.port {
                Port::All => p.accent,
                Port::Any => p.amber,
                Port::Then => p.green,
            };
            wires.push((p0, p1, color, false));
        }
        for (act, cond) in self.graph.chains() {
            let (Some(a), Some(c)) = (self.graph.node(act), self.graph.node(cond)) else {
                continue;
            };
            // Chains run back from the action column to the condition column,
            // so they leave and enter vertically instead of looping round.
            let (p0, p1) = if c.y > a.y {
                (
                    (a.x + NODE_W / 2.0, a.y + a.height()),
                    (c.x + NODE_W / 2.0, c.y),
                )
            } else {
                (
                    (a.x + NODE_W / 2.0, a.y),
                    (c.x + NODE_W / 2.0, c.y + c.height()),
                )
            };
            wires.push((p0, p1, p.muted.opacity(0.7), true));
        }
        let pending = match &self.drag {
            Some(Drag::Wire { from, to }) => self
                .graph
                .node(*from)
                .and_then(|n| n.out_port())
                .map(|p| (p, *to)),
            _ => None,
        };
        let pan = self.pan;
        let bounds_cell = self.bounds.clone();
        let accent = p.accent;
        let dots: Hsla = gpui::rgba(0xffffff14).into();
        let ids: Vec<NodeId> = self.graph.nodes.iter().map(|n| n.id).collect();
        let nodes: Vec<AnyElement> = ids
            .into_iter()
            .filter_map(|id| self.node_view(id, &p, cx))
            .collect();
        let empty = nodes.is_empty();
        div()
            .id("graph")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(p.bg)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.on_canvas_down(ev, window, cx)
                }),
            )
            .on_mouse_move(cx.listener(Self::on_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_up))
            .child(
                canvas(
                    move |bounds, _, _| bounds_cell.set(bounds),
                    move |bounds: Bounds<Pixels>, (), window, _| {
                        let origin = bounds.origin + pan;
                        // A dot grid, so panning reads as movement.
                        let ox = f32::from(pan.x).rem_euclid(GRID);
                        let oy = f32::from(pan.y).rem_euclid(GRID);
                        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                        let mut gy = oy;
                        while gy < h {
                            let mut gx = ox;
                            while gx < w {
                                window.paint_quad(gpui::fill(
                                    Bounds::new(
                                        bounds.origin + point(px(gx), px(gy)),
                                        gpui::size(px(1.5), px(1.5)),
                                    ),
                                    dots,
                                ));
                                gx += GRID;
                            }
                            gy += GRID;
                        }
                        let at = |(x, y): (f32, f32)| origin + point(px(x), px(y));
                        let curve = |from: Point<Pixels>,
                                     to: Point<Pixels>,
                                     color: Hsla,
                                     dashed: bool,
                                     window: &mut Window| {
                            let mut path = PathBuilder::stroke(px(if dashed { 1.2 } else { 1.8 }));
                            // Wires go left to right; dashed chains go up or down.
                            let bend = if dashed {
                                let dy = f32::from(to.y - from.y);
                                point(px(0.), px(dy.signum() * (dy.abs() / 2.0).max(40.0)))
                            } else {
                                point(px((f32::from(to.x - from.x).abs() / 2.0).max(40.0)), px(0.))
                            };
                            if dashed {
                                path = path.dash_array(&[px(5.), px(4.)]);
                            }
                            path.move_to(from);
                            path.cubic_bezier_to(to, from + bend, to - bend);
                            if let Ok(path) = path.build() {
                                window.paint_path(path, color);
                            }
                        };
                        for (p0, p1, color, dashed) in &wires {
                            curve(at(*p0), at(*p1), *color, *dashed, window);
                        }
                        if let Some((p0, to)) = pending {
                            curve(at(p0), to, accent, false, window);
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .children(nodes)
            .when(empty, |d| {
                d.child(ui::empty(
                    Some(IconName::Workflow),
                    "No rules yet. Add a condition, a rule and an action, then wire them.",
                    cx,
                ))
            })
    }
}

/// One line naming a node, for the wire list.
fn title(node: &crate::graph::Node) -> String {
    match &node.kind {
        Kind::Rule { name, .. } => format!("rule {name}"),
        Kind::Cond(c) => c.describe(),
        Kind::Act(a) => a.describe(),
    }
}

impl Focusable for RulesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RulesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let has_db = !self.bench.read(cx).session.db.messages.is_empty();
        let problems = self.graph.problems();
        let (note, note_color) = match problems.first() {
            Some(first) => (format!("⚠ {} to fix: {first}", problems.len()), p.amber),
            None if self.dirty => ("Unsaved changes".to_string(), p.muted),
            None => ("Saved".to_string(), p.dim),
        };
        let toolbar = div()
            .flex_none()
            .h(px(48.))
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .border_b_1()
            .border_color(p.line)
            .child(
                Button::new("add-cond")
                    .small()
                    .outline()
                    .icon(IconName::Plus)
                    .disabled(!has_db)
                    .label("Condition")
                    .on_click(cx.listener(|this, _, w, cx| this.add_condition(w, cx))),
            )
            .child(
                Button::new("add-rule")
                    .small()
                    .outline()
                    .icon(IconName::Plus)
                    .label("Rule")
                    .on_click(cx.listener(|this, _, w, cx| this.add_rule(w, cx))),
            )
            .child(
                Button::new("add-act")
                    .small()
                    .outline()
                    .icon(IconName::Plus)
                    .disabled(!has_db)
                    .label("Action")
                    .on_click(cx.listener(|this, _, w, cx| this.add_action(w, cx))),
            )
            .child(
                Button::new("tidy")
                    .small()
                    .ghost()
                    .label("Tidy up")
                    .tooltip("Lay the graph out again: conditions, rules, actions")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.graph.layout();
                        this.pan = HOME;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_right()
                    .text_color(note_color)
                    .child(note),
            )
            .child(
                Button::new("revert")
                    .small()
                    .ghost()
                    .disabled(!self.dirty)
                    .label("Revert")
                    .on_click(cx.listener(|this, _, w, cx| this.revert(w, cx))),
            )
            .child(
                Button::new("save")
                    .small()
                    .primary()
                    .disabled(!self.dirty)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child("Save")
                            .child(ui::kbd("⌘S", cx).text_color(gpui::rgba(0xffffffb3))),
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.save(&SaveRules, w, cx))),
            );
        div()
            .key_context("Rules")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::delete))
            .size_full()
            .flex()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(toolbar)
                    .child(div().flex_1().min_h_0().child(self.canvas_view(cx))),
            )
            .child(self.inspector(window, cx))
    }
}
