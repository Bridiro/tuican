//! The interface, bitrate and DBC choosers.

use super::action::Action;
use super::remote::Source;
use super::{App, Mode, Picker, PickerKind, PickerRow};
use crate::bus::command::Command;
use crate::dbc;
use crate::transport::discover;
use crate::transport::spec::{COMMON_BITRATES, DATA_BITRATES, TransportSpec};
use toucanet::remote::{self, servers};

impl App {
    pub fn open_interface_picker(&mut self, startup: bool) {
        // Recordings go last: there can be many, and they are not live.
        let (logs, mut rows): (Vec<_>, Vec<_>) = discover::scan(self.config.bitrate)
            .into_iter()
            .map(|c| (c.label, c.detail, Source::Adapter(c.spec)))
            .partition(|r| matches!(r.2, Source::Adapter(TransportSpec::Replay { .. })));
        rows.extend(servers::list().into_iter().map(|s| {
            let label = format!("server {}", remote::short(&s));
            (label, "telecan, over the network".into(), Source::Server(s))
        }));
        rows.push((
            "add a server…".into(),
            "by the address telecan prints".into(),
            Source::AddServer,
        ));
        rows.extend(logs);
        self.show_interfaces("interface".into(), rows, startup);
    }

    /// Label, detail and what choosing it means. The cursor starts on what was
    /// used last.
    pub(super) fn show_interfaces(
        &mut self,
        title: String,
        rows: Vec<(String, String, Source)>,
        startup: bool,
    ) {
        let last = self.config.interface.as_ref();
        let index = rows
            .iter()
            .position(|(_, _, source)| match (source, last) {
                (Source::Adapter(spec), Some(last)) => spec.same_device(last),
                (Source::Server(s), Some(TransportSpec::Remote { server, .. })) => s == server,
                _ => false,
            })
            .unwrap_or(0);
        let (rows, sources) = rows
            .into_iter()
            .map(|(label, detail, source)| (PickerRow { label, detail }, source))
            .unzip();
        self.mode = Mode::Picker(Picker {
            title,
            rows,
            index,
            kind: PickerKind::Interface(sources),
            startup,
            then_interface: false,
            query: String::new(),
            filterable: false,
        });
    }

    pub fn open_dbc_picker(&mut self, startup: bool) {
        self.open_dbc_picker_chaining(startup, false);
    }

    /// `then_interface` chains straight into the interface picker on accept.
    pub fn open_dbc_picker_chaining(&mut self, startup: bool, then_interface: bool) {
        let cwd = std::env::current_dir().unwrap_or_default();
        let found = dbc::load::discover(&cwd);
        if found.is_empty() {
            self.session.status = "no .dbc files here, pass one with --dbc".into();
            if !startup {
                self.mode = Mode::Normal;
            }
            return;
        }
        let index = self
            .config
            .dbc
            .as_ref()
            .and_then(|d| found.iter().position(|p| p == d))
            .unwrap_or(0);
        self.mode = Mode::Picker(Picker {
            title: "dbc file".into(),
            rows: found
                .iter()
                .map(|p| PickerRow {
                    label: p
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    // Relative to where we were launched: `dbc/primary` reads
                    // far better than a home-directory-deep absolute path.
                    detail: p
                        .parent()
                        .map(|d| d.strip_prefix(&cwd).unwrap_or(d).display().to_string())
                        .filter(|d| !d.is_empty())
                        .unwrap_or_else(|| ".".into()),
                })
                .collect(),
            index,
            kind: PickerKind::Dbc(found),
            startup,
            then_interface,
            query: String::new(),
            filterable: false,
        });
    }

    pub(super) fn open_bitrate_picker(&mut self, spec: TransportSpec, startup: bool) {
        let index = COMMON_BITRATES
            .iter()
            .position(|&b| b == self.config.bitrate)
            .unwrap_or(0);
        self.mode = Mode::Picker(Picker {
            title: "bitrate".into(),
            rows: COMMON_BITRATES
                .iter()
                .map(|&b| PickerRow {
                    label: crate::fmt_bitrate(b),
                    detail: String::new(),
                })
                .collect(),
            index,
            kind: PickerKind::Bitrate(spec),
            startup,
            then_interface: false,
            query: String::new(),
            filterable: false,
        });
    }

    /// Classic CAN first, so the common case stays one Enter.
    fn open_data_bitrate_picker(&mut self, spec: TransportSpec, startup: bool) {
        let mut rows = vec![PickerRow {
            label: "classic CAN".into(),
            detail: "no FD".into(),
        }];
        rows.extend(DATA_BITRATES.iter().map(|&b| PickerRow {
            label: crate::fmt_bitrate(b),
            detail: "CAN FD data phase".into(),
        }));
        let index = self
            .config
            .interface
            .as_ref()
            .filter(|last| last.same_device(&spec))
            .and_then(|last| last.data_bitrate())
            .and_then(|d| DATA_BITRATES.iter().position(|&b| b == d))
            .map_or(0, |i| i + 1);
        self.mode = Mode::Picker(Picker {
            title: "data bitrate".into(),
            rows,
            index,
            kind: PickerKind::DataBitrate(spec),
            startup,
            then_interface: false,
            query: String::new(),
            filterable: false,
        });
    }

