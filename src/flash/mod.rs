//! Flashing boards that run the OpenBLT bootloader, over CAN or CAN FD.
//!
//! This is the host side of the XCP subset OpenBLT speaks, run the way
//! BootCommander runs it: connect (retrying until the bootloader answers),
//! unlock with seed/key if the target asks for it, start programming, erase
//! every segment of the image, program them, then end programming and reset
//! the target into the new firmware. Written from the OpenBLT manual and the
//! XCP 1.0 command set.
//!
//! It drives a plain [`Transport`], so the same code runs inside the bus
//! thread for the TUI and directly on an adapter for `tuican flash`.

mod seedkey;
pub mod srec;
#[cfg(test)]
mod target;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use embedded_can::Id;

use crate::transport::{Frame, Payload, Transport, TransportError, dlc_to_len, len_to_dlc};
pub use srec::Firmware;

// XCP 1.0 command codes, packet identifiers and the values used with them.
const CONNECT: u8 = 0xFF;
const GET_STATUS: u8 = 0xFD;
const GET_SEED: u8 = 0xF8;
const UNLOCK: u8 = 0xF7;
const SET_MTA: u8 = 0xF6;
const PROGRAM_START: u8 = 0xD2;
const PROGRAM_CLEAR: u8 = 0xD1;
const PROGRAM: u8 = 0xD0;
const PROGRAM_RESET: u8 = 0xCF;
const PROGRAM_MAX: u8 = 0xC9;
const PID_RES: u8 = 0xFF;
const PID_ERR: u8 = 0xFE;
const ERR_CMD_BUSY: u8 = 0x10;
/// The programming resource, in GET_STATUS protection bits and GET_SEED.
const RESOURCE_PGM: u8 = 0x10;

/// BootCommander's `-t1` .. `-t7`, with its defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timeouts {
    /// Any command without a timeout of its own.
    pub t1: Duration,
    /// PROGRAM_START.
    pub t3: Duration,
    /// PROGRAM_CLEAR, i.e. erasing.
    pub t4: Duration,
    /// PROGRAM, PROGRAM_MAX and PROGRAM_RESET.
    pub t5: Duration,
    /// Each CONNECT attempt.
    pub t6: Duration,
    /// How long a target may keep answering "busy" before we give up.
    pub t7: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        let ms = Duration::from_millis;
        Self {
            t1: ms(1000),
            t3: ms(2000),
            t4: ms(10_000),
            t5: ms(1000),
            t6: ms(50),
            t7: ms(2000),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    /// Host to target (BootCommander's `-tid`, 0x667 by default).
    pub tx_id: Id,
    /// Target to host (`-rid`, 0x7E1 by default).
    pub rx_id: Id,
    /// Send every packet as a CAN FD frame (with bit rate switching), as
    /// OpenBLT expects when built for CAN FD.
    pub fd: bool,
    /// The byte sent with CONNECT (`-cm`); boards use it to pick a node.
    pub connect_mode: u8,
    pub timeouts: Timeouts,
    /// The shared library holding `XCP_ComputeKeyFromSeed` (`-sk`).
    pub seed_key: Option<PathBuf>,
    /// Reset the target into the new firmware when done (BootCommander's
    /// default; `-ns` turns it off).
    pub start: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            tx_id: crate::canid::make(0x667, false).expect("valid id"),
            rx_id: crate::canid::make(0x7E1, false).expect("valid id"),
            fd: false,
            connect_mode: 0,
            timeouts: Timeouts::default(),
            seed_key: None,
            start: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Waiting for the bootloader; `done` counts the attempts.
    Connecting,
    Unlocking,
    Erasing,
    Programming,
    /// Ending programming and starting the new firmware.
    Finishing,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Phase::Connecting => "connecting",
            Phase::Unlocking => "unlocking",
            Phase::Erasing => "erasing",
            Phase::Programming => "programming",
            Phase::Finishing => "finishing",
        }
    }
}

/// Bytes `done` of `total` in the current phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum FlashError {
    #[error("cancelled")]
    Cancelled,
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error("no answer to {cmd} within {} ms", .timeout.as_millis())]
    Timeout {
        cmd: &'static str,
        timeout: Duration,
    },
    #[error("{cmd} refused: {} (XCP error {code:#04X})", err_name(*.code))]
    Refused { cmd: &'static str, code: u8 },
    #[error("{0}")]
    Other(String),
}

