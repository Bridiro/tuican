//! A recorded log played back as if it were a live bus, at its original pace.
//! Decoding, plotting and rules then work on recorded traffic unchanged.

use std::fs::File;
use std::io::{BufRead, BufReader, Lines};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{Frame, Transport, TransportError, candump};

pub struct Replay {
    lines: Lines<BufReader<File>>,
    path: PathBuf,
    started: Instant,
    /// Timestamp of the first frame, which plays at `started`.
    base: Option<f64>,
    next: Option<(f64, Frame)>,
}

impl Replay {
    pub fn open(path: &Path) -> Result<Self, TransportError> {
        let file = File::open(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => TransportError::NotFound(path.display().to_string()),
            _ => TransportError::Other(format!("{}: {e}", path.display())),
        })?;
        Ok(Self {
            lines: BufReader::new(file).lines(),
            path: path.to_path_buf(),
            started: Instant::now(),
            base: None,
            next: None,
        })
    }

    /// The next frame in the file, skipping lines that are not frames.
    fn peek(&mut self) -> Option<(f64, Frame)> {
        if self.next.is_none() {
            self.next = self
                .lines
                .by_ref()
                .map_while(Result::ok)
                .find_map(|l| candump::parse_log_line(&l));
        }
        self.next
    }
}

impl Transport for Replay {
    /// A recording cannot be talked to. Accepting quietly keeps periodic sends
    /// and rules from filling the error line while you watch it.
    fn send(&mut self, _frame: &Frame) -> Result<(), TransportError> {
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Frame>, TransportError> {
        let Some((ts, frame)) = self.peek() else {
            // The end: a quiet bus from now on.
            std::thread::sleep(timeout);
            return Ok(None);
        };
        let base = *self.base.get_or_insert(ts);
        let due = self.started + Duration::from_secs_f64((ts - base).max(0.0));
        let now = Instant::now();
        if due > now {
            std::thread::sleep((due - now).min(timeout));
            if Instant::now() < due {
                return Ok(None);
            }
        }
        self.next = None;
        Ok(Some(frame))
    }

    fn describe(&self) -> String {
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        format!("replay {name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_play_in_order_and_at_their_recorded_spacing() {
        let dir = std::env::temp_dir().join(format!("tuican-replay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.log");
        std::fs::write(
            &path,
            "(100.000000) can0 001#01 R\nnot a frame\n(100.050000) can0 002#02 T\n",
        )
        .unwrap();

        let mut r = Replay::open(&path).unwrap();
        let first = r.recv(Duration::from_millis(5)).unwrap().unwrap();
        assert_eq!(&*first.data, &[1]);
        // 50 ms later in the recording, so not yet.
        assert!(r.recv(Duration::from_millis(5)).unwrap().is_none());
        std::thread::sleep(Duration::from_millis(60));
        let second = r.recv(Duration::from_millis(5)).unwrap().unwrap();
        assert_eq!(&*second.data, &[2]);
        assert!(
            r.recv(Duration::from_millis(1)).unwrap().is_none(),
            "end of file"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
