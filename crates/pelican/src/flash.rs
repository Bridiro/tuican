//! Flash: a board running the OpenBLT bootloader, with the options
//! BootCommander has. The form is on the left, the run on the right: its
//! phases, progress and a log. Every field is remembered in the settings.

use std::time::Instant;

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, Hsla, SharedString, Subscription, Window, div,
    prelude::*, px, relative,
};
use gpui_component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
    switch::Switch,
    tab::{Tab, TabBar},
};
use gpui_kit_assets::IconName;
use toucanet::canid;
use toucanet::flash::{Firmware, Phase};
use toucanet::session::Link;
use toucanet::transport::TransportSpec;

use crate::bench::{Bench, BenchEvent};
use crate::theme::{Pal, pal};
use crate::ui;
use crate::workspace::pick_file;

type Names = SelectState<Vec<SharedString>>;

/// t1, t3, t4, t5, t6 (t7 is accepted and unused, as in BootCommander).
const TIMEOUTS: [(&str, &str); 5] = [
    ("t1", "any command"),
    ("t3", "program start"),
    ("t4", "erase"),
    ("t5", "program"),
    ("t6", "each connect attempt"),
];

const FRAMES: [&str; 3] = ["Classic CAN", "CAN FD + BRS", "CAN FD, no BRS"];

const STEPS: [(&str, Phase); 5] = [
    ("Connect", Phase::Connecting),
    ("Unlock", Phase::Unlocking),
    ("Erase", Phase::Erasing),
    ("Program", Phase::Programming),
    ("Start", Phase::Finishing),
];

/// What the run panel has written down about the current run.
#[derive(Default)]
struct RunLog {
    started: Option<Instant>,
    phase: Option<Phase>,
    finished: bool,
    lines: Vec<(f64, String)>,
}

pub struct FlashView {
    bench: Entity<Bench>,
    tx_id: Entity<InputState>,
    rx_id: Entity<InputState>,
    tx_pick: Entity<Names>,
    rx_pick: Entity<Names>,
    connect_mode: Entity<InputState>,
    timeouts: Vec<Entity<InputState>>,
    show_timeouts: bool,
    image: Option<Result<Firmware, String>>,
    /// The link the frame format was last matched to.
    matched: Option<TransportSpec>,
    log: RunLog,
    _subs: Vec<Subscription>,
}

