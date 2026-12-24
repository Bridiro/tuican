//! What crosses a remote link, byte for byte. `PROTOCOL.md` in the telecan
//! crate is the prose version, for writing the other end in another language.
//!
//! A message is one or more records, each `len: u16, type: u8, body[len]`.
//! Integers are little-endian; a string is a length byte then UTF-8. A type
//! the reader does not know is skipped and so are extra bytes at the end of a
//! body, so either end can be newer than the other.

use std::time::Duration;

use embedded_can::Id;

use crate::canid;
use crate::flash::{Options, Phase, Progress, Timeouts};
use crate::transport::{Frame, Payload};

pub const VERSION: u8 = 1;
/// The most plaintext one Noise message holds.
pub const MAX_MESSAGE: usize = 65535 - 16;
/// The least a peer may accept: every record but the variable ones fits.
pub const MIN_MESSAGE: usize = 320;

/// [`Reply::Hello`] capability: the server can flash OpenBLT boards itself.
pub const CAP_FLASH: u32 = 1;
/// The server can run rules across the interfaces one client opened.
pub const CAP_RULES: u32 = 2;

const FD: u8 = 1;
const BRS: u8 = 2;
const TX: u8 = 4;
const START: u8 = 4;

/// Client to server.
#[derive(Clone, Debug)]
pub enum Request {
    Ping,
    Hello {
        version: u8,
        max_message: u16,
        name: String,
    },
    /// List the interfaces: answered by `Interface`s then `ScanDone`.
    Scan,
    Open {
        interface: String,
        /// 0 where the interface sets its own.
        bitrate: u32,
        /// 0 is classic CAN.
        data_bitrate: u32,
    },
    Close,
    Send {
        id: Id,
        data: Payload,
    },
    /// Send a frame of just this kind, however short.
    Forward(Frame),
    /// Arm or replace one periodic send; `slot` is the client's number for it.
    SetCyclic {
        slot: u16,
        /// The message it sends, for rules at the server; may be empty.
        name: String,
        period: Duration,
        id: Id,
        data: Payload,
    },
    ClearCyclic {
        slot: u16,
        name: String,
    },
    ClearAllCyclic,
    /// Report the frames `Rx` leaves out, so the client can keep a full log.
    Trace(bool),
    /// A piece of the firmware the next `Flash` programs.
    FlashData {
        addr: u32,
        data: Vec<u8>,
    },
    Flash {
        /// Bytes sent in `FlashData`, to notice a missing one.
        total: u32,
        options: Options,
    },
    CancelFlash,
    /// The answer to `Seed`.
    Key(Result<Vec<u8>, String>),
    /// A signal of a message we send was set.
    Value {
        message: String,
        signal: String,
        value: f64,
    },
    /// A piece of the rules to run; the last one puts them to work.
    Rules {
        /// The same on every connection of one client.
        bench: u64,
        last: bool,
        /// What the rules call the interface open on this connection.
        channel: String,
        text: Vec<u8>,
    },
}

/// Server to client.
#[derive(Clone, Debug)]
pub enum Reply {
    Ping,
    Hello {
        version: u8,
        max_message: u16,
        max_cyclic: u16,
        caps: u32,
        name: String,
    },
    Interface(Interface),
    ScanDone,
    Opened {
        /// The adapter came back by itself; periodic sends were kept.
        resumed: bool,
        who: String,
    },
    OpenFailed(String),
    Closed {
        retrying: bool,
    },
    Retrying(u32),
    /// Times count from the start of the session, in microseconds.
    Rx {
        at: u64,
        frame: Frame,
    },
    Trace {
        at: u64,
        tx: bool,
        frame: Frame,
    },
    Error(String),
    Stats {
        tx: u64,
        tx_errors: u64,
        tx_echo: u64,
        rx: u64,
        cyclic: Vec<(u16, u64)>,
    },
    Flash(Progress),
    FlashDone(Result<(), String>),
    /// The bootloader is locked: compute the key for this seed.
    Seed {
        resource: u8,
        seed: Vec<u8>,
    },
    /// A rule at the server sent this frame.
    Sent {
        at: u64,
        frame: Frame,
    },
    /// A rule at the server set a signal of a message we send.
    Value {
        message: String,
        signal: String,
        value: f64,
    },
    /// A rule at the server started, re-timed or stopped a periodic send.
    Cyclic {
        slot: u16,
        name: String,
        armed: Option<(Id, Payload, Duration)>,
    },
    Fired {
        rule: u16,
        count: u64,
    },
}

