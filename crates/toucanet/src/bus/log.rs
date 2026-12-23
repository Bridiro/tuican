//! The candump log. Written on the bus thread rather than by the UI, so a busy
//! screen never drops a frame.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::SystemTime;

use crossbeam_channel::Sender;

use super::event::Event;
use crate::transport::{Frame, candump};

pub struct Log {
    out: Option<(BufWriter<File>, PathBuf)>,
    /// Frames written since the log started.
    pub frames: u64,
    events: Sender<Event>,
}

impl Log {
    pub fn new(events: Sender<Event>) -> Self {
        Self {
            out: None,
            frames: 0,
            events,
        }
    }

    pub fn active(&self) -> bool {
        self.out.is_some()
    }

    pub fn start(&mut self, path: PathBuf) {
        self.stop();
        match File::create(&path) {
            Ok(file) => {
                self.frames = 0;
                self.out = Some((BufWriter::new(file), path.clone()));
                self.emit(Event::Logging(Some(path)));
            }
            Err(e) => self.emit(Event::BusError(format!(
                "cannot log to {}: {e}",
                path.display()
            ))),
        }
    }

    pub fn stop(&mut self) {
        if let Some((mut out, path)) = self.out.take() {
            if let Err(e) = out.flush() {
                self.emit(Event::BusError(format!("log {}: {e}", path.display())));
            }
            self.emit(Event::Logging(None));
        }
    }

    pub fn write(&mut self, at: SystemTime, iface: &str, frame: &Frame, tx: bool) {
        let Some((out, path)) = self.out.as_mut() else {
            return;
        };
        let line = candump::log_line(at, iface, frame, tx);
        if let Err(e) = writeln!(out, "{line}") {
            // A full disk must not go unnoticed for the rest of the session.
            let msg = format!("log {} stopped: {e}", path.display());
            self.out = None;
            self.emit(Event::BusError(msg));
            self.emit(Event::Logging(None));
            return;
        }
        self.frames += 1;
    }

    /// Called every stats period, which bounds what a crash can lose.
    pub fn flush(&mut self) {
        if let Some((out, _)) = self.out.as_mut() {
            let _ = out.flush();
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }
}
