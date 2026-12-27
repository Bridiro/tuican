//! Received signals over time, for the plots.
//!
//! Only the data lives here; each front end draws it its own way. History goes
//! back to when a signal was first plotted, within a fixed amount of memory:
//! a value that does not change costs nothing, and once the room is used up
//! the older half is thinned to its extremes.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::dbc::{Database, codec};
use crate::transport::candump;

/// The time windows `+` and `-` step through, in seconds.
pub const WINDOWS: &[u64] = &[1, 2, 5, 10, 30, 60, 120];
const DEFAULT_WINDOW: usize = 3;
/// Shared by all the series of one plot. A point is 16 bytes, so 64 MB, which
/// is an hour of eleven signals that change 100 times a second.
const MAX_POINTS: usize = 4_000_000;

/// Seconds since the plot was made, and the value.
pub type Point = (f64, f64);

/// One signal's values, oldest first.
#[derive(Default)]
pub struct History {
    points: Vec<Point>,
    /// How far apart the thinned part's extremes were taken, in seconds.
    grid: f64,
}

impl History {
    /// Everything between two moments, plus the neighbour on either side, so a
    /// line drawn through it reaches both edges.
    pub fn slice(&self, from: f64, to: f64) -> &[Point] {
        let a = self.points.partition_point(|p| p.0 < from);
        let b = self.points.partition_point(|p| p.0 <= to);
        &self.points[a.saturating_sub(1)..(b + 1).min(self.points.len())]
    }

    /// The line between two moments, cut exactly at both.
    pub fn line(&self, from: f64, to: f64) -> Vec<Point> {
        let near = self.slice(from, to);
        let cut = |a: Point, b: Point, t: f64| (t, a.1 + (b.1 - a.1) * (t - a.0) / (b.0 - a.0));
        let mut out = Vec::with_capacity(near.len());
        for (i, &p) in near.iter().enumerate() {
            if p.0 < from {
                out.extend(near.get(i + 1).map(|&next| cut(p, next, from)));
            } else if p.0 > to {
                out.extend(i.checked_sub(1).map(|i| cut(near[i], p, to)));
            } else {
                out.push(p);
            }
        }
        out
    }

    /// The value as it stood at some moment.
    pub fn at(&self, t: f64) -> Option<f64> {
        let i = self.points.partition_point(|p| p.0 <= t);
        Some(self.points[i.checked_sub(1)?].1)
    }

    pub fn first(&self) -> Option<f64> {
        self.points.first().map(|p| p.0)
    }

    pub fn last(&self) -> Option<f64> {
        self.points.last().map(|p| p.0)
    }

    fn push(&mut self, t: f64, v: f64, max: usize) {
        if !v.is_finite() {
            return;
        }
        // Three in a row say no more than the outer two.
        if let [.., (_, a), (at, b)] = self.points.as_mut_slice()
            && (*a, *b) == (v, v)
        {
            *at = t;
            return;
        }
        if self.points.len() >= max {
            self.thin(max);
        }
        if self.points.len() == self.points.capacity() {
            // Doubling could take twice the room there is.
            self.points.reserve_exact((self.points.len() / 4).max(64));
        }
        self.points.push((t, v));
    }

    /// Keep the newest half of the room as it is, and of everything older only
    /// the extremes, as closely as fits a quarter.
    fn thin(&mut self, max: usize) {
        let split = self.points.len().saturating_sub(max / 2);
        let (old, new) = self.points.split_at(split);
        let (Some(first), Some(last)) = (old.first(), old.last()) else {
            return;
        };
        self.grid = self
            .grid
            .max((last.0 - first.0) / split as f64)
            .max(f64::EPSILON);
        let mut kept = extremes(old, self.grid);
        while kept.len() > (max / 4).max(2) {
            self.grid *= 2.0;
            kept = extremes(&kept, self.grid);
        }
        kept.extend_from_slice(new);
        self.points = kept;
    }
}