/// One CAN interface the server offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    /// Names it in `Open`, and stays the same across a replug or a reboot.
    pub id: String,
    pub label: String,
    pub detail: String,
    pub needs_bitrate: bool,
    pub may_do_fd: bool,
}

/// A body too short or otherwise not what its type says.
#[derive(Debug, PartialEq, Eq)]
pub struct Malformed;

/// The records of a message.
pub fn records(mut message: &[u8]) -> Result<Vec<(u8, &[u8])>, Malformed> {
    let mut out = Vec::new();
    while !message.is_empty() {
        let (head, rest) = message.split_at_checked(3).ok_or(Malformed)?;
        let len = u16::from_le_bytes([head[0], head[1]]) as usize;
        let (body, rest) = rest.split_at_checked(len).ok_or(Malformed)?;
        out.push((head[2], body));
        message = rest;
    }
    Ok(out)
}

/// Append one record. The bodies written here all stay far below the 64 KiB a
/// length can say: strings are cut at 255 bytes, firmware is sent in pieces.
fn record(out: &mut Vec<u8>, kind: u8, body: impl FnOnce(&mut Vec<u8>)) {
    let at = out.len();
    out.extend([0, 0, kind]);
    body(out);
    let len = (out.len() - at - 3) as u16;
    out[at..at + 2].copy_from_slice(&len.to_le_bytes());
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    let mut end = s.len().min(255);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    out.push(end as u8);
    out.extend(&s.as_bytes()[..end]);
}

fn put_frame(out: &mut Vec<u8>, id: Id, flags: u8, data: &Payload) {
    out.extend(canid::key(id).to_le_bytes());
    out.push(flags);
    out.push(data.len() as u8);
    out.extend(&**data);
}

fn put_period(out: &mut Vec<u8>, period: Duration) {
    let us = u32::try_from(period.as_micros()).unwrap_or(u32::MAX);
    out.extend(us.to_le_bytes());
}

fn put_value(out: &mut Vec<u8>, message: &str, signal: &str, value: f64) {
    out.extend(value.to_le_bytes());
    put_str(out, message);
    put_str(out, signal);
}

fn put_result(out: &mut Vec<u8>, r: Result<&[u8], &String>) {
    match r {
        Ok(data) => {
            out.push(1);
            out.extend(data);
        }
        Err(e) => {
            out.push(0);
            put_str(out, e);
        }
    }
}

/// Reads a body front to back.
struct Body<'a>(&'a [u8]);

impl<'a> Body<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Malformed> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(Malformed)?;
        self.0 = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Malformed> {
        Ok(self.take(N)?.try_into().expect("took N bytes"))
    }

    fn u8(&mut self) -> Result<u8, Malformed> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16, Malformed> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Result<u32, Malformed> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Result<u64, Malformed> {
        self.array().map(u64::from_le_bytes)
    }

    fn str(&mut self) -> Result<String, Malformed> {
        let len = self.u8()? as usize;
        // Shown to the user, so control characters must not reach a terminal.
        Ok(String::from_utf8_lossy(self.take(len)?)
            .chars()
            .filter(|c| !c.is_control())
            .collect())
    }

    /// A string added to a body later, which an older peer leaves out.
    fn str_if_any(&mut self) -> Result<String, Malformed> {
        if self.0.is_empty() {
            Ok(String::new())
        } else {
            self.str()
        }
    }

    /// Value, message, signal. A number nothing can be set to is refused.
    fn value(&mut self) -> Result<(String, String, f64), Malformed> {
        let value = f64::from_le_bytes(self.array()?);
        if !value.is_finite() {
            return Err(Malformed);
        }
        Ok((self.str()?, self.str()?, value))
    }

    fn id(&mut self) -> Result<Id, Malformed> {
        canid::from_key(self.u32()?).ok_or(Malformed)
    }

    /// Id, flags, data.
    fn frame(&mut self) -> Result<(Id, u8, Payload), Malformed> {
        let id = self.id()?;
        let flags = self.u8()?;
        let len = self.u8()? as usize;
        if len > Payload::MAX {
            return Err(Malformed);
        }
        Ok((id, flags, Payload::new(self.take(len)?)))
    }

    fn result(&mut self) -> Result<Result<Vec<u8>, String>, Malformed> {
        Ok(match self.u8()? {
            0 => Err(self.str()?),
            _ => Ok(std::mem::take(&mut self.0).to_vec()),
        })
    }
}