impl FlashView {
    pub fn new(bench: Entity<Bench>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = bench.read(cx).settings.flash.clone();
        let names = message_names(&bench, cx);
        let hex = |key: u32| -> SharedString {
            let id = canid::from_key(key).map(canid::display).unwrap_or_default();
            id.trim_start_matches("0x").to_string().into()
        };
        let tx_id = cx.new(|cx| InputState::new(window, cx).default_value(hex(s.tx_id)));
        let rx_id = cx.new(|cx| InputState::new(window, cx).default_value(hex(s.rx_id)));
        let tx_pick =
            cx.new(|cx| SelectState::new(names.clone(), None, window, cx).searchable(true));
        let rx_pick = cx.new(|cx| SelectState::new(names, None, window, cx).searchable(true));
        let connect_mode =
            cx.new(|cx| InputState::new(window, cx).default_value(s.connect_mode.to_string()));
        let ms = [0, 1, 2, 3, 4].map(|i| s.timeouts_ms[i]);
        let timeouts: Vec<_> = ms
            .iter()
            .map(|v| cx.new(|cx| InputState::new(window, cx).default_value(v.to_string())))
            .collect();

        let mut subs = Vec::new();
        for input in [&tx_id, &rx_id, &connect_mode].into_iter().chain(&timeouts) {
            subs.push(cx.subscribe(input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.commit(cx);
                }
            }));
        }
        for (pick, target) in [(&tx_pick, tx_id.clone()), (&rx_pick, rx_id.clone())] {
            subs.push(cx.subscribe_in(
                pick,
                window,
                move |this, _, ev: &SelectEvent<Vec<SharedString>>, window, cx| {
                    if let SelectEvent::Confirm(Some(name)) = ev
                        && let Some(id) = this
                            .bench
                            .read(cx)
                            .flash()
                            .session
                            .message(name)
                            .map(|m| m.id)
                    {
                        let text = canid::display(id).trim_start_matches("0x").to_string();
                        target.update(cx, |s, cx| s.set_value(text, window, cx));
                        this.commit(cx);
                    }
                },
            ));
        }
        subs.push(cx.subscribe_in(
            &bench,
            window,
            |this, bench, ev: &BenchEvent, window, cx| {
                if *ev == BenchEvent::DbcLoaded {
                    this.offer_names(bench, window, cx);
                }
            },
        ));
        subs.push(cx.observe(&bench, |this, _, cx| {
            this.follow_link(cx);
            this.note_progress(cx);
            cx.notify();
        }));

        let image = s
            .firmware
            .as_ref()
            .map(|p| Firmware::load(p).map_err(|e| format!("{e:#}")));
        Self {
            bench,
            tx_id,
            rx_id,
            tx_pick,
            rx_pick,
            connect_mode,
            timeouts,
            show_timeouts: false,
            image,
            matched: None,
            log: RunLog::default(),
            _subs: subs,
        }
    }

    fn offer_names(&self, bench: &Entity<Bench>, window: &mut Window, cx: &mut Context<Self>) {
        let names = message_names(bench, cx);
        for pick in [&self.tx_pick, &self.rx_pick] {
            pick.update(cx, |p, cx| p.set_items(names.clone(), window, cx));
        }
    }

    /// Which network the board is on, when there are several.
    fn network(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let bench = self.bench.read(cx);
        if !bench.several() {
            return None;
        }
        let ids: Vec<u32> = bench.channels.iter().map(|c| c.id).collect();
        let at = ids.iter().position(|id| *id == bench.flash().id);
        let tabs: Vec<Tab> = bench
            .channels
            .iter()
            .map(|c| Tab::new().label(c.cfg.name.clone()))
            .collect();
        let busy = bench.channels.iter().any(|c| c.session.flashing());
        let tabs = TabBar::new("flash-net")
            .segmented()
            .small()
            .when_some(at, |t, i| t.selected_index(i))
            .children(tabs)
            .on_click(cx.listener(move |this, ix: &usize, window, cx| {
                if busy {
                    return;
                }
                let bench = this.bench.clone();
                bench.update(cx, |b, cx| {
                    b.flash_on = ids[*ix];
                    cx.notify();
                });
                this.offer_names(&bench, window, cx);
            }));
        Some(ui::field("Network the board is on", tabs, cx).into_any_element())
    }

    /// The frame format follows the link when the link says what it is:
    /// FD when a data rate is set, with BRS only for a faster data phase
    /// (BootCommander's rule).
    fn follow_link(&mut self, cx: &mut Context<Self>) {
        let spec = self.bench.read(cx).flash().session.spec.clone();
        if spec == self.matched {
            return;
        }
        self.matched = spec.clone();
        let Some(spec) = spec.filter(TransportSpec::may_do_fd) else {
            return;
        };
        let fd = spec.data_bitrate().is_some();
        let brs = match (spec.data_bitrate(), spec.bitrate()) {
            (Some(d), Some(n)) => d > n,
            _ => self.bench.read(cx).settings.flash.brs,
        };
        self.set_frames(fd, brs, cx);
    }

    fn set_frames(&mut self, fd: bool, brs: bool, cx: &mut Context<Self>) {
        self.bench.update(cx, |b, cx| {
            b.settings.flash.fd = fd;
            b.settings.flash.brs = brs;
            b.settings.save();
            cx.notify();
        });
    }

    /// Write each phase change and the end of a run into the log.
    fn note_progress(&mut self, cx: &mut Context<Self>) {
        let s = &self.bench.read(cx).flash().session;
        let Some(run) = &s.flash else {
            return;
        };
        let log = &mut self.log;
        if log.started != Some(run.started) {
            *log = RunLog {
                started: Some(run.started),
                ..RunLog::default()
            };
            log.lines.push((0.0, format!("flashing {}", run.file)));
        }
        let t = run.started.elapsed().as_secs_f64();
        let phase = run.progress.map(|p| p.phase);
        if phase.is_some() && phase != log.phase {
            log.phase = phase;
            if let Some(p) = phase {
                log.lines.push((t, p.label().to_string()));
            }
        }
        if !log.finished
            && let Some((result, took)) = &run.result
        {
            log.finished = true;
            let took = took.as_secs_f64();
            log.lines.push((
                took,
                match result {
                    Ok(()) => format!("done in {took:.1} s"),
                    Err(e) => format!("failed: {e}"),
                },
            ));
        }
    }

    /// Read every field back into the settings, keeping the old value of a
    /// field that does not parse.
    fn commit(&mut self, cx: &mut Context<Self>) {
        let text = |e: &Entity<InputState>, cx: &Context<Self>| e.read(cx).value().to_string();
        let tx = canid::parse(&text(&self.tx_id, cx));
        let rx = canid::parse(&text(&self.rx_id, cx));
        let mode = text(&self.connect_mode, cx).trim().parse::<u8>().ok();
        let ms: Vec<Option<u64>> = self
            .timeouts
            .iter()
            .map(|t| text(t, cx).trim().parse::<u64>().ok().filter(|v| *v > 0))
            .collect();
        self.bench.update(cx, |b, cx| {
            let s = &mut b.settings.flash;
            if let Some(tx) = tx {
                s.tx_id = tx;
            }
            if let Some(rx) = rx {
                s.rx_id = rx;
            }
            if let Some(mode) = mode {
                s.connect_mode = mode;
            }
            for (i, v) in ms.into_iter().enumerate() {
                if let Some(v) = v {
                    s.timeouts_ms[i] = v;
                }
            }
            b.settings.save();
            cx.notify();
        });
    }

    fn choose_firmware(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        pick_file(window, cx, "Choose an S-record file", move |path, cx| {
            let _ = this.update(cx, |this, cx| {
                this.image = Some(Firmware::load(&path).map_err(|e| format!("{e:#}")));
                this.bench.update(cx, |b, _| {
                    b.settings.flash.firmware = Some(path);
                    b.settings.save();
                });
                cx.notify();
            });
        });
    }

    fn choose_seed_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bench = self.bench.clone();
        pick_file(
            window,
            cx,
            "Choose the seed/key library",
            move |path, cx| {
                bench.update(cx, |b, cx| {
                    b.settings.flash.seed_key = Some(path);
                    b.settings.save();
                    cx.notify();
                });
            },
        );
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.commit(cx);
        self.bench.update(cx, |b, cx| {
            let Some(path) = b.settings.flash.firmware.clone() else {
                b.say("choose a firmware file first");
                return;
            };
            // Read again: the file may have been rebuilt since it was chosen.
            match Firmware::load(&path) {
                Ok(fw) => {
                    let options = b.settings.flash.options();
                    b.flash_mut().start_flash(ui::file_name(&path), fw, options);
                }
                Err(e) => b.say(format!("{e:#}")),
            }
            cx.notify();
        });
    }

    // ---- the form --------------------------------------------------------

    fn form(&self, p: &Pal, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.bench.read(cx).settings.flash.clone();
        let mono = cx.theme().mono_font_family.clone();
        let image = match &self.image {
            None => ("No file chosen".to_string(), p.dim),
            Some(Err(e)) => (e.clone(), p.red),
            Some(Ok(fw)) => (
                format!(
                    "{} segment{}, {}",
                    fw.segments.len(),
                    if fw.segments.len() == 1 { "" } else { "s" },
                    toucanet::session::kib(fw.total())
                ),
                p.muted,
            ),
        };
        let frames = match (s.fd, s.brs) {
            (false, _) => 0,
            (true, true) => 1,
            (true, false) => 2,
        };
        let network = self.network(cx);
        let id_row = |label: &str, input: &Entity<InputState>, pick: &Entity<Names>| {
            ui::field(
                label.to_string(),
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div().w(px(130.)).font_family(mono.clone()).child(
                            Input::new(input)
                                .small()
                                .prefix(div().text_xs().text_color(p.dim).child("0x")),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Select::new(pick).small().placeholder("Pick from the DBC…")),
                    ),
                cx,
            )
        };

        let firmware = ui::card(cx).child(ui::section("Firmware", cx)).child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(ui::icon(IconName::FileText, 18., p.muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div().truncate().child(
                                s.firmware
                                    .as_deref()
                                    .map(ui::file_name)
                                    .unwrap_or_else(|| "Choose an S-record (.srec)".into()),
                            ),
                        )
                        .child(div().text_xs().text_color(image.1).child(image.0)),
                )
                .child(
                    Button::new("fw")
                        .small()
                        .outline()
                        .label("Browse…")
                        .on_click(cx.listener(|this, _, w, cx| this.choose_firmware(w, cx))),
                ),
        );

        let ids = ui::card(cx)
            .child(ui::section("Bootloader ids", cx))
            .children(network)
            .child(id_row("Host → target", &self.tx_id, &self.tx_pick))
            .child(id_row("Target → host", &self.rx_id, &self.rx_pick));

        let frames_card = ui::card(cx).child(ui::section("Frames", cx)).child(
            TabBar::new("frames")
                .segmented()
                .small()
                .selected_index(frames)
                .children(FRAMES.iter().map(|f| Tab::new().label(*f)))
                .on_click(cx.listener(|this, ix: &usize, _, cx| {
                    this.set_frames(*ix > 0, *ix != 2, cx);
                })),
        )
        .child(
            div()
                .text_xs()
                .text_color(p.dim)
                .child("Follows the connection when it uses CAN FD; BRS only when the data phase is faster."),
        );

        let security = ui::card(cx)
            .child(ui::section("Security and start", cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child("Seed/key library"))
                            .child(
                                div().text_xs().text_color(p.dim).truncate().child(
                                    s.seed_key.as_deref().map(ui::file_name).unwrap_or_else(|| {
                                        "none: the bootloader is not locked".into()
                                    }),
                                ),
                            ),
                    )
                    .when(s.seed_key.is_some(), |d| {
                        d.child(
                            Button::new("sk-clear")
                                .small()
                                .ghost()
                                .label("Clear")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.bench.update(cx, |b, cx| {
                                        b.settings.flash.seed_key = None;
                                        b.settings.save();
                                        cx.notify();
                                    })
                                })),
                        )
                    })
                    .child(
                        Button::new("sk")
                            .small()
                            .outline()
                            .label("Choose…")
                            .on_click(cx.listener(|this, _, w, cx| this.choose_seed_key(w, cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Switch::new("start")
                            .small()
                            .checked(s.start)
                            .label("Start the new firmware when done")
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                let on = *on;
                                this.bench.update(cx, |b, cx| {
                                    b.settings.flash.start = on;
                                    b.settings.save();
                                    cx.notify();
                                })
                            })),
                    )
                    .child(div().flex_1())
                    .child(div().text_xs().text_color(p.muted).child("Connect mode"))
                    .child(
                        div()
                            .w(px(64.))
                            .font_family(mono.clone())
                            .child(Input::new(&self.connect_mode).small()),
                    ),
            );

        let show = self.show_timeouts;
        let timeouts = ui::card(cx)
            .child(
                div()
                    .id("timeouts-head")
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .child(ui::section("Timeouts", cx))
                    .child(div().text_xs().text_color(p.dim).child("ms"))
                    .child(div().flex_1())
                    .child(ui::icon(
                        if show {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        },
                        14.,
                        p.dim,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_timeouts = !this.show_timeouts;
                        cx.notify();
                    })),
            )
            .when(show, |d| {
                d.child(
                    div().flex().flex_wrap().gap_3().children(
                        TIMEOUTS
                            .iter()
                            .zip(&self.timeouts)
                            .map(|((name, what), input)| {
                                div().w(px(132.)).child(ui::field(
                                    format!("{name} · {what}"),
                                    div()
                                        .font_family(mono.clone())
                                        .child(Input::new(input).small()),
                                    cx,
                                ))
                            }),
                    ),
                )
            });

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(firmware)
            .child(ids)
            .child(frames_card)
            .child(security)
            .child(timeouts)
    }

    // ---- the run ---------------------------------------------------------

    fn run_panel(&self, p: &Pal, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let s = &self.bench.read(cx).flash().session;
        let up = s.link == Link::Up;
        let ready = up && matches!(self.image, Some(Ok(_)));
        let run = s.flash.as_ref();
        let (text, ratio) = run.map(|r| r.summary()).unwrap_or_default();
        let done = run.is_some_and(|r| r.result.is_some());
        let failed = run.is_some_and(|r| matches!(r.result, Some((Err(_), _))));
        let cancelled = failed
            && run.is_some_and(|r| matches!(&r.result, Some((Err(e), _)) if e.contains("cancel")));
        let busy = run.is_some() && !done;
        let cancelling = run.is_some_and(|r| r.cancelling);
        let phase = run.and_then(|r| r.progress).map(|p| p.phase);
        let title = match (run, done, failed, cancelled) {
            (None, ..) => "Ready to flash".to_string(),
            (Some(_), true, false, _) => "Flashed".to_string(),
            (Some(_), true, true, true) => "Cancelled".to_string(),
            (Some(_), true, true, false) => "Failed".to_string(),
            (Some(_), false, ..) => phase
                .map(|ph| capitalise(ph.label()))
                .unwrap_or_else(|| "Starting".into()),
        };
        let bar: Hsla = if failed {
            p.red
        } else if done {
            p.green
        } else {
            p.accent
        };
        let current = phase.and_then(|ph| STEPS.iter().position(|(_, s)| *s == ph));
        let file = run
            .map(|r| r.file.clone())
            .or_else(|| {
                self.bench
                    .read(cx)
                    .settings
                    .flash
                    .firmware
                    .as_deref()
                    .map(ui::file_name)
            })
            .unwrap_or_else(|| "no firmware chosen".into());

        let steps = div()
            .flex()
            .flex_col()
            .gap_1()
            .children(STEPS.iter().enumerate().map(|(i, (label, _))| {
                let state = match current {
                    _ if done && !failed => 2,
                    Some(c) if i < c => 2,
                    Some(c) if i == c && busy => 1,
                    _ => 0,
                };
                let (mark, color) = match state {
                    2 => (IconName::Check, p.green),
                    1 => (IconName::LoaderCircle, p.accent),
                    _ => (IconName::Minus, p.dim),
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .py_1()
                    .text_sm()
                    .text_color(if state == 0 { p.muted } else { p.text })
                    .child(
                        div()
                            .size(px(20.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(color.opacity(0.14))
                            .child(ui::icon(mark, 12., color)),
                    )
                    .child(*label)
            }));

        let action = if busy {
            Button::new("cancel")
                .w_full()
                .danger()
                .disabled(cancelling)
                .label(if cancelling {
                    "Cancelling…"
                } else {
                    "Cancel"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.bench.update(cx, |b, cx| {
                        b.flash_mut().cancel_flash();
                        cx.notify();
                    })
                }))
        } else {
            Button::new("flash-go")
                .w_full()
                .primary()
                .icon(IconName::Zap)
                .disabled(!ready)
                .label(if done { "Flash again" } else { "Flash" })
                .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
        };

        div()
            .flex_none()
            .w(px(if ui::narrow(window) { 320. } else { 400. }))
            .h_full()
            .flex()
            .flex_col()
            .bg(p.p1)
            .border_l_1()
            .border_color(p.line)
            .child(
                div()
                    .flex_none()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .border_b_1()
                    .border_color(p.line)
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(div().text_xs().text_color(p.muted).truncate().child(file))
                    .child(div().h(px(6.)).w_full().rounded_full().bg(p.p3).child(
                        div().h_full().rounded_full().bg(bar).w(relative(
                            ratio.unwrap_or(if done { 1.0 } else { 0.0 }) as f32,
                        )),
                    ))
                    .child(
                        div()
                            .text_xs()
                            .line_height(px(17.))
                            .text_color(if failed { p.red } else { p.muted })
                            .child(if run.is_some() {
                                text
                            } else if !up {
                                "Connect to the board's bus first (⇧⌘K).".into()
                            } else if !matches!(self.image, Some(Ok(_))) {
                                "Choose a firmware file.".into()
                            } else {
                                "Reset the board into its bootloader when asked.".into()
                            }),
                    )
                    .child(steps)
                    .child(action)
                    .when(done, |d| {
                        d.child(
                            Button::new("dismiss")
                                .small()
                                .ghost()
                                .label("Clear")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.log = RunLog::default();
                                    this.bench.update(cx, |b, cx| {
                                        b.flash_mut().flash = None;
                                        cx.notify();
                                    })
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .id("flash-log")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .font_family(mono)
                    .text_size(px(11.5))
                    .child(ui::section("Log", cx).mb_1())
                    .when(self.log.lines.is_empty(), |d| {
                        d.child(div().text_color(p.dim).child("Nothing yet."))
                    })
                    .children(self.log.lines.iter().map(|(t, line)| {
                        div()
                            .flex()
                            .gap_3()
                            .child(
                                div()
                                    .w(px(52.))
                                    .text_color(p.dim)
                                    .child(format!("{t:6.1} s")),
                            )
                            .child(div().flex_1().text_color(p.muted).child(line.clone()))
                    })),
            )
            .into_any_element()
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

fn message_names(bench: &Entity<Bench>, cx: &App) -> Vec<SharedString> {
    bench
        .read(cx)
        .flash()
        .session
        .db
        .messages
        .iter()
        .map(|m| SharedString::from(m.name.clone()))
        .collect()
}

impl Render for FlashView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let busy = self
            .bench
            .read(cx)
            .flash()
            .session
            .flash
            .as_ref()
            .is_some_and(|f| f.result.is_none());
        div()
            .size_full()
            .flex()
            .child(
                div()
                    .id("flash-form")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .max_w(px(720.))
                            .p_6()
                            .flex()
                            .flex_col()
                            .gap_5()
                            .child(
                                div()
                                    .child(
                                        div()
                                            .text_size(px(20.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child("Flash firmware"),
                                    )
                                    .child(div().mt_1().text_sm().text_color(p.muted).child(
                                        "OpenBLT over CAN or CAN FD, with the options BootCommander has.",
                                    )),
                            )
                            .child(
                                div()
                                    .when(busy, |d| d.opacity(0.5))
                                    .child(self.form(&p, cx)),
                            ),
                    ),
            )
            .child(self.run_panel(&p, window, cx))
    }
}
