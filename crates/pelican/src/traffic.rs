//! Traffic: one table of everything on every channel, what we receive, what we
//! send and what rules send for us, and an inspector for the selected row. Received messages show their
//! signals, timing and raw bytes; messages we send show an editor.
//!
//! The table has no raw-data column: a DBC message reads as its decoded
//! signals, and its bytes are in the inspector. Ids the DBC does not know show
//! their bytes in place of the decoded text. Long rows scroll sideways, with
//! the header following.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, HighlightStyle, Hsla, ListHorizontalSizingBehavior, PathBuilder, Pixels,
    SharedString, StyledText, Subscription, UniformListScrollHandle, Window, canvas, div, point,
    prelude::*, px, uniform_list,
};
use gpui_component::{
    ActiveTheme, Disableable, IndexPath, Selectable, Sizable,
    button::{Button, ButtonVariants},
    input::{Escape, Input, InputEvent, InputState},
    scroll::Scrollbar,
    select::{Select, SelectEvent, SelectState},
    slider::{Slider, SliderEvent, SliderState},
    switch::Switch,
    tab::{Tab, TabBar},
};
use gpui_kit_assets::IconName;
use toucanet::canid;
use toucanet::dbc::{MessageDef, SignalDef, mux};
use toucanet::rules::{Act, Condition, Do, MessageRef, Op, Rule};
use toucanet::rx_table::RxRow;
use toucanet::session::Link;

use crate::bench::{Bench, BenchEvent, Channel};
use crate::menu::{Choice, Picker};
use crate::rules::{automap, message_choices};
use crate::theme::{Pal, pal};
use crate::ui;
use crate::{FocusFilter, SelectNext, SelectPrev, TogglePause};

type Choices = SelectState<Vec<SharedString>>;

const ROW_H: f32 = 34.;
const COL_CHANNEL: f32 = 110.;
const COL_DIR: f32 = 44.;
const COL_ID: f32 = 96.;
const COL_NAME: f32 = 200.;
const COL_PERIOD: f32 = 80.;
const COL_COUNT: f32 = 84.;
/// Points kept per sparkline.
const SPARK_LEN: usize = 120;

/// Asks the owner to add a rule and open it.
pub struct NewRule(pub Rule);