fn to_frame((id, flags, data): (Id, u8, Payload)) -> Frame {
    Frame {
        id,
        data,
        echo: false,
        fd: flags & FD != 0,
        brs: flags & BRS != 0,
    }
}

fn frame_flags(f: &Frame) -> u8 {
    (if f.fd { FD } else { 0 }) | (if f.brs { BRS } else { 0 })
}

impl Request {
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::Ping => record(out, 0x00, |_| {}),
            Self::Hello {
                version,
                max_message,
                name,
            } => record(out, 0x01, |b| {
                b.push(*version);
                b.extend(max_message.to_le_bytes());
                put_str(b, name);
            }),
            Self::Scan => record(out, 0x02, |_| {}),
            Self::Open {
                interface,
                bitrate,
                data_bitrate,
            } => record(out, 0x03, |b| {
                b.extend(bitrate.to_le_bytes());
                b.extend(data_bitrate.to_le_bytes());
                put_str(b, interface);
            }),
            Self::Close => record(out, 0x04, |_| {}),
            Self::Send { id, data } => record(out, 0x05, |b| put_frame(b, *id, 0, data)),
            Self::Forward(f) => record(out, 0x05, |b| put_frame(b, f.id, frame_flags(f), &f.data)),
            Self::SetCyclic {
                slot,
                name,
                period,
                id,
                data,
            } => record(out, 0x06, |b| {
                b.extend(slot.to_le_bytes());
                put_period(b, *period);
                put_frame(b, *id, 0, data);
                if !name.is_empty() {
                    put_str(b, name);
                }
            }),
            Self::ClearCyclic { slot, name } => record(out, 0x07, |b| {
                b.extend(slot.to_le_bytes());
                if !name.is_empty() {
                    put_str(b, name);
                }
            }),
            Self::ClearAllCyclic => record(out, 0x08, |_| {}),
            Self::Trace(on) => record(out, 0x09, |b| b.push(*on as u8)),
            Self::FlashData { addr, data } => record(out, 0x0A, |b| {
                b.extend(addr.to_le_bytes());
                b.extend(data);
            }),
            Self::Flash { total, options: o } => record(out, 0x0B, |b| {
                b.extend(total.to_le_bytes());
                b.extend(canid::key(o.tx_id).to_le_bytes());
                b.extend(canid::key(o.rx_id).to_le_bytes());
                b.push(
                    (if o.fd { FD } else { 0 })
                        | (if o.brs { BRS } else { 0 })
                        | (if o.start { START } else { 0 }),
                );
                b.push(o.connect_mode);
                let t = &o.timeouts;
                for d in [t.t1, t.t3, t.t4, t.t5, t.t6] {
                    let ms = u32::try_from(d.as_millis()).unwrap_or(u32::MAX);
                    b.extend(ms.to_le_bytes());
                }
            }),
            Self::CancelFlash => record(out, 0x0C, |_| {}),
            Self::Key(key) => record(out, 0x0D, |b| {
                put_result(b, key.as_ref().map(Vec::as_slice))
            }),
            Self::Value {
                message,
                signal,
                value,
            } => record(out, 0x0E, |b| put_value(b, message, signal, *value)),
            Self::Rules {
                bench,
                last,
                channel,
                text,
            } => record(out, 0x0F, |b| {
                b.extend(bench.to_le_bytes());
                b.push(*last as u8);
                put_str(b, channel);
                b.extend(text);
            }),
        }
    }

    /// `None` for a type this version does not know.
    pub fn decode(kind: u8, body: &[u8]) -> Result<Option<Self>, Malformed> {
        let mut b = Body(body);
        Ok(Some(match kind {
            0x00 => Self::Ping,
            0x01 => Self::Hello {
                version: b.u8()?,
                max_message: b.u16()?,
                name: b.str()?,
            },
            0x02 => Self::Scan,
            0x03 => Self::Open {
                bitrate: b.u32()?,
                data_bitrate: b.u32()?,
                interface: b.str()?,
            },
            0x04 => Self::Close,
            0x05 => {
                let f = b.frame()?;
                if f.1 == 0 {
                    Self::Send { id: f.0, data: f.2 }
                } else {
                    Self::Forward(to_frame(f))
                }
            }
            0x06 => {
                let slot = b.u16()?;
                let period = Duration::from_micros(b.u32()? as u64);
                let (id, _, data) = b.frame()?;
                Self::SetCyclic {
                    slot,
                    name: b.str_if_any()?,
                    period,
                    id,
                    data,
                }
            }
            0x07 => Self::ClearCyclic {
                slot: b.u16()?,
                name: b.str_if_any()?,
            },
            0x08 => Self::ClearAllCyclic,
            0x09 => Self::Trace(b.u8()? != 0),
            0x0A => Self::FlashData {
                addr: b.u32()?,
                data: b.0.to_vec(),
            },
            0x0B => {
                let total = b.u32()?;
                let (tx_id, rx_id) = (b.id()?, b.id()?);
                let flags = b.u8()?;
                let connect_mode = b.u8()?;
                let mut ms = || b.u32().map(|v| Duration::from_millis(v as u64));
                Self::Flash {
                    total,
                    options: Options {
                        tx_id,
                        rx_id,
                        fd: flags & FD != 0,
                        brs: flags & BRS != 0,
                        start: flags & START != 0,
                        connect_mode,
                        timeouts: Timeouts {
                            t1: ms()?,
                            t3: ms()?,
                            t4: ms()?,
                            t5: ms()?,
                            t6: ms()?,
                            ..Timeouts::default()
                        },
                        seed_key: None,
                    },
                }
            }
            0x0C => Self::CancelFlash,
            0x0D => Self::Key(b.result()?),
            0x0E => {
                let (message, signal, value) = b.value()?;
                Self::Value {
                    message,
                    signal,
                    value,
                }
            }
            0x0F => Self::Rules {
                bench: b.u64()?,
                last: b.u8()? != 0,
                channel: b.str()?,
                text: b.0.to_vec(),
            },
            _ => return Ok(None),
        }))
    }
}

