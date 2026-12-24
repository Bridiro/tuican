//! The popover under a channel's chip in the top bar: its name and colour,
//! every adapter found, what each known telecan server offers, the bit rates,
//! a log to replay as if it were a bus, and the DBC files that describe it.

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, SharedString, Subscription, Window,
    div, prelude::*, px,
};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    tab::{Tab, TabBar},
};
use gpui_kit_assets::IconName;
use toucanet::remote::{self, Address, servers};
use toucanet::session::Link;
use toucanet::transport::spec::{COMMON_BITRATES, DATA_BITRATES};
use toucanet::transport::{TransportSpec, discover};

use crate::bench::{Bench, Channel};
use crate::theme::{self, pal};
use crate::ui;
use crate::workspace::pick_file;

/// Asks the owner to close the popover.
pub struct Dismiss;

/// A telecan server and what it answered.
struct Server {
    /// `host:port`.
    name: String,
    /// `None` while it is being asked.
    answer: Option<Result<Vec<discover::Candidate>, String>>,
}

pub struct ConnectView {
    bench: Entity<Bench>,
    /// The channel it is open for.
    channel: u32,
    name: Entity<InputState>,
    name_problem: Option<String>,
    found: Vec<discover::Candidate>,
    servers: Vec<Server>,
    chosen: Option<TransportSpec>,
    /// Counts scans, so a late answer to an old one is not mixed in.
    scan: usize,
    /// The address field, shown once "Add server" is pressed.
    address: Entity<InputState>,
    adding: bool,
    /// Why the address was not taken.
    problem: Option<String>,
    nominal: u32,
    /// The CAN FD data rate; `None` is classic CAN.
    data: Option<u32>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<Dismiss> for ConnectView {}

impl ConnectView {
    pub fn new(bench: Entity<Bench>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("telecan://KEY@HOST"));
        let subs = vec![
            cx.subscribe_in(
                &address,
                window,
                |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } => this.add_server(window, cx),
                    InputEvent::Change => {
                        this.problem = None;
                        cx.notify();
                    }
                    _ => {}
                },
            ),
            cx.subscribe(&name, |this, name, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let (id, name) = (this.channel, name.read(cx).value());
                    let done = this
                        .bench
                        .update(cx, |b, cx| b.rename_channel(id, &name, cx));
                    this.name_problem = done.err();
                    cx.notify();
                }
            }),
        ];
        Self {
            bench,
            channel: 0,
            name,
            name_problem: None,
            found: Vec::new(),
            servers: Vec::new(),
            chosen: None,
            scan: 0,
            address,
            adding: false,
            problem: None,
            nominal: 500_000,
            data: None,
            _subs: subs,
        }
    }

    fn target<'a>(&self, cx: &'a App) -> &'a Channel {
        let b = self.bench.read(cx);
        b.channel(self.channel).unwrap_or(&b.channels[0])
    }

    /// Get ready to be shown for a channel.
    pub fn show(&mut self, channel: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.channel = channel;
        let cfg = self.target(cx).cfg.clone();
        self.chosen = cfg.interface;
        self.nominal = cfg.bitrate;
        self.data = cfg.data_bitrate;
        self.name_problem = None;
        self.adding = false;
        self.name
            .update(cx, |i, cx| i.set_value(cfg.name, window, cx));
        self.rescan(cx);
    }

    /// Look for adapters again, here and on every known server.
    fn rescan(&mut self, cx: &mut Context<Self>) {
        self.scan += 1;
        self.found = discover::scan(self.nominal);
        self.servers = Vec::new();
        for name in servers::list() {
            self.ask(name, cx);
        }
        self.settle_choice(cx);
        cx.notify();
    }

    /// Ask one server for its interfaces, off the UI thread.
    fn ask(&mut self, name: String, cx: &mut Context<Self>) {
        let scan = self.scan;
        self.servers.retain(|s| s.name != name);
        self.servers.push(Server {
            name: name.clone(),
            answer: None,
        });
        let task = cx.background_spawn({
            let name = name.clone();
            async move { remote::scan(&name) }
        });
        cx.spawn(async move |this, cx| {
            let answer = task.await;
            this.update(cx, |this, cx| {
                if this.scan == scan
                    && let Some(s) = this.servers.iter_mut().find(|s| s.name == name)
                {
                    s.answer = Some(answer);
                    this.settle_choice(cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn offered(&self) -> impl Iterator<Item = &discover::Candidate> {
        let remote = self
            .servers
            .iter()
            .filter_map(|s| s.answer.as_ref()?.as_ref().ok())
            .flatten();
        self.found.iter().chain(remote)
    }

    /// Keep the choice on something that exists: what was chosen if it is
    /// there or may still turn up, else the first adapter nobody uses.
    fn settle_choice(&mut self, cx: &App) {
        if let Some(chosen) = &self.chosen {
            if self.offered().any(|c| c.spec.same_device(chosen)) {
                return;
            }
            if let TransportSpec::Remote { server, .. } = chosen
                && self
                    .servers
                    .iter()
                    .any(|s| s.name == *server && s.answer.is_none())
            {
                return;
            }
        }
        let bench = self.bench.read(cx);
        let free = |c: &&discover::Candidate| bench.user_of(&c.spec, Some(self.channel)).is_none();
        self.chosen = self.found.iter().find(free).map(|c| c.spec.clone());
    }

    fn add_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let added = self
            .address
            .read(cx)
            .value()
            .parse::<Address>()
            .and_then(|a| servers::add(&a).map(|()| a.server));
        match added {
            Ok(name) => {
                self.address.update(cx, |i, cx| i.set_value("", window, cx));
                self.adding = false;
                self.problem = None;
                self.ask(name, cx);
            }
            Err(e) => self.problem = Some(e),
        }
        cx.notify();
    }

    fn forget(&mut self, name: &str, cx: &mut Context<Self>) {
        match servers::forget(name) {
            Ok(()) => self.servers.retain(|s| s.name != name),
            Err(e) => self.problem = Some(e),
        }
        self.settle_choice(cx);
        cx.notify();
    }

    fn spec(&self) -> Option<TransportSpec> {
        let chosen = self.chosen.as_ref()?;
        // Only what a scan showed: a server may still be answering.
        let spec = self
            .offered()
            .find(|c| c.spec.same_device(chosen))?
            .spec
            .clone();
        if !spec.needs_bitrate() {
            return Some(spec);
        }
        let fd = spec.may_do_fd();
        Some(
            spec.with_bitrate(self.nominal)
                .with_data_bitrate(self.data.filter(|_| fd)),
        )
    }

    /// One interface, here or on a server.
    fn row(
        &self,
        id: impl Into<SharedString>,
        c: &discover::Candidate,
        cx: &Context<Self>,
    ) -> AnyElement {
        let p = pal(cx);
        let active = self
            .chosen
            .as_ref()
            .is_some_and(|chosen| chosen.same_device(&c.spec));
        let icon = match &c.spec {
            TransportSpec::Virtual => IconName::Repeat,
            TransportSpec::Replay { .. } => IconName::FileText,
            TransportSpec::Remote { interface, .. } if interface == "virtual" => IconName::Repeat,
            _ => IconName::Usb,
        };
        let used = self.bench.read(cx).user_of(&c.spec, Some(self.channel));
        let detail = used.map_or(c.detail.clone(), |by| format!("open as {by}"));
        let free = used.is_none();
        let spec = c.spec.clone();
        div()
            .id(id.into())
            .flex()
            .flex_none()
            .items_center()
            .gap_2p5()
            .px_2p5()
            .py_2()
            .rounded(px(7.))
            .when(!free, |d| d.opacity(0.5))
            .when(free, |d| d.cursor_pointer())
            .when(active, |d| d.bg(p.accent_soft))
            .when(!active && free, |d| d.hover(|d| d.bg(p.p3)))
            .child(ui::icon(icon, 15., if active { p.accent } else { p.muted }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().truncate().child(c.label.clone()))
                    .child(div().text_xs().truncate().text_color(p.dim).child(detail)),
            )
            .when(active, |d| {
                d.child(ui::icon(IconName::Check, 14., p.accent))
            })
            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                if !free {
                    return;
                }
                this.chosen = Some(spec.clone());
                if ev.click_count() > 1 {
                    this.connect(cx);
                }
                cx.notify();
            }))
            .into_any_element()
    }

    /// A server's heading, then its interfaces or why there are none.
    fn server(&self, i: usize, s: &Server, cx: &Context<Self>) -> AnyElement {
        let p = pal(cx);
        let name = s.name.clone();
        let note = |text: SharedString, color| {
            div()
                .px_2p5()
                .pb_1()
                .text_xs()
                .text_color(color)
                .child(text)
        };
        let list = div().flex().flex_col().gap_0p5();
        let list = match &s.answer {
            None => list.child(note("Asking for its interfaces…".into(), p.dim)),
            Some(Err(e)) => list.child(note(e.clone().into(), p.red)),
            Some(Ok(found)) => list.children(
                found
                    .iter()
                    .enumerate()
                    .map(|(j, c)| self.row(format!("remote-{i}-{j}"), c, cx)),
            ),
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .mt_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .h(px(26.))
                    .child(ui::icon(IconName::Server, 13., p.dim))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.muted)
                            .child(remote::short(&s.name).to_string()),
                    )
                    .child(
                        Button::new(("forget", i))
                            .xsmall()
                            .ghost()
                            .icon(IconName::X)
                            .tooltip("Forget this server and its key")
                            .on_click(cx.listener(move |this, _, _, cx| this.forget(&name, cx))),
                    ),
            )
            .child(list)
            .into_any_element()
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let Some(spec) = self.spec() else {
            return;
        };
        let id = self.channel;
        self.bench.update(cx, |b, cx| b.connect(id, spec, cx));
        cx.emit(Dismiss);
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        let id = self.channel;
        self.bench.update(cx, |b, cx| b.disconnect(id, cx));
        cx.emit(Dismiss);
    }

    fn replay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (bench, id) = (self.bench.clone(), self.channel);
        cx.emit(Dismiss);
        pick_file(window, cx, "Replay a candump log", move |path, cx| {
            bench.update(cx, |b, cx| {
                b.connect(id, TransportSpec::Replay { path }, cx)
            });
        });
    }

    /// What this channel is called and drawn in.
    fn head(&self, cx: &Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let color = self.target(cx).cfg.color;
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().flex_1().child(Input::new(&self.name).small()))
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .children((0..theme::CHANNELS.len()).map(|k| {
                                let on = k == color;
                                div()
                                    .id(("color", k))
                                    .size(px(20.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(if on {
                                        theme::channel(k)
                                    } else {
                                        gpui::transparent_black()
                                    })
                                    .cursor_pointer()
                                    .child(ui::dot(theme::channel(k)).size(px(12.)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = this.channel;
                                        this.bench.update(cx, |b, cx| b.set_color(id, k, cx));
                                    }))
                            })),
                    ),
            )
            .children(
                self.name_problem
                    .clone()
                    .map(|e| div().text_xs().text_color(p.red).child(e)),
            )
    }

    /// The files describing this network.
    fn dbcs(&self, cx: &Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let files = self.target(cx).cfg.dbc.clone();
        let empty = files.is_empty();
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.muted)
                            .child("DBC files"),
                    )
                    .child(
                        Button::new("add-dbc")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Plus)
                            .label("Add DBC")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let (bench, id) = (this.bench.clone(), this.channel);
                                pick_file(window, cx, "Add a DBC", move |path, cx| {
                                    bench.update(cx, |b, cx| b.add_dbc(id, &path, cx));
                                });
                            })),
                    ),
            )
            .when(empty, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(p.dim)
                        .child("None yet: frames show as raw bytes."),
                )
            })
            .children(files.into_iter().enumerate().map(|(i, path)| {
                div()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::icon(IconName::FileText, 13., p.dim))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(ui::file_name(&path)),
                    )
                    .child(
                        Button::new(("rm-dbc", i))
                            .xsmall()
                            .ghost()
                            .icon(IconName::X)
                            .tooltip("Remove it from this channel")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let (id, path) = (this.channel, path.clone());
                                this.bench.update(cx, |b, cx| b.remove_dbc(id, &path, cx));
                                cx.notify();
                            })),
                    )
            }))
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let chosen = self.spec();
        let needs_rate = chosen.as_ref().is_some_and(TransportSpec::needs_bitrate);
        let may_fd = chosen.as_ref().is_some_and(TransportSpec::may_do_fd);
        let up = self.target(cx).session.link != Link::Down;
        let several = self.bench.read(cx).several();
        let room = window.viewport_size().height - px(crate::BAR_H + 60.);

        // Slowest first reads left to right like a scale.
        let mut nominal: Vec<u32> = COMMON_BITRATES.to_vec();
        nominal.sort_unstable();
        let at_nominal = nominal.iter().position(|b| *b == self.nominal);
        let at_data = match self.data {
            None => Some(0),
            Some(d) => DATA_BITRATES.iter().position(|b| *b == d).map(|i| i + 1),
        };

        // Recordings go last: there can be many, and they are not live.
        let local = |logs: bool| {
            self.found
                .iter()
                .enumerate()
                .filter(move |(_, c)| matches!(c.spec, TransportSpec::Replay { .. }) == logs)
                .map(|(i, c)| self.row(format!("adapter-{i}"), c, cx))
                .collect::<Vec<_>>()
        };
        let adapters = div()
            .id("adapters")
            .max_h(px(260.))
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
            .children(local(false))
            .children(
                self.servers
                    .iter()
                    .enumerate()
                    .map(|(i, s)| self.server(i, s, cx)),
            )
            .when(!self.servers.is_empty(), |d| {
                d.child(div().h_2().flex_none())
            })
            .children(local(true));

        // Adding a server: the address `telecan` prints, pasted whole.
        let add = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.address).small()),
                    )
                    .child(
                        Button::new("add-server")
                            .small()
                            .outline()
                            .label("Add")
                            .on_click(cx.listener(|this, _, w, cx| this.add_server(w, cx))),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(if self.problem.is_some() { p.red } else { p.dim })
                    .child(self.problem.clone().unwrap_or_else(|| {
                        "Paste the address telecan shows on the other machine.".into()
                    })),
            );

        div()
            .id("channel")
            .w(px(400.))
            .max_h(room)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_1()
            .child(self.head(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.5))
                            .text_color(p.muted)
                            .child("Adapter"),
                    )
                    .child(
                        Button::new("new-server")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Server)
                            .label("Add server")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.adding = !this.adding;
                                this.problem = None;
                                if this.adding {
                                    this.address.update(cx, |i, cx| i.focus(window, cx));
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("rescan")
                            .xsmall()
                            .ghost()
                            .icon(IconName::RefreshCw)
                            .label("Scan")
                            .on_click(cx.listener(|this, _, _, cx| this.rescan(cx))),
                    ),
            )
            .when(self.adding, |d| d.child(add))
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
            .child(self.dbcs(cx))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .pt_1()
                    .when(several, |d| {
                        d.child(
                            Button::new("remove-channel")
                                .small()
                                .ghost()
                                .label("Remove")
                                .tooltip("Remove this channel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let id = this.channel;
                                    this.bench.update(cx, |b, cx| b.remove_channel(id, cx));
                                    cx.emit(Dismiss);
                                })),
                        )
                    })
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