/// What a row stands for, stable across frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sel {
    pub channel: u32,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    /// A received id, by its [`canid::key`].
    Rx(u32),
    /// A message we send, by name.
    Tx(String),
    /// An id that rules send as frames come in.
    Rule(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Show {
    All,
    Received,
    Sent,
    ByRules,
}

/// What the list shows, line by line.
#[derive(Clone)]
enum Line {
    /// Over the rows of one network, when grouped.
    Head {
        channel: u32,
        name: SharedString,
        color: Hsla,
        rate: f64,
        rows: usize,
    },
    Row(Row),
}

/// One table row, ready to draw.
#[derive(Clone)]
struct Row {
    sel: Sel,
    channel: SharedString,
    color: Hsla,
    by_rule: bool,
    id: SharedString,
    name: SharedString,
    known: bool,
    period: SharedString,
    count: SharedString,
    text: SharedString,
    marks: Vec<(Range<usize>, HighlightStyle)>,
    stale: bool,
}

impl Row {
    fn tx(&self) -> bool {
        !matches!(self.sel.what, What::Rx(_))
    }

    fn matches(&self, needle: &str) -> bool {
        needle.is_empty()
            || self.name.to_lowercase().contains(needle)
            || self.channel.to_lowercase().contains(needle)
            || self.id.to_lowercase().contains(needle)
            || self.text.to_lowercase().contains(needle)
    }
}

/// One editable signal of the selected message we send.
struct TxSignal {
    name: String,
    unit: String,
    range: (f64, f64),
    kind: TxKind,
}

enum TxKind {
    Switch,
    Choice(Entity<Choices>, Vec<i64>),
    Number {
        input: Entity<InputState>,
        slider: Option<Entity<SliderState>>,
    },
}

/// Recent values of the selected received message, one line per signal.
#[derive(Default)]
struct Sparks {
    sel: Option<Sel>,
    count: u64,
    lines: HashMap<String, VecDeque<f64>>,
}

pub struct TrafficView {
    bench: Entity<Bench>,
    focus: FocusHandle,
    filter: Entity<InputState>,
    show: Show,
    grouped: bool,
    /// While paused, the rows as they were.
    frozen: Option<Vec<Row>>,
    selected: Option<Sel>,
    /// The rows on screen, for the list's item builder.
    lines: Rc<Vec<Line>>,
    scroll: UniformListScrollHandle,
    raw: Entity<InputState>,
    /// Where a raw frame goes.
    raw_on: u32,
    picker: Option<Entity<Picker>>,
    period: Entity<InputState>,
    signals: Vec<TxSignal>,
    /// Which signals `signals` was built for; a multiplexer switch rebuilds.
    shape: (Option<(u32, String)>, Vec<String>),
    sparks: Sparks,
    _subs: Vec<Subscription>,
    _signal_subs: Vec<Subscription>,
}

impl EventEmitter<NewRule> for TrafficView {}

impl TrafficView {
    pub fn new(bench: Entity<Bench>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter by name, id or value"));
        let raw = cx.new(|cx| InputState::new(window, cx).placeholder("7E1 02 10 03"));
        let period = cx.new(|cx| InputState::new(window, cx).default_value("100"));
        let subs = vec![
            cx.subscribe(&filter, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&raw, |this, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    let text = input.read(cx).value().to_string();
                    this.send_raw(&text, cx);
                }
            }),
            cx.subscribe(&period, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.retime(cx);
                }
            }),
            cx.subscribe_in(&bench, window, |this, _, ev: &BenchEvent, window, cx| {
                if *ev == BenchEvent::DbcLoaded {
                    this.selected = None;
                    this.frozen = None;
                    this.picker = None;
                    this.sync_editor(window, cx);
                }
            }),
            cx.observe_in(&bench, window, |this, _, window, cx| {
                this.sync_editor(window, cx);
                this.sample_sparks(cx);
                cx.notify();
            }),
        ];
        Self {
            bench,
            focus: cx.focus_handle(),
            filter,
            show: Show::All,
            grouped: false,
            frozen: None,
            selected: None,
            lines: Rc::default(),
            scroll: UniformListScrollHandle::new(),
            raw,
            raw_on: 0,
            picker: None,
            period,
            signals: Vec::new(),
            shape: (None, Vec::new()),
            sparks: Sparks::default(),
            _subs: subs,
            _signal_subs: Vec::new(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    /// The message we send that is selected, and its channel.
    pub fn selected_tx(&self) -> Option<(u32, &str)> {
        match &self.selected {
            Some(Sel {
                channel,
                what: What::Tx(name),
            }) => Some((*channel, name)),
            _ => None,
        }
    }

    /// Select a message by DBC name: the one we send if it is on the
    /// transmit list, else the received one.
    pub fn select_name(
        &mut self,
        channel: u32,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let what = self.bench.update(cx, |b, _| {
            if !b.shows(channel) {
                b.shown.clear();
            }
            let c = b.channel(channel)?;
            if c.transmit().iter().any(|n| n == name) {
                Some(What::Tx(name.to_string()))
            } else {
                Some(What::Rx(canid::key(c.session.message(name)?.id)))
            }
        });
        if let Some(what) = what {
            self.select(Sel { channel, what }, window, cx);
        }
    }

    fn line_of(&self, sel: Option<&Sel>) -> Option<usize> {
        let sel = sel?;
        self.lines
            .iter()
            .position(|l| matches!(l, Line::Row(r) if r.sel == *sel))
    }

    fn select(&mut self, sel: Sel, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(sel);
        if let Some(ix) = self.line_of(self.selected.as_ref()) {
            self.scroll
                .scroll_to_item(ix, gpui::ScrollStrategy::Nearest);
        }
        self.sync_editor(window, cx);
        cx.notify();
    }

    fn step(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let rows: Vec<&Sel> = self
            .lines
            .iter()
            .filter_map(|l| match l {
                Line::Row(r) => Some(&r.sel),
                Line::Head { .. } => None,
            })
            .collect();
        if rows.is_empty() {
            return;
        }
        let at = rows.iter().position(|r| Some(*r) == self.selected.as_ref());
        let next = match at {
            None => 0,
            Some(i) => (i as isize + by).clamp(0, rows.len() as isize - 1) as usize,
        };
        let sel = rows[next].clone();
        self.select(sel, window, cx);
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        self.frozen = match self.frozen {
            Some(_) => None,
            None => Some(self.build_rows(cx)),
        };
        cx.notify();
    }

    /// Do something to a channel, then redraw.
    fn on_channel(&self, id: u32, cx: &mut Context<Self>, act: impl FnOnce(&mut Channel)) {
        self.bench.update(cx, |b, cx| {
            b.channel_mut(id).map(act);
            cx.notify();
        });
    }

    pub fn send_selected(&mut self, cx: &mut Context<Self>) {
        if let Some((channel, name)) = self.selected_tx() {
            let name = name.to_string();
            self.on_channel(channel, cx, |c| c.send_once(&name));
        }
    }

    fn raw_channel<'a>(&self, cx: &'a App) -> &'a Channel {
        let b = self.bench.read(cx);
        b.channel(self.raw_on).unwrap_or(&b.channels[0])
    }

    fn send_raw(&mut self, text: &str, cx: &mut Context<Self>) {
        let id = self.raw_channel(cx).id;
        self.on_channel(id, cx, |c| match canid::parse_frame(text) {
            Ok((id, data)) => c.session.send_raw(id, data),
            Err(e) => c.session.status = e,
        });
    }

    fn period_ms(&self, cx: &App) -> Option<f64> {
        self.period
            .read(cx)
            .value()
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|ms| *ms > 0.0)
    }

    fn set_repeat(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some((channel, name)) = self.selected_tx().map(|(c, n)| (c, n.to_string())) else {
            return;
        };
        let period = self.period_ms(cx).and_then(toucanet::rules::period);
        self.on_channel(channel, cx, |c| {
            if !on {
                c.session.stop_cyclic(&name);
            } else if let Some(period) = period {
                c.session.start_cyclic(&name, period);
            } else {
                c.session.status = "the period must be a number of ms above 0".into();
            }
        });
    }

    /// A new period while repeating takes effect at once.
    fn retime(&mut self, cx: &mut Context<Self>) {
        let repeating = self.selected_tx().is_some_and(|(channel, name)| {
            let c = self.bench.read(cx).channel(channel);
            c.is_some_and(|c| c.session.cyclic.contains_key(name))
        });
        if repeating {
            self.set_repeat(true, cx);
        }
    }

    // ---- the editor for a message we send --------------------------------

    fn current_tx(&self, cx: &App) -> Option<MessageDef> {
        let (channel, name) = self.selected_tx()?;
        let c = self.bench.read(cx).channel(channel)?;
        c.session.message(name).cloned()
    }

    /// Rebuild the editor when the selection or the active signals change,
    /// else bring its fields in line with the session (a rule may have set a
    /// value), leaving alone a field being typed in.
    fn sync_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let msg = self.current_tx(cx);
        let channel = self.selected_tx().map(|(c, _)| c);
        let c = channel.and_then(|c| self.bench.read(cx).channel(c));
        let values = msg
            .as_ref()
            .and_then(|m| Some(c?.session.values_of(&m.name)))
            .unwrap_or_default();
        let shape = (
            msg.as_ref().zip(channel).map(|(m, c)| (c, m.name.clone())),
            msg.as_ref()
                .map(|m| {
                    mux::active_signals(m, &values)
                        .iter()
                        .map(|s| s.name.clone())
                        .collect()
                })
                .unwrap_or_default(),
        );
        if shape != self.shape {
            let new_message = shape.0 != self.shape.0;
            self.shape = shape;
            let msg = channel.zip(msg.as_ref());
            self.rebuild_editor(msg, &values, new_message, window, cx);
            return;
        }
        let Some(msg) = msg else {
            return;
        };
        for row in &self.signals {
            let Some(v) = values.get(&row.name).copied() else {
                continue;
            };
            match &row.kind {
                TxKind::Switch => {}
                TxKind::Choice(select, raws) => {
                    let Some(sig) = msg.signals.iter().find(|s| s.name == row.name) else {
                        continue;
                    };
                    let ix = raws.iter().position(|r| *r as f64 == raw_of(sig, v));
                    select.update(cx, |s, cx| {
                        if s.selected_index(cx).map(|i| i.row) != ix {
                            s.set_selected_index(ix.map(IndexPath::new), window, cx);
                        }
                    });
                }
                TxKind::Number { input, slider } => {
                    let text = toucanet::trim(v);
                    let state = input.read(cx);
                    let editing = state.focus_handle(cx).is_focused(window);
                    if !editing && state.value().as_ref() != text {
                        input.update(cx, |s, cx| s.set_value(text, window, cx));
                    }
                    if let Some(slider) = slider
                        && (slider.read(cx).value().start() - v as f32).abs() > f32::EPSILON
                    {
                        slider.update(cx, |s, cx| s.set_value(v as f32, window, cx));
                    }
                }
            }
        }
    }

    fn rebuild_editor(
        &mut self,
        msg: Option<(u32, &MessageDef)>,
        values: &HashMap<String, f64>,
        new_message: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.signals.clear();
        self._signal_subs.clear();
        let Some((channel, msg)) = msg else {
            return;
        };
        if new_message {
            let running = self
                .bench
                .read(cx)
                .channel(channel)
                .and_then(|c| c.session.cyclic.get(&msg.name))
                .map(|c| c.period.as_millis() as u64);
            let ms = running.or(msg.cycle_time_ms.map(u64::from)).unwrap_or(100);
            self.period
                .update(cx, |p, cx| p.set_value(ms.to_string(), window, cx));
        }
        for sig in mux::active_signals(msg, values) {
            let value = values.get(&sig.name).copied().unwrap_or_default();
            let range = mux::effective_range(sig);
            let kind = if sig.len == 1 && sig.choices.is_empty() {
                TxKind::Switch
            } else if !sig.choices.is_empty() {
                self.choice((channel, &msg.name), sig, value, window, cx)
            } else {
                self.number((channel, &msg.name), sig, value, range, window, cx)
            };
            self.signals.push(TxSignal {
                name: sig.name.clone(),
                unit: sig.unit.clone(),
                range,
                kind,
            });
        }
    }

    fn choice(
        &mut self,
        (channel, message): (u32, &str),
        sig: &SignalDef,
        value: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TxKind {
        let raws: Vec<i64> = sig.choices.keys().copied().collect();
        let labels: Vec<SharedString> = sig
            .choices
            .iter()
            .map(|(raw, label)| format!("{label}  ({raw})").into())
            .collect();
        let current = raws.iter().position(|r| *r as f64 == raw_of(sig, value));
        let state = cx.new(|cx| SelectState::new(labels, current.map(IndexPath::new), window, cx));
        let (message, signal, factor, offset) = (
            message.to_string(),
            sig.name.clone(),
            sig.factor,
            sig.offset,
        );
        let keys = raws.clone();
        self._signal_subs.push(cx.subscribe(
            &state,
            move |this, state, ev: &SelectEvent<Vec<SharedString>>, cx| {
                if let SelectEvent::Confirm(Some(_)) = ev
                    && let Some(ix) = state.read(cx).selected_index(cx)
                    && let Some(raw) = keys.get(ix.row)
                {
                    this.commit(
                        channel,
                        &message,
                        &signal,
                        *raw as f64 * factor + offset,
                        cx,
                    );
                }
            },
        ));
        TxKind::Choice(state, raws)
    }

    fn number(
        &mut self,
        (channel, message): (u32, &str),
        sig: &SignalDef,
        value: f64,
        (lo, hi): (f64, f64),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TxKind {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(toucanet::trim(value)));
        let (m, s) = (message.to_string(), sig.name.clone());
        self._signal_subs.push(
            cx.subscribe(&input, move |this, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    let text = input.read(cx).value().trim().to_string();
                    match text.parse::<f64>() {
                        Ok(v) => this.commit(channel, &m, &s, v, cx),
                        Err(_) => this.on_channel(channel, cx, |c| {
                            c.session.status = format!("{text:?} is not a number");
                        }),
                    }
                }
            }),
        );
        // A slider only where the range is finite and small enough to drag.
        let slider = (lo.is_finite() && hi.is_finite() && hi > lo && sig.len <= 32).then(|| {
            let step = sig.factor.abs().max((hi - lo) / 10_000.0) as f32;
            let state = cx.new(|_| {
                SliderState::new()
                    .min(lo as f32)
                    .max(hi as f32)
                    .step(step)
                    .default_value(value as f32)
            });
            let (m, s) = (message.to_string(), sig.name.clone());
            self._signal_subs
                .push(cx.subscribe(&state, move |this, _, ev: &SliderEvent, cx| {
                    let (SliderEvent::Change(v) | SliderEvent::Release(v)) = ev;
                    this.commit(channel, &m, &s, v.start() as f64, cx);
                }));
            state
        });
        TxKind::Number { input, slider }
    }

    /// Set a signal we send, within what it can hold.
    fn commit(
        &mut self,
        channel: u32,
        message: &str,
        signal: &str,
        value: f64,
        cx: &mut Context<Self>,
    ) {
        let Some(sig) = self
            .bench
            .read(cx)
            .channel(channel)
            .and_then(|c| c.session.message(message))
            .and_then(|m| m.signals.iter().find(|s| s.name == signal).cloned())
        else {
            return;
        };
        let (lo, hi) = mux::effective_range(&sig);
        // Land on a value the signal can encode.
        let snapped = (raw_of(&sig, value.clamp(lo, hi)) * sig.factor + sig.offset).clamp(lo, hi);
        self.on_channel(channel, cx, |c| {
            c.session.set_signal(message, signal, snapped);
            if snapped != value {
                c.session.status = format!(
                    "{message}.{signal} set to {} (range {} … {})",
                    toucanet::trim(snapped),
                    toucanet::trim(lo),
                    toucanet::trim(hi)
                );
            }
        });
    }

    // ---- rows ------------------------------------------------------------

    /// Every row, sent first, then received in id order.
    fn build_rows(&self, cx: &App) -> Vec<Row> {
        let p = pal(cx);
        let bench = self.bench.read(cx);
        let now = Instant::now();
        let mut out = Vec::new();
        for c in &bench.channels {
            let s = &c.session;
            for name in c.transmit() {
                let Some(msg) = s.message(&name) else {
                    continue;
                };
                let values = s.values_of(&name);
                let (text, marks) = decoded(msg, &values, &p);
                let cyclic = s.cyclic.get(&name);
                out.push(Row {
                    channel: c.cfg.name.clone().into(),
                    color: c.color(),
                    by_rule: c.repeated_by_rule(&name),
                    id: canid::display(msg.id).into(),
                    known: true,
                    period: cyclic
                        .map(|c| format!("{} ms", c.period.as_millis()))
                        .unwrap_or_else(|| "—".into())
                        .into(),
                    count: ui::thousands(c.sent_count(&name)).into(),
                    text,
                    marks,
                    stale: cyclic.is_none(),
                    name: name.clone().into(),
                    sel: Sel {
                        channel: c.id,
                        what: What::Tx(name),
                    },
                });
            }
            for r in s.by_rules.matching("") {
                out.push(frame_row(r, c, What::Rule(canid::key(r.id)), now, &p));
            }
        }
        for c in &bench.channels {
            for r in c.session.rx.matching("") {
                out.push(frame_row(r, c, What::Rx(canid::key(r.id)), now, &p));
            }
        }
        out
    }

    fn visible(&self, cx: &App) -> Vec<Line> {
        let needle = self.filter.read(cx).value().trim().to_lowercase();
        let bench = self.bench.read(cx);
        let rows = match &self.frozen {
            Some(rows) => rows.clone(),
            None => self.build_rows(cx),
        };
        let mut rows: Vec<Row> = rows
            .into_iter()
            .filter(|r| bench.shows(r.sel.channel))
            .filter(|r| match self.show {
                Show::All => true,
                Show::Received => !r.tx(),
                Show::Sent => r.tx(),
                Show::ByRules => r.by_rule,
            })
            .filter(|r| r.matches(&needle))
            .collect();
        if !self.grouped || !bench.several() {
            return rows.into_iter().map(Line::Row).collect();
        }
        let mut out = Vec::new();
        for c in &bench.channels {
            let (mine, rest): (Vec<_>, Vec<_>) =
                rows.into_iter().partition(|r| r.sel.channel == c.id);
            rows = rest;
            if mine.is_empty() {
                continue;
            }
            out.push(Line::Head {
                channel: c.id,
                name: c.cfg.name.clone().into(),
                color: c.color(),
                rate: c.rates.0 + c.rates.1,
                rows: mine.len(),
            });
            out.extend(mine.into_iter().map(Line::Row));
        }
        out
    }

    /// The heading over a network's rows; a click shows only that one.
    fn head_line(
        &self,
        ix: usize,
        (channel, name, color, rate, rows): (u32, SharedString, Hsla, f64, usize),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = pal(cx);
        div()
            .id(("row", ix))
            .h(px(ROW_H))
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .bg(p.p1)
            .border_b_1()
            .border_color(p.line)
            .cursor_pointer()
            .child(ui::dot(color))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .text_xs()
                    .text_color(p.dim)
                    .child(ui::num(format!("{rate:.0}"), 4))
                    .child(format!(
                        "frames/s · {rows} {}",
                        if rows == 1 { "message" } else { "messages" }
                    )),
            )
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                let several = ev.modifiers().shift;
                this.bench.update(cx, |b, cx| {
                    b.show_net(channel, several);
                    cx.notify();
                });
            }))
            .into_any_element()
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let p = pal(cx);
        let mono = cx.theme().mono_font_family.clone();
        let several = self.bench.read(cx).several();
        let lines = self.lines.clone();
        range
            .filter_map(|ix| {
                let row = match lines.get(ix)? {
                    Line::Row(row) => row,
                    Line::Head {
                        channel,
                        name,
                        color,
                        rate,
                        rows,
                    } => {
                        let head = (*channel, name.clone(), *color, *rate, *rows);
                        return Some(self.head_line(ix, head, cx));
                    }
                };
                let selected = Some(&row.sel) == self.selected.as_ref();
                let sel = row.sel.clone();
                Some(
                    div()
                        .id(("row", ix))
                        .relative()
                        .h(px(ROW_H))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_4()
                        .border_b_1()
                        .border_color(p.line)
                        .cursor_pointer()
                        .when(selected, |d| {
                            d.bg(p.accent_soft).child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .bottom_0()
                                    .w(px(2.))
                                    .bg(p.accent),
                            )
                        })
                        .when(!selected, |d| d.hover(|d| d.bg(gpui::rgba(0xffffff06))))
                        .when(row.stale, |d| d.opacity(0.5))
                        .when(several, |d| {
                            d.child(
                                div()
                                    .w(px(COL_CHANNEL))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(ui::dot(row.color).size(px(7.)))
                                    .child(div().truncate().child(row.channel.clone())),
                            )
                        })
                        .child(
                            div()
                                .w(px(COL_DIR))
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(ui::dir_badge(row.tx(), cx))
                                .when(row.by_rule, |d| {
                                    d.child(ui::icon(IconName::Workflow, 12., p.muted))
                                }),
                        )
                        .child(
                            div()
                                .w(px(COL_ID))
                                .flex_none()
                                .font_family(mono.clone())
                                .text_size(px(12.))
                                .text_color(p.muted)
                                .child(row.id.clone()),
                        )
                        .child(
                            div()
                                .w(px(COL_NAME))
                                .flex_none()
                                .truncate()
                                .when(!row.known, |d| d.text_color(p.dim).italic())
                                .child(row.name.clone()),
                        )
                        .child(
                            div()
                                .w(px(COL_PERIOD))
                                .flex_none()
                                .text_right()
                                .font_family(mono.clone())
                                .text_size(px(12.))
                                .text_color(p.muted)
                                .child(row.period.clone()),
                        )
                        .child(
                            div()
                                .w(px(COL_COUNT))
                                .flex_none()
                                .text_right()
                                .font_family(mono.clone())
                                .text_size(px(12.))
                                .text_color(p.muted)
                                .child(row.count.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .pl_3()
                                .pr_6()
                                .whitespace_nowrap()
                                .text_size(px(12.5))
                                .text_color(p.muted)
                                .when(!row.known, |d| d.font_family(mono.clone()))
                                .child(
                                    StyledText::new(row.text.clone())
                                        .with_highlights(row.marks.clone()),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.focus.focus(window, cx);
                            this.select(sel.clone(), window, cx);
                        }))
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn header(&self, cx: &App) -> impl IntoElement {
        let p = pal(cx);
        let several = self.bench.read(cx).several();
        let scroll_x = self.scroll.0.borrow().base_handle.offset().x;
        let cell = |w: f32, label: &'static str, right: bool| {
            div()
                .w(px(w))
                .flex_none()
                .when(right, |d| d.text_right())
                .child(label)
        };
        div()
            .flex_none()
            .h(px(30.))
            .overflow_hidden()
            .border_b_1()
            .border_color(p.line)
            .child(
                div()
                    .ml(scroll_x)
                    .h_full()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.dim)
                    .when(several, |d| d.child(cell(COL_CHANNEL, "CHANNEL", false)))
                    .child(cell(COL_DIR, "", false))
                    .child(cell(COL_ID, "ID", false))
                    .child(cell(COL_NAME, "MESSAGE", false))
                    .child(cell(COL_PERIOD, "PERIOD", true))
                    .child(cell(COL_COUNT, "COUNT", true))
                    .child(div().pl_3().whitespace_nowrap().child("DECODED")),
            )
    }

    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let paused = self.frozen.is_some();
        let several = self.bench.read(cx).several();
        let shown = self
            .lines
            .iter()
            .filter(|l| matches!(l, Line::Row(_)))
            .count();
        let show_ix = match self.show {
            Show::All => 0,
            Show::Received => 1,
            Show::Sent => 2,
            Show::ByRules => 3,
        };
        div()
            .flex_none()
            .min_h(px(48.))
            .py_2()
            .flex_wrap()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .border_b_1()
            .border_color(p.line)
            .child(
                div()
                    .w(px(if several { 210. } else { 280. }))
                    .flex_shrink_1()
                    .min_w(px(140.))
                    .on_action(cx.listener(|this, _: &Escape, window, cx| {
                        this.focus.focus(window, cx);
                    }))
                    .child(
                        Input::new(&self.filter)
                            .small()
                            .cleanable(true)
                            .prefix(ui::icon(IconName::Search, 13., p.dim))
                            .suffix(ui::kbd("/", cx)),
                    ),
            )
            .when(several, |d| d.child(ui::net_filter(&self.bench, cx)))
            .child(
                TabBar::new("show")
                    .segmented()
                    .small()
                    .selected_index(show_ix)
                    .child(Tab::new().label("All"))
                    .child(Tab::new().label("Received"))
                    .child(Tab::new().label("Sent"))
                    .child(Tab::new().label("By rules"))
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.show = [Show::All, Show::Received, Show::Sent, Show::ByRules][*ix];
                        cx.notify();
                    })),
            )
            .when(several, |d| {
                d.child(
                    Button::new("group")
                        .small()
                        .ghost()
                        .selected(self.grouped)
                        .label("Group")
                        .tooltip("Group by network")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.grouped = !this.grouped;
                            cx.notify();
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .text_xs()
                    .text_color(if paused { p.amber } else { p.dim })
                    .child(if paused {
                        "Paused".to_string()
                    } else {
                        format!("{shown} rows")
                    }),
            )
            .child(
                Button::new("pause")
                    .small()
                    .ghost()
                    .icon(if paused {
                        IconName::Play
                    } else {
                        IconName::Pause
                    })
                    .label(if paused { "Resume" } else { "Pause" })
                    .tooltip("Freeze the table (Space)")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))),
            )
    }

    fn raw_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let several = self.bench.read(cx).several();
        let c = self.raw_channel(cx);
        let up = c.session.link == Link::Up;
        let target = several.then(|| {
            div()
                .id("raw-on")
                .flex_none()
                .h(px(24.))
                .px_2()
                .flex()
                .items_center()
                .gap_1p5()
                .rounded(px(6.))
                .border_1()
                .border_color(p.line2)
                .cursor_pointer()
                .hover(|d| d.bg(p.p2))
                .text_size(px(12.))
                .child(ui::dot(c.color()).size(px(7.)))
                .child(c.cfg.name.clone())
                .child(ui::icon(IconName::ChevronDown, 12., p.dim))
        });
        div()
            .flex_none()
            .h(px(46.))
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .border_t_1()
            .border_color(p.line)
            .bg(p.p1)
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(p.muted)
                    .child(if several { "Raw frame to" } else { "Raw frame" }),
            )
            .children(target.map(|d| {
                d.on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                    let pick = |this: &mut Self, id, _: &mut Window, cx: &mut Context<Self>| {
                        this.raw_on = id;
                        cx.notify();
                    };
                    this.pick_channel(ev, None, None, pick, window, cx);
                }))
            }))
            .child(
                div()
                    .flex_1()
                    .max_w(px(420.))
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(Input::new(&self.raw).small()),
            )
            .child(
                Button::new("send-raw")
                    .small()
                    .icon(IconName::Send)
                    .label("Send")
                    .disabled(!up)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let text = this.raw.read(cx).value().to_string();
                        this.send_raw(&text, cx);
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(p.dim)
                    .child("id then bytes, e.g. 18DAF110 02 10 03"),
            )
    }

    fn table(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        if self.lines.is_empty() {
            let mut channels = self.bench.read(cx).channels.iter();
            let quiet = channels.all(|c| c.session.link == Link::Down && c.session.rx.is_empty());
            let query = self.filter.read(cx).value().to_string();
            let text = if !query.trim().is_empty() {
                format!("Nothing matches “{}”.", query.trim())
            } else if self.show == Show::ByRules {
                "No rule has sent anything yet.".to_string()
            } else if quiet {
                "Nothing on the bus yet. Connect an adapter or replay a log (⇧⌘K).".to_string()
            } else {
                "Waiting for frames…".to_string()
            };
            return ui::empty(Some(IconName::Activity), text, cx).into_any_element();
        }
        // The list sizes its width from its longest row.
        let widest = self
            .lines
            .iter()
            .enumerate()
            .max_by_key(|(_, l)| match l {
                Line::Row(r) => r.text.len() + r.name.len(),
                Line::Head { .. } => 0,
            })
            .map(|(i, _)| i);
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.header(cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list("traffic", self.lines.len(), cx.processor(Self::render_rows))
                            .size_full()
                            .with_horizontal_sizing_behavior(
                                ListHorizontalSizingBehavior::Unconstrained,
                            )
                            .with_width_from_item(widest)
                            .track_scroll(&self.scroll),
                    )
                    .child(Scrollbar::new(&self.scroll)),
            )
            .bg(p.bg)
            .into_any_element()
    }

    // ---- inspector -------------------------------------------------------

    fn sample_sparks(&mut self, cx: &App) {
        let sel = self.selected.clone();
        let Some(row) = sel.as_ref().and_then(|s| self.frame_of(s, cx)) else {
            if !matches!(
                sel,
                Some(Sel {
                    what: What::Rx(_) | What::Rule(_),
                    ..
                })
            ) {
                self.sparks = Sparks::default();
            }
            return;
        };
        if self.sparks.sel != sel {
            self.sparks = Sparks {
                sel,
                ..Sparks::default()
            };
        }
        if row.count == self.sparks.count {
            return;
        }
        self.sparks.count = row.count;
        for (name, v) in &row.values {
            let line = self.sparks.lines.entry(name.clone()).or_default();
            line.push_back(*v);
            if line.len() > SPARK_LEN {
                line.pop_front();
            }
        }
    }

    /// The received or rule-sent frame a selection stands for.
    fn frame_of<'a>(&self, sel: &Sel, cx: &'a App) -> Option<&'a RxRow> {
        let s = &self.bench.read(cx).channel(sel.channel)?.session;
        match &sel.what {
            What::Rx(key) => s.rx.get(*key),
            What::Rule(key) => s.by_rules.get(*key),
            What::Tx(_) => None,
        }
    }

    fn inspector(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let body = match self.selected.clone() {
            None => ui::empty(
                Some(IconName::Search),
                "Select a row to see its signals, timing and bytes.",
                cx,
            )
            .into_any_element(),
            Some(Sel {
                channel,
                what: What::Tx(name),
            }) => self.tx_inspector(channel, &name, cx),
            Some(sel) => self.frame_inspector(&sel, cx),
        };
        let p = pal(cx);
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
            .into_any_element()
    }

    fn frame_inspector(&self, sel: &Sel, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let mono = cx.theme().mono_font_family.clone();
        let bench = self.bench.read(cx);
        let several = bench.several();
        let row = self.frame_of(sel, cx).cloned();
        let Some((c, row)) = bench.channel(sel.channel).zip(row) else {
            return ui::empty(
                None,
                "This id has not been seen since the table was cleared.",
                cx,
            )
            .into_any_element();
        };
        let (s, channel) = (&c.session, c.id);
        let received = matches!(sel.what, What::Rx(_));
        let msg = s.message(&row.name).filter(|_| row.known).cloned();
        let plot = &s.plot;
        let id = canid::display(row.id);
        let mut line = if several {
            format!("{} · {id} · {} bytes", c.cfg.name, row.data.len())
        } else {
            format!("{id} · {} bytes", row.data.len())
        };
        if !received {
            line.push_str(" · sent by rules");
        }
        if row.fd {
            line.push_str(if row.brs { " · FD, BRS" } else { " · FD" });
        }
        if let Some(ms) = msg.as_ref().and_then(|m| m.cycle_time_ms) {
            line.push_str(&format!(" · DBC cycle {ms} ms"));
        }
        let title = if row.known {
            row.name.clone()
        } else {
            id.clone()
        };

        // What a rule means by this message.
        let from = MessageRef {
            channel: bench.name_for_rules(c),
            message: row.name.clone(),
        };
        let actions = (received && row.known).then(|| {
            let (mirror, copy) = (from.clone(), from.clone());
            div()
                .flex()
                .gap_2()
                .pt_3()
                .when(several, |d| {
                    d.child(
                        Button::new("mirror")
                            .small()
                            .outline()
                            .icon(IconName::Repeat)
                            .label("Mirror to…")
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                this.mirror_to(ev, channel, mirror.clone(), window, cx);
                            })),
                    )
                })
                .child(
                    Button::new("copy")
                        .small()
                        .outline()
                        .icon(IconName::Copy)
                        .label("Copy values into…")
                        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                            this.copy_into(ev, copy.clone(), window, cx);
                        })),
                )
        });

        let signals: Vec<AnyElement> = match &msg {
            None => vec![
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child("Not in the DBC: only its bytes and timing are known.")
                    .into_any_element(),
            ],
            Some(m) => mux::active_signals(m, &row.values)
                .into_iter()
                .enumerate()
                .map(|(i, sig)| {
                    let v = row.values.get(&sig.name).copied();
                    let on = plot.has(&m.name, &sig.name);
                    let spark: Vec<f64> = self
                        .sparks
                        .lines
                        .get(&sig.name)
                        .map(|l| l.iter().copied().collect())
                        .unwrap_or_default();
                    let (message, signal, unit) =
                        (m.name.clone(), sig.name.clone(), sig.unit.clone());
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .py_2()
                        .border_b_1()
                        .border_color(p.line)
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
                                        .text_xs()
                                        .text_color(p.muted)
                                        .child(sig.name.clone()),
                                )
                                .children(received.then(|| {
                                    let watch = Condition {
                                        channel: from.channel.clone(),
                                        message: from.message.clone(),
                                        signal: sig.name.clone(),
                                        op: if sig.len == 1 || !sig.choices.is_empty() {
                                            Op::Eq
                                        } else {
                                            Op::Ge
                                        },
                                        value: v.unwrap_or_default(),
                                        ..Default::default()
                                    };
                                    Button::new(("react", i))
                                        .xsmall()
                                        .ghost()
                                        .icon(IconName::Workflow)
                                        .tooltip("Make a rule that reacts to this value")
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            let mut rule =
                                                new_rule(format!("When {} changes", watch.signal));
                                            rule.all = vec![watch.clone()];
                                            rule.then =
                                                vec![Act::new(Do::Send, watch.channel.clone(), "")];
                                            cx.emit(NewRule(rule));
                                        }))
                                }))
                                .children(received.then(|| {
                                    Button::new(("pin", i))
                                        .xsmall()
                                        .ghost()
                                        .icon(IconName::ChartLine)
                                        .selected(on)
                                        .tooltip(if on {
                                            "Remove from the plot"
                                        } else {
                                            "Plot it"
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.on_channel(channel, cx, |c| {
                                                c.session.plot.toggle(&message, &signal, &unit);
                                            });
                                        }))
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .items_end()
                                .gap_3()
                                .child(
                                    div()
                                        .flex()
                                        .items_baseline()
                                        .gap_1()
                                        .flex_none()
                                        .min_w(px(132.))
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .text_size(px(17.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(
                                                    v.map(|v| value_text(sig, v))
                                                        .unwrap_or_else(|| "—".into()),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(p.dim)
                                                .child(sig.unit.clone()),
                                        ),
                                )
                                .child(div().flex_1().h(px(22.)).child(sparkline(spark, p.accent))),
                        )
                        .into_any_element()
                })
                .collect(),
        };

        let t = row.timing;
        let stat = |label: &'static str, value: String| {
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(div().text_xs().text_color(p.dim).child(label))
                .child(div().font_family(mono.clone()).text_sm().child(value))
        };
        let ms = |v: f64| {
            if t.n == 0 {
                "—".to_string()
            } else {
                format!("{v:.1} ms")
            }
        };
        let timing = ui::card(cx)
            .child(ui::section("Timing", cx))
            .child(
                div()
                    .grid()
                    .grid_cols(2)
                    .gap_3()
                    .child(stat("Mean", ms(t.mean)))
                    .child(stat("Jitter", ms(t.jitter())))
                    .child(stat("Min", ms(t.min)))
                    .child(stat("Max", ms(t.max))),
            )
            .child(div().text_xs().text_color(p.dim).child(format!(
                "{} frames · last {}",
                ui::thousands(row.count),
                ms(t.last)
            )));
        let bytes = ui::card(cx).child(ui::section("Raw bytes", cx)).child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .font_family(mono.clone())
                .text_size(px(12.))
                .children(row.data.iter().map(|b| {
                    div()
                        .w(px(26.))
                        .py_0p5()
                        .text_center()
                        .rounded(px(4.))
                        .bg(p.p3)
                        .child(format!("{b:02X}"))
                })),
        );

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(ui::insp_head(
                title,
                Some(ui::dir_badge(!received, cx).into_any_element()),
                line,
                cx,
            ))
            .child(
                div()
                    .id("rx-inspector")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .pt_1()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(div().flex().flex_col().children(actions).children(signals))
                    .child(timing)
                    .child(bytes),
            )
            .into_any_element()
    }

    // ---- rules from what is on the bus ------------------------------------

    /// Offer the channels, `except` greyed out.
    fn pick_channel(
        &mut self,
        ev: &ClickEvent,
        title: Option<SharedString>,
        except: Option<u32>,
        then: impl Fn(&mut Self, u32, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bench = self.bench.read(cx);
        let ids: Vec<u32> = bench.channels.iter().map(|c| c.id).collect();
        let choices = bench
            .channels
            .iter()
            .map(|c| Choice {
                label: c.cfg.name.clone().into(),
                color: Some(c.color()),
                disabled: except == Some(c.id),
                ..Default::default()
            })
            .collect();
        let pick = move |this: &mut Self, i: usize, w: &mut Window, cx: &mut Context<Self>| {
            then(this, ids[i], w, cx)
        };
        self.pick(ev.position(), title, choices, pick, window, cx);
    }

    fn pick(
        &mut self,
        at: gpui::Point<Pixels>,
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

    fn mirror_to(
        &mut self,
        ev: &ClickEvent,
        channel: u32,
        from: MessageRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = format!("Mirror every {} to", from.message).into();
        let then = move |this: &mut Self, to, _: &mut Window, cx: &mut Context<Self>| {
            let Some(to) = this.bench.read(cx).channel(to).map(|c| c.cfg.name.clone()) else {
                return;
            };
            let mut rule = new_rule(format!("Mirror {} to {to}", from.message));
            rule.on = vec![from.clone()];
            rule.then = vec![Act::new(Do::Mirror, to, "")];
            cx.emit(NewRule(rule));
        };
        self.pick_channel(ev, Some(title), Some(channel), then, window, cx);
    }

    fn copy_into(
        &mut self,
        ev: &ClickEvent,
        from: MessageRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (choices, refs) = message_choices(self.bench.read(cx));
        let title = format!("Copy values of {} into", from.message).into();
        let then = move |this: &mut Self, i: usize, _: &mut Window, cx: &mut Context<Self>| {
            let to = &refs[i];
            let mut act = Act::new(Do::Send, to.channel.clone(), to.message.clone());
            act.set = automap(this.bench.read(cx), std::slice::from_ref(&from), to);
            let mut rule = new_rule(format!("{} into {}", from.message, to.message));
            rule.on = vec![from.clone()];
            rule.then = vec![act];
            cx.emit(NewRule(rule));
        };
        self.pick(ev.position(), Some(title), choices, then, window, cx);
    }

    fn tx_inspector(&self, channel: u32, name: &str, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let mono = cx.theme().mono_font_family.clone();
        let bench = self.bench.read(cx);
        let c = bench.channel(channel).unwrap_or(&bench.channels[0]);
        let s = &c.session;
        let Some(msg) = s.message(name).cloned() else {
            return ui::empty(None, "This message is not in the DBC any more.", cx)
                .into_any_element();
        };
        let values = s.values_of(name);
        let repeating = s.cyclic.contains_key(name);
        let sent = c.sent_count(name);
        let up = s.link == Link::Up;
        let on = if bench.several() {
            format!("{} · ", c.cfg.name)
        } else {
            String::new()
        };
        let line = format!(
            "{on}{} · {} bytes{}",
            canid::display(msg.id),
            msg.len,
            msg.cycle_time_ms
                .map(|ms| format!(" · DBC cycle {ms} ms"))
                .unwrap_or_default()
        );
        let bytes = toucanet::dbc::codec::encode(&msg, &values)
            .map(|d| toucanet::transport::Payload::new(&d).hex())
            .unwrap_or_default();

        let fields: Vec<AnyElement> = self
            .signals
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let v = values.get(&row.name).copied().unwrap_or_default();
                let range = format!(
                    "{} … {}",
                    toucanet::trim(row.range.0),
                    toucanet::trim(row.range.1)
                );
                // Switches sit on the label line, other controls under it.
                let (inline, below): (Option<AnyElement>, Option<AnyElement>) = match &row.kind {
                    TxKind::Switch => {
                        let (m, sname) = (msg.name.clone(), row.name.clone());
                        let switch =
                            Switch::new(("sw", i))
                                .checked(v != 0.0)
                                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                    this.commit(
                                        channel,
                                        &m,
                                        &sname,
                                        if *on { 1.0 } else { 0.0 },
                                        cx,
                                    )
                                }));
                        (Some(switch.into_any_element()), None)
                    }
                    TxKind::Choice(select, _) => (
                        Some(
                            div()
                                .text_xs()
                                .text_color(p.dim)
                                .child(row.unit.clone())
                                .into_any_element(),
                        ),
                        Some(Select::new(select).small().into_any_element()),
                    ),
                    TxKind::Number { input, slider } => (
                        None,
                        Some(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .w(px(120.))
                                                .font_family(mono.clone())
                                                .child(Input::new(input).small()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(p.dim)
                                                .child(row.unit.clone()),
                                        )
                                        .child(div().flex_1())
                                        .child(
                                            div().text_xs().text_color(p.dim).child(range.clone()),
                                        ),
                                )
                                .when_some(slider.clone(), |d, s| d.child(Slider::new(&s)))
                                .into_any_element(),
                        ),
                    ),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .py_2p5()
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().child(row.name.clone()))
                            .children(inline),
                    )
                    .children(below)
                    .into_any_element()
            })
            .collect();

        let footer = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .border_t_1()
            .border_color(p.line)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Switch::new("repeat")
                            .checked(repeating)
                            .label("Repeat")
                            .on_click(
                                cx.listener(|this, on: &bool, _, cx| this.set_repeat(*on, cx)),
                            ),
                    )
                    .child(div().text_sm().text_color(p.muted).child("every"))
                    .child(
                        div()
                            .w(px(72.))
                            .font_family(mono.clone())
                            .child(Input::new(&self.period).small()),
                    )
                    .child(div().text_sm().text_color(p.muted).child("ms"))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.dim)
                            .child(format!("{} sent", ui::thousands(sent))),
                    ),
            )
            .child(
                Button::new("send-once")
                    .primary()
                    .w_full()
                    .icon(IconName::Send)
                    .disabled(!up)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child("Send once")
                            .child(ui::kbd("⌘↩", cx).text_color(gpui::rgba(0xffffffb3))),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.send_selected(cx))),
            );

        let name_owned = name.to_string();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                ui::insp_head(
                    msg.name.clone(),
                    Some(ui::dir_badge(true, cx).into_any_element()),
                    line,
                    cx,
                )
                .relative()
                .child(
                    div().absolute().top_3().right_3().child(
                        Button::new("untransmit")
                            .xsmall()
                            .ghost()
                            .icon(IconName::X)
                            .tooltip("Remove from the transmit list")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected = None;
                                let name = name_owned.clone();
                                this.bench
                                    .update(cx, |b, cx| b.remove_transmit(channel, &name, cx));
                            })),
                    ),
                ),
            )
            .child(
                div()
                    .id("tx-inspector")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .pb_4()
                    .flex()
                    .flex_col()
                    .children(fields)
                    .child(
                        div()
                            .pt_3()
                            .text_xs()
                            .line_height(px(17.))
                            .text_color(p.dim)
                            .child("Edits go out with the next frame while it repeats."),
                    )
                    .child(
                        div()
                            .pt_2()
                            .font_family(mono)
                            .text_xs()
                            .text_color(p.muted)
                            .child(bytes),
                    ),
            )
            .child(footer)
            .into_any_element()
    }
}

