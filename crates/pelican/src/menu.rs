//! A list to choose from, opened at a point: channels, messages, signals.
//! Typing narrows it down once it is long, the arrows and return choose.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Hsla, Pixels, Point,
    ScrollStrategy, SharedString, Subscription, UniformListScrollHandle, Window, anchored,
    deferred, div, prelude::*, px, uniform_list,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_kit_assets::IconName;

use crate::theme::pal;
use crate::ui;
use crate::{PickClose, PickConfirm, PickNext, PickPrev};

const ROW_H: f32 = 28.;
/// More choices than this get a search field.
const SEARCHED: usize = 8;
const ROWS_SHOWN: usize = 11;

#[derive(Clone, Default)]
pub struct Choice {
    /// Choices with the same group in a row sit under one heading.
    pub group: SharedString,
    pub label: SharedString,
    /// Quiet, on the right.
    pub detail: SharedString,
    pub color: Option<Hsla>,
    pub disabled: bool,
}

#[derive(Clone)]
enum Line {
    Head(SharedString),
    Item(usize),
}

type OnPick = Rc<dyn Fn(Option<usize>, &mut Window, &mut App)>;

pub struct Picker {
    at: Point<Pixels>,
    title: Option<SharedString>,
    width: f32,
    choices: Vec<Choice>,
    lines: Rc<Vec<Line>>,
    /// Into `lines`.
    selected: usize,
    query: Option<Entity<InputState>>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    on_pick: OnPick,
    _subs: Vec<Subscription>,
}

impl Picker {
    /// `on_pick` gets the index of what was chosen, or `None` when the list was
    /// closed without choosing. Either way the owner drops the picker.
    pub fn open(
        at: Point<Pixels>,
        title: Option<SharedString>,
        choices: Vec<Choice>,
        on_pick: impl Fn(Option<usize>, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let long = choices.len() > SEARCHED;
        let wide = long || choices.iter().any(|c| !c.detail.is_empty());
        cx.new(|cx| {
            let query =
                long.then(|| cx.new(|cx| InputState::new(window, cx).placeholder("Search")));
            let focus = cx.focus_handle();
            let mut subs = Vec::new();
            match &query {
                Some(q) => {
                    subs.push(cx.subscribe(q, |this: &mut Self, _, ev: &InputEvent, cx| {
                        if matches!(ev, InputEvent::Change) {
                            this.narrow(cx);
                        }
                    }));
                    q.update(cx, |q, cx| q.focus(window, cx));
                }
                None => focus.focus(window, cx),
            }
            let mut this = Self {
                at,
                title,
                width: if wide { 340. } else { 240. },
                choices,
                lines: Rc::default(),
                selected: 0,
                query,
                focus,
                scroll: UniformListScrollHandle::new(),
                on_pick: Rc::new(on_pick),
                _subs: subs,
            };
            this.narrow(cx);
            this
        })
    }

    /// Keep what contains every word typed.
    fn narrow(&mut self, cx: &mut Context<Self>) {
        let query = self.query.as_ref().map(|q| q.read(cx).value().to_string());
        self.lines = Rc::new(lines(&self.choices, &query.unwrap_or_default()));
        self.selected = 0;
        self.step(0, cx);
    }

    /// Move to the next line that can be chosen, `by` lines on or more.
    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let ok = |i: usize| matches!(self.lines[i], Line::Item(c) if !self.choices[c].disabled);
        let from = self.selected as isize + by;
        let next = if by < 0 {
            (0..=from.max(-1)).rev().find(|i| ok(*i as usize))
        } else {
            (from..self.lines.len() as isize).find(|i| ok(*i as usize))
        };
        if let Some(i) = next {
            self.selected = i as usize;
            self.scroll
                .scroll_to_item(i as usize, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn confirm(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Line::Item(i)) = self.lines.get(line)
            && !self.choices[*i].disabled
        {
            self.done(Some(*i), window, cx);
        }
    }

    fn done(&mut self, choice: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        // Later, since the owner drops this picker, which is in use now.
        let on_pick = self.on_pick.clone();
        window.defer(cx, move |window, cx| on_pick(choice, window, cx));
    }

    fn rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let p = pal(cx);
        let lines = self.lines.clone();
        range
            .map(|i| match &lines[i] {
                Line::Head(text) => div()
                    .h(px(ROW_H))
                    .px_2()
                    .pb_1()
                    .flex()
                    .items_end()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.dim)
                    .child(div().truncate().child(text.clone()))
                    .into_any_element(),
                Line::Item(c) => {
                    let choice = &self.choices[*c];
                    let on = i == self.selected && !choice.disabled;
                    div()
                        .id(("pick", i))
                        .w_full()
                        .h(px(ROW_H))
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .rounded(px(6.))
                        .when(choice.disabled, |d| d.opacity(0.45))
                        .when(!choice.disabled, |d| {
                            d.cursor_pointer().hover(|d| d.bg(p.p3))
                        })
                        .when(on, |d| d.bg(p.p3))
                        .children(choice.color.map(|c| ui::dot(c).size(px(7.))))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(choice.label.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .max_w(px(150.))
                                .truncate()
                                .text_xs()
                                .text_color(p.dim)
                                .child(choice.detail.clone()),
                        )
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.confirm(i, window, cx)),
                        )
                        .into_any_element()
                }
            })
            .collect()
    }
}

