//! The window: a top bar (brand, channels, record, command search), a
//! sidebar (pages, channels, what we transmit, rules), the page, and a status
//! bar. Each page draws its own main area and right-hand column.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Anchor, App, Context, Entity, FocusHandle, Focusable, FontWeight, Image, ImageFormat,
    PathPromptOptions, SharedString, Subscription, Window, div, img, prelude::*, px, relative,
};
use gpui_component::{
    ActiveTheme, Sizable, TitleBar, WindowExt,
    button::{Button, ButtonVariants},
    notification::Notification,
    popover::Popover,
    tooltip::Tooltip,
};
use gpui_kit_assets::IconName;
use toucanet::session::Link;
use toucanet::transport::TransportSpec;

use crate::bench::{Bench, BenchEvent, Channel};
use crate::connect::{ConnectView, Dismiss};
use crate::flash::FlashView;
use crate::palette::{self, Cmd};
use crate::plot::PlotView;
use crate::rules::{RulesView, ShowMessage};
use crate::theme::{Pal, pal};
use crate::traffic::{NewRule, TrafficView};
use crate::ui;
use crate::{
    BAR_H, Connect, Help, OpenDbc, OpenRules, Palette, SendSelected, ShowFlash, ShowPlot,
    ShowRules, ShowTraffic, ToggleLog,
};

static LOGO: &[u8] = include_bytes!("../assets/pelican.png");

/// A rule that fired this recently lights the Rules badge.
const FIRED_RECENTLY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Traffic,
    Plot,
    Rules,
    Flash,
}

const PAGES: [(Page, &str, IconName, &str); 4] = [
    (Page::Traffic, "Traffic", IconName::Activity, "⌘1"),
    (Page::Plot, "Plot", IconName::ChartLine, "⌘2"),
    (Page::Rules, "Rules", IconName::Workflow, "⌘3"),
    (Page::Flash, "Flash", IconName::Zap, "⌘4"),
];

pub struct Workspace {
    bench: Entity<Bench>,
    focus: FocusHandle,
    page: Page,
    traffic: Entity<TrafficView>,
    plot: Entity<PlotView>,
    rules: Entity<RulesView>,
    flash: Entity<FlashView>,
    connect: Entity<ConnectView>,
    /// The channel whose settings are open.
    connect_open: Option<u32>,
    logo: Arc<Image>,
    _subs: Vec<Subscription>,
}

impl Workspace {
    pub fn new(files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let bench = cx.new(|cx| Bench::new(files, cx));
        let traffic = cx.new(|cx| TrafficView::new(bench.clone(), window, cx));
        let plot = cx.new(|cx| PlotView::new(bench.clone(), window, cx));
        let rules = cx.new(|cx| RulesView::new(bench.clone(), window, cx));
        let flash = cx.new(|cx| FlashView::new(bench.clone(), window, cx));
        let connect = cx.new(|cx| ConnectView::new(bench.clone(), window, cx));
        let subs = vec![
            cx.observe(&bench, |_, _, cx| cx.notify()),
            cx.subscribe_in(&bench, window, |_, _, ev: &BenchEvent, window, cx| {
                if let BenchEvent::Failed(e) = ev {
                    window.push_notification(Notification::error(e.clone()), cx);
                }
            }),
            cx.subscribe(&connect, |this, _, _: &Dismiss, cx| {
                this.connect_open = None;
                cx.notify();
            }),
            cx.subscribe_in(&rules, window, |this, _, ev: &ShowMessage, window, cx| {
                let ShowMessage(channel, message) = ev;
                if message.is_empty() {
                    this.bench.update(cx, |b, _| b.shown = [*channel].into());
                    this.show(Page::Traffic, window, cx);
                } else {
                    this.run(Cmd::Select(*channel, message.clone()), window, cx);
                }
            }),
            cx.subscribe_in(&traffic, window, |this, _, ev: &NewRule, window, cx| {
                let id = this.bench.update(cx, |b, cx| b.add_rule(ev.0.clone(), cx));
                this.edit_rule(id, window, cx);
            }),
        ];
        let focus = cx.focus_handle();
        traffic.update(cx, |t, cx| t.focus(window, cx));
        Self {
            bench,
            focus,
            page: Page::Traffic,
            traffic,
            plot,
            rules,
            flash,
            connect,
            connect_open: None,
            logo: Arc::new(Image::from_bytes(ImageFormat::Png, LOGO.to_vec())),
            _subs: subs,
        }
    }