/// Off until its maker turns it on, so nothing half-built reaches a bus.
pub fn new_rule(name: impl Into<String>) -> Rule {
    Rule {
        enabled: false,
        ..Rule::new(name)
    }
}

pub fn raw_of(sig: &SignalDef, value: f64) -> f64 {
    ((value - sig.offset) / sig.factor).round()
}

/// A signal's value as text: its value description if it has one.
pub fn value_text(sig: &SignalDef, v: f64) -> String {
    sig.choices
        .get(&(raw_of(sig, v) as i64))
        .cloned()
        .unwrap_or_else(|| toucanet::trim(v))
}

/// `name value unit · name value unit`, with the values bright.
fn decoded(
    msg: &MessageDef,
    values: &HashMap<String, f64>,
    p: &Pal,
) -> (SharedString, Vec<(Range<usize>, HighlightStyle)>) {
    let mut text = String::new();
    let mut marks = Vec::new();
    for sig in mux::active_signals(msg, values) {
        let Some(v) = values.get(&sig.name) else {
            continue;
        };
        if !text.is_empty() {
            text.push_str("  ·  ");
        }
        text.push_str(&sig.name);
        text.push(' ');
        let start = text.len();
        text.push_str(&value_text(sig, *v));
        marks.push((
            start..text.len(),
            HighlightStyle {
                color: Some(p.text),
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            },
        ));
        if !sig.unit.is_empty() {
            text.push(' ');
            let start = text.len();
            text.push_str(&sig.unit);
            marks.push((
                start..text.len(),
                HighlightStyle {
                    color: Some(p.dim),
                    ..Default::default()
                },
            ));
        }
    }
    (text.into(), marks)
}

