//! The flash form: choose an S-record, the bootloader's ids (from the DBC or
//! typed in hex), timeouts and the rest, then watch the board being flashed.
//! The fields are remembered in the config, so the next flash is `F`, Enter.

use std::path::PathBuf;

use super::action::Action;
use super::{App, Link, Mode, Picker, PickerKind, PickerRow, PromptKind};
use crate::canid;
use crate::flash::Firmware;

/// One line of the form.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Row {
    Firmware,
    TxId,
    RxId,
    Fd,
    ConnectMode,
    /// Index into [`TIMEOUTS`].
    Timeout(usize),
    SeedKey,
    Start,
    Go,
    Close,
}

/// What a picker opened from the form is choosing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pick {
    Firmware,
    TxId,
    RxId,
    SeedKey,
}

/// A picker row, or text typed that matched none.
pub enum Choice {
    Row(usize),
    Typed(String),
}

/// BootCommander's names for them, and what each one bounds.
pub const TIMEOUTS: [(&str, &str); 5] = [
    ("t1", "command"),
    ("t3", "start programming"),
    ("t4", "erase"),
    ("t5", "program"),
    ("t6", "connect attempt"),
    // t7 is left out: BootCommander accepts it and never uses it.
];

/// Not searched for firmware or key libraries: huge, and never the place.
const SKIP: &[&str] = &["target", "node_modules", "venv", ".venv", "__pycache__"];

pub struct FlashForm {
    pub cursor: usize,
    /// What the chosen file holds, or why it cannot be used.
    pub image: Option<Result<Firmware, String>>,
    /// The row a number prompt is filling in.
    editing: Row,
}

impl FlashForm {
    pub fn rows() -> Vec<Row> {
        let mut rows = vec![
            Row::Firmware,
            Row::TxId,
            Row::RxId,
            Row::Fd,
            Row::ConnectMode,
        ];
        rows.extend((0..TIMEOUTS.len()).map(Row::Timeout));
        rows.extend([Row::SeedKey, Row::Start, Row::Go, Row::Close]);
        rows
    }

    pub fn selected(&self) -> Row {
        let rows = Self::rows();
        rows[self.cursor.min(rows.len() - 1)]
    }
}

/// `667`, `0x7E1`, `18DA00F1`: hex, extended when it needs to be or when
/// written with eight digits, as candump does.
fn parse_id(text: &str) -> Option<u32> {
    canid::parse(text)
}

fn file_name(p: &std::path::Path) -> String {
    p.file_name()
        .unwrap_or(p.as_os_str())
        .to_string_lossy()
        .into_owned()
}

impl App {
    /// `F`: open the form, on the remembered settings.
    pub(super) fn open_flash_form(&mut self) {
        // The frame format follows the link when the link says what it is.
        if let Some(spec) = &self.session.spec
            && spec.may_do_fd()
        {
            let s = &mut self.config.flash;
            s.fd = spec.data_bitrate().is_some();
            if let (Some(d), Some(n)) = (spec.data_bitrate(), spec.bitrate()) {
                // BootCommander's rule: switch only for a faster data phase.
                s.brs = d > n;
            }
        }
        let image = self
            .config
            .flash
            .firmware
            .as_ref()
            .map(|p| Firmware::load(p).map_err(|e| format!("{e:#}")));
        self.flash = Some(FlashForm {
            cursor: 0,
            image,
            editing: Row::ConnectMode,
        });
        self.mode = Mode::Flash;
        self.session.status =
            "flash an OpenBLT bootloader: ⏎ changes a field, choose flash to start".into();
    }

    /// The text of one form row, label and value.
    pub fn flash_row_text(&self, row: Row) -> String {
        let s = &self.config.flash;
        let id = |key: u32| {
            let ext = key & canid::EXTENDED_FLAG != 0;
            let Some(id) = canid::make(key & !canid::EXTENDED_FLAG, ext) else {
                return "?".into();
            };
            match self.session.db.by_id(id) {
                Some(m) => format!("{}  {}", canid::display(id), m.name),
                None => canid::display(id),
            }
        };
        match row {
            Row::Firmware => {
                let what = match (
                    &s.firmware,
                    self.flash.as_ref().and_then(|f| f.image.as_ref()),
                ) {
                    (None, _) => "choose an .srec file".into(),
                    (Some(p), Some(Ok(fw))) => format!(
                        "{}  ({} segment{}, {})",
                        file_name(p),
                        fw.segments.len(),
                        if fw.segments.len() == 1 { "" } else { "s" },
                        toucanet::session::kib(fw.total())
                    ),
                    (Some(p), Some(Err(e))) => format!("{}  unusable: {e}", file_name(p)),
                    (Some(p), None) => file_name(p),
                };
                format!("firmware      {what}")
            }
            Row::TxId => format!("request id    {}", id(s.tx_id)),
            Row::RxId => format!("response id   {}", id(s.rx_id)),
            Row::Fd => format!(
                "frames        {}",
                match (s.fd, s.brs) {
                    (false, _) => "classic CAN",
                    (true, true) => "CAN FD, bit rate switch",
                    (true, false) => "CAN FD, no bit rate switch",
                }
            ),
            Row::ConnectMode => format!("connect mode  {}", s.connect_mode),
            Row::Timeout(i) => format!(
                "{} {:<11} {} ms",
                TIMEOUTS[i].0, TIMEOUTS[i].1, s.timeouts_ms[i]
            ),
            Row::SeedKey => format!(
                "seed/key      {}",
                s.seed_key.as_deref().map_or("none".into(), file_name)
            ),
            Row::Start => format!(
                "when done     {}",
                if s.start {
                    "start the new firmware"
                } else {
                    "stay in the bootloader"
                }
            ),
            Row::Go => "flash".into(),
            Row::Close => "close".into(),
        }
    }

