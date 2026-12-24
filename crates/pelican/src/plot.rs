//! Plot: pick signals on the left, read them on the right. One chart per
//! unit, stacked, so mixed units each keep a real y axis. Hovering a chart
//! reads every line at that moment.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, Focusable, FontWeight, Hsla,
    MouseMoveEvent, PathBuilder, Pixels, SharedString, Subscription, Window, canvas, div, point,
    prelude::*, px, uniform_list,
};
use gpui_component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    tab::{Tab, TabBar},
};
use gpui_kit_assets::IconName;

use crate::bench::{Bench, BenchEvent};
use crate::theme::{self, pal};
use crate::ui;
use crate::{TogglePause, ZoomIn, ZoomOut};

/// The windows offered as buttons; ⌘= and ⌘- step through every one the
/// engine has.
const OFFERED: [u64; 4] = [5, 10, 30, 60];
/// More points than pixels only costs time; past this, every n-th is drawn.
// shortcut: stride decimation can hide a one-sample spike; a min/max per
// pixel column would keep it, if that ever matters.
const MAX_DRAWN: usize = 2_000;
const AXIS_W: f32 = 56.;
const LIST_W: f32 = 250.;
const ENTRY_H: f32 = 28.;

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
    /// (seconds before `now`, value), oldest first.
    points: Vec<(f32, f64)>,
    key: Key,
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
    /// Set while paused: the instant the charts are frozen at.
    paused: Option<Instant>,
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
            cx.observe(&bench, |this, _, cx| {
                if this.paused.is_none() {
                    cx.notify();
                }
            }),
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
            paused: None,
            hover: None,
            area: Rc::new(Cell::new(Bounds::default())),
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
        self.paused = match self.paused {
            Some(_) => None,
            None => Some(Instant::now()),
        };
        cx.notify();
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

    /// Lines grouped by unit, in the order units first appear.
    fn groups(&self, now: Instant, window: Duration, cx: &App) -> Vec<(String, Vec<Line>)> {
        let bench = self.bench.read(cx);
        let several = bench.several();
        let span = window.as_secs_f32();
        let at = self.hover.map(|x| (1.0 - x) * span);
        let mut groups: Vec<(String, Vec<Line>)> = Vec::new();
        let series = bench
            .channels
            .iter()
            .flat_map(|c| c.session.plot.series.iter().map(move |s| (c, s)));
        for (c, s) in series {
            let key = (c.id, s.message.clone(), s.signal.clone());
            let visible: Vec<(f32, f64)> = s
                .points
                .iter()
                .filter(|(t, _)| *t <= now && now.duration_since(*t) <= window)
                .map(|(t, v)| (now.duration_since(*t).as_secs_f32(), *v))
                .collect();
            let value = match at {
                Some(ago) => nearest(&visible, ago),
                None => s
                    .points
                    .iter()
                    .rev()
                    .find(|(t, _)| *t <= now)
                    .map(|(_, v)| *v),
            };
            let stride = visible.len().div_ceil(MAX_DRAWN).max(1);
            let line = Line {
                label: if several {
                    format!("{} {}.{}", c.cfg.name, s.message, s.signal)
                } else {
                    format!("{}.{}", s.message, s.signal)
                },
                color: self.color(&key).unwrap_or_default(),
                value,
                points: visible.into_iter().step_by(stride).collect(),
                key,
            };
            match groups.iter_mut().find(|(u, _)| *u == s.unit) {
                Some((_, lines)) => lines.push(line),
                None => groups.push((s.unit.clone(), vec![line])),
            }
        }
        groups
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
        span: f32,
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
                        .map(|(ago, v)| (1.0 - ago / span, y(*v)))
                        .collect(),
                )
            })
            .collect();
        let dots: Vec<(Hsla, f32)> = lines
            .iter()
            .filter_map(|l| l.value.map(|v| (l.color, y(v))))
            .collect();
        let hover = self.hover;
        let ago = hover.map(|x| format!("{:.1} s ago", (1.0 - x) * span));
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
                                if let Some(ago) = &ago {
                                    let run = gpui::TextRun {
                                        len: ago.len(),
                                        font: gpui::font(cx.theme().font_family.clone()),
                                        color: text_col,
                                        background_color: None,
                                        underline: None,
                                        strikethrough: None,
                                    };
                                    let shaped = window.text_system().shape_line(
                                        ago.clone().into(),
                                        px(10.5),
                                        &[run],
                                        None,
                                    );
                                    let w = shaped.width;
                                    let left =
                                        (at((x, 1.0)).x + px(6.)).min(bounds.right() - w - px(2.));
                                    shaped
                                        .paint(
                                            point(left, bounds.top()),
                                            px(14.),
                                            gpui::TextAlign::Left,
                                            None,
                                            window,
                                            cx,
                                        )
                                        .ok();
                                }
                            },
                        )
                        .flex_1()
                        .h_full(),
                    ),
            )
    }

    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let paused = self.paused.is_some();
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
                    .small()
                    .ghost()
                    .icon(if paused {
                        IconName::Play
                    } else {
                        IconName::Pause
                    })
                    .label(if paused { "Resume" } else { "Pause" })
                    .tooltip("Freeze the charts (Space)")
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
                    .child(if paused {
                        "Paused"
                    } else {
                        "Hover a chart to read every line at that moment"
                    }),
            )
    }
}