    pub fn bench<'a>(&self, cx: &'a App) -> &'a Bench {
        self.bench.read(cx)
    }

    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        match page {
            Page::Traffic => self.traffic.update(cx, |t, cx| t.focus(window, cx)),
            Page::Plot => self.plot.update(cx, |p, cx| p.focus(window, cx)),
            Page::Rules => self.rules.update(cx, |r, cx| r.focus(window, cx)),
            Page::Flash => self.focus.focus(window, cx),
        }
        cx.notify();
    }

    /// Run a palette command.
    pub fn run(&mut self, cmd: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            Cmd::Action(action) => {
                // The palette's dialog had focus; act from the window.
                self.focus.focus(window, cx);
                window.dispatch_action(action, cx);
            }
            Cmd::Select(channel, name) => {
                self.show(Page::Traffic, window, cx);
                self.traffic
                    .update(cx, |t, cx| t.select_name(channel, &name, window, cx));
            }
            Cmd::Transmit(channel, name) => {
                self.bench
                    .update(cx, |b, cx| b.add_transmit(channel, &name, cx));
                self.run(Cmd::Select(channel, name), window, cx);
            }
            Cmd::SendOnce(channel, name) => self.on_channel(channel, cx, |c| c.send_once(&name)),
            Cmd::StopCyclic(channel, name) => self.on_channel(channel, cx, |c| {
                c.session.stop_cyclic(&name);
            }),
            Cmd::Plot {
                channel,
                message,
                signal,
                unit,
            } => self.on_channel(channel, cx, |c| {
                c.session.plot.toggle(&message, &signal, &unit);
            }),
            Cmd::ToggleRule(id) => self.bench.update(cx, |b, cx| {
                b.edit_rule(id, |r| r.enabled = !r.enabled, cx);
            }),
            Cmd::EditRule(id) => self.edit_rule(id, window, cx),
            Cmd::AddChannel => self.add_channel(window, cx),
            Cmd::Channel(id) => self.open_channel(id, window, cx),
            Cmd::AddDbc(id) => self.add_dbc(id, window, cx),
        }
    }

    fn on_channel(&self, id: u32, cx: &mut Context<Self>, act: impl FnOnce(&mut Channel)) {
        self.bench.update(cx, |b, cx| {
            b.channel_mut(id).map(act);
            cx.notify();
        });
    }

    fn edit_rule(&mut self, id: u16, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Page::Rules, window, cx);
        self.rules.update(cx, |r, cx| r.select(id, window, cx));
    }

    fn add_dbc(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        let bench = self.bench.clone();
        pick_file(window, cx, "Add a DBC", move |path, cx| {
            bench.update(cx, |b, cx| b.add_dbc(id, &path, cx));
        });
    }

    fn open_dbc(&mut self, _: &OpenDbc, window: &mut Window, cx: &mut Context<Self>) {
        let bench = self.bench.read(cx);
        if bench.several() {
            palette::open(cx.entity(), "Add a DBC to ", window, cx);
        } else {
            self.add_dbc(bench.channels[0].id, window, cx);
        }
    }

    fn open_rules(&mut self, _: &OpenRules, window: &mut Window, cx: &mut Context<Self>) {
        let bench = self.bench.clone();
        pick_file(window, cx, "Open rules", move |path, cx| {
            bench.update(cx, |b, cx| b.load_rules(&path, cx));
        });
    }

    /// The settings of the channel in view, or of the first one.
    fn open_connect(&mut self, _: &Connect, window: &mut Window, cx: &mut Context<Self>) {
        let b = self.bench.read(cx);
        let c = b.channels.iter().find(|c| b.shown.contains(&c.id));
        let id = c.unwrap_or(&b.channels[0]).id;
        self.open_channel(id, window, cx);
    }

    fn open_channel(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.connect.update(cx, |c, cx| c.show(id, window, cx));
        self.connect_open = Some(id);
        cx.notify();
    }

    fn add_channel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.bench.update(cx, |b, cx| b.add_channel(cx));
        self.open_channel(id, window, cx);
    }

    fn toggle_log(&mut self, _: &ToggleLog, _: &mut Window, cx: &mut Context<Self>) {
        self.bench.update(cx, |b, cx| b.toggle_log(cx));
    }

    fn send_selected(&mut self, _: &SendSelected, _: &mut Window, cx: &mut Context<Self>) {
        self.traffic.update(cx, |t, cx| t.send_selected(cx));
    }

    fn palette(&mut self, _: &Palette, window: &mut Window, cx: &mut Context<Self>) {
        palette::open(cx.entity(), "", window, cx);
    }

    fn help(&mut self, _: &Help, window: &mut Window, cx: &mut Context<Self>) {
        window.open_dialog(cx, |dialog, _, cx| {
            dialog
                .title("Keyboard shortcuts")
                .w(px(600.))
                .child(help_grid(cx))
        });
    }

    // ---- top bar ---------------------------------------------------------

    fn top_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let narrow = ui::narrow(window);
        let bench = self.bench.read(cx);
        let logging = bench.logging();
        let elapsed = bench
            .log_started
            .map(|t| {
                let secs = t.elapsed().as_secs();
                format!("{:02}:{:02}", secs / 60, secs % 60)
            })
            .unwrap_or_default();
        let brand = div()
            .flex()
            .items_center()
            .gap_2()
            .child(img(self.logo.clone()).size(px(20.)).rounded(px(5.)))
            .when(!narrow, |d| {
                d.child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(13.5))
                        .child("pelican"),
                )
            });

        let chips: Vec<_> = bench
            .channels
            .iter()
            .map(|c| self.chip(c, narrow, cx))
            .collect();
        let several = bench.several();

        let record = Button::new("record")
            .small()
            .outline()
            .when(logging, |b| b.border_color(p.red).text_color(p.red))
            .tooltip("Record every frame to a candump .log (⌘L)")
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(ui::dot(if logging { p.red } else { p.muted }))
                    .child(if logging {
                        SharedString::from(elapsed)
                    } else {
                        "Record".into()
                    })
                    .when(!narrow && !logging, |d| d.child(ui::kbd("⌘L", cx))),
            )
            .on_click(cx.listener(|this, _, w, cx| this.toggle_log(&ToggleLog, w, cx)));

        let search = Button::new("search")
            .small()
            .ghost()
            .border_1()
            .border_color(p.line2)
            .bg(p.p2)
            .tooltip("Search or run a command (⌘K)")
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(!narrow, |d| d.w(px(226.)))
                    .child(ui::icon(IconName::Search, 13., p.muted))
                    .when(!narrow, |d| {
                        d.child(
                            div()
                                .flex_1()
                                .text_color(p.muted)
                                .child("Search or run a command"),
                        )
                        .child(ui::kbd("⌘K", cx))
                    }),
            )
            .on_click(cx.listener(|this, _, w, cx| this.palette(&Palette, w, cx)));

        TitleBar::new().h(px(BAR_H)).child(
            div()
                .w_full()
                .h_full()
                .flex()
                .items_center()
                .pr_3()
                .child(
                    div()
                        .flex_none()
                        .when(!several, |d| d.flex_1())
                        .flex()
                        .child(brand),
                )
                .child(
                    div()
                        .id("channels")
                        .min_w_0()
                        .when(several, |d| d.flex_1().pl_5())
                        .overflow_x_scroll()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .children(chips)
                        .child(
                            Button::new("add-channel")
                                .small()
                                .ghost()
                                .icon(IconName::Plus)
                                .when(!narrow && several, |b| b.label("Channel"))
                                .tooltip("Add a channel: another adapter with its own DBC files")
                                .on_click(cx.listener(|this, _, w, cx| this.add_channel(w, cx))),
                        ),
                )
                .child(
                    div()
                        .when(!several, |d| d.flex_1())
                        .flex_none()
                        .pl_3()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(record)
                        .child(search)
                        .child(
                            Button::new("help")
                                .small()
                                .ghost()
                                .icon(IconName::CircleQuestionMark)
                                .tooltip("Keyboard shortcuts (?)")
                                .on_click(cx.listener(|this, _, w, cx| this.help(&Help, w, cx))),
                        ),
                ),
        )
    }

    /// A channel, with its settings under it: its name, or the whole
    /// connection while it is the only one.
    fn chip(&self, c: &Channel, narrow: bool, cx: &Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let id = c.id;
        let several = self.bench.read(cx).several();
        let text = if several {
            c.cfg.name.clone()
        } else {
            link_text(c)
        };
        let entity = cx.entity().downgrade();
        let connect = self.connect.clone();
        Popover::new(("channel", id as usize))
            .anchor(if several {
                Anchor::TopLeft
            } else {
                Anchor::TopCenter
            })
            .open(self.connect_open == Some(id))
            .on_open_change(move |open, window, cx| {
                let open = *open;
                entity
                    .update(cx, |this, cx| {
                        if open {
                            this.open_channel(id, window, cx);
                        } else if this.connect_open == Some(id) {
                            this.connect_open = None;
                            cx.notify();
                        }
                    })
                    .ok();
            })
            .trigger(
                Button::new(("chip", id as usize))
                    .ghost()
                    .small()
                    .rounded_full()
                    .border_1()
                    .border_color(p.line2)
                    .bg(p.p2)
                    .px_3()
                    .max_w(px(match (several, narrow) {
                        (true, _) => 170.,
                        (false, true) => 300.,
                        (false, false) => 440.,
                    }))
                    .tooltip(if several {
                        link_text(c)
                    } else {
                        "Adapter, bit rate and DBC files (⇧⌘K)".into()
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(ui::chan_dot(c, cx))
                            .child(div().truncate().text_size(px(12.5)).child(text))
                            .child(ui::icon(IconName::ChevronDown, 13., p.dim)),
                    ),
            )
            .content(move |_, _, _| connect.clone())
    }

    // ---- sidebar ---------------------------------------------------------

    fn sidebar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let narrow = ui::narrow(window);
        let bench = self.bench.read(cx);
        let fired = bench.rules.iter().any(|r| {
            r.rule
                .last_fired
                .is_some_and(|t| t.elapsed() < FIRED_RECENTLY)
        });
        let flash_pct = flashing(bench).map(|r| format!("{:.0}%", r * 100.0));
        let plotted = bench.channels.iter().map(|c| c.session.plot.series.len());
        let plotted: usize = plotted.sum();
        let count = |n: usize| (n > 0).then(|| n.to_string());
        let badges: [(Option<String>, bool); 4] = [
            (None, false),
            (count(plotted), false),
            (count(bench.rules.len()), fired),
            (flash_pct, false),
        ];
        let mono = cx.theme().mono_font_family.clone();

        let nav =
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .children(PAGES.iter().zip(badges).map(
                    |((page, label, icon, keys), (badge, lit))| {
                        let (page, label, keys) = (*page, *label, *keys);
                        let active = page == self.page;
                        div()
                            .id(label)
                            .h(px(30.))
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .px_2p5()
                            .when(narrow, |d| d.justify_center().px_0())
                            .rounded(px(7.))
                            .cursor_pointer()
                            .text_color(if active { p.text } else { p.muted })
                            .when(active, |d| d.bg(p.p3))
                            .when(!active, |d| d.hover(|d| d.bg(p.p2)))
                            .child(ui::icon(
                                *icon,
                                15.,
                                if active { p.accent } else { p.muted },
                            ))
                            .when(!narrow, |d| {
                                d.child(div().flex_1().child(label))
                                    .when(lit, |d| d.child(ui::dot(p.green).size(px(6.))))
                                    .when_some(badge, |d, b| {
                                        d.child(
                                            div()
                                                .text_xs()
                                                .text_color(p.dim)
                                                .font_family(mono.clone())
                                                .child(b),
                                        )
                                    })
                            })
                            .tooltip(move |window, cx| {
                                Tooltip::new(format!("{label}  {keys}")).build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _, w, cx| this.show(page, w, cx)))
                    },
                ));

        div()
            .id("sidebar")
            .flex_none()
            .w(px(if narrow { 56. } else { 216. }))
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_5()
            .p_2()
            .pt_3()
            .bg(p.p1)
            .border_r_1()
            .border_color(p.line)
            .child(nav)
            .when(!narrow, |d| {
                d.child(self.channel_list(&p, cx))
                    .child(self.transmit_list(&p, cx))
                    .child(self.rules_file(&p, cx))
            })
    }

    fn transmit_list(&self, p: &Pal, cx: &mut Context<Self>) -> impl IntoElement {
        let bench = self.bench.read(cx);
        let several = bench.several();
        let selected = self.traffic.read(cx).selected_tx();
        let selected = selected.map(|(c, n)| (c, n.to_string()));
        let mono = cx.theme().mono_font_family.clone();
        let rows: Vec<_> = bench
            .channels
            .iter()
            .filter(|c| bench.shows(c.id))
            .flat_map(|c| c.transmit().into_iter().map(move |name| (c, name)))
            .enumerate()
            .map(|(i, (c, name))| {
                let (s, channel) = (&c.session, c.id);
                let id = s
                    .message(&name)
                    .map(|m| toucanet::canid::display(m.id))
                    .unwrap_or_default();
                let cyclic = s.cyclic.get(&name).map(|c| c.period.as_millis());
                let count = c.sent_count(&name);
                let active = selected == Some((channel, name.clone()));
                let line = match cyclic {
                    Some(ms) => format!("every {ms} ms · {} sent", ui::thousands(count)),
                    None if count > 0 => format!("not sending · {} sent", ui::thousands(count)),
                    None => "not sending · ⌘↩ sends once".into(),
                };
                div()
                    .id(("tx", i))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(p.accent_soft))
                    .when(!active, |d| d.hover(|d| d.bg(p.p2)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(several, |d| d.child(ui::dot(c.color()).size(px(7.))))
                            .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.dim)
                                    .font_family(mono.clone())
                                    .child(id),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .text_color(if cyclic.is_some() { p.green } else { p.dim })
                            .when(cyclic.is_some(), |d| d.child(ui::dot(p.green).size(px(6.))))
                            .child(div().truncate().child(line)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run(Cmd::Select(channel, name.clone()), window, cx)
                    }))
            })
            .collect();
        let empty = rows.is_empty();
        let has_db = bench.channels.iter().any(|c| !c.session.db.is_empty());
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pl_2p5()
                    .child(ui::section("Transmit", cx))
                    .child(
                        Button::new("add-tx")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Plus)
                            .tooltip("Add a message to send")
                            .on_click(cx.listener(|_, _, window, cx| {
                                palette::open(cx.entity(), "Transmit ", window, cx);
                            })),
                    ),
            )
            .when(empty, |d| {
                d.child(
                    div()
                        .px_2p5()
                        .text_xs()
                        .line_height(px(17.))
                        .text_color(p.dim)
                        .child(if has_db {
                            "Nothing to send yet. Add a message with +."
                        } else {
                            "Add a DBC to send its messages."
                        }),
                )
            })
            .children(rows)
    }

    /// Each network and the files describing it.
    fn channel_list(&self, p: &Pal, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<_> = self
            .bench
            .read(cx)
            .channels
            .iter()
            .map(|c| {
                let id = c.id;
                let files: Vec<String> = c.cfg.dbc.iter().map(|f| ui::file_name(f)).collect();
                let none = files.is_empty();
                div()
                    .id(("net", id as usize))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|d| d.bg(p.p2))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(ui::chan_dot(c, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(c.cfg.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .pl_4()
                            .text_xs()
                            .truncate()
                            .text_color(p.dim)
                            .child(if none {
                                "No DBC yet".to_string()
                            } else {
                                files.join(", ")
                            }),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| this.open_channel(id, w, cx)))
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pl_2p5()
                    .child(ui::section("Channels", cx))
                    .child(
                        Button::new("add-net")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Plus)
                            .tooltip("Add a channel")
                            .on_click(cx.listener(|this, _, w, cx| this.add_channel(w, cx))),
                    ),
            )
            .children(rows)
    }

    fn rules_file(&self, p: &Pal, cx: &mut Context<Self>) -> impl IntoElement {
        let bench = self.bench.read(cx);
        let name = match &bench.rules_path {
            Some(path) => ui::file_name(path),
            None => "Open rules…".into(),
        };
        let detail = if bench.unsaved { "not saved" } else { "" };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().px_2p5().child(ui::section("Rules file", cx)))
            .child(
                div()
                    .id("file-rules")
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|d| d.bg(p.p2))
                    .child(ui::icon(IconName::File, 14., p.dim))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(div().text_xs().text_color(p.amber).child(detail))
                    .on_click(cx.listener(|this, _, w, cx| this.open_rules(&OpenRules, w, cx))),
            )
    }

    // ---- status bar ------------------------------------------------------

    fn status_bar(&self, window: &Window, cx: &App) -> impl IntoElement {
        let p = pal(cx);
        let narrow = ui::narrow(window);
        let bench = self.bench.read(cx);
        let several = bench.several();
        let errors: u64 = bench
            .channels
            .iter()
            .map(|c| c.session.stats.tx_errors)
            .sum();
        let armed = bench.rules.iter().filter(|r| r.rule.enabled).count();
        let fired: u64 = bench.rules.iter().map(|r| r.rule.fired).sum();
        let logged: u64 = bench.channels.iter().map(|c| c.session.stats.logged).sum();
        let gauge = |c: &Channel| {
            let load = c.bus_load();
            let text = load.map_or("—".into(), |l| format!("{:.0}%", l * 100.0));
            let load = load.unwrap_or(0.0);
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .when(!several, |d| d.child("load"))
                .when(!several || !narrow, |d| {
                    d.child(
                        div()
                            .w(px(if several { 28. } else { 46. }))
                            .h(px(4.))
                            .rounded_full()
                            .bg(p.p3)
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(if load > 0.7 { p.amber } else { p.accent })
                                    .w(relative(load as f32)),
                            ),
                    )
                })
                .child(ui::num(text, 4))
        };
        // label, number in a fixed slot, suffix
        let stat = |label: &'static str, value: String, chars: usize, suffix: &'static str| {
            div()
                .flex_none()
                .flex()
                .when(!label.is_empty(), |d| d.child(div().mr_1().child(label)))
                .child(ui::num(value, chars))
                .when(!suffix.is_empty(), |d| {
                    // a unit like "/s" hugs its number, a word does not
                    d.child(
                        div()
                            .when(!suffix.starts_with('/'), |d| d.ml_1())
                            .child(suffix),
                    )
                })
        };
        div()
            .flex_none()
            .h(px(26.))
            .flex()
            .items_center()
            .gap_4()
            .px_3()
            .bg(p.p1)
            .border_t_1()
            .border_color(p.line)
            .text_size(px(11.5))
            .text_color(p.muted)
            .when(!several, |d| {
                let c = &bench.channels[0];
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(ui::chan_dot(c, cx).size(px(7.)))
                        .child(match c.session.link {
                            Link::Up => "Connected",
                            Link::Retrying => "Reconnecting",
                            Link::Down => "Not connected",
                        }),
                )
                .child(stat("rx", format!("{:.0}", c.rates.0), 4, "/s"))
                .child(stat("tx", format!("{:.0}", c.rates.1), 4, "/s"))
                .child(gauge(c))
            })
            .when(several, |d| {
                d.children(bench.channels.iter().map(|c| {
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(ui::chan_dot(c, cx).size(px(7.)))
                        .when(!narrow, |d| {
                            d.child(div().max_w(px(90.)).truncate().child(c.cfg.name.clone()))
                        })
                        .child(stat("", format!("{:.0}", c.rates.0 + c.rates.1), 4, "/s"))
                        .child(gauge(c))
                }))
            })
            .child(
                stat(
                    "",
                    ui::thousands(errors),
                    4,
                    if errors == 1 { "error" } else { "errors" },
                )
                .when(errors > 0, |d| d.text_color(p.red)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(p.dim)
                    .child(bench.status.clone()),
            )
            .when(!narrow && armed > 0, |d| {
                d.child(
                    stat("", armed.to_string(), 2, "rules armed ·")
                        .child(div().ml_1().child(ui::num(ui::thousands(fired), 3)))
                        .child(div().ml_1().child("fired")),
                )
            })
            .when_some(flashing(bench), |d, r| {
                d.child(stat("Flashing", format!("{:.0}%", r * 100.0), 4, "").text_color(p.amber))
            })
            .when(bench.logging(), |d| {
                d.child(stat("●", ui::thousands(logged), 9, "frames logged").text_color(p.red))
            })
    }
}