/// The lowest and highest point of every `grid` seconds, in time order: fewer
/// points that look the same from afar, spikes included.
pub fn extremes(points: &[Point], grid: f64) -> Vec<Point> {
    let cell = |p: &Point| (p.0 / grid).floor();
    let mut out = Vec::new();
    for run in points.chunk_by(|a, b| cell(a) == cell(b)) {
        let by_value = |a: &&Point, b: &&Point| a.1.total_cmp(&b.1);
        let (Some(lo), Some(hi)) = (run.iter().min_by(by_value), run.iter().max_by(by_value))
        else {
            continue;
        };
        let (a, b) = if lo.0 <= hi.0 { (lo, hi) } else { (hi, lo) };
        out.push(*a);
        if a != b {
            out.push(*b);
        }
    }
    out
}

pub struct Series {
    pub message: String,
    pub signal: String,
    pub unit: String,
    pub points: History,
    /// Holds all of the recording being replayed, so the replay adds nothing.
    read_ahead: bool,
}

/// A recording being replayed, in the plot's time.
#[derive(Clone, Copy, Default)]
pub struct Recording {
    /// When its first frame played.
    pub start: Option<f64>,
    /// When its last one will, once the file has been read.
    pub end: Option<f64>,
}

/// What [`scan`] found in a recording, in its own time.
pub struct Scan {
    series: Vec<(String, String, History)>,
    len: f64,
}

pub struct Plot {
    pub series: Vec<Series>,
    pub show: bool,
    pub recording: Option<Recording>,
    window: usize,
    epoch: Instant,
}

impl Default for Plot {
    fn default() -> Self {
        Self {
            series: Vec::new(),
            show: false,
            recording: None,
            window: DEFAULT_WINDOW,
            epoch: Instant::now(),
        }
    }
}

impl Plot {
    pub fn window(&self) -> Duration {
        Duration::from_secs(WINDOWS[self.window])
    }

    /// Positive widens the window, negative narrows it.
    pub fn zoom(&mut self, step: i32) {
        self.window = (self.window as i32 + step).clamp(0, WINDOWS.len() as i32 - 1) as usize;
    }

    /// Jump to one of [`WINDOWS`]; other lengths are ignored.
    pub fn set_window(&mut self, secs: u64) {
        if let Some(i) = WINDOWS.iter().position(|w| *w == secs) {
            self.window = i;
        }
    }

    /// A moment in the plot's time; negative before the plot was made.
    pub fn secs(&self, at: Instant) -> f64 {
        match at.checked_duration_since(self.epoch) {
            Some(d) => d.as_secs_f64(),
            None => -self.epoch.duration_since(at).as_secs_f64(),
        }
    }

    pub fn has(&self, message: &str, signal: &str) -> bool {
        self.series
            .iter()
            .any(|s| s.message == message && s.signal == signal)
    }

    /// Add the signal, or remove it if it is already plotted. True if added.
    pub fn toggle(&mut self, message: &str, signal: &str, unit: &str) -> bool {
        if self.has(message, signal) {
            self.series
                .retain(|s| !(s.message == message && s.signal == signal));
            return false;
        }
        self.series.push(Series {
            message: message.into(),
            signal: signal.into(),
            unit: unit.into(),
            points: History::default(),
            read_ahead: false,
        });
        // Everyone's share just got smaller.
        let share = self.share();
        for s in &mut self.series {
            if s.points.points.len() > share {
                s.points.thin(share);
            }
        }
        true
    }

    /// The points one series may have.
    pub fn share(&self) -> usize {
        MAX_POINTS / self.series.len().max(1)
    }

    /// A decoded frame arrived: extend every series it carries.
    pub fn record(&mut self, message: &str, values: &HashMap<String, f64>, at: Instant) {
        let (t, share) = (self.secs(at), self.share());
        let live = |s: &&mut Series| s.message == message && !s.read_ahead;
        for s in self.series.iter_mut().filter(live) {
            if let Some(&v) = values.get(&s.signal) {
                s.points.push(t, v, share);
            }
        }
    }

    // ---- recordings --------------------------------------------------------

    /// The channel is on another bus, or on none. What a recording still had
    /// to play never happened.
    pub fn restart(&mut self, replaying: bool, now: Instant) {
        let now = self.secs(now);
        for s in self.series.iter_mut().filter(|s| s.read_ahead) {
            s.read_ahead = false;
            let played = s.points.points.partition_point(|p| p.0 <= now);
            s.points.points.truncate(played);
        }
        self.recording = replaying.then(Recording::default);
    }

