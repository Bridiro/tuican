//! All mutable state, and the reducer that changes it.
//!
//! The UI renders from this and the bus thread never sees it. Every mutation
//! enters through [`App::update`] for user intent or [`App::on_bus_event`] for
//! adapter traffic.

pub mod action;
mod cursor;
mod detail;
pub mod editor;
pub mod flash;
mod messages;
mod picker;
pub mod plot;
mod prompt;
mod reactions;
pub mod remote;
pub use toucanet::rx_table;
mod send;

use std::path::PathBuf;
use std::time::Instant;

use crossbeam_channel::Sender;

use crate::bus::command::Command;
use crate::bus::event::Event;
use crate::config::Config;
use crate::transport::spec::TransportSpec;
use crate::ui::layout::LayoutMap;
use action::{Action, Pane, WindowSpot};
pub use detail::{Detail, DetailRow};
pub use toucanet::session::{CyclicEntry, Link, Session};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PromptKind {
    Filter,
    /// The receive-table search, same behaviour as `Filter` on another list.
    RxFilter,
    SignalValue,
    Period,
    RawSend,
    /// The address of a telecan server.
    Server,
    /// The rule editor's name field, and its values and periods.
    EditorName,
    EditorNumber,
    /// A number on the flash form: connect mode or a timeout.
    FlashNumber,
}

pub struct Prompt {
    pub kind: PromptKind,
    pub label: String,
    pub buffer: String,
    /// Shown greyed until the user types, and used when they submit an empty
    /// line. A default must never be pre-filled into `buffer`: typing would
    /// append to it, so `250` over a default of `100` would mean 100250.
    pub default: Option<String>,
}

pub struct PickerRow {
    pub label: String,
    pub detail: String,
}

pub enum PickerKind {
    Interface(Vec<remote::Source>),
    /// A chosen adapter waiting on a bitrate before we open it.
    Bitrate(TransportSpec),
    /// Then on a CAN FD data bitrate, or classic CAN.
    DataBitrate(TransportSpec),
    Dbc(Vec<PathBuf>),
    /// The signals of one message, toggled into the plot one by one.
    Plot(String),
    /// One step of building a rule condition or action.
    Editor(editor::Step),
    /// A field of the flash form, with the files its rows stand for.
    Flash(flash::Pick, Vec<PathBuf>),
}

pub struct Picker {
    pub title: String,
    pub rows: Vec<PickerRow>,
    pub index: usize,
    pub kind: PickerKind,
    /// True for the pickers shown on launch, where Esc needs to explain how to
    /// get back to them rather than leave the user staring at an empty screen.
    pub startup: bool,
    /// Set on the launch DBC picker when the interface still needs choosing,
    /// so the two chain. Clear when `--interface` already settled it.
    pub then_interface: bool,
    /// Typed text narrowing the rows, for lists too long to scroll through.
    /// Only filterable pickers take it; the others keep j/k for moving.
    pub query: String,
    pub filterable: bool,
}

impl Picker {
    /// Indices into `rows` that match the query, in order. `index` points into
    /// this list, not into `rows`.
    pub fn visible(&self) -> Vec<usize> {
        let needle = self.query.to_lowercase();
        (0..self.rows.len())
            .filter(|&i| needle.is_empty() || self.rows[i].label.to_lowercase().contains(&needle))
            .collect()
    }
}

pub enum Mode {
    Normal,
    Prompt(Prompt),
    Picker(Picker),
    /// One row shown in full, for when a pane had to cut it short.
    Detail(Detail),
    /// The rule editor form; its state is `App::editor`, which outlives the
    /// pickers and prompts opened from it.
    Editor,
    /// The flash form, then its progress; its state is `App::flash`.
    Flash,
    Help,
}

/// A pane's scroll offset.
///
/// While `follow` is set the view tracks the cursor on every frame. A wheel
/// event clears it so the user can look around without losing their place, and
/// the next keyboard move sets it again.
#[derive(Clone, Copy, Default)]
pub struct Scroll {
    pub offset: usize,
    pub follow: bool,
}

