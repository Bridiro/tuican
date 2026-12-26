//! Plot: pick signals on the left, read them on the right. One chart per
//! unit, stacked, so mixed units each keep a real y axis; signals with named
//! values are strips of labelled boxes instead. Hovering reads everything at
//! that moment, and the timeline underneath moves the charts through the past,
//! or through what a replay has yet to play.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, App, BorderStyle, Bounds, ContentMask, Context, Entity, FocusHandle, Focusable,
    FontWeight, Hsla, MouseButton, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, ShapedLine,
    SharedString, Subscription, Window, canvas, div, point, prelude::*, px, uniform_list,
};
use gpui_component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    tab::{Tab, TabBar},
};
use gpui_kit_assets::IconName;
use toucanet::dbc::SignalDef;
use toucanet::plot::{Point, extremes};
use toucanet::session::Link;

use crate::bench::{Bench, BenchEvent};
use crate::theme::{self, pal};
use crate::traffic::{raw_of, value_text};
use crate::ui;
use crate::{StepBack, StepForward, TogglePause, ZoomIn, ZoomOut};

/// The windows offered as buttons; ⌘= and ⌘- step through every one the
/// engine has.
const OFFERED: [u64; 4] = [5, 10, 30, 60];
/// More points than pixels only costs time; past this, only the extremes of
/// each of so many slices of the window are drawn.
const MAX_DRAWN: usize = 2_000;
const AXIS_W: f32 = 56.;
const LIST_W: f32 = 250.;
const ENTRY_H: f32 = 28.;
const STRIP_H: f32 = 26.;
/// The timeline's handle never gets narrower than this.
const HANDLE_W: f32 = 14.;
/// Letting go of the timeline this close to now is going back to now.
const SNAP: f32 = 5.;
/// A value still counts as current this long after its last message.
const HOLD: f64 = 1.0;

/// A row of the signal chooser.
#[derive(Clone)]
enum Entry {
    Message {
        channel: u32,
        name: String,
        id: String,
    },
    Signal {
        channel: u32,
        message: String,
        signal: String,
        unit: String,
    },
}

struct Line {
    label: String,
    color: Hsla,
    /// The value shown in the legend: under the crosshair, else the latest.
    value: Option<f64>,
    /// Oldest first, in the view's time.
    points: Vec<Point>,
    key: Key,
}

/// A signal with named values: which one it had, and for how long.
struct Strip {
    label: String,
    /// The value shown next to the name: under the crosshair, else the latest.
    state: Option<(SharedString, Hsla)>,
    /// Room for the longest name, so nothing moves when the state changes.
    name_w: f32,
    boxes: Vec<StateBox>,
    key: Key,
}

struct StateBox {
    from: f64,
    to: f64,
    name: SharedString,
    color: Hsla,
}

/// What the timeline spans, in the view's time.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Timeline {
    start: f64,
    /// The newest there is: now, or when the bus went away.
    head: f64,
    /// Later than `head` while a recording still has more to play.
    end: f64,
}

impl Timeline {
    /// The moments the charts' right edge can be at.
    fn clamp(&self, t: f64, span: f64) -> f64 {
        t.clamp((self.start + span).min(self.head), self.end)
    }

    fn frac(&self, t: f64) -> f32 {
        ((t - self.start) / (self.end - self.start).max(1e-9)) as f32
    }
}

/// A plotted signal: channel, message, signal.
type Key = (u32, String, String);

pub struct PlotView {
    bench: Entity<Bench>,
    focus: FocusHandle,
    search: Entity<InputState>,
    entries: Rc<Vec<Entry>>,
    /// Which colour each plotted signal has. It keeps it while others come and
    /// go.
    colors: Vec<Option<Key>>,
    /// Times here are seconds since this moment.
    epoch: Instant,
    /// The moment at the charts' right edge; none follows the present.
    at: Option<f64>,
    /// While the timeline is dragged: how far right of the pointer that moment
    /// is, in pixels.
    grab: Option<f32>,
    track: Rc<Cell<Bounds<Pixels>>>,
    /// Where the pointer is across the charts, 0 (oldest) to 1 (now).
    hover: Option<f32>,
    /// The drawing area of the charts, as last painted; they share an x axis.
    area: Rc<Cell<Bounds<Pixels>>>,
    _subs: Vec<Subscription>,
}