    pub(super) fn update_flash(&mut self, action: Action) {
        let Some(form) = self.flash.as_mut() else {
            self.mode = Mode::Normal;
            return;
        };
        if let Some(run) = &self.session.flash {
            if run.result.is_none() {
                if action == Action::Cancel {
                    self.session.cancel_flash();
                }
            } else if matches!(action, Action::Cancel | Action::PickerAccept) {
                // Back to the form, ready to flash the next board.
                self.session.flash = None;
            }
            return;
        }
        let last = FlashForm::rows().len() - 1;
        match action {
            Action::Move(step) => {
                form.cursor = (form.cursor as i32 + step).clamp(0, last as i32) as usize;
            }
            Action::Home => form.cursor = 0,
            Action::End => form.cursor = last,
            Action::PickerAccept | Action::PromptSubmit => self.activate_flash_row(),
            Action::Cancel => self.close_flash_form(),
            _ => {}
        }
    }

    fn close_flash_form(&mut self) {
        self.flash = None;
        self.mode = Mode::Normal;
        self.session.status = "flash form closed".into();
    }

    fn activate_flash_row(&mut self) {
        let Some(form) = self.flash.as_mut() else {
            return;
        };
        let row = form.selected();
        let s = &mut self.config.flash;
        match row {
            Row::Firmware => self.flash_picker(Pick::Firmware),
            Row::TxId => self.flash_picker(Pick::TxId),
            Row::RxId => self.flash_picker(Pick::RxId),
            Row::SeedKey => self.flash_picker(Pick::SeedKey),
            // classic → FD with BRS → FD without BRS → classic
            Row::Fd => {
                (s.fd, s.brs) = match (s.fd, s.brs) {
                    (false, _) => (true, true),
                    (true, true) => (true, false),
                    (true, false) => (false, true),
                }
            }
            Row::Start => s.start = !s.start,
            Row::ConnectMode | Row::Timeout(_) => {
                form.editing = row;
                let (label, default) = match row {
                    Row::Timeout(i) => (
                        format!("{} {} timeout (ms):", TIMEOUTS[i].0, TIMEOUTS[i].1),
                        s.timeouts_ms[i].to_string(),
                    ),
                    _ => (
                        "connect mode (0-255):".to_string(),
                        s.connect_mode.to_string(),
                    ),
                };
                self.prompt_with_default(PromptKind::FlashNumber, label, default);
            }
            Row::Go => self.start_flash(),
            Row::Close => self.close_flash_form(),
        }
    }