fn frame_row(r: &RxRow, c: &Channel, what: What, now: Instant, p: &Pal) -> Row {
    let msg = c.session.message(&r.name).filter(|_| r.known);
    let (text, marks) = match msg {
        Some(m) => decoded(m, &r.values, p),
        None => (r.data.hex().into(), Vec::new()),
    };
    let period = if r.period_ms <= 0.0 {
        "—".to_string()
    } else if r.period_ms < 10.0 {
        format!("{:.1} ms", r.period_ms)
    } else {
        format!("{:.0} ms", r.period_ms)
    };
    Row {
        channel: c.cfg.name.clone().into(),
        color: c.color(),
        by_rule: matches!(what, What::Rule(_)),
        sel: Sel {
            channel: c.id,
            what,
        },
        id: canid::display(r.id).into(),
        name: if r.known {
            r.name.clone().into()
        } else {
            "unknown".into()
        },
        known: r.known,
        period: period.into(),
        count: ui::thousands(r.count).into(),
        text,
        marks,
        stale: r.stale(now),
    }
}

/// A small line of recent values, scaled to its own range.
fn sparkline(points: Vec<f64>, color: gpui::Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, (), window, _| {
            if points.len() < 2 {
                return;
            }
            let (lo, hi) = points
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| {
                    (a.min(*v), b.max(*v))
                });
            let span = if hi > lo { hi - lo } else { 1.0 };
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let step = w / (SPARK_LEN - 1) as f32;
            let x0 = w - step * (points.len() - 1) as f32;
            let mut path = PathBuilder::stroke(px(1.25));
            for (i, v) in points.iter().enumerate() {
                let y = if hi > lo {
                    h - 2.0 - ((v - lo) / span) as f32 * (h - 4.0)
                } else {
                    h / 2.0
                };
                let at = bounds.origin + point(px(x0 + step * i as f32), px(y));
                if i == 0 {
                    path.move_to(at);
                } else {
                    path.line_to(at);
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size_full()
}

impl Render for TrafficView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.lines = Rc::new(self.visible(cx));
        if let Some(sel) = &self.selected {
            let gone = match &sel.what {
                What::Tx(name) => {
                    let c = self.bench.read(cx).channel(sel.channel);
                    !c.is_some_and(|c| c.transmit().contains(name))
                }
                _ => self.frame_of(sel, cx).is_none(),
            };
            if gone {
                self.selected = None;
            }
        }
        div()
            .size_full()
            .flex()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(self.bar(cx))
                    .child(
                        // Single-key shortcuts live here, away from the text fields.
                        div()
                            .key_context("Keys")
                            .track_focus(&self.focus)
                            .on_action(
                                cx.listener(|this, _: &SelectPrev, w, cx| this.step(-1, w, cx)),
                            )
                            .on_action(
                                cx.listener(|this, _: &SelectNext, w, cx| this.step(1, w, cx)),
                            )
                            .on_action(
                                cx.listener(|this, _: &TogglePause, _, cx| this.toggle_pause(cx)),
                            )
                            .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                                this.filter.update(cx, |f, cx| f.focus(window, cx));
                            }))
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(self.table(cx)),
                    )
                    .child(self.raw_bar(cx)),
            )
            .child(self.inspector(window, cx))
            .children(self.picker.clone())
    }
}
