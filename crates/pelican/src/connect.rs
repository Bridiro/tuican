//! The connection popover under the top bar's pill: every adapter found,
//! the bit rates, or a log to replay as if it were a bus.

use gpui::{Context, Entity, EventEmitter, FontWeight, Window, div, prelude::*, px};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    tab::{Tab, TabBar},
};
use gpui_kit_assets::IconName;
use toucanet::bus::command::Command;
use toucanet::session::Link;
use toucanet::transport::spec::{COMMON_BITRATES, DATA_BITRATES};
use toucanet::transport::{TransportSpec, discover};

use crate::bench::Bench;
use crate::theme::pal;
use crate::ui;
use crate::workspace::pick_file;

/// Asks the owner to close the popover.
pub struct Dismiss;

pub struct ConnectView {
    bench: Entity<Bench>,
    found: Vec<discover::Candidate>,
    chosen: usize,
    nominal: u32,
    /// The CAN FD data rate; `None` is classic CAN.
    data: Option<u32>,
}

impl EventEmitter<Dismiss> for ConnectView {}

impl ConnectView {
    pub fn new(bench: Entity<Bench>, cx: &mut Context<Self>) -> Self {
        let s = bench.read(cx).settings.clone();
        let found = discover::scan(s.bitrate);
        let chosen = s
            .interface
            .as_ref()
            .and_then(|last| found.iter().position(|c| c.spec.same_device(last)))
            .unwrap_or(0);
        Self {
            bench,
            found,
            chosen,
            nominal: s.bitrate,
            data: s.data_bitrate,
        }
    }

    /// Look for adapters again; the popover calls this each time it opens.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        self.found = discover::scan(self.nominal);
        self.chosen = self.chosen.min(self.found.len().saturating_sub(1));
        cx.notify();
    }

    fn spec(&self) -> Option<TransportSpec> {
        let spec = self.found.get(self.chosen)?.spec.clone();
        if !spec.needs_bitrate() {
            return Some(spec);
        }
        let fd = spec.may_do_fd();
        Some(
            spec.with_bitrate(self.nominal)
                .with_data_bitrate(self.data.filter(|_| fd)),
        )
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let Some(spec) = self.spec() else {
            return;
        };
        self.bench.update(cx, |b, cx| b.connect(spec, cx));
        cx.emit(Dismiss);
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.bench.update(cx, |b, cx| {
            b.session.send(Command::Disconnect);
            cx.notify();
        });
        cx.emit(Dismiss);
    }

    fn replay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bench = self.bench.clone();
        cx.emit(Dismiss);
        pick_file(window, cx, "Replay a candump log", move |path, cx| {
            bench.update(cx, |b, cx| b.connect(TransportSpec::Replay { path }, cx));
        });
    }
}

fn short_rate(bps: u32) -> String {
    if bps >= 1_000_000 {
        format!("{}M", bps / 1_000_000)
    } else {
        format!("{}k", bps / 1_000)
    }
}

impl Render for ConnectView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let chosen = self.found.get(self.chosen).map(|c| c.spec.clone());
        let needs_rate = chosen.as_ref().is_some_and(TransportSpec::needs_bitrate);
        let may_fd = chosen.as_ref().is_some_and(TransportSpec::may_do_fd);
        let up = self.bench.read(cx).session.link != Link::Down;

        // Slowest first reads left to right like a scale.
        let mut nominal: Vec<u32> = COMMON_BITRATES.to_vec();
        nominal.sort_unstable();
        let at_nominal = nominal.iter().position(|b| *b == self.nominal);
        let at_data = match self.data {
            None => Some(0),
            Some(d) => DATA_BITRATES.iter().position(|b| *b == d).map(|i| i + 1),
        };

        let adapters = div()
            .id("adapters")
            .max_h(px(240.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_0p5()
            .when(self.found.is_empty(), |d| {
                d.child(
                    div()
                        .p_3()
                        .text_sm()
                        .text_color(p.muted)
                        .child("No adapter found. Plug one in and scan again."),
                )
            })
            .children(self.found.iter().enumerate().map(|(i, c)| {
                let active = i == self.chosen;
                let icon = match c.spec {
                    TransportSpec::Virtual => IconName::Repeat,
                    TransportSpec::Replay { .. } => IconName::FileText,
                    _ => IconName::Usb,
                };
                div()
                    .id(("adapter", i))
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .px_2p5()
                    .py_2()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(p.accent_soft))
                    .when(!active, |d| d.hover(|d| d.bg(p.p3)))
                    .child(ui::icon(icon, 15., if active { p.accent } else { p.muted }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().truncate().child(c.label.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .text_color(p.dim)
                                    .child(c.detail.clone()),
                            ),
                    )
                    .when(active, |d| {
                        d.child(ui::icon(IconName::Check, 14., p.accent))
                    })
                    .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                        this.chosen = i;
                        if ev.click_count() > 1 {
                            this.connect(cx);
                        }
                        cx.notify();
                    }))
            }));

        div()
            .w(px(380.))
            .flex()
            .flex_col()
            .gap_3()
            .p_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Connection"))
                    .child(
                        Button::new("rescan")
                            .xsmall()
                            .ghost()
                            .icon(IconName::RefreshCw)
                            .label("Scan")
                            .on_click(cx.listener(|this, _, _, cx| this.rescan(cx))),
                    ),
            )
            .child(adapters)
            .when(needs_rate, |d| {
                d.child(ui::field(
                    "Bit rate",
                    TabBar::new("nominal")
                        .segmented()
                        .small()
                        .when_some(at_nominal, |t, i| t.selected_index(i))
                        .children(nominal.iter().map(|b| Tab::new().label(short_rate(*b))))
                        .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                            this.nominal = nominal[*ix];
                            cx.notify();
                        })),
                    cx,
                ))
            })
            .when(needs_rate && may_fd, |d| {
                d.child(ui::field(
                    "CAN FD data rate",
                    TabBar::new("data")
                        .segmented()
                        .small()
                        .when_some(at_data, |t, i| t.selected_index(i))
                        .child(Tab::new().label("Off"))
                        .children(
                            DATA_BITRATES
                                .iter()
                                .map(|b| Tab::new().label(short_rate(*b))),
                        )
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            this.data = ix.checked_sub(1).map(|i| DATA_BITRATES[i]);
                            cx.notify();
                        })),
                    cx,
                ))
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .pt_1()
                    .child(
                        Button::new("replay")
                            .small()
                            .ghost()
                            .icon(IconName::FileText)
                            .label("Replay a log…")
                            .on_click(cx.listener(|this, _, window, cx| this.replay(window, cx))),
                    )
                    .child(div().flex_1())
                    .when(up, |d| {
                        d.child(
                            Button::new("disconnect")
                                .small()
                                .ghost()
                                .label("Disconnect")
                                .on_click(cx.listener(|this, _, _, cx| this.disconnect(cx))),
                        )
                    })
                    .child(
                        Button::new("go")
                            .small()
                            .primary()
                            .disabled(chosen.is_none())
                            .label("Connect")
                            .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                    ),
            )
    }
}
