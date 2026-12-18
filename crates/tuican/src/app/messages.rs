//! Looking up messages and signals, and turning them into frames.

use std::collections::HashMap;

use super::{App, Scroll};
use crate::dbc::MessageDef;
use crate::transport::Payload;

impl App {
    pub fn visible_messages(&self) -> Vec<&MessageDef> {
        if self.filter.is_empty() {
            return self.session.db.messages.iter().collect();
        }
        let needle = self.filter.to_lowercase();
        self.session
            .db
            .messages
            .iter()
            .filter(|m| {
                m.name.to_lowercase().contains(&needle)
                    || crate::canid::display(m.id).to_lowercase().contains(&needle)
            })
            .collect()
    }

    /// The receive rows the pane shows, after its search.
    pub fn visible_rx(&self) -> Vec<&crate::app::rx_table::RxRow> {
        self.session.rx.matching(&self.rx_filter)
    }

    pub fn current_message(&self) -> Option<&MessageDef> {
        let shown = self.visible_messages();
        shown
            .get(self.msg_index.min(shown.len().saturating_sub(1)))
            .copied()
    }

    pub fn values_of(&self, name: &str) -> HashMap<String, f64> {
        self.session.values_of(name)
    }

    pub(super) fn encode_current(&mut self) -> Option<(String, embedded_can::Id, Payload)> {
        let name = self.current_message()?.name.clone();
        let (id, data) = self.encode_named(&name)?;
        Some((name, id, data))
    }

    pub(super) fn encode_named(&mut self, name: &str) -> Option<(embedded_can::Id, Payload)> {
        self.session.encode_named(name)
    }

    /// Swap the loaded file. On failure the old database stays live, so a typo
    /// cannot leave you with nothing loaded.
    pub fn load_dbc(&mut self, path: &std::path::Path) {
        if !self.session.load_dbc(path) {
            return;
        }
        self.msg_index = 0;
        self.sig_index = 0;
        self.msg_scroll = Scroll {
            offset: 0,
            follow: true,
        };
        self.sig_scroll = Scroll {
            offset: 0,
            follow: true,
        };
        self.config.remember_dbc(path);
    }
}
