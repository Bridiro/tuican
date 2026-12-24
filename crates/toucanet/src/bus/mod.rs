//! The one thread allowed to touch the adapter.
//!
//! It owns the transport, the clock, and the periodic-send table, and knows
//! nothing about DBCs or the UI. Everything crosses as [`Command`] and
//! [`Event`] values, so there is no lock anywhere in the program.

pub mod command;
pub mod cyclic;
pub mod event;
pub(crate) mod log;

use std::cell::RefCell;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};

use crate::flash::{self, FlashError};
use crate::remote::client::{self, Exit};
use crate::transport::{self, Frame, Transport, TransportError, TransportSpec};
use command::Command;
use cyclic::Cyclic;
use event::{Event, Stats};
use log::Log;

/// How long a single pass may spend draining the receive queue.
///
/// Draining continuously is not an optimisation. It stops a gs_usb adapter
/// backing up and stalling its own transmit path.
const DRAIN_SLICE: Duration = Duration::from_millis(10);
/// Also how often an adapter shared with other instances gets to serve them,
/// so it bounds the latency of their sends.
const IDLE_SLICE: Duration = Duration::from_millis(5);
const STATS_EVERY: Duration = Duration::from_millis(200);
/// How long a flash waits for the front end to work out a key, network included.
const KEY_TIME: Duration = Duration::from_secs(10);

/// How soon to try again after the link drops, and the ceiling the backoff
/// climbs to. The first retry is quick because the common cause is a board
/// being reset, which re-enumerates within a second or so.
pub(crate) const FIRST_RETRY: Duration = Duration::from_millis(250);
pub(crate) const MAX_RETRY: Duration = Duration::from_secs(2);

pub struct Bus {
    transport: Option<Box<dyn Transport>>,
    /// What we are connected to, or were until the link dropped. Kept so the
    /// bus can reopen it without the user doing anything.
    spec: Option<TransportSpec>,
    retry_at: Option<Instant>,
    retry_backoff: Duration,
    retry_count: u32,
    cyclic: Cyclic,
    commands: Receiver<Command>,
    events: Sender<Event>,
    stats: Stats,
    stats_sent: Instant,
    running: bool,
    log: Log,
    trace: bool,
}

pub fn spawn(commands: Receiver<Command>, events: Sender<Event>) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("can-bus".into())
        .spawn(move || {
            Bus {
                transport: None,
                spec: None,
                retry_at: None,
                retry_backoff: FIRST_RETRY,
                retry_count: 0,
                cyclic: Cyclic::default(),
                commands,
                log: Log::new(events.clone()),
                events,
                stats: Stats::default(),
                stats_sent: Instant::now(),
                running: true,
                trace: false,
            }
            .run()
        })
        .expect("spawn bus thread")
}

