//! Pelican's look: a dark, quiet palette with one blue accent, applied to
//! gpui-component's theme so its inputs, selects and buttons match the
//! hand-drawn parts (tables, graph, charts) that read [`Pal`].

use gpui::{App, Global, Hsla, rgb, rgba};
use gpui_component::{Theme, ThemeMode};

/// The palette by role. Copy it out of the global once per render.
#[derive(Clone, Copy)]
pub struct Pal {
    /// The window, behind tables and the graph.
    pub bg: Hsla,
    /// Bars and side panels.
    pub p1: Hsla,
    /// Raised surfaces: inputs, cards, menus.
    pub p2: Hsla,
    /// Hover and selected surfaces.
    pub p3: Hsla,
    /// Hairlines between areas.
    pub line: Hsla,
    /// Borders of controls.
    pub line2: Hsla,
    pub text: Hsla,
    /// Secondary text.
    pub muted: Hsla,
    /// Labels, units, axis ticks.
    pub dim: Hsla,
    pub accent: Hsla,
    /// The accent as a faint fill, for selections.
    pub accent_soft: Hsla,
    pub green: Hsla,
    pub amber: Hsla,
    pub red: Hsla,
}

impl Global for Pal {}

impl Default for Pal {
    fn default() -> Self {
        Self {
            bg: rgb(0x0d1015).into(),
            p1: rgb(0x11151c).into(),
            p2: rgb(0x161b24).into(),
            p3: rgb(0x1d2330).into(),
            line: rgba(0xffffff12).into(),
            line2: rgba(0xffffff1f).into(),
            text: rgb(0xe7ebf2).into(),
            muted: rgb(0x8c95a6).into(),
            dim: rgb(0x5a6375).into(),
            accent: rgb(0x5b9bff).into(),
            accent_soft: rgba(0x5b9bff24).into(),
            green: rgb(0x2fc58c).into(),
            amber: rgb(0xf0b44c).into(),
            red: rgb(0xf2636b).into(),
        }
    }
}

/// Distinct series colours for charts, in the order series are added.
pub const SERIES: [u32; 8] = [
    0x5b9bff, 0x2fc58c, 0xf0b44c, 0xd98cf2, 0x4cd3e0, 0xf2636b, 0xa3e635, 0xfb923c,
];

pub fn series(i: usize) -> Hsla {
    rgb(SERIES[i % SERIES.len()]).into()
}

/// Colours a channel can have. No red: that means trouble.
pub const CHANNELS: [u32; 6] = [0x5b9bff, 0x2fc58c, 0xf0b44c, 0xd98cf2, 0x4cd3e0, 0xfb923c];

pub fn channel(i: usize) -> Hsla {
    rgb(CHANNELS[i % CHANNELS.len()]).into()
}

pub fn pal(cx: &App) -> Pal {
    *cx.global::<Pal>()
}

/// Dark mode with Pelican's colours on top.
pub fn apply(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let p = Pal::default();
    cx.set_global(p);
    let t = Theme::global_mut(cx);
    t.radius = gpui::px(7.);
    t.radius_lg = gpui::px(10.);
    t.font_size = gpui::px(13.);
    t.mono_font_size = gpui::px(12.);
    t.shadow = true;
    let c = &mut t.colors;
    c.background = p.bg;
    c.foreground = p.text;
    c.border = p.line2;
    c.input = p.line2;
    c.ring = p.accent;
    c.caret = p.accent;
    c.selection = p.accent_soft;
    c.muted = p.p3;
    c.muted_foreground = p.muted;
    c.accent = p.p3;
    c.accent_foreground = p.text;
    c.popover = p.p2;
    c.popover_foreground = p.text;
    c.secondary = p.p2;
    c.secondary_hover = p.p3;
    c.secondary_active = p.p3;
    c.secondary_foreground = p.text;
    c.primary = p.accent;
    c.primary_hover = rgb(0x6fa8ff).into();
    c.primary_active = rgb(0x4b8bef).into();
    c.primary_foreground = rgb(0xffffff).into();
    c.success = p.green;
    c.warning = p.amber;
    c.danger = p.red;
    c.list = p.p1;
    c.list_hover = p.p2;
    c.list_active = p.accent_soft;
    c.list_active_border = p.accent;
    c.list_even = p.p1;
    c.list_head = p.bg;
    c.table = p.bg;
    c.table_head = p.bg;
    c.table_head_foreground = p.dim;
    c.table_hover = rgba(0xffffff06).into();
    c.table_active = p.accent_soft;
    c.table_active_border = p.accent;
    c.table_even = p.bg;
    c.table_row_border = p.line;
    c.tab_bar = p.p2;
    c.tab_bar_segmented = p.p2;
    c.tab = gpui::transparent_black();
    c.tab_active = p.p3;
    c.tab_foreground = p.muted;
    c.tab_active_foreground = p.text;
    c.title_bar = p.p1;
    c.title_bar_border = p.line;
    c.status_bar = p.p1;
    c.status_bar_border = p.line;
    c.sidebar = p.p1;
    c.sidebar_border = p.line;
    c.sidebar_foreground = p.muted;
    c.sidebar_accent = p.p3;
    c.sidebar_accent_foreground = p.text;
    c.switch = rgba(0xffffff24).into();
    c.switch_thumb = rgb(0xffffff).into();
    c.scrollbar = gpui::transparent_black();
    c.scrollbar_thumb = rgba(0xffffff26).into();
    c.scrollbar_thumb_hover = rgba(0xffffff40).into();
    c.overlay = rgba(0x05070a73).into();
    c.progress_bar = p.accent;
    c.slider_bar = p.accent;
    c.slider_thumb = rgb(0xffffff).into();
    c.blue = p.accent;
    c.green = p.green;
    c.yellow = p.amber;
    c.red = p.red;
    c.chart_grid = p.line;
    c.window_border = p.line2;
    c.drag_border = p.accent;
    c.drop_target = p.accent_soft;
}
