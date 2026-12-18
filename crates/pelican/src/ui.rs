//! Small pieces every view draws the same way.

use std::time::Instant;

use gpui::{
    AnyElement, App, Div, FontWeight, Hsla, IntoElement, ParentElement, SharedString, Styled, div,
    prelude::FluentBuilder, px,
};
use gpui_component::{ActiveTheme, Icon, Sizable};
use gpui_kit_assets::IconName;
use toucanet::session::Link;

use crate::theme::{Pal, pal};

/// A small upper-case label over a group: "TRANSMIT", "TIMING".
pub fn section(label: &str, cx: &App) -> Div {
    div()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(pal(cx).dim)
        .child(label.to_uppercase())
}

/// A key cap: `⌘K`, `/`.
pub fn kbd(keys: impl Into<SharedString>, cx: &App) -> Div {
    let p = pal(cx);
    let keys: SharedString = keys.into();
    // The bindings use ctrl off macOS (see `primary!`), so say so.
    #[cfg(not(target_os = "macos"))]
    let keys: SharedString = keys.replace('⌘', "Ctrl+").replace('⇧', "Shift+").into();
    div()
        .flex_none()
        .px(px(4.))
        .py(px(1.))
        .rounded(px(4.))
        .border_1()
        .border_color(p.line2)
        .text_size(px(11.))
        .font_family(cx.theme().mono_font_family.clone())
        .text_color(p.dim)
        .child(keys)
}

/// `TX` / `RX` badge in front of a row.
pub fn dir_badge(tx: bool, cx: &App) -> Div {
    let p = pal(cx);
    div()
        .flex_none()
        .px(px(5.))
        .py(px(2.))
        .rounded(px(4.))
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .font_family(cx.theme().mono_font_family.clone())
        .when(tx, |d| d.text_color(p.accent).bg(p.accent_soft))
        .when(!tx, |d| d.text_color(p.muted).bg(p.p3))
        .child(if tx { "TX" } else { "RX" })
}

/// A coloured dot, for link state and activity.
pub fn dot(color: Hsla) -> Div {
    div().size(px(8.)).rounded_full().bg(color).flex_none()
}

pub fn link_color(link: Link, p: &Pal) -> Hsla {
    match link {
        Link::Up => p.green,
        Link::Retrying => p.amber,
        Link::Down => p.dim,
    }
}

pub fn icon(name: IconName, size: f32, color: Hsla) -> Icon {
    Icon::new(name).with_size(px(size)).text_color(color)
}

/// A quiet centred message for an empty area, with an optional icon.
pub fn empty(icon_name: Option<IconName>, text: impl Into<SharedString>, cx: &App) -> Div {
    let p = pal(cx);
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .p_6()
        .when_some(icon_name, |d, i| d.child(icon(i, 26., p.dim)))
        .child(
            div()
                .max_w(px(360.))
                .text_center()
                .text_sm()
                .line_height(px(20.))
                .text_color(p.muted)
                .child(text.into()),
        )
}

/// The head of a right-hand inspector: a title, an optional badge, a line.
pub fn insp_head(
    title: impl Into<SharedString>,
    badge: Option<AnyElement>,
    line: impl Into<SharedString>,
    cx: &App,
) -> Div {
    let p = pal(cx);
    div()
        .flex_none()
        .px_4()
        .pt_3p5()
        .pb_3()
        .border_b_1()
        .border_color(p.line)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(div().truncate().child(title.into()))
                .children(badge),
        )
        .child(
            div()
                .mt_1()
                .text_xs()
                .text_color(p.muted)
                .child(line.into()),
        )
}

/// A labelled field in a form: small muted label over the control.
pub fn field(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .text_size(px(11.5))
                .text_color(pal(cx).muted)
                .child(label.into()),
        )
        .child(control)
}

/// A bordered group on a settings-style page.
pub fn card(cx: &App) -> Div {
    let p = pal(cx);
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded(px(10.))
        .border_1()
        .border_color(p.line)
        .bg(p.p1)
}

/// `12,345`.
pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// "just now", "4 s ago", "2 min ago".
pub fn ago(t: Option<Instant>) -> String {
    let Some(t) = t else {
        return "never".into();
    };
    let s = t.elapsed().as_secs();
    match s {
        0 => "just now".into(),
        1..=59 => format!("{s} s ago"),
        _ => format!("{} min ago", s / 60),
    }
}

pub fn file_name(p: &std::path::Path) -> String {
    p.file_name()
        .unwrap_or(p.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Digits of equal width, so live numbers do not jiggle as they change.
/// Text style inherits, so setting it at the root covers the whole window.
pub fn tabular() -> gpui::FontFeatures {
    gpui::FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]))
}

/// A number in a slot wide enough for `chars` digits, right-aligned, so a
/// value gaining a digit (9 → 10) does not push its neighbours.
pub fn num(text: impl Into<SharedString>, chars: usize) -> Div {
    div()
        .flex_none()
        .min_w(px(chars as f32 * 7.))
        .text_right()
        .child(text.into())
}

/// Below this window width the sidebar folds to icons and the inspector
/// narrows: the bare minimum that keeps a small window usable.
pub const NARROW: f32 = 1180.;

pub fn narrow(window: &gpui::Window) -> bool {
    f32::from(window.viewport_size().width) < NARROW
}

/// The right-hand inspector's width for this window.
pub fn inspector_w(window: &gpui::Window) -> gpui::Pixels {
    px(if narrow(window) { 288. } else { 340. })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousands_groups_by_three() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1234567), "1,234,567");
    }
}