impl PlotView {
    pub fn new(bench: Entity<Bench>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a signal"));
        let subs = vec![
            cx.observe(&bench, |_, _, cx| cx.notify()),
            cx.subscribe(&bench, |this, _, ev: &BenchEvent, cx| {
                if *ev == BenchEvent::DbcLoaded {
                    this.rebuild_entries(cx);
                }
            }),
            cx.subscribe(&search, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.rebuild_entries(cx);
                }
            }),
        ];
        let mut this = Self {
            bench,
            focus: cx.focus_handle(),
            search,
            entries: Rc::default(),
            colors: Vec::new(),
            epoch: Instant::now(),
            at: None,
            grab: None,
            track: Rc::default(),
            hover: None,
            area: Rc::default(),
            _subs: subs,
        };
        this.rebuild_entries(cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    fn rebuild_entries(&mut self, cx: &mut Context<Self>) {
        let needle = self.search.read(cx).value().trim().to_lowercase();
        let bench = self.bench.read(cx);
        let mut out = Vec::new();
        for c in &bench.channels {
            for m in &c.session.db.messages {
                let all = needle.is_empty() || m.name.to_lowercase().contains(&needle);
                let signals: Vec<_> = m
                    .signals
                    .iter()
                    .filter(|s| all || s.name.to_lowercase().contains(&needle))
                    .collect();
                if signals.is_empty() {
                    continue;
                }
                out.push(Entry::Message {
                    channel: c.id,
                    name: m.name.clone(),
                    id: toucanet::canid::display(m.id),
                });
                out.extend(signals.into_iter().map(|s| Entry::Signal {
                    channel: c.id,
                    message: m.name.clone(),
                    signal: s.name.clone(),
                    unit: s.unit.clone(),
                }));
            }
        }
        self.entries = Rc::new(out);
        cx.notify();
    }

    fn zoom(&mut self, step: i32, cx: &mut Context<Self>) {
        self.bench.update(cx, |b, cx| {
            for c in &mut b.channels {
                c.session.plot.zoom(step);
            }
            cx.notify();
        });
        cx.notify();
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        self.at = match self.at {
            Some(_) => None,
            None => Some(self.timeline(cx).head),
        };
        cx.notify();
    }

    /// Everything the plotted signals have.
    fn timeline(&self, cx: &App) -> Timeline {
        let now = self.epoch.elapsed().as_secs_f64();
        let mut t = Timeline {
            start: f64::INFINITY,
            head: f64::NEG_INFINITY,
            end: f64::NEG_INFINITY,
        };
        for c in &self.bench.read(cx).channels {
            let plot = &c.session.plot;
            if plot.series.is_empty() {
                continue;
            }
            let shift = plot.secs(self.epoch);
            let recording = plot.recording.unwrap_or_default();
            let firsts = plot.series.iter().filter_map(|s| s.points.first());
            for first in firsts.chain(recording.start) {
                t.start = t.start.min(first - shift);
            }
            let lasts = plot.series.iter().filter_map(|s| s.points.last());
            let head = match (recording.end, c.session.link) {
                (Some(end), _) => now.min(end - shift),
                (None, Link::Up) => now,
                (None, _) => lasts.fold(f64::NEG_INFINITY, f64::max) - shift,
            };
            t.head = t.head.max(head);
            t.end = t.end.max(recording.end.map_or(head, |end| end - shift));
        }
        if !t.head.is_finite() {
            (t.head, t.end) = (now, now);
        }
        t.start = t.start.min(t.head);
        t
    }

    fn span(&self, cx: &App) -> f64 {
        let plot = &self.bench.read(cx).channels[0].session.plot;
        plot.window().as_secs_f64()
    }

    /// Show the time up to `t`, or follow the present if that is where it is,
    /// give or take `snap` seconds.
    fn go(&mut self, t: f64, snap: f64, cx: &mut Context<Self>) {
        let line = self.timeline(cx);
        let t = line.clamp(t, self.span(cx));
        self.at = ((t - line.head).abs() > snap).then_some(t);
        cx.notify();
    }

    fn step(&mut self, by: f64, cx: &mut Context<Self>) {
        let at = self.at.unwrap_or_else(|| self.timeline(cx).head);
        let step = self.span(cx) / 4.0;
        self.go(at + by * step, step / 10.0, cx);
    }

    /// Pressed on the timeline: take the handle, or bring it here first.
    fn grab(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let (track, line, span) = (self.track.get(), self.timeline(cx), self.span(cx));
        let at = line.clamp(self.at.unwrap_or(line.head), span);
        let (left, width) = handle(&line, at, span, f32::from(track.size.width));
        let x = f32::from(x - track.left());
        let inside = (left..=left + width).contains(&x);
        self.grab = Some(if inside {
            left + width - x
        } else {
            width / 2.0
        });
        if !inside {
            self.drag(track.left() + px(x), cx);
        }
        cx.notify();
    }

    fn drag(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(grab) = self.grab else {
            return;
        };
        let (track, line) = (self.track.get(), self.timeline(cx));
        let per_px = (line.end - line.start) / f32::from(track.size.width).max(1.0) as f64;
        let right = f32::from(x - track.left()) + grab;
        self.go(line.start + right as f64 * per_px, SNAP as f64 * per_px, cx);
    }

    fn toggle(&mut self, (channel, message, signal): &Key, unit: &str, cx: &mut Context<Self>) {
        self.bench.update(cx, |b, cx| {
            if let Some(c) = b.channel_mut(*channel) {
                c.session.plot.toggle(message, signal, unit);
            }
            cx.notify();
        });
    }

    /// Give new signals a free colour and take back those of removed ones.
    fn assign_colors(&mut self, cx: &App) {
        let plotted: Vec<Key> = self
            .bench
            .read(cx)
            .channels
            .iter()
            .flat_map(|c| {
                let series = c.session.plot.series.iter();
                series.map(|s| (c.id, s.message.clone(), s.signal.clone()))
            })
            .collect();
        for slot in &mut self.colors {
            slot.take_if(|k| !plotted.contains(k));
        }
        for key in plotted {
            if self.color(&key).is_none() {
                match self.colors.iter_mut().find(|c| c.is_none()) {
                    Some(free) => *free = Some(key),
                    None => self.colors.push(Some(key)),
                }
            }
        }
    }

    fn color(&self, key: &Key) -> Option<Hsla> {
        let at = self.colors.iter().position(|c| c.as_ref() == Some(key))?;
        Some(theme::series(at))
    }

    fn on_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let area = self.area.get();
        let x = f32::from(ev.position.x - area.left()) / f32::from(area.size.width).max(1.0);
        let hover = (0.0..=1.0).contains(&x).then_some(x);
        if hover != self.hover {
            self.hover = hover;
            cx.notify();
        }
    }

    /// What there is to see between two moments: lines grouped by unit, in the
    /// order units first appear, and the signals with named values.
    fn visible(&self, from: f64, to: f64, cx: &App) -> (Vec<(String, Vec<Line>)>, Vec<Strip>) {
        let bench = self.bench.read(cx);
        let several = bench.several();
        let at = self.hover.map(|x| from + (to - from) * x as f64);
        let mut groups: Vec<(String, Vec<Line>)> = Vec::new();
        let mut strips = Vec::new();
        for c in &bench.channels {
            let shift = c.session.plot.secs(self.epoch);
            for s in &c.session.plot.series {
                let key = (c.id, s.message.clone(), s.signal.clone());
                let label = if several {
                    format!("{} {}.{}", c.cfg.name, s.message, s.signal)
                } else {
                    format!("{}.{}", s.message, s.signal)
                };
                let def = c
                    .session
                    .message(&s.message)
                    .and_then(|m| m.signals.iter().find(|d| d.name == s.signal));
                if let Some(def) = def.filter(|d| has_states(d)) {
                    let named = |v: f64| {
                        let name = SharedString::from(value_text(def, v));
                        (name, state_color(def, v, cx))
                    };
                    let near = s.points.slice(from + shift, to + shift);
                    let boxes = states(near, from + shift, to + shift)
                        .into_iter()
                        .map(|(from, to, v)| {
                            let (name, color) = named(v);
                            StateBox {
                                from: from - shift,
                                to: to - shift,
                                name,
                                color,
                            }
                        })
                        .collect();
                    let longest = def.choices.values().map(|n| n.chars().count()).max();
                    strips.push(Strip {
                        label,
                        state: s.points.at(at.unwrap_or(to) + shift).map(named),
                        name_w: (longest.unwrap_or(0) as f32 * 7.5).clamp(40., 180.),
                        boxes,
                        key,
                    });
                    continue;
                }
                let value = match at {
                    Some(t) => nearest(s.points.slice(from + shift, to + shift), t + shift),
                    None => s.points.at(to + shift),
                };
                let mut points = s.points.line(from + shift, to + shift);
                if points.len() > MAX_DRAWN {
                    points = extremes(&points, (to - from) / (MAX_DRAWN / 2) as f64);
                }
                for p in &mut points {
                    p.0 -= shift;
                }
                let line = Line {
                    label,
                    color: self.color(&key).unwrap_or_default(),
                    value,
                    points,
                    key,
                };
                match groups.iter_mut().find(|(u, _)| *u == s.unit) {
                    Some((_, lines)) => lines.push(line),
                    None => groups.push((s.unit.clone(), vec![line])),
                }
            }
        }
        (groups, strips)
    }

    // ---- the signal chooser ------------------------------------------------

    fn render_entries(
        &mut self,
        range: std::ops::Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let p = pal(cx);
        let mono = cx.theme().mono_font_family.clone();
        let entries = self.entries.clone();
        let bench = self.bench.read(cx);
        let several = bench.several();
        range
            .filter_map(|ix| {
                let el = match entries.get(ix)? {
                    Entry::Message { channel, name, id } => div()
                        .id(("entry", ix))
                        .h(px(ENTRY_H))
                        .flex()
                        .items_end()
                        .gap_2()
                        .px_3()
                        .pb_1()
                        .children(bench.channel(*channel).filter(|_| several).map(|c| {
                            // Sits on the text's line, which hugs the bottom.
                            div().pb(px(4.)).child(ui::dot(c.color()).size(px(7.)))
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.muted)
                                .child(name.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.dim)
                                .font_family(mono.clone())
                                .child(id.clone()),
                        )
                        .into_any_element(),
                    Entry::Signal {
                        channel,
                        message,
                        signal,
                        unit,
                    } => {
                        let key = (*channel, message.clone(), signal.clone());
                        let color = self.color(&key);
                        let value = bench
                            .channel(*channel)
                            .and_then(|c| c.session.rx.signal(message, signal))
                            .map(toucanet::trim)
                            .unwrap_or_else(|| "—".into());
                        let unit_owned = unit.clone();
                        div()
                            .id(("entry", ix))
                            // The list would let it hug its text otherwise, and
                            // that changes with the value.
                            .w(px(LIST_W - 13.))
                            .h(px(ENTRY_H))
                            .flex()
                            .items_center()
                            .gap_2()
                            .mx_1p5()
                            .px_2()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(color.is_some(), |d| d.bg(p.p3))
                            .when(color.is_none(), |d| d.hover(|d| d.bg(p.p2)))
                            .child(
                                div()
                                    .size(px(10.))
                                    .flex_none()
                                    .rounded(px(3.))
                                    .when_some(color, |d, c| d.bg(c))
                                    .when(color.is_none(), |d| d.border_1().border_color(p.line2)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .child(signal.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.dim)
                                    .font_family(mono.clone())
                                    .child(format!("{value} {unit}")),
                            )
                            .on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.toggle(&key, &unit_owned, cx)
                                }),
                            )
                            .into_any_element()
                    }
                };
                Some(el)
            })
            .collect()
    }

    fn chooser(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let empty = self.entries.is_empty();
        let no_db = self.entries.is_empty() && self.search.read(cx).value().is_empty();
        div()
            .flex_none()
            .w(px(LIST_W))
            .h_full()
            .flex()
            .flex_col()
            .bg(p.p1)
            .border_r_1()
            .border_color(p.line)
            .child(
                div().p_3().child(
                    Input::new(&self.search)
                        .small()
                        .cleanable(true)
                        .prefix(ui::icon(IconName::Search, 13., p.dim)),
                ),
            )
            .child(if empty {
                ui::empty(
                    None,
                    if no_db {
                        "Open a DBC to plot its signals."
                    } else {
                        "No signal matches."
                    },
                    cx,
                )
                .into_any_element()
            } else {
                uniform_list(
                    "signals",
                    self.entries.len(),
                    cx.processor(Self::render_entries),
                )
                .flex_1()
                .pb_2()
                .into_any_element()
            })
    }

    // ---- charts ------------------------------------------------------------

    fn chart(
        &self,
        index: usize,
        unit: String,
        lines: Vec<Line>,
        (from, to): (f64, f64),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = pal(cx);
        let mono = cx.theme().mono_font_family.clone();
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        for (_, v) in lines.iter().flat_map(|l| &l.points) {
            lo = lo.min(*v);
            hi = hi.max(*v);
        }
        if !lo.is_finite() {
            (lo, hi) = (0.0, 1.0);
        }
        let ticks = nice_ticks(lo, hi);
        let (lo, hi) = (ticks[0], *ticks.last().expect("at least two ticks"));
        let y = move |v: f64| ((v - lo) / (hi - lo)) as f32;
        let paths: Vec<(Hsla, Vec<(f32, f32)>)> = lines
            .iter()
            .map(|l| {
                (
                    l.color,
                    l.points
                        .iter()
                        .map(|(t, v)| (((t - from) / (to - from)) as f32, y(*v)))
                        .collect(),
                )
            })
            .collect();
        let dots: Vec<(Hsla, f32)> = lines
            .iter()
            .filter_map(|l| l.value.map(|v| (l.color, y(v))))
            .collect();
        let hover = self.hover;
        let when = hover.map(|x| self.when(x, from, to, cx));
        let area = (index == 0).then(|| self.area.clone());
        let tick_fracs: Vec<f32> = ticks.iter().map(|t| y(*t)).collect();
        let (grid, line_col, text_col) = (p.line, p.line2, p.dim);

        let legend =
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .children(lines.iter().enumerate().map(|(i, l)| {
                    let key = l.key.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .pl_2()
                        .pr_0p5()
                        .py_0p5()
                        .rounded(px(6.))
                        .bg(p.p2)
                        .border_1()
                        .border_color(p.line)
                        .child(div().size(px(8.)).rounded(px(2.)).bg(l.color))
                        .child(div().text_xs().child(l.label.clone()))
                        .child(
                            div()
                                .text_xs()
                                .font_family(mono.clone())
                                .font_weight(FontWeight::SEMIBOLD)
                                .min_w(px(56.))
                                .text_right()
                                .child(l.value.map(toucanet::trim).unwrap_or_else(|| "—".into())),
                        )
                        .child(
                            Button::new(SharedString::from(format!("rm-{index}-{i}")))
                                .xsmall()
                                .ghost()
                                .icon(IconName::X)
                                .tooltip("Stop plotting")
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.toggle(&key, "", cx)),
                                ),
                        )
                }));

        div()
            .flex_1()
            .min_h(px(150.))
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(10.))
            .border_1()
            .border_color(p.line)
            .bg(p.p1)
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(div().flex_1().child(legend))
                    .child(
                        div()
                            .pt_1()
                            .text_xs()
                            .text_color(p.dim)
                            .child(if unit.is_empty() {
                                "no unit".to_string()
                            } else {
                                unit
                            }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .w(px(AXIS_W))
                            .flex_none()
                            .relative()
                            .text_size(px(10.5))
                            .font_family(mono.clone())
                            .text_color(p.dim)
                            .children(ticks.iter().zip(&tick_fracs).map(|(t, f)| {
                                div()
                                    .absolute()
                                    .right_2()
                                    .bottom(gpui::relative(*f))
                                    .mb(px(-7.))
                                    .child(toucanet::trim(round(*t)))
                            })),
                    )
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                if let Some(area) = &area {
                                    area.set(bounds);
                                }
                            },
                            move |bounds: Bounds<Pixels>, (), window, cx| {
                                let at = |(x, y): (f32, f32)| {
                                    point(
                                        bounds.left() + bounds.size.width * x,
                                        bounds.bottom() - bounds.size.height * y,
                                    )
                                };
                                for f in &tick_fracs {
                                    window.paint_quad(gpui::fill(
                                        Bounds::new(
                                            at((0.0, *f)),
                                            gpui::size(bounds.size.width, px(1.)),
                                        ),
                                        grid,
                                    ));
                                }
                                // Half a stroke of room, and nothing beyond.
                                let mask = ContentMask {
                                    bounds: bounds.dilate(px(1.)),
                                };
                                window.with_content_mask(Some(mask), |window| {
                                    for (color, pts) in &paths {
                                        if pts.len() < 2 {
                                            continue;
                                        }
                                        let mut path = PathBuilder::stroke(px(1.6));
                                        path.move_to(at(pts[0]));
                                        for p in &pts[1..] {
                                            path.line_to(at(*p));
                                        }
                                        if let Ok(path) = path.build() {
                                            window.paint_path(path, *color);
                                        }
                                    }
                                });
                                let Some(x) = hover else {
                                    return;
                                };
                                window.paint_quad(gpui::fill(
                                    Bounds::new(
                                        at((x, 1.0)),
                                        gpui::size(px(1.), bounds.size.height),
                                    ),
                                    line_col,
                                ));
                                for (color, y) in &dots {
                                    let c = at((x, *y));
                                    window.paint_quad(
                                        gpui::fill(
                                            Bounds::centered_at(c, gpui::size(px(8.), px(8.))),
                                            *color,
                                        )
                                        .corner_radii(px(4.)),
                                    );
                                }
                                if let Some(when) = &when {
                                    let text = shape(when.clone(), 10.5, text_col, window, cx);
                                    let left = (at((x, 1.0)).x + px(6.))
                                        .min(bounds.right() - text.width - px(2.));
                                    let origin = point(left, bounds.top());
                                    let align = gpui::TextAlign::Left;
                                    text.paint(origin, px(14.), align, None, window, cx).ok();
                                }
                            },
                        )
                        .flex_1()
                        .h_full(),
                    ),
            )
    }

    /// The moment at `x` across the charts, as the crosshair says it.
    fn when(&self, x: f32, from: f64, to: f64, cx: &App) -> SharedString {
        match self.at {
            None => format!("{:.1} s ago", (to - from) * (1.0 - x as f64)),
            Some(_) => clock(from + (to - from) * x as f64 - self.timeline(cx).start),
        }
        .into()
    }

    /// Signals with named values, one strip each, on the charts' time axis.
    fn strips(
        &self,
        strips: Vec<Strip>,
        (from, to): (f64, f64),
        only: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = pal(cx);
        let hover = self.hover;
        let rows: Vec<AnyElement> = strips
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                let key = s.key.clone();
                let area = (only && i == 0).then(|| self.area.clone());
                let boxes = s.boxes;
                let head = div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .h(px(20.))
                    .child(div().text_xs().text_color(p.muted).child(s.label))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .w(px(s.name_w + 14.))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .map(|d| match s.state {
                                Some((name, color)) => d
                                    .child(div().size(px(8.)).flex_none().rounded(px(2.)).bg(color))
                                    .child(div().min_w_0().truncate().child(name)),
                                None => d.child("—"),
                            }),
                    )
                    .child(
                        Button::new(("rm-strip", i))
                            .xsmall()
                            .ghost()
                            .icon(IconName::X)
                            .tooltip("Stop plotting")
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(&key, "", cx))),
                    );
                let strip = canvas(
                    move |bounds, _, _| {
                        if let Some(area) = &area {
                            area.set(bounds);
                        }
                    },
                    move |bounds: Bounds<Pixels>, (), window, cx| {
                        let x = |t: f64| {
                            bounds.left() + bounds.size.width * ((t - from) / (to - from)) as f32
                        };
                        let mut drawn = bounds.left();
                        for b in &boxes {
                            // At least a pixel each, and one box per pixel, so a
                            // value that never rests stays cheap.
                            let (left, right) = (x(b.from).max(drawn), x(b.to).min(bounds.right()));
                            if right - left < px(1.) && drawn > bounds.left() {
                                continue;
                            }
                            drawn = right;
                            paint_state(b, left, right, bounds, p.text, window, cx);
                        }
                        if let Some(h) = hover {
                            let origin = point(bounds.left() + bounds.size.width * h, bounds.top());
                            let size = gpui::size(px(1.), bounds.size.height);
                            window.paint_quad(gpui::fill(Bounds::new(origin, size), p.muted));
                        }
                    },
                )
                .flex_1()
                .h_full();
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(head)
                    .child(div().h(px(STRIP_H)).flex().pl(px(AXIS_W)).child(strip))
                    .into_any_element()
            })
            .collect();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2p5()
            .p_3()
            .rounded(px(10.))
            .border_1()
            .border_color(p.line)
            .bg(p.p1)
            .children(rows)
    }

    /// All the time there is, with the part the charts show as a handle.
    fn scrubber(&self, line: Timeline, at: f64, span: f64, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let mono = cx.theme().mono_font_family.clone();
        let (track, live, grabbed) = (self.track.clone(), self.at.is_none(), self.grab.is_some());
        let this = cx.entity();
        let ends = |text: String| {
            div()
                .flex_none()
                .text_size(px(10.5))
                .font_family(mono.clone())
                .text_color(p.dim)
                .child(text)
        };
        let bar = canvas(
            move |bounds, _, _| track.set(bounds),
            move |bounds: Bounds<Pixels>, (), window, _| {
                let rail = |from: f32, to: f32, h: f32, color: Hsla| {
                    let mid = bounds.center().y;
                    let origin = point(bounds.left() + px(from), mid - px(h / 2.));
                    let area = Bounds::new(origin, gpui::size(px(to - from), px(h)));
                    gpui::fill(area, color).corner_radii(px(h.min(to - from) / 2.))
                };
                let w = f32::from(bounds.size.width);
                let head = line.frac(line.head) * w;
                window.paint_quad(rail(0., w, 4., p.p3));
                window.paint_quad(rail(0., head, 4., p.line2));
                let (left, width) = handle(&line, at, span, w);
                let color = if live { p.accent } else { p.amber };
                let body = rail(left, left + width, 14., color.opacity(0.28));
                window.paint_quad(
                    body.corner_radii(px(4.))
                        .border_widths(1.)
                        .border_color(color),
                );
                // Where a replay is, once the handle has left it.
                if !live && line.end > line.head {
                    window.paint_quad(rail(head - 1., head + 1., 18., p.accent));
                }
                if !grabbed {
                    return;
                }
                // The pointer may leave the bar, or the window, while it drags.
                let view = this.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if phase.capture() {
                        view.update(cx, |this, cx| match ev.pressed_button {
                            Some(MouseButton::Left) => this.drag(ev.position.x, cx),
                            _ => this.grab = None,
                        });
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase.capture() {
                        this.update(cx, |this, cx| {
                            this.grab = None;
                            cx.notify();
                        });
                    }
                });
            },
        )
        .size_full();
        div()
            .flex_none()
            .h(px(40.))
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .border_t_1()
            .border_color(p.line)
            .child(ends("0:00".into()))
            .child(
                div()
                    .id("timeline")
                    .flex_1()
                    .h_full()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &gpui::MouseDownEvent, _, cx| {
                            this.grab(ev.position.x, cx)
                        }),
                    )
                    .child(bar),
            )
            .child(ends(clock_secs(line.end - line.start)))
            .into_any_element()
    }

    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let paused = self.at.is_some();
        let line = self.timeline(cx);
        let secs = self.bench.read(cx).channels[0]
            .session
            .plot
            .window()
            .as_secs();
        let at = OFFERED.iter().position(|w| *w == secs);
        div()
            .flex_none()
            .h(px(48.))
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .border_b_1()
            .border_color(p.line)
            .child(
                TabBar::new("window")
                    .segmented()
                    .small()
                    .when_some(at, |t, i| t.selected_index(i))
                    .children(OFFERED.iter().map(|w| Tab::new().label(format!("{w} s"))))
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.bench.update(cx, |b, cx| {
                            for c in &mut b.channels {
                                c.session.plot.set_window(OFFERED[*ix]);
                            }
                            cx.notify();
                        });
                        cx.notify();
                    })),
            )
            .child(
                Button::new("pause")
                    .w(px(84.))
                    .small()
                    .ghost()
                    .icon(if paused {
                        IconName::Play
                    } else {
                        IconName::Pause
                    })
                    .label(if paused { "Resume" } else { "Pause" })
                    .tooltip(if paused {
                        "Back to now (Space)"
                    } else {
                        "Freeze the charts (Space)"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))),
            )
            .child(
                Button::new("clear-plot")
                    .small()
                    .ghost()
                    .label("Clear")
                    .tooltip("Stop plotting every signal")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.bench.update(cx, |b, cx| {
                            for c in &mut b.channels {
                                c.session.plot.series.clear();
                            }
                            cx.notify();
                        });
                    })),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_xs()
                    .text_color(if paused { p.amber } else { p.dim })
                    .truncate()
                    .child(match self.at {
                        Some(t) if t > line.head => {
                            format!("At {}, not played yet", clock(t - line.start))
                        }
                        Some(t) => format!("Paused at {}", clock(t - line.start)),
                        None => "Hover a chart to read every line at that moment".into(),
                    }),
            )
    }
}

