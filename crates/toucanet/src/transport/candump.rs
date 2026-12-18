//! The text form can-utils uses for a frame: `123#DEADBEEF` for classic CAN,
//! `123##1DEADBEEF` for CAN FD (the digit after `##` holds the BRS and ESI
//! flags). Used for log files and for passing frames between instances.

use std::time::{SystemTime, UNIX_EPOCH};

use super::{Frame, Payload};
use crate::canid;

const FD_BRS: u8 = 0x1;

pub fn format(f: &Frame) -> String {
    let id = if canid::is_extended(f.id) {
        format!("{:08X}", canid::raw(f.id))
    } else {
        format!("{:03X}", canid::raw(f.id))
    };
    let data: String = f.data.iter().map(|b| format!("{b:02X}")).collect();
    if f.fd {
        let flags = if f.brs { FD_BRS } else { 0 };
        format!("{id}##{flags:X}{data}")
    } else {
        format!("{id}#{data}")
    }
}

/// The inverse of [`format`]. Remote frames (`123#R`) come back with no data.
pub fn parse(text: &str) -> Option<Frame> {
    let (id_hex, rest) = text.trim().split_once('#')?;
    // Eight digits is how candump marks an extended id, whatever its value.
    let id = canid::make(u32::from_str_radix(id_hex, 16).ok()?, id_hex.len() > 3)?;
    let (fd, brs, hex) = match rest.strip_prefix('#') {
        Some(r) => {
            let (flags, hex) = r.split_at_checked(1)?;
            let flags = u8::from_str_radix(flags, 16).ok()?;
            (true, flags & FD_BRS != 0, hex)
        }
        None => (false, false, rest),
    };
    let mut data = Vec::with_capacity(hex.len() / 2);
    if !hex.starts_with('R') {
        if hex.len() % 2 != 0 || hex.len() / 2 > Payload::MAX {
            return None;
        }
        for pair in hex.as_bytes().chunks(2) {
            data.push(u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?);
        }
    }
    Some(Frame {
        id,
        data: Payload::new(&data),
        echo: false,
        fd,
        brs,
    })
}

/// A log line as `candump -l` writes it, plus the direction (`R`eceived or
/// `T`ransmitted by us) as a trailing field.
pub fn log_line(at: SystemTime, iface: &str, frame: &Frame, tx: bool) -> String {
    let t = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    format!(
        "({}.{:06}) {iface} {} {}",
        t.as_secs(),
        t.subsec_micros(),
        format(frame),
        if tx { 'T' } else { 'R' }
    )
}

/// The timestamp in seconds and the frame. Blank lines, comments and anything
/// unreadable come back as `None` so a reader can skip them.
pub fn parse_log_line(line: &str) -> Option<(f64, Frame)> {
    let mut parts = line.split_whitespace();
    let ts = parts
        .next()?
        .strip_prefix('(')?
        .strip_suffix(')')?
        .parse()
        .ok()?;
    let _iface = parts.next()?;
    Some((ts, parse(parts.next()?)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_lines_round_trip_with_their_timestamp() {
        let id = canid::make(0x7FF, false).unwrap();
        let at = UNIX_EPOCH + std::time::Duration::from_micros(1_700_000_000_123_456);
        let line = log_line(at, "can0", &Frame::new(id, Payload::new(&[1])), true);
        assert_eq!(line, "(1700000000.123456) can0 7FF#01 T");
        let (ts, f) = parse_log_line(&line).unwrap();
        assert!((ts - 1_700_000_000.123_456).abs() < 1e-6);
        assert_eq!(f.id, id);
        // Plain candump output, with no direction field, reads too.
        assert!(parse_log_line("(1.000000) vcan0 123#").is_some());
        assert!(parse_log_line("# a comment").is_none());
    }

    #[test]
    fn classic_and_fd_frames_round_trip() {
        let std = canid::make(0x123, false).unwrap();
        let ext = canid::make(0x18FF_1234, true).unwrap();
        let classic = Frame::new(std, Payload::new(&[0xDE, 0xAD]));
        assert_eq!(format(&classic), "123#DEAD");
        let fd = Frame::new(ext, Payload::new(&[0xAB; 12]));
        assert_eq!(format(&fd), format!("18FF1234##1{}", "AB".repeat(12)));

        for f in [classic, fd] {
            let back = parse(&format(&f)).unwrap();
            assert_eq!(back.id, f.id);
            assert_eq!(&*back.data, &*f.data);
            assert_eq!((back.fd, back.brs), (f.fd, f.brs));
        }
    }

    #[test]
    fn an_extended_id_with_a_small_value_stays_extended() {
        let f = parse("00000123#").unwrap();
        assert!(canid::is_extended(f.id));
        assert!(f.data.is_empty());
    }

    #[test]
    fn garbage_is_rejected_not_misread() {
        assert!(parse("").is_none());
        assert!(parse("123").is_none());
        assert!(parse("123#ABC").is_none());
        assert!(parse("XYZ#00").is_none());
        assert!(parse("123#R").is_some_and(|f| f.data.is_empty()));
    }
}