impl Reply {
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::Ping => record(out, 0x80, |_| {}),
            Self::Hello {
                version,
                max_message,
                max_cyclic,
                caps,
                name,
            } => record(out, 0x81, |b| {
                b.push(*version);
                b.extend(max_message.to_le_bytes());
                b.extend(max_cyclic.to_le_bytes());
                b.extend(caps.to_le_bytes());
                put_str(b, name);
            }),
            Self::Interface(i) => record(out, 0x82, |b| {
                b.push((i.needs_bitrate as u8) | ((i.may_do_fd as u8) << 1));
                put_str(b, &i.id);
                put_str(b, &i.label);
                put_str(b, &i.detail);
            }),
            Self::ScanDone => record(out, 0x83, |_| {}),
            Self::Opened { resumed, who } => record(out, 0x84, |b| {
                b.push(*resumed as u8);
                put_str(b, who);
            }),
            Self::OpenFailed(e) => record(out, 0x85, |b| put_str(b, e)),
            Self::Closed { retrying } => record(out, 0x86, |b| b.push(*retrying as u8)),
            Self::Retrying(attempt) => record(out, 0x87, |b| b.extend(attempt.to_le_bytes())),
            Self::Rx { at, frame } => record(out, 0x88, |b| {
                b.extend(at.to_le_bytes());
                put_frame(b, frame.id, frame_flags(frame), &frame.data);
            }),
            Self::Trace { at, tx, frame } => record(out, 0x89, |b| {
                b.extend(at.to_le_bytes());
                let flags = frame_flags(frame) | if *tx { TX } else { 0 };
                put_frame(b, frame.id, flags, &frame.data);
            }),
            Self::Error(e) => record(out, 0x8A, |b| put_str(b, e)),
            Self::Stats {
                tx,
                tx_errors,
                tx_echo,
                rx,
                cyclic,
            } => record(out, 0x8B, |b| {
                for v in [tx, tx_errors, tx_echo, rx] {
                    b.extend(v.to_le_bytes());
                }
                // No more than fits: a record's length is 16 bits.
                for (slot, count) in cyclic.iter().take(MAX_CYCLIC as usize) {
                    b.extend(slot.to_le_bytes());
                    b.extend(count.to_le_bytes());
                }
            }),
            Self::Flash(p) => record(out, 0x8C, |b| {
                b.push(phase_code(p.phase));
                b.extend(p.done.to_le_bytes());
                b.extend(p.total.to_le_bytes());
            }),
            Self::FlashDone(r) => {
                record(out, 0x8D, |b| put_result(b, r.as_ref().map(|()| &[][..])))
            }
            Self::Seed { resource, seed } => record(out, 0x8E, |b| {
                b.push(*resource);
                b.extend(seed);
            }),
            Self::Sent { at, frame } => record(out, 0x8F, |b| {
                b.extend(at.to_le_bytes());
                put_frame(b, frame.id, frame_flags(frame), &frame.data);
            }),
            Self::Value {
                message,
                signal,
                value,
            } => record(out, 0x90, |b| put_value(b, message, signal, *value)),
            Self::Cyclic { slot, name, armed } => record(out, 0x91, |b| {
                b.extend(slot.to_le_bytes());
                put_str(b, name);
                if let Some((id, data, period)) = armed {
                    put_period(b, *period);
                    put_frame(b, *id, 0, data);
                }
            }),
            Self::Fired { rule, count } => record(out, 0x92, |b| {
                b.extend(rule.to_le_bytes());
                b.extend(count.to_le_bytes());
            }),
        }
    }

    /// `None` for a type this version does not know.
    pub fn decode(kind: u8, body: &[u8]) -> Result<Option<Self>, Malformed> {
        let mut b = Body(body);
        Ok(Some(match kind {
            0x80 => Self::Ping,
            0x81 => Self::Hello {
                version: b.u8()?,
                max_message: b.u16()?,
                max_cyclic: b.u16()?,
                caps: b.u32()?,
                name: b.str()?,
            },
            0x82 => {
                let flags = b.u8()?;
                Self::Interface(Interface {
                    id: b.str()?,
                    label: b.str()?,
                    detail: b.str()?,
                    needs_bitrate: flags & 1 != 0,
                    may_do_fd: flags & 2 != 0,
                })
            }
            0x83 => Self::ScanDone,
            0x84 => Self::Opened {
                resumed: b.u8()? != 0,
                who: b.str()?,
            },
            0x85 => Self::OpenFailed(b.str()?),
            0x86 => Self::Closed {
                retrying: b.u8()? != 0,
            },
            0x87 => Self::Retrying(b.u32()?),
            0x88 => Self::Rx {
                at: b.u64()?,
                frame: to_frame(b.frame()?),
            },
            0x89 => {
                let at = b.u64()?;
                let f = b.frame()?;
                Self::Trace {
                    at,
                    tx: f.1 & TX != 0,
                    frame: to_frame(f),
                }
            }
            0x8A => Self::Error(b.str()?),
            0x8B => Self::Stats {
                tx: b.u64()?,
                tx_errors: b.u64()?,
                tx_echo: b.u64()?,
                rx: b.u64()?,
                cyclic: {
                    let mut out = Vec::new();
                    while !b.0.is_empty() {
                        out.push((b.u16()?, b.u64()?));
                    }
                    out
                },
            },
            0x8C => Self::Flash(Progress {
                phase: phase(b.u8()?).ok_or(Malformed)?,
                done: b.u64()?,
                total: b.u64()?,
            }),
            0x8D => Self::FlashDone(b.result()?.map(|_| ())),
            0x8E => Self::Seed {
                resource: b.u8()?,
                seed: b.0.to_vec(),
            },
            0x8F => Self::Sent {
                at: b.u64()?,
                frame: to_frame(b.frame()?),
            },
            0x90 => {
                let (message, signal, value) = b.value()?;
                Self::Value {
                    message,
                    signal,
                    value,
                }
            }
            0x91 => Self::Cyclic {
                slot: b.u16()?,
                name: b.str()?,
                armed: if b.0.is_empty() {
                    None
                } else {
                    let period = Duration::from_micros(b.u32()? as u64);
                    let (id, _, data) = b.frame()?;
                    Some((id, data, period))
                },
            },
            0x92 => Self::Fired {
                rule: b.u16()?,
                count: b.u64()?,
            },
            _ => return Ok(None),
        }))
    }
}

