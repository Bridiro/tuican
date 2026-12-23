//! Interfaces of telecan servers: adding a server by its address, and asking
//! a known one what it has. Asking takes as long as the network does, so it
//! happens on a thread and [`App::poll_remote`] picks up the answer.

use crossbeam_channel::{Receiver, bounded};

use super::{App, Mode, PromptKind};
use crate::transport::TransportSpec;
use crate::transport::discover::Candidate;
use toucanet::remote::{self, Address, servers};

/// One row of the interface picker.
pub enum Source {
    Adapter(TransportSpec),
    /// A known server, as `host:port`.
    Server(String),
    AddServer,
}

/// A server being asked for its interfaces.
pub struct Asking {
    server: String,
    answer: Receiver<Result<Vec<Candidate>, String>>,
    startup: bool,
}

impl App {
    pub(super) fn prompt_server(&mut self) {
        self.prompt(
            PromptKind::Server,
            "server address (telecan://…):".into(),
            String::new(),
        );
    }

    pub(super) fn add_server(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let added = text
            .parse::<Address>()
            .and_then(|a| servers::add(&a).map(|()| a.server));
        match added {
            Ok(server) => self.ask_server(server, false),
            Err(e) => self.session.status = e,
        }
    }

    pub fn ask_server(&mut self, server: String, startup: bool) {
        self.session.status = format!("asking {} for its interfaces…", remote::short(&server));
        let (tx, answer) = bounded(1);
        let who = server.clone();
        std::thread::spawn(move || {
            let _ = tx.send(remote::scan(&who));
        });
        self.asking = Some(Asking {
            server,
            answer,
            startup,
        });
    }

    /// Show a server's interfaces once they are in and nothing else is open.
    pub fn poll_remote(&mut self) {
        if !matches!(self.mode, Mode::Normal) {
            return;
        }
        let Some(answer) = self.asking.as_ref().and_then(|a| a.answer.try_recv().ok()) else {
            return;
        };
        let Some(asked) = self.asking.take() else {
            return;
        };
        match answer {
            Ok(found) => {
                self.session.status = "pick one of its interfaces".into();
                let rows = found
                    .into_iter()
                    .map(|c| (c.label, c.detail, Source::Adapter(c.spec)))
                    .collect();
                let title = format!("interface on {}", remote::short(&asked.server));
                self.show_interfaces(title, rows, asked.startup);
            }
            Err(e) => self.session.status = e,
        }
    }

    /// `d` on a server in the interface picker.
    pub(super) fn forget_server(&mut self, server: &str) {
        self.session.status = match servers::forget(server) {
            Ok(()) => format!("forgot {}", remote::short(server)),
            Err(e) => e,
        };
    }
}