/// How far a flash running on any channel is, 0..1.
fn flashing(bench: &Bench) -> Option<f64> {
    let run = bench.channels.iter().find_map(|c| {
        let run = c.session.flash.as_ref()?;
        run.result.is_none().then_some(run)
    })?;
    Some(run.summary().1.unwrap_or(0.0))
}

/// A channel's connection: adapter · bit rate · FD.
fn link_text(c: &Channel) -> String {
    let s = &c.session;
    let Some(spec) = s.spec.as_ref().filter(|_| s.link != Link::Down) else {
        return "Not connected · choose an adapter".into();
    };
    let mut parts = vec![s.link_label.clone()];
    if let Some(b) = TransportSpec::bitrate(spec) {
        parts.push(toucanet::fmt_bitrate(b));
    }
    if let Some(d) = spec.data_bitrate() {
        parts.push(format!("FD {}", toucanet::fmt_bitrate(d)));
    }
    parts.join(" · ")
}

/// Every key, for the `?` dialog. Keep in sync with `bind_keys` and the
/// README.
pub const KEYS: [(&str, &str); 17] = [
    ("⌘K", "Search or run a command"),
    ("⇧⌘K", "Channel: adapter, bit rate, DBC files"),
    ("⌘1 … ⌘4", "Traffic, Plot, Rules, Flash"),
    ("⌘O", "Add a DBC"),
    ("⇧⌘O", "Open rules"),
    ("⌘L", "Start / stop recording"),
    ("⌘↩", "Send the selected message once"),
    ("/", "Filter the traffic"),
    ("↑ ↓  j k", "Previous / next row"),
    ("Space", "Pause / resume the table or plot"),
    ("⌘S", "Save the rules"),
    ("⌫", "Delete the selected rule"),
    ("⇧ click", "Several networks in a network filter"),
    ("⌘= ⌘-", "Shorter / longer plot window"),
    ("Esc", "Clear the filter, close a dialog"),
    ("?", "These shortcuts"),
    ("⌘Q", "Quit"),
];