/// Draw one state's box, with its name if that fits.
fn paint_state(
    b: &StateBox,
    left: Pixels,
    right: Pixels,
    strip: Bounds<Pixels>,
    text: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let width = (right - left).max(px(1.));
    let area = Bounds::new(
        point(left, strip.top()),
        gpui::size(width, strip.size.height),
    );
    if width < px(4.) {
        window.paint_quad(gpui::fill(area, b.color.opacity(0.6)));
        return;
    }
    // A hair apart, so two of one colour stay two.
    let mut inner = area;
    inner.size.width -= px(1.);
    window.paint_quad(gpui::quad(
        inner,
        px(3.),
        b.color.opacity(0.24),
        px(1.),
        b.color.opacity(0.85),
        BorderStyle::default(),
    ));
    let room = width - px(13.);
    let mut line = shape(b.name.clone(), 11.5, text, window, cx);
    if line.width > room {
        let fits = (b.name.chars().count() as f32 * (room / line.width)) as usize;
        if fits < 3 {
            return;
        }
        let short: String = b.name.chars().take(fits - 1).chain(['…']).collect();
        line = shape(short.into(), 11.5, text, window, cx);
    }
    let origin = point(
        left + (width - line.width) / 2.,
        strip.top() + (strip.size.height - px(16.)) / 2.,
    );
    line.paint(origin, px(16.), gpui::TextAlign::Left, None, window, cx)
        .ok();
}

