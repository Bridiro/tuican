//! `P`: choosing what to plot. The series themselves live in `toucanet::plot`.

use super::action::Pane;
use super::{App, Mode, Picker, PickerKind, PickerRow};

impl App {
    /// `P`: on a signal, plot it; on a message or a received row, choose
    /// which of its signals to plot.
    pub(super) fn plot_selected(&mut self) {
        match self.pane {
            Pane::Signals => {
                let Some(msg) = self.current_message() else {
                    return;
                };
                let Some(sig) = msg.signals.get(self.sig_index) else {
                    return;
                };
                let (m, s, u) = (msg.name.clone(), sig.name.clone(), sig.unit.clone());
                let added = self.session.plot.toggle(&m, &s, &u);
                self.session.plot.show |= added;
                self.session.status = if added {
                    format!("plotting {m}.{s}, F9 hides the plot")
                } else {
                    format!("{m}.{s} removed from the plot")
                };
            }
            Pane::Messages => {
                if let Some(name) = self.current_message().map(|m| m.name.clone()) {
                    self.open_plot_picker(&name, 0);
                }
            }
            Pane::Rx => {
                let Some(row) = self.visible_rx().get(self.rx_index).copied() else {
                    return;
                };
                if !row.known {
                    self.session.status =
                        "this id is not in the DBC, so it has no signals to plot".into();
                    return;
                }
                let name = row.name.clone();
                self.open_plot_picker(&name, 0);
            }
            _ => {
                self.session.status =
                    "P plots signals from the messages, signals or receive pane".into()
            }
        }
    }

    /// Stays open while you toggle, so picking several takes one visit.
    pub(super) fn open_plot_picker(&mut self, message: &str, index: usize) {
        let Some(msg) = self.session.db.messages.iter().find(|m| m.name == message) else {
            return;
        };
        let rows = msg
            .signals
            .iter()
            .map(|s| PickerRow {
                label: format!(
                    "{} {}",
                    if self.session.plot.has(message, &s.name) {
                        "●"
                    } else {
                        "○"
                    },
                    s.name
                ),
                detail: s.unit.clone(),
            })
            .collect();
        self.mode = Mode::Picker(Picker {
            title: format!("plot signals of {message}"),
            rows,
            index,
            kind: PickerKind::Plot(message.to_string()),
            startup: false,
            then_interface: false,
            query: String::new(),
            filterable: false,
        });
    }

    pub(super) fn toggle_plot_signal(&mut self, message: &str, index: usize) {
        let Some(sig) = self
            .session
            .db
            .messages
            .iter()
            .find(|m| m.name == message)
            .and_then(|m| m.signals.get(index))
        else {
            return;
        };
        let (s, u) = (sig.name.clone(), sig.unit.clone());
        self.session.plot.show |= self.session.plot.toggle(message, &s, &u);
        self.open_plot_picker(message, index);
    }
}