impl Bus {
    fn run(mut self) {
        while self.running {
            // Block only until there is something to do: the next periodic
            // frame, or the next reconnect attempt.
            let now = Instant::now();
            let mut budget = IDLE_SLICE;
            let mut sending = false;
            if self.transport.is_some() {
                if let Some(due) = self.cyclic.next_due() {
                    budget = budget.min(due.saturating_duration_since(now));
                    sending = true;
                }
            } else if let Some(at) = self.retry_at {
                budget = budget.min(at.saturating_duration_since(now));
            }

            // `recv_timeout` yields the thread before it waits, and macOS then
            // takes 20 ms to come back now and then. So while sending, sleep and
            // look; in short steps, as a command cannot end a sleep.
            let cmd = if sending {
                std::thread::sleep(budget.min(Duration::from_millis(1)));
                self.commands.try_recv().map_err(|e| match e {
                    TryRecvError::Empty => RecvTimeoutError::Timeout,
                    TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
                })
            } else {
                self.commands.recv_timeout(budget)
            };
            match cmd {
                Ok(cmd) => {
                    self.handle(cmd);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }

            if self.transport.is_some() {
                for (id, data) in self.cyclic.take_due(Instant::now()) {
                    self.transmit(&Frame::new(id, data));
                }
                self.drain();
            } else {
                // Periodic sends are deliberately left in place while the link
                // is down; they resume on their own when it comes back.
                self.try_reconnect();
            }
            self.report();
        }
        // Dropping the transport takes the adapter off the bus.
        self.transport = None;
    }

    fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::Connect(spec) => self.connect(spec),
            Command::Disconnect => self.disconnect(),
            Command::Send { id, data } => {
                self.transmit(&Frame::new(id, data));
                self.report_now();
            }
            // No report each time: a rule can forward a whole bus.
            Command::Forward(frame) => self.transmit(&frame),
            Command::SetCyclic {
                key,
                id,
                data,
                period,
            } => self.cyclic.set(key, id, data, period),
            Command::ClearCyclic(key) => self.cyclic.remove(&key),
            Command::ClearAllCyclic => self.cyclic.clear(),
            Command::StartLog(path) => self.log.start(path),
            Command::StopLog => self.log.stop(),
            Command::Trace(on) => self.trace = on,
            Command::Flash { firmware, options } => self.flash(&firmware, &options),
            // Only meaningful while a flash runs; see `flash`.
            Command::CancelFlash | Command::Key(_) => {}
            // For rules at the far end of a remote interface.
            Command::Value { .. } | Command::Rules { .. } => {}
            Command::Shutdown => self.running = false,
        }
    }

    fn connect(&mut self, spec: TransportSpec) {
        // Close the old adapter *before* opening the new one. Assigning to this
        // one field is the whole of the "only one interface is ever live" rule.
        self.transport = None;
        self.cyclic.clear();
        self.stats = Stats::default();
        self.retry_at = None;
        self.retry_backoff = FIRST_RETRY;
        self.retry_count = 0;
        self.spec = None;

        // A remote interface has its own loop, here on the bus thread; it
        // comes back when the user leaves it.
        let mut spec = spec;
        while let TransportSpec::Remote { .. } = spec {
            let exit = client::run(
                spec,
                &self.commands,
                &self.events,
                &mut self.log,
                &mut self.stats,
            );
            match exit {
                Exit::Connect(next) => spec = next,
                Exit::Idle => return,
                Exit::Quit => {
                    self.running = false;
                    return;
                }
            }
            self.stats = Stats::default();
        }
        self.spec = Some(spec.clone());

        match transport::spec::open(&spec) {
            Ok(t) => {
                let who = t.describe();
                self.transport = Some(t);
                tracing::info!(%who, "connected");
                self.emit(Event::Connected {
                    spec,
                    who,
                    resumed: false,
                    rules: false,
                });
            }
            Err(e) => {
                tracing::warn!(error = %e, "connect failed");
                self.emit(Event::ConnectFailed(e.to_string()));
            }
        }
    }

    fn disconnect(&mut self) {
        self.transport = None;
        self.spec = None;
        self.retry_at = None;
        self.cyclic.clear();
        tracing::info!("disconnected");
        self.emit(Event::Disconnected { retrying: false });
    }

    /// The link went away underneath us. Schedule a retry rather than making
    /// the user reconnect by hand: the usual cause is a board being reset.
    fn lost_link(&mut self) {
        self.transport = None;
        self.retry_count = 0;
        self.retry_backoff = FIRST_RETRY;
        self.retry_at = self.spec.as_ref().map(|_| Instant::now() + FIRST_RETRY);
        let retrying = self.retry_at.is_some();
        tracing::warn!(retrying, "link lost");
        self.emit(Event::Disconnected { retrying });
    }

    fn try_reconnect(&mut self) {
        let Some(at) = self.retry_at else { return };
        if Instant::now() < at {
            return;
        }
        let Some(spec) = self.spec.clone() else {
            self.retry_at = None;
            return;
        };
        self.retry_count += 1;
        match transport::spec::open(&spec) {
            Ok(t) => {
                let who = t.describe();
                self.transport = Some(t);
                self.retry_at = None;
                self.retry_backoff = FIRST_RETRY;
                // Stale deadlines would otherwise all come due at once.
                self.cyclic.rearm(Instant::now());
                tracing::info!(%who, attempts = self.retry_count, "link restored");
                self.emit(Event::Connected {
                    spec,
                    who,
                    resumed: true,
                    rules: false,
                });
            }
            Err(e) => {
                tracing::debug!(error = %e, attempt = self.retry_count, "retry failed");
                self.retry_backoff = (self.retry_backoff * 2).min(MAX_RETRY);
                self.retry_at = Some(Instant::now() + self.retry_backoff);
                self.emit(Event::Reconnecting {
                    attempt: self.retry_count,
                });
            }
        }
    }

    fn transmit(&mut self, frame: &Frame) {
        let Some(t) = self.transport.as_mut() else {
            self.emit(Event::BusError("not connected".into()));
            return;
        };
        match t.send(frame) {
            Ok(()) => {
                self.stats.tx += 1;
                self.log(frame, true, false);
            }
            Err(e) => {
                self.stats.tx_errors += 1;
                let fatal = matches!(e, transport::TransportError::Disconnected);
                self.emit(Event::BusError(format!(
                    "tx {}: {e}",
                    crate::canid::display(frame.id)
                )));
                if fatal {
                    self.lost_link();
                }
            }
        }
    }

    fn drain(&mut self) {
        let mut deadline = Instant::now() + DRAIN_SLICE;
        if let Some(due) = self.cyclic.next_due() {
            deadline = deadline.min(due);
        }
        // Read at least once, or short periods would leave no time for it.
        loop {
            let Some(t) = self.transport.as_mut() else {
                return;
            };
            let left = deadline.saturating_duration_since(Instant::now());
            match t.recv(left.min(Duration::from_millis(2))) {
                Ok(Some(frame)) if frame.echo => self.stats.tx_echo += 1,
                Ok(Some(frame)) => {
                    self.stats.rx += 1;
                    self.log(&frame, false, true);
                    self.emit(Event::Rx(frame, Instant::now()));
                }
                Ok(None) => return,
                Err(transport::TransportError::Disconnected) => {
                    self.lost_link();
                    return;
                }
                Err(e) => {
                    self.emit(Event::BusError(e.to_string()));
                    return;
                }
            }
            // A frame a rule forwards here must not wait for this bus to go quiet.
            if Instant::now() >= deadline || !self.commands.is_empty() {
                return;
            }
        }
    }

    /// Run a flash job to the end, on the adapter we already hold. This blocks
    /// the loop on purpose: nothing else should talk on the bus meanwhile.
    fn flash(&mut self, fw: &flash::Firmware, opts: &flash::Options) {
        let Some(mut t) = self.transport.take() else {
            self.emit(Event::FlashDone(Err("not connected".into())));
            return;
        };
        let (commands, events) = (self.commands.clone(), self.events.clone());
        // Commands that arrive meanwhile run afterwards, in order.
        let deferred = RefCell::new(Vec::new());
        let mut shown: Option<(flash::Phase, Instant)> = None;
        let mut progress = |p: flash::Progress| {
            let now = Instant::now();
            if shown.is_none_or(|(phase, at)| phase != p.phase || now - at >= STATS_EVERY / 2) {
                let _ = events.send(Event::Flash(p));
                shown = Some((p.phase, now));
            }
            let mut go = true;
            for cmd in commands.try_iter() {
                match cmd {
                    Command::CancelFlash => go = false,
                    Command::Shutdown => {
                        go = false;
                        deferred.borrow_mut().push(cmd);
                    }
                    other => deferred.borrow_mut().push(other),
                }
            }
            go
        };
        let mut ask = |resource: u8, seed: &[u8]| {
            let _ = events.send(Event::Seed {
                resource,
                seed: seed.to_vec(),
            });
            let deadline = Instant::now() + KEY_TIME;
            loop {
                match commands.recv_deadline(deadline) {
                    Ok(Command::Key(key)) => return key.map_err(FlashError::Other),
                    Ok(Command::CancelFlash) => return Err(FlashError::Cancelled),
                    Ok(cmd @ Command::Shutdown) => {
                        deferred.borrow_mut().push(cmd);
                        return Err(FlashError::Cancelled);
                    }
                    Ok(other) => deferred.borrow_mut().push(other),
                    Err(_) => return Err(FlashError::Other("no key came for the seed".into())),
                }
            }
        };
        let result = flash::run(
            &mut Wire {
                bus: self,
                inner: t.as_mut(),
            },
            fw,
            opts,
            &mut ask,
            &mut progress,
        );
        self.transport = Some(t);
        self.cyclic.rearm(Instant::now());
        let lost = matches!(
            result,
            Err(FlashError::Transport(TransportError::Disconnected))
        );
        self.emit(Event::FlashDone(result.map_err(|e| e.to_string())));
        if lost {
            self.lost_link();
        }
        self.report_now();
        for cmd in deferred.into_inner() {
            self.handle(cmd);
        }
    }

    fn report(&mut self) {
        if self.stats_sent.elapsed() >= STATS_EVERY {
            self.report_now();
        }
    }

    /// Every frame that crosses the wire goes through here. `shown` says it is
    /// also reported as [`Event::Rx`]; a trace carries the ones that are not.
    fn log(&mut self, frame: &Frame, tx: bool, shown: bool) {
        if self.trace && !shown {
            self.emit(Event::Trace {
                frame: *frame,
                at: Instant::now(),
                tx,
            });
        }
        if self.log.active() {
            let iface = self
                .spec
                .as_ref()
                .map_or("can0".into(), TransportSpec::log_name);
            self.log.write(SystemTime::now(), &iface, frame, tx);
        }
    }

    fn report_now(&mut self) {
        self.stats_sent = Instant::now();
        self.log.flush();
        self.stats.logged = self.log.frames;
        self.stats.cyclic = self.cyclic.counts();
        let stats = self.stats.clone();
        self.emit(Event::Stats(stats));
    }

    fn emit(&self, event: Event) {
        // A closed channel means the UI is already gone; nothing to do about it.
        let _ = self.events.send(event);
    }
}