fn help_grid(cx: &App) -> impl IntoElement {
    let p = pal(cx);
    div()
        .grid()
        .grid_cols(2)
        .gap_x_6()
        .gap_y_2()
        .children(KEYS.iter().map(|(keys, what)| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().w(px(84.)).flex().child(ui::kbd(*keys, cx)))
                .child(div().text_sm().text_color(p.muted).child(*what))
        }))
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let page = match self.page {
            Page::Traffic => self.traffic.clone().into_any_element(),
            Page::Plot => self.plot.clone().into_any_element(),
            Page::Rules => self.rules.clone().into_any_element(),
            Page::Flash => self.flash.clone().into_any_element(),
        };
        div()
            .key_context("Workspace")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::open_dbc))
            .on_action(cx.listener(Self::open_rules))
            .on_action(cx.listener(Self::open_connect))
            .on_action(cx.listener(Self::toggle_log))
            .on_action(cx.listener(Self::send_selected))
            .on_action(cx.listener(Self::palette))
            .on_action(cx.listener(Self::help))
            .on_action(cx.listener(|this, _: &ShowTraffic, w, cx| this.show(Page::Traffic, w, cx)))
            .on_action(cx.listener(|this, _: &ShowPlot, w, cx| this.show(Page::Plot, w, cx)))
            .on_action(cx.listener(|this, _: &ShowRules, w, cx| this.show(Page::Rules, w, cx)))
            .on_action(cx.listener(|this, _: &ShowFlash, w, cx| this.show(Page::Flash, w, cx)))
            .size_full()
            .flex()
            .flex_col()
            .bg(p.bg)
            .text_color(p.text)
            .text_size(px(13.))
            .font_features(ui::tabular())
            .child(self.top_bar(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.sidebar(window, cx))
                    .child(div().flex_1().min_w_0().h_full().child(page)),
            )
            .child(self.status_bar(window, cx))
    }
}

/// Ask for one file, then hand it to `then` on the main thread.
pub fn pick_file(
    window: &mut Window,
    cx: &mut App,
    prompt: &str,
    then: impl FnOnce(PathBuf, &mut App) + 'static,
) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(SharedString::from(prompt.to_string())),
    });
    window
        .spawn(cx, async move |cx| {
            if let Ok(Ok(Some(mut paths))) = paths.await
                && let Some(path) = paths.pop()
            {
                cx.update(|_, cx| then(path, cx)).ok();
            }
        })
        .detach();
}