fn lines(choices: &[Choice], query: &str) -> Vec<Line> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut out = Vec::new();
    let mut group = SharedString::default();
    for (i, c) in choices.iter().enumerate() {
        let text = format!("{} {} {}", c.group, c.label, c.detail).to_lowercase();
        if !words.iter().all(|w| text.contains(w)) {
            continue;
        }
        if c.group != group {
            group = c.group.clone();
            out.push(Line::Head(group.clone()));
        }
        out.push(Line::Item(i));
    }
    out
}

impl Focusable for Picker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let n = self.lines.len();
        let body = if n == 0 {
            div()
                .p_3()
                .text_color(p.muted)
                .child(if self.choices.is_empty() {
                    "Nothing to choose from. Add a DBC to a channel first."
                } else {
                    "Nothing matches."
                })
                .into_any_element()
        } else {
            uniform_list("choices", n, cx.processor(Self::rows))
                .h(px(ROW_H * n.min(ROWS_SHOWN) as f32))
                .track_scroll(&self.scroll)
                .into_any_element()
        };
        deferred(
            anchored()
                .position(self.at)
                .snap_to_window_with_margin(px(8.))
                .child(
                    div()
                        .key_context("Picker")
                        .track_focus(&self.focus)
                        .on_action(cx.listener(|this, _: &PickPrev, _, cx| this.step(-1, cx)))
                        .on_action(cx.listener(|this, _: &PickNext, _, cx| this.step(1, cx)))
                        .on_action(cx.listener(|this, _: &PickConfirm, window, cx| {
                            this.confirm(this.selected, window, cx)
                        }))
                        .on_action(cx.listener(|this, _: &PickClose, window, cx| {
                            this.done(None, window, cx)
                        }))
                        .on_mouse_down_out(
                            cx.listener(|this, _, window, cx| this.done(None, window, cx)),
                        )
                        .occlude()
                        .w(px(self.width))
                        .mt_1()
                        .p_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .rounded(px(10.))
                        .bg(p.p2)
                        .border_1()
                        .border_color(p.line2)
                        .shadow_lg()
                        .text_size(px(13.))
                        .text_color(p.text)
                        .children(self.title.clone().map(|t| {
                            div()
                                .px_2()
                                .pt_1p5()
                                .font_weight(FontWeight::MEDIUM)
                                .child(t)
                        }))
                        .children(
                            self.query.as_ref().map(|q| {
                                Input::new(q).prefix(ui::icon(IconName::Search, 13., p.dim))
                            }),
                        )
                        .child(body),
                ),
        )
        .with_priority(3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_keeps_the_heading_of_what_is_left() {
        let choice = |group: &'static str, label: &'static str| Choice {
            group: group.into(),
            label: label.into(),
            ..Default::default()
        };
        let all = [
            choice("Body  Lights", "left"),
            choice("Body  Lights", "right"),
            choice("Drive  Motor", "speed"),
        ];
        let show = |q: &str| {
            let one = |l: &Line| match l {
                Line::Head(t) => t.to_string(),
                Line::Item(i) => all[*i].label.to_string(),
            };
            lines(&all, q).iter().map(one).collect::<Vec<_>>().join("|")
        };
        assert_eq!(show(""), "Body  Lights|left|right|Drive  Motor|speed");
        assert_eq!(show("motor SP"), "Drive  Motor|speed");
        assert_eq!(show("nothing"), "");
    }
}