fn shape(text: SharedString, size: f32, color: Hsla, window: &Window, cx: &App) -> ShapedLine {
    let run = gpui::TextRun {
        len: text.len(),
        font: gpui::font(cx.theme().font_family.clone()),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let system = window.text_system();
    system.shape_line(text, px(size), &[run], None)
}

/// Whether a signal reads as states rather than as a number: its values have
/// names and no unit. A measurement that only names its error codes has one.
fn has_states(def: &SignalDef) -> bool {
    def.choices.len() > 1 && matches!(def.unit.trim(), "" | "-" | "U" | "enum")
}

/// Each named value keeps its colour; one without a name is grey.
fn state_color(def: &SignalDef, v: f64, cx: &App) -> Hsla {
    let raw = raw_of(def, v) as i64;
    match def.choices.keys().position(|k| *k == raw) {
        Some(i) => theme::series(i),
        None => pal(cx).muted,
    }
}

/// How long each value lasted within a window: (from, to, value), without gaps.
/// `points` are the samples in it and one either side.
fn states(points: &[Point], from: f64, to: f64) -> Vec<(f64, f64, f64)> {
    let mut out: Vec<(f64, f64, f64)> = Vec::new();
    for run in points.chunk_by(|a, b| a.1 == b.1) {
        let start = run[0].0.max(from);
        if let Some(last) = out.last_mut() {
            last.1 = start.min(to);
        }
        // Until the next value; nobody knows how long after the last message.
        let last = run[run.len() - 1].0;
        let end = if to - last < HOLD { to } else { last };
        out.push((start, end, run[0].1));
    }
    out.retain(|(a, b, _)| b > a);
    out
}

/// Where the timeline's handle is: its left edge and width, in pixels.
fn handle(line: &Timeline, at: f64, span: f64, width: f32) -> (f32, f32) {
    let left = (line.frac(at - span) * width).max(0.);
    let right = line.frac(at) * width;
    let w = (right - left).max(HANDLE_W);
    // Too short to grab: grow to the left, or to the right at the very start.
    ((right - w).max(0.), w)
}

/// `1:23.4`, with hours in front when there are any; nothing before the start.
fn clock(secs: f64) -> String {
    if secs < -0.05 {
        return String::new();
    }
    let tenths = (secs.max(0.) * 10.).round() as u64;
    format!("{}.{}", clock_secs((tenths / 10) as f64), tenths % 10)
}

/// `1:23`.
fn clock_secs(secs: f64) -> String {
    let s = secs.max(0.) as u64;
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

/// The value of the sample nearest to `t`; `points` are oldest first.
fn nearest(points: &[Point], t: f64) -> Option<f64> {
    let i = points.partition_point(|p| p.0 < t);
    let before = i.checked_sub(1).and_then(|j| points.get(j));
    match (before, points.get(i)) {
        (Some(b), Some(a)) => Some(if t - b.0 < a.0 - t { b.1 } else { a.1 }),
        (Some(p), None) | (None, Some(p)) => Some(p.1),
        (None, None) => None,
    }
}

/// Round axis ticks covering `lo..hi`: 1, 2 or 5 times a power of ten
/// apart, about four of them.
fn nice_ticks(lo: f64, hi: f64) -> Vec<f64> {
    let (lo, hi) = if hi > lo {
        (lo, hi)
    } else {
        (lo - 1.0, hi + 1.0)
    };
    let raw = (hi - lo) / 4.0;
    let mag = 10f64.powf(raw.log10().floor());
    // the 1-2-5 step closest to a quarter of the range, so about four lines
    let step = [1.0, 2.0, 5.0, 10.0]
        .iter()
        .map(|m| m * mag)
        .min_by(|a, b| (a / raw).ln().abs().total_cmp(&(b / raw).ln().abs()))
        .unwrap_or(mag);
    let first = (lo / step).floor() * step;
    let mut out = Vec::new();
    let mut t = first;
    // Up to the first one the highest value fits under.
    while t < hi {
        out.push(t);
        t += step;
    }
    out.push(t);
    out
}

/// Four significant digits are plenty for an axis label.
fn round(v: f64) -> f64 {
    if v == 0.0 || !v.is_finite() {
        return v;
    }
    let scale = 10f64.powi(3 - v.abs().log10().floor() as i32);
    (v * scale).round() / scale
}

impl Focusable for PlotView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PlotView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.assign_colors(cx);
        let p = pal(cx);
        let (line, span) = (self.timeline(cx), self.span(cx));
        if let Some(t) = self.at {
            self.at = Some(line.clamp(t, span));
        }
        let to = self.at.unwrap_or(line.head);
        let view = (to - span, to);
        let (groups, strips) = self.visible(view.0, view.1, cx);
        let nothing = groups.is_empty() && strips.is_empty();
        if nothing {
            (self.at, self.grab) = (None, None);
        }
        let body = if nothing {
            ui::empty(
                Some(IconName::ChartLine),
                "Nothing plotted yet. Pick signals on the left, or pin them from the Traffic inspector.",
                cx,
            )
            .into_any_element()
        } else {
            let only = groups.is_empty();
            let charts: Vec<AnyElement> = groups
                .into_iter()
                .enumerate()
                .map(|(i, (unit, lines))| self.chart(i, unit, lines, view, cx).into_any_element())
                .collect();
            let strips = (!strips.is_empty())
                .then(|| self.strips(strips, view, only, cx).into_any_element());
            let label = |ago: f64| match self.at {
                Some(_) => clock(to - ago - line.start),
                None if ago > 0.0 => format!("−{} s", toucanet::trim(ago)),
                None => "now".into(),
            };
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("charts")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .px_4()
                        .pt_4()
                        .on_mouse_move(cx.listener(Self::on_move))
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            if !hovered && this.hover.take().is_some() {
                                cx.notify();
                            }
                        }))
                        .children(charts)
                        .children(strips),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .justify_between()
                        .py_2()
                        .pl(px(16. + AXIS_W + 13.))
                        .pr(px(16. + 13.))
                        .text_size(px(10.5))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(p.dim)
                        .child(label(span))
                        .child(label(span / 2.0))
                        .child(label(0.0)),
                )
                .child(self.scrubber(line, to, span, cx))
                .into_any_element()
        };
        div().size_full().flex().child(self.chooser(cx)).child(
            div()
                .key_context("Plot Keys")
                .track_focus(&self.focus)
                .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(-1, cx)))
                .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(1, cx)))
                .on_action(cx.listener(|this, _: &TogglePause, _, cx| this.toggle_pause(cx)))
                .on_action(cx.listener(|this, _: &StepBack, _, cx| this.step(-1.0, cx)))
                .on_action(cx.listener(|this, _: &StepForward, _, cx| this.step(1.0, cx)))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.focus.focus(window, cx)),
                )
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(self.bar(cx))
                .child(body),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_are_round_and_cover_the_range() {
        let t = nice_ticks(0.3, 9.6);
        assert_eq!(t.first(), Some(&0.0));
        assert!(*t.last().unwrap() >= 9.6);
        assert!(t.windows(2).all(|w| ((w[1] - w[0]) - 2.0).abs() < 1e-9));
        let flat = nice_ticks(5.0, 5.0);
        assert!(flat.len() >= 2 && flat[0] <= 5.0 && *flat.last().unwrap() >= 5.0);
    }

    #[test]
    fn no_line_leaves_its_chart() {
        for (lo, hi) in [(20.3, 37.1), (0.0, 1.01), (-3.7, 88.0), (5.0, 5.0)] {
            let t = nice_ticks(lo, hi);
            assert!(t[0] <= lo && *t.last().unwrap() >= hi, "{lo}..{hi}: {t:?}");
            assert!(t.len() < 9, "{lo}..{hi}: {t:?}");
        }
    }

    #[test]
    fn nearest_picks_the_closer_sample() {
        let pts = [(1.0, 10.0), (2.0, 20.0), (3.0, 30.0)];
        assert_eq!(nearest(&pts, 2.2), Some(20.0));
        assert_eq!(nearest(&pts, 0.0), Some(10.0));
        assert_eq!(nearest(&pts, 9.0), Some(30.0));
        assert_eq!(nearest(&[], 1.0), None);
    }

    #[test]
    fn states_follow_each_other_without_gaps() {
        let pts = [(1.0, 0.0), (4.0, 0.0), (6.0, 1.0), (9.0, 1.0), (12.0, 2.0)];
        // Both neighbours are outside the window.
        assert_eq!(states(&pts, 3.0, 11.0), [(3.0, 6.0, 0.0), (6.0, 11.0, 1.0)]);
        // The last one holds a little, but not once its message has stopped.
        assert_eq!(states(&pts[2..4], 5.0, 9.5), [(6.0, 9.5, 1.0)]);
        assert_eq!(states(&pts[2..4], 5.0, 20.0), [(6.0, 9.0, 1.0)]);
        assert!(states(&[], 0.0, 1.0).is_empty());
    }

    #[test]
    fn the_timeline_stays_within_what_there_is() {
        let t = Timeline {
            start: 0.0,
            head: 40.0,
            end: 100.0,
        };
        assert_eq!((t.clamp(-5.0, 10.0), t.clamp(500.0, 10.0)), (10.0, 100.0));
        // Less history than the window is wide.
        assert_eq!(t.clamp(5.0, 60.0), 40.0);
        assert_eq!(handle(&t, 40.0, 10.0, 1000.0), (300.0, 100.0));
        assert_eq!(handle(&t, 0.0, 10.0, 1000.0), (0.0, HANDLE_W));
        assert_eq!(clock(83.44), "1:23.4");
        assert_eq!(clock(3_725.96), "1:02:06.0");
        assert_eq!(clock(-3.0), "");
    }
}