impl Scroll {
    fn to(&mut self, offset: usize) {
        self.offset = offset;
        self.follow = false;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Pending {
    #[default]
    None,
    G,
}

pub struct App {
    /// Everything that is not about the terminal: the bus link, the DBC, the
    /// values we send, what was received, periodic sends, rules, plots.
    pub session: Session,

    pub pane: Pane,
    pub msg_index: usize,
    pub sig_index: usize,
    pub rx_index: usize,
    pub msg_scroll: Scroll,
    pub sig_scroll: Scroll,
    pub rx_scroll: Scroll,
    pub filter: String,
    pub rx_filter: String,

    pub mode: Mode,
    /// A count typed before a motion, e.g. the `12` of `12j`.
    pub count: Option<u32>,
    /// The count as typed, or `None` when the user typed no digits.
    explicit_count: Option<u32>,
    pub pending: Pending,
    /// What `/` replaced, so Esc can put it back.
    filter_before: String,
    pub layout: LayoutMap,

    pub show_cyclic_panel: bool,
    pub cyclic_index: usize,
    pub cyclic_scroll: Scroll,

    pub show_rules_panel: bool,
    pub rules_index: usize,
    pub rules_scroll: Scroll,

    pub editor: Option<editor::Editor>,
    pub flash: Option<flash::FlashForm>,
    asking: Option<remote::Asking>,
    /// A rule `d` was pressed on once; a second `d` deletes it.
    confirm_delete: Option<usize>,

    pub config: Config,
    pub mouse: bool,
    pub should_quit: bool,
}

impl App {
    pub fn new(commands: Sender<Command>, config: Config) -> Self {
        Self {
            session: Session::new(commands),
            pane: Pane::Messages,
            msg_index: 0,
            sig_index: 0,
            rx_index: 0,
            msg_scroll: Scroll::default(),
            sig_scroll: Scroll::default(),
            rx_scroll: Scroll::default(),
            filter: String::new(),
            rx_filter: String::new(),
            mode: Mode::Normal,
            count: None,
            explicit_count: None,
            pending: Pending::None,
            filter_before: String::new(),
            layout: LayoutMap::default(),
            show_cyclic_panel: false,
            cyclic_index: 0,
            cyclic_scroll: Scroll::default(),
            show_rules_panel: false,
            rules_index: 0,
            rules_scroll: Scroll::default(),
            editor: None,
            flash: None,
            asking: None,
            confirm_delete: None,
            mouse: config.mouse,
            config,
            should_quit: false,
        }
    }

    pub fn on_bus_event(&mut self, event: Event) {
        match &event {
            Event::Connected { spec, .. } => {
                self.config.interface = Some(spec.clone());
                if let Some(b) = spec.bitrate() {
                    self.config.bitrate = b;
                }
            }
            Event::Logging(Some(_)) => {
                self.session.on_event(event);
                self.session.status.push_str(", F8 stops");
                return;
            }
            _ => {}
        }
        self.session.on_event(event);
    }

    pub fn update(&mut self, action: Action) {
        match &self.mode {
            Mode::Prompt(_) => return self.update_prompt(action),
            Mode::Picker(_) => return self.update_picker(action),
            Mode::Detail(_) => return self.update_detail(action),
            Mode::Editor => return self.update_editor(action),
            Mode::Flash => return self.update_flash(action),
            Mode::Help => {
                if !matches!(action, Action::None) {
                    self.mode = Mode::Normal;
                }
                return;
            }
            Mode::Normal => {}
        }

        // Every action except a count digit ends a count, and every action
        // except the second `g` ends a pending sequence.
        if !matches!(action, Action::CountDigit(_)) {
            self.pending = Pending::None;
        }

        match action {
            Action::CountDigit(d) => {
                // A leading zero is not a count, so `0` stays free.
                if d != 0 || self.count.is_some() {
                    let next = self.count.unwrap_or(0).saturating_mul(10) + d;
                    self.count = Some(next.min(100_000));
                }
                return;
            }
            Action::BeginG => {
                self.pending = Pending::G;
                return;
            }
            _ => {}
        }
        let count = self.take_count();
        let confirm_delete = self.confirm_delete.take();

        match action {
            Action::None => {}
            Action::Quit => self.quit(),
            Action::NextPane => self.pane = self.next_pane(1),
            Action::PrevPane => self.pane = self.next_pane(-1),
            Action::Move(step) => self.move_cursor(step * count),
            Action::Page(step) => self.move_cursor(step * self.page_size(self.pane) as i32 * count),
            Action::HalfPage(step) => {
                let half = (self.page_size(self.pane) / 2).max(1) as i32;
                self.move_cursor(step * half * count);
            }
            Action::Home => self.set_cursor(0),
            // `G` alone goes to the end; `42G` goes to row 42, as in vim.
            Action::End => match self.explicit_count {
                Some(n) => self.set_cursor((n as usize).saturating_sub(1)),
                None => self.set_cursor(usize::MAX),
            },
            Action::Window(spot) => {
                let top = self.scroll_of(self.pane);
                let rows = self.page_size(self.pane);
                let last = self.len_of(self.pane).saturating_sub(1);
                let target = match spot {
                    WindowSpot::Top => top,
                    WindowSpot::Middle => top + rows / 2,
                    WindowSpot::Bottom => top + rows.saturating_sub(1),
                };
                self.set_cursor(target.min(last));
            }
            Action::FocusAndSelect(pane, row) => {
                self.pane = pane;
                let row = self.scroll_of(pane) + row;
                if row < self.len_of(pane) {
                    self.set_cursor(row);
                }
            }
            Action::ScrollIn(pane, step) => {
                // Deliberately does not move focus: a stray wheel event must
                // never displace where the keyboard is.
                let pane = pane.unwrap_or(self.pane);
                let len = self.len_of(pane);
                let page = self.page_size(pane);
                let max = len.saturating_sub(page);
                let cur = self.scroll_of(pane) as i32;
                let next = (cur + step).clamp(0, max as i32) as usize;
                self.scroll_mut(pane).to(next);
            }

            Action::BeginFilter => {
                // Start empty: re-filtering is nearly always a fresh search, and
                // editing the old text meant cancelling and retyping anyway.
                // The receive pane searches its own rows; every other pane
                // filters the message list.
                if self.pane == Pane::Rx {
                    self.filter_before = std::mem::take(&mut self.rx_filter);
                    self.prompt(
                        PromptKind::RxFilter,
                        "search received:".into(),
                        String::new(),
                    );
                } else {
                    self.filter_before = std::mem::take(&mut self.filter);
                    self.prompt(PromptKind::Filter, "filter:".into(), String::new());
                }
                self.reset_filtered_cursor();
            }
            Action::Inspect => self.inspect(),
            Action::Flash => self.open_flash_form(),
            Action::BeginEditSignal => {
                // The receive table has nothing to edit, so enter shows the row
                // in full instead, which is what you want there anyway.
                if self.pane == Pane::Rx {
                    self.inspect();
                } else if self.pane == Pane::Rules {
                    self.toggle_selected_rule();
                } else if self.pane == Pane::Cyclic {
                    // Enter on a periodic send jumps to the message it sends,
                    // which is where you would go to change it anyway.
                    self.jump_to_selected_cyclic();
                } else {
                    self.begin_edit_signal();
                }
            }
            Action::ToggleCyclicPanel => {
                self.show_cyclic_panel = !self.show_cyclic_panel;
                if !self.show_cyclic_panel && self.pane == Pane::Cyclic {
                    self.pane = Pane::Messages;
                }
                self.session.status = if self.show_cyclic_panel {
                    "cyclic panel open: tab to focus, d stops one, enter jumps to it".into()
                } else {
                    "cyclic panel closed".into()
                };
            }
            Action::DeleteSelected => match self.pane {
                Pane::Rules => {
                    let again = confirm_delete == Some(self.rules_index);
                    self.delete_selected_rule(again);
                }
                _ => self.stop_selected_cyclic(),
            },
            Action::NewRule => self.new_rule(),
            Action::EditRule => self.edit_rule(),
            Action::ToggleRulesPanel => {
                self.show_rules_panel = !self.show_rules_panel;
                if !self.show_rules_panel && self.pane == Pane::Rules {
                    self.pane = Pane::Messages;
                }
                self.session.status = if self.show_rules_panel {
                    format!(
                        "rules panel open: {} loaded, enter toggles one, F7 reloads",
                        self.session.rules.rules.len()
                    )
                } else {
                    "rules panel closed".into()
                };
            }
            Action::ReloadRules => self.reload_rules(),
            Action::Plot => self.plot_selected(),
            Action::TogglePlot => {
                self.session.plot.show = !self.session.plot.show;
                self.session.status = if self.session.plot.show {
                    "plot shown: P adds signals, + - zoom".into()
                } else {
                    "plot hidden; its signals keep recording".into()
                };
            }
            Action::PlotZoom(step) => {
                self.session.plot.zoom(step);
                self.session.status =
                    format!("plot window {} s", self.session.plot.window().as_secs());
            }
            Action::ToggleLog => {
                if self.session.logging.is_some() {
                    self.send_command(Command::StopLog);
                } else {
                    // shortcut: named by Unix time, not a calendar date, to
                    // avoid a date dependency; it still sorts by age.
                    let secs = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    let path = PathBuf::from(format!("tuican-{secs}.log"));
                    self.session.status = format!("starting log {}", path.display());
                    self.send_command(Command::StartLog(path));
                }
            }
            Action::SendOnce => self.send_once(),
            Action::ToggleCyclic => self.toggle_cyclic(),
            Action::StopAllCyclic => {
                self.send_command(Command::ClearAllCyclic);
                self.session.cyclic.clear();
                self.session.status = "all cyclic sends stopped".into();
            }
            Action::BeginRawSend => self.prompt(
                PromptKind::RawSend,
                "raw  <hex id> <hex bytes>:".into(),
                String::new(),
            ),
            Action::ClearRx => {
                self.session.rx.clear();
                self.rx_index = 0;
                self.rx_scroll = Scroll {
                    offset: 0,
                    follow: true,
                };
                self.session.status = "receive table cleared".into();
            }

            Action::OpenInterfacePicker => self.open_interface_picker(false),
            Action::OpenDbcPicker => self.open_dbc_picker(false),
            Action::ToggleMouse => {
                self.mouse = !self.mouse;
                self.config.mouse = self.mouse;
                self.session.status = format!(
                    "mouse {}, {}",
                    if self.mouse { "on" } else { "off" },
                    if self.mouse {
                        "wheel scrolls, click selects"
                    } else {
                        "terminal text selection works again"
                    }
                );
            }
            Action::ToggleHelp => self.mode = Mode::Help,
            Action::Cancel => {}
            _ => {}
        }
    }

    fn quit(&mut self) {
        self.send_command(Command::ClearAllCyclic);
        self.send_command(Command::Shutdown);
        self.should_quit = true;
    }

    fn send_command(&self, cmd: Command) {
        self.session.send(cmd);
    }

    /// Consume the pending count, defaulting to 1. `explicit_count` keeps the
    /// raw value for the motions that treat "no count" differently from "1".
    fn take_count(&mut self) -> i32 {
        self.explicit_count = self.count.take();
        self.explicit_count.unwrap_or(1).clamp(1, 100_000) as i32
    }

    pub fn now(&self) -> Instant {
        Instant::now()
    }
}

pub use toucanet::trim;