    /// A frame came in; the first one says when the recording started.
    pub fn heard(&mut self, at: Instant) {
        let t = self.secs(at);
        if let Some(r) = &mut self.recording {
            r.start.get_or_insert(t);
        }
    }

    /// Signals to look up in the recording being replayed.
    pub fn unread(&self) -> Vec<(String, String)> {
        if self.recording.is_none_or(|r| r.start.is_none()) {
            return Vec::new();
        }
        self.series
            .iter()
            .filter(|s| !s.read_ahead)
            .map(|s| (s.message.clone(), s.signal.clone()))
            .collect()
    }

    /// Take what a scan of the recording being replayed found.
    pub fn fill(&mut self, scan: Scan) {
        let share = self.share();
        let Some((r, start)) = self
            .recording
            .as_mut()
            .and_then(|r| r.start.map(|s| (r, s)))
        else {
            return;
        };
        r.end = Some(start + scan.len);
        for (message, signal, found) in scan.series {
            let Some(s) = self
                .series
                .iter_mut()
                .find(|s| s.message == message && s.signal == signal)
            else {
                continue;
            };
            let before = s.points.points.partition_point(|p| p.0 < start);
            s.points.points.truncate(before);
            for (t, v) in found.points {
                s.points.push(start + t, v, share);
            }
            s.read_ahead = true;
        }
    }
}