fn err_name(code: u8) -> &'static str {
    match code {
        0x00 => "command synch",
        0x10 => "busy",
        0x12 => "programming already active",
        0x20 => "unknown command",
        0x21 => "syntax error",
        0x22 => "out of range",
        0x23 => "write protected",
        0x24 => "access denied",
        0x25 => "access locked, seed/key needed",
        0x26 => "page not valid",
        0x27 => "mode not valid",
        0x28 => "segment not valid",
        0x29 => "wrong sequence",
        0x30 => "memory overflow",
        0x31 => "generic error",
        0x32 => "verify failed",
        _ => "unknown error",
    }
}

/// Flash `fw`. `progress` is called before every packet; returning `false`
/// stops the job with [`FlashError::Cancelled`]. Waits for the bootloader
/// indefinitely, as BootCommander does, so cancelling is how to give up.
pub fn run(
    link: &mut dyn Transport,
    fw: &Firmware,
    opts: &Options,
    progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<(), FlashError> {
    let mut key = |resource: u8, seed: &[u8]| match &opts.seed_key {
        Some(lib) => seedkey::compute(lib, resource, seed),
        None => Err(FlashError::Other(
            "the target is locked and needs a seed/key library".into(),
        )),
    };
    run_with(link, fw, opts, &mut key, progress)
}

type KeyFn<'a> = dyn FnMut(u8, &[u8]) -> Result<Vec<u8>, FlashError> + 'a;

fn run_with(
    link: &mut dyn Transport,
    fw: &Firmware,
    opts: &Options,
    key: &mut KeyFn,
    progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<(), FlashError> {
    let mut s = Session {
        link,
        opts,
        progress,
        max_cto: 8,
        intel: true,
    };
    s.connect()?;
    s.unlock(key)?;
    let res = s.command("PROGRAM_START", &[PROGRAM_START], opts.timeouts.t3)?;
    // MAX_CTO_PGM, when the target gives a usable one, bounds program packets.
    if let Some(&m) = res.get(3)
        && (8..=s.max_cto).contains(&(m as usize))
    {
        s.max_cto = m as usize;
    }

    let total = fw.total();
    let mut done = 0;
    for seg in &fw.segments {
        s.tick(Phase::Erasing, done, total)?;
        s.set_mta(seg.addr)?;
        let mut p = vec![PROGRAM_CLEAR, 0, 0, 0];
        p.extend(s.u32(seg.data.len() as u32));
        s.command("PROGRAM_CLEAR", &p, opts.timeouts.t4)?;
        done += seg.data.len() as u64;
    }

    done = 0;
    for seg in &fw.segments {
        // The target moves its address along as it programs, so one SET_MTA
        // per segment is enough.
        s.set_mta(seg.addr)?;
        let mut rest = &seg.data[..];
        while !rest.is_empty() {
            s.tick(Phase::Programming, done, total)?;
            let full = s.max_cto - 1;
            let (name, n, mut p) = if rest.len() >= full {
                ("PROGRAM_MAX", full, vec![PROGRAM_MAX])
            } else {
                let n = rest.len().min(s.max_cto - 2);
                ("PROGRAM", n, vec![PROGRAM, n as u8])
            };
            p.extend_from_slice(&rest[..n]);
            s.command(name, &p, opts.timeouts.t5)?;
            rest = &rest[n..];
            done += n as u64;
        }
    }

    s.tick(Phase::Finishing, total, total)?;
    // An empty PROGRAM ends programming; OpenBLT finalises the image here.
    s.command("PROGRAM", &[PROGRAM, 0], opts.timeouts.t5)?;
    if opts.start {
        // The target may reset before it gets to answer, so none is required.
        s.send(&[PROGRAM_RESET])?;
        s.wait(opts.timeouts.t5)?;
    }
    Ok(())
}

struct Session<'a> {
    link: &'a mut dyn Transport,
    opts: &'a Options,
    progress: &'a mut dyn FnMut(Progress) -> bool,
    /// The largest packet the target takes, from CONNECT.
    max_cto: usize,
    /// Byte order for addresses and lengths, from CONNECT.
    intel: bool,
}

impl Session<'_> {
    fn tick(&mut self, phase: Phase, done: u64, total: u64) -> Result<(), FlashError> {
        if (self.progress)(Progress { phase, done, total }) {
            Ok(())
        } else {
            Err(FlashError::Cancelled)
        }
    }

    fn u32(&self, v: u32) -> [u8; 4] {
        if self.intel {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    }

    fn send(&mut self, packet: &[u8]) -> Result<(), FlashError> {
        let frame = if self.opts.fd {
            // An FD frame can only carry certain lengths; pad up to the next.
            let mut padded = packet.to_vec();
            padded.resize(dlc_to_len(len_to_dlc(packet.len())), 0);
            Frame {
                id: self.opts.tx_id,
                data: Payload::new(&padded),
                echo: false,
                fd: true,
                brs: true,
            }
        } else {
            Frame {
                id: self.opts.tx_id,
                data: Payload::new(packet),
                echo: false,
                fd: false,
                brs: false,
            }
        };
        Ok(self.link.send(&frame)?)
    }

    /// The next packet from the target, ignoring everything else on the bus.
    fn wait(&mut self, timeout: Duration) -> Result<Option<Payload>, FlashError> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            if let Some(f) = self.link.recv(left)?
                && !f.echo
                && f.id == self.opts.rx_id
                && !f.data.is_empty()
            {
                return Ok(Some(f.data));
            }
        }
    }

    /// Send a command and return its positive response. A target that says
    /// it is busy gets the command again until `t7` runs out.
    fn command(
        &mut self,
        cmd: &'static str,
        packet: &[u8],
        timeout: Duration,
    ) -> Result<Payload, FlashError> {
        let mut busy_since = None;
        loop {
            self.send(packet)?;
            let res = self
                .wait(timeout)?
                .ok_or(FlashError::Timeout { cmd, timeout })?;
            match (res[0], res.get(1).copied().unwrap_or(0)) {
                (PID_RES, _) => return Ok(res),
                (PID_ERR, ERR_CMD_BUSY)
                    if busy_since.get_or_insert_with(Instant::now).elapsed()
                        < self.opts.timeouts.t7 => {}
                (PID_ERR, code) => return Err(FlashError::Refused { cmd, code }),
                _ => {
                    return Err(FlashError::Other(format!(
                        "{cmd}: unexpected answer {}",
                        res.hex()
                    )));
                }
            }
        }
    }

    fn connect(&mut self) -> Result<(), FlashError> {
        let frame_max = if self.opts.fd { Payload::MAX } else { 8 };
        let mut attempt = 0;
        loop {
            self.tick(Phase::Connecting, attempt, 0)?;
            attempt += 1;
            self.send(&[CONNECT, self.opts.connect_mode])?;
            // Silence is normal here: the board may still be running its
            // application, or resetting into the bootloader.
            let Some(res) = self.wait(self.opts.timeouts.t6)? else {
                continue;
            };
            if res[0] != PID_RES || res.len() < 4 {
                continue;
            }
            let max_cto = res[3] as usize;
            if max_cto > frame_max {
                return Err(FlashError::Other(format!(
                    "the bootloader uses {max_cto}-byte packets, which need CAN FD"
                )));
            }
            if max_cto < 8 {
                return Err(FlashError::Other(format!(
                    "the bootloader reports {max_cto}-byte packets, too small for XCP on CAN"
                )));
            }
            self.max_cto = max_cto;
            self.intel = res[2] & 1 == 0;
            return Ok(());
        }
    }

    fn set_mta(&mut self, addr: u32) -> Result<(), FlashError> {
        let mut p = vec![SET_MTA, 0, 0, 0];
        p.extend(self.u32(addr));
        self.command("SET_MTA", &p, self.opts.timeouts.t1)?;
        Ok(())
    }

    /// Seed/key, only if the programming resource is protected. Seeds and keys
    /// longer than one packet travel in several, as XCP allows.
    fn unlock(&mut self, key: &mut KeyFn) -> Result<(), FlashError> {
        let t1 = self.opts.timeouts.t1;
        let status = self.command("GET_STATUS", &[GET_STATUS], t1)?;
        if status.get(2).copied().unwrap_or(0) & RESOURCE_PGM == 0 {
            return Ok(());
        }
        self.tick(Phase::Unlocking, 0, 0)?;
        let per_packet = self.max_cto - 2;
        let mut seed = Vec::new();
        let mut mode = 0;
        loop {
            let res = self.command("GET_SEED", &[GET_SEED, mode, RESOURCE_PGM], t1)?;
            let left = res.get(1).copied().unwrap_or(0) as usize;
            if left == 0 {
                // A zero-length seed means the resource is not locked after all.
                return Ok(());
            }
            let part = &res[2.min(res.len())..(2 + left.min(per_packet)).min(res.len())];
            if part.is_empty() {
                return Err(FlashError::Other("GET_SEED: answer carries no seed".into()));
            }
            seed.extend_from_slice(part);
            if left <= part.len() {
                break;
            }
            mode = 1;
        }

        let k = key(RESOURCE_PGM, &seed)?;
        if k.is_empty() || k.len() > 255 {
            return Err(FlashError::Other(format!("unusable {}-byte key", k.len())));
        }
        let mut left = k.len();
        let mut res = Payload::new(&[]);
        for chunk in k.chunks(per_packet) {
            let mut p = vec![UNLOCK, left as u8];
            p.extend_from_slice(chunk);
            res = self.command("UNLOCK", &p, t1)?;
            left -= chunk.len();
        }
        if res.get(1).copied().unwrap_or(0) & RESOURCE_PGM != 0 {
            return Err(FlashError::Other("the target rejected the key".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::target::Target;
    use super::*;
    use srec::Segment;

    fn quick() -> Options {
        let ms = Duration::from_millis;
        Options {
            timeouts: Timeouts {
                t1: ms(50),
                t3: ms(50),
                t4: ms(50),
                t5: ms(50),
                t6: ms(5),
                t7: ms(50),
            },
            ..Options::default()
        }
    }

    fn image() -> Firmware {
        // Two segments with lengths that do not divide into packets evenly.
        Firmware {
            segments: vec![
                Segment {
                    addr: 0x0800_4000,
                    data: (0..100u8).collect(),
                },
                Segment {
                    addr: 0x0800_8000,
                    data: (0..37u8).map(|b| b ^ 0x5A).collect(),
                },
            ],
        }
    }

    fn flash(t: &mut Target, opts: &Options) -> (Result<(), FlashError>, Vec<Progress>) {
        let mut seen = Vec::new();
        let r = run_with(
            t,
            &image(),
            opts,
            &mut |_, seed| Ok(seed.iter().map(|b| b.wrapping_sub(1)).collect()),
            &mut |p| {
                seen.push(p);
                true
            },
        );
        (r, seen)
    }

    #[test]
    fn a_classic_can_flash_writes_the_image_and_starts_it() {
        let mut t = Target::new(8, false);
        t.ignore_connects = 3; // still in the application at first
        let (r, seen) = flash(&mut t, &quick());
        r.unwrap();
        assert_eq!(t.image(), image().segments, "flash content");
        assert!(t.finished && t.reset, "programming ended and target reset");
        assert!(t.classic_only, "classic link sent an FD frame");
        let attempts = seen.iter().filter(|p| p.phase == Phase::Connecting).count();
        assert_eq!(attempts, 4, "retries until the bootloader answers");
        let last = seen
            .iter()
            .rfind(|p| p.phase == Phase::Programming)
            .unwrap();
        assert!(last.done < last.total && last.total == 137);
    }

    #[test]
    fn can_fd_uses_big_packets_and_fd_frames() {
        let mut t = Target::new(64, true);
        let opts = Options {
            fd: true,
            start: false,
            ..quick()
        };
        let (r, _) = flash(&mut t, &opts);
        r.unwrap();
        assert_eq!(t.image(), image().segments);
        assert!(t.fd_only, "an FD link sent a classic frame");
        assert!(!t.reset, "--no-start still reset the target");
        // 100 bytes at 63 per PROGRAM_MAX, then the rest: far fewer packets.
        assert!(t.program_packets <= 4, "{} packets", t.program_packets);

        // A 64-byte bootloader cannot be driven over classic CAN.
        let mut t = Target::new(64, true);
        let (r, _) = flash(&mut t, &quick());
        assert!(r.unwrap_err().to_string().contains("CAN FD"));
    }

    #[test]
    fn a_locked_target_is_unlocked_with_the_key_and_busy_is_retried() {
        let mut t = Target::new(8, false);
        t.seed = Some(vec![0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90]);
        t.busy_once = true;
        let (r, seen) = flash(&mut t, &quick());
        r.unwrap();
        assert!(seen.iter().any(|p| p.phase == Phase::Unlocking));
        assert_eq!(t.image(), image().segments);

        // Without a key the error says what is missing.
        let mut t = Target::new(8, false);
        t.seed = Some(vec![1, 2, 3, 4]);
        let err = run(&mut t, &image(), &quick(), &mut |_| true).unwrap_err();
        assert!(err.to_string().contains("seed/key"), "{err}");
    }

    #[test]
    fn errors_timeouts_and_cancelling_stop_the_job() {
        // The target refuses to program outside what it erased.
        let mut t = Target::new(8, false);
        t.skip_erase = true;
        let (r, _) = flash(&mut t, &quick());
        assert!(
            matches!(
                r,
                Err(FlashError::Refused {
                    cmd: "PROGRAM_MAX",
                    ..
                })
            ),
            "{r:?}"
        );

        let mut t = Target::new(8, false);
        t.mute_after_connect = true;
        let (r, _) = flash(&mut t, &quick());
        assert!(
            matches!(
                r,
                Err(FlashError::Timeout {
                    cmd: "GET_STATUS",
                    ..
                })
            ),
            "{r:?}"
        );

        let mut t = Target::new(8, false);
        let mut n = 0;
        let r = run(&mut t, &image(), &quick(), &mut |p| {
            n += 1;
            p.phase != Phase::Programming || n < 10
        });
        assert!(matches!(r, Err(FlashError::Cancelled)));
        assert!(!t.finished);
    }
}