    pub(super) fn update_picker(&mut self, action: Action) {
        let Mode::Picker(picker) = &mut self.mode else {
            return;
        };
        match action {
            Action::PickerMove(step) | Action::Move(step) => {
                let len = picker.visible().len().max(1);
                picker.index = (picker.index as i32 + step).rem_euclid(len as i32) as usize;
            }
            Action::PromptChar(c) if picker.filterable => {
                picker.query.push(c);
                picker.index = 0;
            }
            Action::PromptBackspace if picker.filterable => {
                picker.query.pop();
                picker.index = 0;
            }
            Action::Cancel => {
                let startup = picker.startup;
                if let PickerKind::Editor(_) = picker.kind {
                    self.editor_back();
                    return;
                }
                if let PickerKind::Flash(..) = picker.kind {
                    self.mode = Mode::Flash;
                    return;
                }
                self.mode = Mode::Normal;
                if startup {
                    self.session.status =
                        "skipped. F4 picks an interface, F3 loads a DBC, ? shows the keys".into();
                }
            }
            Action::PickerAccept | Action::PromptSubmit => self.accept_picker(),
            Action::Plot => {
                // P inside the plot picker toggles too, as it would outside.
                if matches!(picker.kind, PickerKind::Plot(_)) {
                    self.accept_picker();
                }
            }
            Action::DeleteSelected => {
                if let PickerKind::Interface(sources) = &picker.kind
                    && let Some(Source::Server(server)) = sources.get(picker.index)
                {
                    let (server, startup) = (server.clone(), picker.startup);
                    self.forget_server(&server);
                    self.open_interface_picker(startup);
                }
            }
            Action::Quit => self.quit(),
            _ => {}
        }
    }

    pub(super) fn accept_picker(&mut self) {
        let Mode::Picker(picker) = &mut self.mode else {
            return;
        };
        // The cursor counts filtered rows; the kinds below index the full list.
        let visible = picker.visible();
        // Flash fields also take what was typed: a hex id, or a path.
        if visible.is_empty()
            && !picker.query.trim().is_empty()
            && let PickerKind::Flash(pick, _) = picker.kind
        {
            let typed = picker.query.trim().to_string();
            return self.flash_picked(pick, Vec::new(), super::flash::Choice::Typed(typed));
        }
        let Some(index) = visible.get(picker.index).copied() else {
            return; // nothing matches the filter, so there is nothing to accept
        };
        let startup = picker.startup;
        let then_interface = picker.then_interface;
        let kind = std::mem::replace(&mut picker.kind, PickerKind::Interface(Vec::new()));
        self.mode = Mode::Normal;

        match kind {
            PickerKind::Interface(sources) => {
                let spec = match sources.into_iter().nth(index) {
                    Some(Source::Adapter(spec)) => spec,
                    Some(Source::Server(server)) => return self.ask_server(server, startup),
                    Some(Source::AddServer) => return self.prompt_server(),
                    None => return,
                };
                if spec.needs_bitrate() {
                    self.open_bitrate_picker(spec, startup);
                } else {
                    self.connect(spec, startup);
                }
            }
            PickerKind::Bitrate(spec) => {
                let rate = COMMON_BITRATES.get(index).copied().unwrap_or(500_000);
                self.config.bitrate = rate;
                let spec = spec.with_bitrate(rate);
                if spec.may_do_fd() {
                    self.open_data_bitrate_picker(spec, startup);
                } else {
                    self.connect(spec, startup);
                }
            }
            PickerKind::DataBitrate(spec) => {
                let rate = index
                    .checked_sub(1)
                    .and_then(|i| DATA_BITRATES.get(i))
                    .copied();
                self.connect(spec.with_data_bitrate(rate), startup);
            }
            PickerKind::Plot(message) => self.toggle_plot_signal(&message, index),
            PickerKind::Editor(step) => self.editor_picked(step, index),
            PickerKind::Flash(pick, paths) => {
                self.flash_picked(pick, paths, super::flash::Choice::Row(index))
            }
            PickerKind::Dbc(paths) => {
                if let Some(path) = paths.into_iter().nth(index) {
                    self.load_dbc(&path);
                }
                // On launch the DBC comes first, and the interface follows,
                // unless --interface already settled it.
                if then_interface {
                    self.open_interface_picker(true);
                }
            }
        }
    }

    /// Connect without going through the picker (CLI flags, or `--last`).
    pub fn connect_to(&mut self, spec: TransportSpec) {
        self.connect(spec, false);
    }

    pub(super) fn connect(&mut self, spec: TransportSpec, _startup: bool) {
        self.session.status = "connecting…".into();
        self.send_command(Command::Connect(spec));
    }
}