/// The adapter as a flash job sees it: still counted and logged, so a log
/// taken during a flash shows every packet both ways.
struct Wire<'a> {
    bus: &'a mut Bus,
    inner: &'a mut dyn Transport,
}

impl Transport for Wire<'_> {
    fn send(&mut self, frame: &Frame) -> Result<(), TransportError> {
        self.inner.send(frame)?;
        self.bus.stats.tx += 1;
        self.bus.log(frame, true, false);
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Frame>, TransportError> {
        let got = self.inner.recv(timeout)?;
        match &got {
            Some(f) if f.echo => self.bus.stats.tx_echo += 1,
            Some(f) => {
                self.bus.stats.rx += 1;
                self.bus.log(f, false, false);
            }
            None => {}
        }
        Ok(got)
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canid;
    use crate::transport::Payload;

    /// The scheduler must keep firing, and on time. Regression test for a
    /// periodic send that stopped after its first frame, and for one that ran at
    /// less than half its rate.
    #[test]
    fn cyclic_keeps_firing_at_the_requested_rate() {
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (evt_tx, evt_rx) = crossbeam_channel::unbounded();
        let handle = spawn(cmd_rx, evt_tx);

        cmd_tx
            .send(Command::Connect(TransportSpec::Virtual))
            .unwrap();
        cmd_tx
            .send(Command::SetCyclic {
                key: "M".into(),
                id: canid::make(0x123, false).unwrap(),
                data: Payload::new(&[1, 2, 3]),
                period: Duration::from_millis(1),
            })
            .unwrap();

        std::thread::sleep(Duration::from_millis(500));
        cmd_tx.send(Command::Shutdown).unwrap();
        handle.join().unwrap();

        let tx = evt_rx
            .try_iter()
            .filter_map(|e| match e {
                Event::Stats(s) => Some(s.tx),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        // 500 ms at 1 ms is 500. Slack for a loaded CI machine, but waiting for
        // received frames past the next deadline gave 200, which must fail.
        assert!(tx >= 250, "only {tx} frames in 500 ms at a 1 ms period");
    }

    #[test]
    fn disconnect_takes_the_link_down_for_good() {
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (evt_tx, evt_rx) = crossbeam_channel::unbounded();
        let handle = spawn(cmd_rx, evt_tx);
        cmd_tx
            .send(Command::Connect(TransportSpec::Virtual))
            .unwrap();
        cmd_tx.send(Command::Disconnect).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        cmd_tx.send(Command::Shutdown).unwrap();
        handle.join().unwrap();
        let events: Vec<Event> = evt_rx.try_iter().collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Disconnected { retrying: false }))
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::Connected { resumed: true, .. }))
        );
    }

    /// The reported bug: resetting the board dropped the link and left the user
    /// to reconnect by hand. The bus must notice, retry, and pick the periodic
    /// sends back up on its own.
    #[test]
    fn a_dropped_link_comes_back_by_itself_with_its_periodic_sends() {
        crate::transport::virt::flaky::arm(1);
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (evt_tx, evt_rx) = crossbeam_channel::unbounded();
        let handle = spawn(cmd_rx, evt_tx);

        cmd_tx.send(Command::Connect(TransportSpec::Flaky)).unwrap();
        cmd_tx
            .send(Command::SetCyclic {
                key: "M".into(),
                id: canid::make(0x123, false).unwrap(),
                data: Payload::new(&[0]),
                period: Duration::from_millis(10),
            })
            .unwrap();

        std::thread::sleep(Duration::from_millis(800));
        cmd_tx.send(Command::Shutdown).unwrap();
        handle.join().unwrap();

        let events: Vec<Event> = evt_rx.try_iter().collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Disconnected { retrying: true })),
            "never reported the drop as retryable"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Connected { resumed: true, .. })),
            "never reconnected on its own"
        );
        // And the periodic send is running again, not merely reconnected.
        let tx = events
            .iter()
            .filter_map(|e| match e {
                Event::Stats(s) => Some(s.tx),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        assert!(tx > 5, "periodic sends did not resume (tx = {tx})");
    }

    /// With no bootloader answering, a flash waits until cancelled; what was
    /// asked for meanwhile runs afterwards rather than mid-flash.
    #[test]
    fn a_flash_waits_for_the_bootloader_until_cancelled() {
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (evt_tx, evt_rx) = crossbeam_channel::unbounded();
        let handle = spawn(cmd_rx, evt_tx);

        cmd_tx
            .send(Command::Connect(TransportSpec::Virtual))
            .unwrap();
        cmd_tx
            .send(Command::Flash {
                firmware: flash::Firmware {
                    segments: vec![flash::srec::Segment {
                        addr: 0,
                        data: vec![1, 2, 3],
                    }],
                },
                options: Box::default(),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(150));
        cmd_tx
            .send(Command::Send {
                id: canid::make(0x123, false).unwrap(),
                data: Payload::new(&[0xAA]),
            })
            .unwrap();
        cmd_tx.send(Command::CancelFlash).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        cmd_tx.send(Command::Shutdown).unwrap();
        handle.join().unwrap();

        let events: Vec<Event> = evt_rx.try_iter().collect();
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Flash(flash::Progress {
                phase: flash::Phase::Connecting,
                ..
            })
        )));
        let done = events
            .iter()
            .position(|e| matches!(e, Event::FlashDone(Err(m)) if m == "cancelled"))
            .expect("cancelled flash reported");
        let echoed = events
            .iter()
            .position(|e| matches!(e, Event::Rx(f, _) if canid::raw(f.id) == 0x123))
            .expect("the send made while flashing still happened");
        assert!(echoed > done, "it went out during the flash");
    }

    /// A server has no key library: the seed goes out, the client's key comes
    /// back, and a trace covers the frames a flash does not otherwise report.
    #[test]
    fn a_locked_target_is_flashed_with_a_key_from_outside() {
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (evt_tx, evt_rx) = crossbeam_channel::unbounded();
        let handle = spawn(cmd_rx, evt_tx);
        cmd_tx
            .send(Command::Connect(TransportSpec::Target))
            .unwrap();
        cmd_tx.send(Command::Trace(true)).unwrap();
        let mut options = flash::Options {
            seed_key: Some(flash::SeedKey::Ask),
            ..Default::default()
        };
        options.timeouts.t6 = Duration::from_millis(2);
        options.timeouts.t5 = Duration::from_millis(20);
        cmd_tx
            .send(Command::Flash {
                firmware: flash::Firmware {
                    segments: vec![flash::srec::Segment {
                        addr: 0,
                        data: vec![1, 2, 3],
                    }],
                },
                options: Box::new(options),
            })
            .unwrap();
        let (mut sent, mut received) = (0, 0);
        let result = loop {
            match evt_rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                Event::Seed { resource, seed } => {
                    assert_eq!((resource, seed.as_slice()), (0x10, &[5, 6, 7][..]));
                    cmd_tx.send(Command::Key(Ok(vec![4, 5, 6]))).unwrap();
                }
                Event::Trace { tx: true, .. } => sent += 1,
                Event::Trace { tx: false, .. } => received += 1,
                Event::FlashDone(r) => break r,
                _ => {}
            }
        };
        assert_eq!(result, Ok(()));
        assert!(sent > 5 && received > 5, "{sent} sent, {received} received");
        cmd_tx.send(Command::Shutdown).unwrap();
        handle.join().unwrap();
    }

    /// Everything that crosses the wire, both ways, ends up in the log.
    #[test]
    fn a_log_records_what_we_send_and_what_comes_back() {
        let path = std::env::temp_dir().join(format!("tuican-bus-{}.log", std::process::id()));
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (evt_tx, evt_rx) = crossbeam_channel::unbounded();
        let handle = spawn(cmd_rx, evt_tx);

        cmd_tx
            .send(Command::Connect(TransportSpec::Virtual))
            .unwrap();
        cmd_tx.send(Command::StartLog(path.clone())).unwrap();
        cmd_tx
            .send(Command::Send {
                id: canid::make(0x123, false).unwrap(),
                data: Payload::new(&[0xAA]),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(100));
        cmd_tx.send(Command::StopLog).unwrap();
        cmd_tx.send(Command::Shutdown).unwrap();
        handle.join().unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(text.contains("123#AA T"), "tx missing:\n{text}");
        assert!(text.contains("123#AA R"), "loopback rx missing:\n{text}");
        assert!(
            evt_rx.try_iter().any(|e| matches!(e, Event::Logging(None))),
            "the UI is told the log closed"
        );
    }
}