    fn flash_picker(&mut self, pick: Pick) {
        let cwd = std::env::current_dir().unwrap_or_default();
        let s = &self.config.flash;
        let row = |label: String, detail: String| PickerRow { label, detail };
        let path_row = |p: &PathBuf| {
            row(
                file_name(p),
                p.parent()
                    .map(|d| d.strip_prefix(&cwd).unwrap_or(d).display().to_string())
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| ".".into()),
            )
        };
        let (title, rows, paths, index) = match pick {
            Pick::Firmware => {
                let found = crate::dbc::load::find(&cwd, &["srec"], SKIP);
                let index = s
                    .firmware
                    .as_ref()
                    .and_then(|f| found.iter().position(|p| p.ends_with(f) || f.ends_with(p)));
                (
                    "firmware (.srec), or type a path",
                    found.iter().map(path_row).collect(),
                    found,
                    index,
                )
            }
            Pick::SeedKey => {
                let found = crate::dbc::load::find(&cwd, &["so", "dll", "dylib"], SKIP);
                let mut rows = vec![row("none".into(), "the target is not locked".into())];
                rows.extend(found.iter().map(path_row));
                let index = s
                    .seed_key
                    .as_ref()
                    .and_then(|k| found.iter().position(|p| p == k))
                    .map(|i| i + 1);
                ("seed/key library, or type a path", rows, found, index)
            }
            Pick::TxId | Pick::RxId => {
                let current = if pick == Pick::TxId { s.tx_id } else { s.rx_id };
                let rows = self
                    .session
                    .db
                    .messages
                    .iter()
                    .map(|m| {
                        row(
                            format!("{}  {}", canid::display(m.id), m.name),
                            if canid::is_extended(m.id) {
                                "extended".into()
                            } else {
                                "standard".into()
                            },
                        )
                    })
                    .collect();
                let index = self
                    .session
                    .db
                    .messages
                    .iter()
                    .position(|m| canid::key(m.id) == current);
                let title = if pick == Pick::TxId {
                    "request id (host → target): a message, or type a hex id"
                } else {
                    "response id (target → host): a message, or type a hex id"
                };
                (title, rows, Vec::new(), index)
            }
        };
        self.mode = Mode::Picker(Picker {
            title: title.into(),
            rows,
            index: index.unwrap_or(0),
            kind: PickerKind::Flash(pick, paths),
            startup: false,
            then_interface: false,
            query: String::new(),
            filterable: true,
        });
    }

    /// A field's picker was accepted, with a row or with typed text.
    pub(super) fn flash_picked(&mut self, pick: Pick, paths: Vec<PathBuf>, choice: Choice) {
        self.mode = Mode::Flash;
        let s = &mut self.config.flash;
        match (pick, choice) {
            (Pick::Firmware, choice) => {
                let path = match choice {
                    Choice::Row(i) => paths[i].clone(),
                    Choice::Typed(t) => PathBuf::from(t),
                };
                let image = Firmware::load(&path).map_err(|e| format!("{e:#}"));
                if let Err(e) = &image {
                    self.session.status = e.clone();
                }
                s.firmware = Some(path);
                if let Some(form) = self.flash.as_mut() {
                    form.image = Some(image);
                }
            }
            (Pick::SeedKey, Choice::Row(0)) => s.seed_key = None,
            (Pick::SeedKey, Choice::Row(i)) => s.seed_key = paths.get(i - 1).cloned(),
            (Pick::SeedKey, Choice::Typed(t)) => {
                let path = PathBuf::from(t);
                if path.is_file() {
                    s.seed_key = Some(path);
                } else {
                    self.session.status = format!("no such file: {}", path.display());
                }
            }
            (Pick::TxId | Pick::RxId, choice) => {
                let key = match choice {
                    Choice::Row(i) => self.session.db.messages.get(i).map(|m| canid::key(m.id)),
                    Choice::Typed(t) => parse_id(&t),
                };
                let Some(key) = key else {
                    self.session.status =
                        "not a CAN id: type it in hex, e.g. 667 or 18DA00F1".into();
                    return;
                };
                if pick == Pick::TxId {
                    s.tx_id = key;
                } else {
                    s.rx_id = key;
                }
            }
        }
    }

    pub(super) fn flash_prompted(&mut self, text: &str) {
        self.mode = Mode::Flash;
        let Some(row) = self.flash.as_ref().map(|f| f.editing) else {
            return;
        };
        let s = &mut self.config.flash;
        match row {
            Row::Timeout(i) => match text.parse::<u64>() {
                Ok(ms) if (1..=60_000).contains(&ms) => s.timeouts_ms[i] = ms,
                _ => self.session.status = "a timeout is 1 to 60000 ms".into(),
            },
            _ => match text.parse::<u8>() {
                Ok(m) => s.connect_mode = m,
                Err(_) => self.session.status = "the connect mode is a number from 0 to 255".into(),
            },
        }
    }

    fn start_flash(&mut self) {
        if self.session.link != Link::Up {
            self.session.status = "connect an adapter first (F4)".into();
            return;
        }
        let Some(path) = self.config.flash.firmware.clone() else {
            self.session.status = "choose a firmware file first".into();
            return;
        };
        // Read again: the file may have been rebuilt since it was chosen.
        let firmware = match Firmware::load(&path) {
            Ok(fw) => fw,
            Err(e) => {
                self.session.status = format!("{e:#}");
                if let Some(form) = self.flash.as_mut() {
                    form.image = Some(Err(self.session.status.clone()));
                }
                return;
            }
        };
        let options = self.config.flash.options();
        let Some(form) = self.flash.as_mut() else {
            return;
        };
        form.image = Some(Ok(firmware.clone()));
        self.session
            .start_flash(file_name(&path), firmware, options);
        self.session.status = "flashing; esc cancels".into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_hex_and_eight_digits_mean_extended() {
        let std = parse_id("667").unwrap();
        assert_eq!(std, 0x667);
        assert_eq!(parse_id("0x7E1"), Some(0x7E1));
        let ext = parse_id("000007E1").unwrap();
        assert_eq!(ext, 0x7E1 | canid::EXTENDED_FLAG);
        assert_eq!(
            parse_id("18DA00F1"),
            Some(0x18DA_00F1 | canid::EXTENDED_FLAG)
        );
        assert!(parse_id("hello").is_none());
        assert!(parse_id("3FFFFFFF").is_none());
    }
}
