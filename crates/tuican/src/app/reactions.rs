//! Loading reaction rules. Evaluating them is the session's job.

use super::App;

impl App {
    /// Load a rules file, replacing whatever was loaded. As with the DBC, a
    /// failure leaves the previous set in place.
    pub fn load_rules(&mut self, path: &std::path::Path) {
        if self.session.load_rules(path) {
            self.config.rules = Some(path.to_path_buf());
        }
    }

    pub(super) fn reload_rules(&mut self) {
        match self.session.rules.path.clone() {
            Some(path) => self.load_rules(&path),
            None => {
                self.session.status = "no rules file loaded, start tuican with --rules FILE".into()
            }
        }
    }

    pub(super) fn toggle_selected_rule(&mut self) {
        self.session.toggle_rule(self.rules_index);
    }

    pub fn run_rules(&mut self) {
        self.session.run_rules();
    }
}
