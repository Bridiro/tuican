//! A pretend OpenBLT bootloader on the far end of a virtual bus, so the whole
//! flash sequence is tested without a board.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use super::srec::Segment;
use crate::transport::{Frame, Payload, Transport, TransportError};

pub struct Target {
    max_cto: usize,
    fd: bool,
    /// CONNECTs to stay silent for, as an application still running would.
    pub ignore_connects: u32,
    /// Locked with this seed; the key is each byte minus one.
    pub seed: Option<Vec<u8>>,
    /// Answer CONNECT twice, as a target that answered late does.
    pub double_connect_reply: bool,
    /// Acknowledge PROGRAM_CLEAR without erasing anything.
    pub skip_erase: bool,
    pub mute_after_connect: bool,

    pub classic_only: bool,
    pub fd_only: bool,
    pub brs_only: bool,
    pub no_brs_only: bool,
    pub set_mtas: usize,
    pub erased: Vec<(u32, u32)>,
    pub disconnected: bool,
    pub program_packets: usize,
    pub finished: bool,
    pub reset: bool,

    connected: bool,
    unlocked: bool,
    seed_sent: usize,
    key: Vec<u8>,
    mta: u32,
    memory: BTreeMap<u32, u8>,
    outbox: VecDeque<Frame>,
}

impl Target {
    pub fn new(max_cto: usize, fd: bool) -> Self {
        Self {
            max_cto,
            fd,
            ignore_connects: 0,
            seed: None,
            double_connect_reply: false,
            skip_erase: false,
            mute_after_connect: false,
            classic_only: true,
            fd_only: true,
            brs_only: true,
            no_brs_only: true,
            set_mtas: 0,
            disconnected: false,
            program_packets: 0,
            finished: false,
            reset: false,
            connected: false,
            unlocked: false,
            seed_sent: 0,
            key: Vec::new(),
            mta: 0,
            erased: Vec::new(),
            memory: BTreeMap::new(),
            outbox: VecDeque::new(),
        }
    }

    /// Programmed memory, as contiguous segments.
    pub fn image(&self) -> Vec<Segment> {
        let mut out: Vec<Segment> = Vec::new();
        for (&addr, &b) in &self.memory {
            match out.last_mut() {
                Some(s) if s.addr + s.data.len() as u32 == addr => s.data.push(b),
                _ => out.push(Segment {
                    addr,
                    data: vec![b],
                }),
            }
        }
        out
    }

    fn reply(&mut self, packet: &[u8]) {
        let frame = Frame {
            id: crate::canid::make(0x7E1, false).unwrap(),
            data: Payload::new(packet),
            echo: false,
            fd: self.fd,
            brs: self.fd,
        };
        self.outbox.push_back(frame);
    }

    fn err(&mut self, code: u8) {
        self.reply(&[0xFE, code]);
    }

    fn handle(&mut self, p: &[u8]) {
        let u32le = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().unwrap());
        if p[0] == 0xFF {
            if self.ignore_connects > 0 {
                self.ignore_connects -= 1;
                return;
            }
            self.connected = true;
            let cto = self.max_cto as u8;
            let res = [0xFF, 0x10, 0x00, cto, cto, 0, 1, 1];
            if self.double_connect_reply {
                self.reply(&res);
            }
            return self.reply(&res);
        }
        if !self.connected || self.mute_after_connect {
            return;
        }
        let locked = self.seed.is_some() && !self.unlocked;
        match p[0] {
            // GET_STATUS: protection in byte 2.
            0xFD => self.reply(&[0xFF, 0, if locked { 0x10 } else { 0 }, 0, 0, 0]),
            0xF8 => {
                let seed = self.seed.clone().unwrap_or_default();
                if p[1] == 0 {
                    self.seed_sent = 0;
                }
                let left = seed.len() - self.seed_sent;
                let n = left.min(self.max_cto - 2);
                let mut r = vec![0xFF, left as u8];
                r.extend_from_slice(&seed[self.seed_sent..self.seed_sent + n]);
                self.seed_sent += n;
                self.reply(&r);
            }
            0xF7 => {
                let left = p[1] as usize;
                let n = left.min(self.max_cto - 2);
                self.key.extend_from_slice(&p[2..2 + n]);
                if left > n {
                    return self.reply(&[0xFF, 0x10]);
                }
                let want: Vec<u8> = self
                    .seed
                    .iter()
                    .flatten()
                    .map(|b| b.wrapping_sub(1))
                    .collect();
                if std::mem::take(&mut self.key) == want {
                    self.unlocked = true;
                    self.reply(&[0xFF, 0]);
                } else {
                    self.err(0x25);
                }
            }
            _ if locked => self.err(0x25),
            0xFE => {
                self.disconnected = true;
                self.reply(&[0xFF]);
            }
            0xF6 => {
                self.set_mtas += 1;
                self.mta = u32le(&p[4..]);
                self.reply(&[0xFF]);
            }
            0xD2 => {
                let cto = self.max_cto as u8;
                self.reply(&[0xFF, 0, 0, cto, 0, 0, 0]);
            }
            0xD1 => {
                if !self.skip_erase {
                    self.erased.push((self.mta, u32le(&p[4..])));
                }
                self.reply(&[0xFF]);
            }
            0xD0 | 0xC9 => {
                let data = if p[0] == 0xC9 {
                    &p[1..self.max_cto]
                } else {
                    &p[2..2 + p[1] as usize]
                };
                if data.is_empty() {
                    self.finished = true;
                    return self.reply(&[0xFF]);
                }
                let (start, end) = (self.mta, self.mta + data.len() as u32);
                if !self.erased.iter().any(|&(a, n)| a <= start && end <= a + n) {
                    return self.err(0x31);
                }
                self.program_packets += 1;
                for (i, &b) in data.iter().enumerate() {
                    self.memory.insert(start + i as u32, b);
                }
                self.mta = end;
                self.reply(&[0xFF]);
            }
            0xCF => self.reset = true, // resets without answering
            _ => self.err(0x20),
        }
    }
}

impl Transport for Target {
    fn send(&mut self, frame: &Frame) -> Result<(), TransportError> {
        self.classic_only &= !frame.fd;
        self.fd_only &= frame.fd;
        self.brs_only &= frame.brs;
        self.no_brs_only &= !frame.brs;
        if crate::canid::raw(frame.id) == 0x667 && !frame.data.is_empty() {
            self.handle(&frame.data.clone());
        }
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Frame>, TransportError> {
        match self.outbox.pop_front() {
            Some(f) => Ok(Some(f)),
            None => {
                std::thread::sleep(timeout.min(Duration::from_millis(1)));
                Ok(None)
            }
        }
    }

    fn describe(&self) -> String {
        "simulated OpenBLT target".into()
    }
}