/// The value nearest `ago` seconds back; `points` are oldest first.
fn nearest(points: &[(f32, f64)], ago: f32) -> Option<f64> {
    let i = points.partition_point(|(a, _)| *a > ago);
    let before = i.checked_sub(1).and_then(|j| points.get(j));
    let after = points.get(i);
    match (before, after) {
        (Some(b), Some(a)) => Some(if (b.0 - ago).abs() < (a.0 - ago).abs() {
            b.1
        } else {
            a.1
        }),
        (Some(x), None) | (None, Some(x)) => Some(x.1),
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
    while t < hi + step * 0.5 {
        out.push(t);
        t += step;
    }
    if out.len() < 2 {
        out.push(first + step);
    }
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
        let now = self.paused.unwrap_or_else(Instant::now);
        let window = self.bench.read(cx).channels[0].session.plot.window();
        let span = window.as_secs_f32();
        let groups = self.groups(now, window, cx);
        let paused = self.paused.is_some();
        let body = if groups.is_empty() {
            ui::empty(
                Some(IconName::ChartLine),
                "Nothing plotted yet. Pick signals on the left, or pin them from the Traffic inspector.",
                cx,
            )
            .into_any_element()
        } else {
            let charts: Vec<AnyElement> = groups
                .into_iter()
                .enumerate()
                .map(|(i, (unit, lines))| self.chart(i, unit, lines, span, cx).into_any_element())
                .collect();
            div()
                .id("charts")
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .on_mouse_move(cx.listener(Self::on_move))
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    if !hovered && this.hover.take().is_some() {
                        cx.notify();
                    }
                }))
                .children(charts)
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .pl(px(AXIS_W + 13.))
                        .pr(px(13.))
                        .text_size(px(10.5))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(p.dim)
                        .child(format!("−{} s", toucanet::trim(span as f64)))
                        .child(format!("−{} s", toucanet::trim(span as f64 / 2.0)))
                        .child(if paused { "paused" } else { "now" }),
                )
                .into_any_element()
        };
        div().size_full().flex().child(self.chooser(cx)).child(
            div()
                .key_context("Plot Keys")
                .track_focus(&self.focus)
                .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(-1, cx)))
                .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(1, cx)))
                .on_action(cx.listener(|this, _: &TogglePause, _, cx| this.toggle_pause(cx)))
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
    fn nearest_picks_the_closer_sample() {
        let pts = [(3.0, 30.0), (2.0, 20.0), (1.0, 10.0)];
        assert_eq!(nearest(&pts, 2.2), Some(20.0));
        assert_eq!(nearest(&pts, 0.0), Some(10.0));
        assert_eq!(nearest(&pts, 9.0), Some(30.0));
        assert_eq!(nearest(&[], 1.0), None);
    }
}