/// Periodic sends one session may hold.
pub const MAX_CYCLIC: u16 = 4096;

const PHASES: [Phase; 5] = [
    Phase::Connecting,
    Phase::Unlocking,
    Phase::Erasing,
    Phase::Programming,
    Phase::Finishing,
];

fn phase(code: u8) -> Option<Phase> {
    PHASES.get(code as usize).copied()
}

fn phase_code(p: Phase) -> u8 {
    PHASES.iter().position(|q| *q == p).expect("listed") as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn id(raw: u32, ext: bool) -> Id {
        canid::make(raw, ext).unwrap()
    }

    /// These bytes are the worked examples in PROTOCOL.md. Changing one is
    /// changing the protocol.
    #[test]
    fn the_documented_examples_encode_as_documented() {
        let mut out = Vec::new();
        Request::Hello {
            version: 1,
            max_message: 4096,
            name: "pc".into(),
        }
        .encode(&mut out);
        assert_eq!(hex(&out), "060001010010027063");

        out.clear();
        Request::Open {
            interface: "can0".into(),
            bitrate: 500_000,
            data_bitrate: 0,
        }
        .encode(&mut out);
        assert_eq!(hex(&out), "0d000320a10700000000000463616e30");

        out.clear();
        Request::Send {
            id: id(0x123, false),
            data: Payload::new(&[0xDE, 0xAD]),
        }
        .encode(&mut out);
        assert_eq!(hex(&out), "080005230100000002dead");

        out.clear();
        Request::SetCyclic {
            slot: 1,
            name: String::new(),
            period: Duration::from_millis(10),
            id: id(0x18FF_1234, true),
            data: Payload::new(&[1]),
        }
        .encode(&mut out);
        assert_eq!(hex(&out), "0d00060100102700003412ff98000101");

        out.clear();
        Request::Value {
            message: "M".into(),
            signal: "s".into(),
            value: 1.0,
        }
        .encode(&mut out);
        assert_eq!(hex(&out), "0c000e000000000000f03f014d0173");

        out.clear();
        Reply::Rx {
            at: 1_000_000,
            frame: Frame::new(id(0x7FF, false), Payload::new(&[0xAA])),
        }
        .encode(&mut out);
        assert_eq!(hex(&out), "0f008840420f0000000000ff0700000001aa");
    }

    /// Decode, encode again, compare: nothing is lost either way.
    #[test]
    fn everything_survives_a_round_trip() {
        let fd = Frame::new(id(0x18FF_1234, true), Payload::new(&[7; 64]));
        let requests = [
            Request::Ping,
            Request::Scan,
            Request::Close,
            Request::Forward(Frame {
                fd: true,
                ..Frame::new(id(5, false), Payload::new(&[1]))
            }),
            Request::SetCyclic {
                slot: 2,
                name: "Motor".into(),
                period: Duration::from_millis(1),
                id: id(5, false),
                data: Payload::new(&[1]),
            },
            Request::ClearCyclic {
                slot: 9,
                name: String::new(),
            },
            Request::ClearCyclic {
                slot: 9,
                name: "Motor".into(),
            },
            Request::Value {
                message: "Motor".into(),
                signal: "speed".into(),
                value: -0.1,
            },
            Request::Rules {
                bench: 7,
                last: true,
                channel: "Body".into(),
                text: b"rev = 1".to_vec(),
            },
            Request::ClearAllCyclic,
            Request::Trace(true),
            Request::FlashData {
                addr: 0x0800_0000,
                data: vec![1, 2, 3],
            },
            Request::Flash {
                total: 3,
                options: Options {
                    fd: true,
                    connect_mode: 4,
                    ..Options::default()
                },
            },
            Request::CancelFlash,
            Request::Key(Ok(vec![1, 2])),
            Request::Key(Err("no library".into())),
        ];
        let mut out = Vec::new();
        requests.iter().for_each(|r| r.encode(&mut out));
        let mut again = Vec::new();
        for (kind, body) in records(&out).unwrap() {
            Request::decode(kind, body)
                .unwrap()
                .unwrap()
                .encode(&mut again);
        }
        assert_eq!(out, again);

        let replies = [
            Reply::Ping,
            Reply::Hello {
                version: 1,
                max_message: 1024,
                max_cyclic: 32,
                caps: CAP_FLASH,
                name: "pi".into(),
            },
            Reply::Interface(Interface {
                id: "socketcan:can0".into(),
                label: "socketcan can0".into(),
                detail: "up".into(),
                needs_bitrate: false,
                may_do_fd: true,
            }),
            Reply::ScanDone,
            Reply::Opened {
                resumed: true,
                who: "x".into(),
            },
            Reply::OpenFailed("busy".into()),
            Reply::Closed { retrying: true },
            Reply::Retrying(3),
            Reply::Rx { at: 5, frame: fd },
            Reply::Trace {
                at: 6,
                tx: true,
                frame: fd,
            },
            Reply::Error("e".into()),
            Reply::Stats {
                tx: 1,
                tx_errors: 2,
                tx_echo: 3,
                rx: 4,
                cyclic: vec![(0, 10), (1, 20)],
            },
            Reply::Flash(Progress {
                phase: Phase::Erasing,
                done: 1,
                total: 2,
            }),
            Reply::FlashDone(Ok(())),
            Reply::FlashDone(Err("cancelled".into())),
            Reply::Seed {
                resource: 0x10,
                seed: vec![9, 8],
            },
            Reply::Sent { at: 7, frame: fd },
            Reply::Value {
                message: "Motor".into(),
                signal: "speed".into(),
                value: 1e9,
            },
            Reply::Cyclic {
                slot: 0x8000,
                name: "Motor".into(),
                armed: Some((id(1, false), Payload::new(&[]), Duration::from_millis(5))),
            },
            Reply::Cyclic {
                slot: 0x8000,
                name: "Motor".into(),
                armed: None,
            },
            Reply::Fired { rule: 3, count: 12 },
        ];
        let mut out = Vec::new();
        replies.iter().for_each(|r| r.encode(&mut out));
        let mut again = Vec::new();
        for (kind, body) in records(&out).unwrap() {
            Reply::decode(kind, body)
                .unwrap()
                .unwrap()
                .encode(&mut again);
        }
        assert_eq!(out, again);
    }

    /// Every type with every truncated or nonsense body: an error or a value,
    /// never a panic.
    #[test]
    fn garbage_is_refused_not_fatal() {
        for kind in 0..=255u8 {
            for len in 0..80 {
                for fill in [0u8, 1, 0x40, 0xFF] {
                    let body = vec![fill; len];
                    let _ = Request::decode(kind, &body);
                    let _ = Reply::decode(kind, &body);
                }
            }
        }
        assert!(records(&[1, 0]).is_err());
        assert!(records(&[5, 0, 0x05, 1]).is_err());
        assert!(Request::decode(0x7F, &[]).unwrap().is_none());
    }

    #[test]
    fn a_long_text_is_cut_on_a_character() {
        let mut out = Vec::new();
        Reply::Error("é".repeat(200)).encode(&mut out);
        let (kind, body) = records(&out).unwrap()[0];
        let Some(Reply::Error(e)) = Reply::decode(kind, body).unwrap() else {
            panic!("not an error");
        };
        assert_eq!(e, "é".repeat(127));
    }
}