/// Read a whole recording for some signals (message, signal), each getting at
/// most `share` points. Takes a while for a big file: not for a UI thread.
pub fn scan(
    path: &Path,
    db: &Database,
    wanted: &[(String, String)],
    share: usize,
) -> io::Result<Scan> {
    let mut series: Vec<_> = wanted
        .iter()
        .map(|(m, s)| (m.clone(), s.clone(), History::default()))
        .collect();
    let (mut base, mut len) = (None, 0.0f64);
    for line in BufReader::new(File::open(path)?).lines() {
        let Some((ts, frame)) = candump::parse_log_line(&line?) else {
            continue;
        };
        // As the replay does: one out of order plays right after the last.
        len = len.max(ts - *base.get_or_insert(ts));
        let Some(msg) = db
            .by_id(frame.id)
            .filter(|m| series.iter().any(|(name, ..)| *name == m.name))
        else {
            continue;
        };
        for d in codec::decode_message(msg, &frame.data) {
            for (_, _, h) in series
                .iter_mut()
                .filter(|(m, s, _)| *m == msg.name && *s == d.name)
            {
                h.push(len, d.value, share);
            }
        }
    }
    Ok(Scan { series, len })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(v: f64) -> HashMap<String, f64> {
        HashMap::from([("a".to_string(), v), ("b".to_string(), 2.0)])
    }

    #[test]
    fn set_window_picks_an_offered_length_only() {
        let mut p = Plot::default();
        p.set_window(30);
        assert_eq!(p.window(), Duration::from_secs(30));
        p.set_window(7);
        assert_eq!(p.window(), Duration::from_secs(30));
    }

    #[test]
    fn toggling_adds_then_removes() {
        let mut p = Plot::default();
        assert!(p.toggle("M", "a", "V"));
        assert!(p.has("M", "a"));
        assert!(!p.toggle("M", "a", "V"));
        assert!(p.series.is_empty());
    }

    #[test]
    fn only_the_plotted_signals_of_the_right_message_are_kept() {
        let mut p = Plot::default();
        p.toggle("M", "a", "V");
        let now = Instant::now();
        p.record("M", &values(1.0), now);
        p.record("Other", &values(3.0), now);
        assert_eq!(p.series[0].points.points, [(p.secs(now), 1.0)]);
    }

    #[test]
    fn a_steady_value_takes_no_room_and_still_reads_right() {
        let mut h = History::default();
        for i in 0..10_000 {
            h.push(i as f64, if i < 5_000 { 1.0 } else { 7.0 }, 1_000);
        }
        assert_eq!(h.points.len(), 4);
        assert_eq!((h.at(4_999.5), h.at(5_000.0)), (Some(1.0), Some(7.0)));
        assert_eq!((h.at(-1.0), h.at(1e9)), (None, Some(7.0)));
        // A window with no sample in it still has a line through it.
        assert_eq!(h.line(100.0, 200.0), [(100.0, 1.0), (200.0, 1.0)]);
        assert_eq!(h.line(4_999.5, 6_000.0)[0], (4_999.5, 4.0));
        assert!(h.line(20_000.0, 20_010.0).is_empty());
    }

    #[test]
    fn a_long_history_stays_within_its_room_and_keeps_its_spikes() {
        let mut h = History::default();
        let max = 1_000;
        for i in 0..200_000 {
            let v = if i == 777 { 500.0 } else { (i % 10) as f64 };
            h.push(i as f64 * 0.01, v, max);
            assert!(h.points.len() <= max);
        }
        assert!(h.points.capacity() <= max * 5 / 4);
        assert!(h.points.is_sorted_by(|a, b| a.0 <= b.0));
        assert!(h.points.iter().any(|p| p.1 == 500.0), "lost the spike");
        assert!(h.first().unwrap() < 10.0, "forgot the beginning");
        // The newest part is as it came.
        let last: Vec<f64> = h.points.iter().rev().take(3).map(|p| p.1).collect();
        assert_eq!(last, [9.0, 8.0, 7.0]);
    }

    #[test]
    fn more_series_share_the_same_room() {
        let mut p = Plot::default();
        p.toggle("M", "a", "");
        assert_eq!(p.share(), MAX_POINTS);
        p.toggle("M", "b", "");
        assert_eq!(p.share(), MAX_POINTS / 2);
    }

    #[test]
    fn a_recording_is_known_before_it_plays_and_forgotten_when_it_stops() {
        let demo = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/demo.dbc");
        let db = crate::dbc::load::load(demo.as_ref()).unwrap();
        let msg = db.messages.iter().find(|m| m.name == "MotorStatus");
        let msg = msg.unwrap();
        let sig = msg.signals.iter().find(|s| s.name == "temperature");
        let line = |t: f64, v: f64| {
            let mut data = vec![0; msg.len];
            codec::patch(sig.unwrap(), &mut data, v);
            let frame = crate::transport::Frame::new(msg.id, crate::transport::Payload::new(&data));
            format!("({t:.6}) can0 {} R\n", candump::format(&frame))
        };
        let path = std::env::temp_dir().join(format!("toucanet-scan-{}.log", std::process::id()));
        let text = line(100.0, 20.0) + "junk\n" + &line(130.0, 30.0) + &line(160.0, 40.0);
        std::fs::write(&path, text).unwrap();

        let mut p = Plot::default();
        p.toggle("MotorStatus", "temperature", "degC");
        let t0 = Instant::now();
        let reading = |v| HashMap::from([("temperature".to_string(), v)]);
        p.record("MotorStatus", &reading(5.0), t0);
        p.restart(true, t0);
        assert!(p.unread().is_empty(), "not started yet");
        let t1 = t0 + Duration::from_secs(1);
        p.heard(t1);
        p.record("MotorStatus", &reading(20.0), t1);
        let found = scan(&path, &db, &p.unread(), p.share()).unwrap();
        let _ = std::fs::remove_file(path);
        p.fill(found);
        assert!(p.unread().is_empty());
        let start = p.secs(t1);
        assert_eq!(p.recording.unwrap().end, Some(start + 60.0));
        // Live again at the second frame: it is there already.
        p.record("MotorStatus", &reading(30.0), t1 + Duration::from_secs(30));
        let h = &p.series[0].points;
        let found: Vec<f64> = h.points.iter().map(|p| p.1).collect();
        assert_eq!(found, [5.0, 20.0, 30.0, 40.0]);
        assert_eq!(h.at(start + 59.0), Some(30.0));

        p.restart(false, t1 + Duration::from_secs(40));
        assert_eq!(p.series[0].points.at(1e9), Some(30.0));
        p.record("MotorStatus", &reading(6.0), t1 + Duration::from_secs(50));
        assert_eq!(p.series[0].points.at(1e9), Some(6.0));
    }

    #[test]
    fn zoom_stays_within_the_offered_windows() {
        let mut p = Plot::default();
        p.zoom(-100);
        assert_eq!(p.window(), Duration::from_secs(WINDOWS[0]));
        p.zoom(100);
        assert_eq!(p.window(), Duration::from_secs(*WINDOWS.last().unwrap()));
    }
}
