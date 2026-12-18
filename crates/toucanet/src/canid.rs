//! CAN identifier helpers.
//!
//! We use `embedded_can::Id` everywhere so that "standard or extended" is a type
//! distinction rather than a `bool` argument that eventually gets passed wrong.

use embedded_can::{ExtendedId, Id, StandardId};

/// Bit 31 marks an extended identifier. This is the convention DBC files
/// themselves use in `BO_` lines, so it doubles as our map key.
pub const EXTENDED_FLAG: u32 = 0x8000_0000;

pub fn raw(id: Id) -> u32 {
    match id {
        Id::Standard(s) => s.as_raw() as u32,
        Id::Extended(e) => e.as_raw(),
    }
}

pub fn is_extended(id: Id) -> bool {
    matches!(id, Id::Extended(_))
}

/// A key that cannot confuse standard `0x123` with extended `0x123`.
pub fn key(id: Id) -> u32 {
    raw(id) | if is_extended(id) { EXTENDED_FLAG } else { 0 }
}

/// Build an `Id`, falling back to extended when the value cannot be standard.
pub fn make(raw: u32, extended: bool) -> Option<Id> {
    if extended || raw > StandardId::MAX.as_raw() as u32 {
        ExtendedId::new(raw & 0x1FFF_FFFF).map(Id::Extended)
    } else {
        StandardId::new(raw as u16).map(Id::Standard)
    }
}

/// Render as a DBC-style hex id: three digits for standard, eight for extended.
pub fn display(id: Id) -> String {
    match id {
        Id::Standard(s) => format!("0x{:03X}", s.as_raw()),
        Id::Extended(e) => format!("0x{:08X}", e.as_raw()),
    }
}

/// A hex id as a user types it: `667`, `0x7E1`, or eight digits for an
/// extended id (`000007E1`). Returns its [`key`].
pub fn parse(text: &str) -> Option<u32> {
    let hex = text
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X");
    let raw = u32::from_str_radix(hex, 16).ok()?;
    if raw > 0x1FFF_FFFF {
        return None;
    }
    make(raw, hex.len() > 3).map(key)
}

/// The id a [`key`] stands for.
pub fn from_key(key: u32) -> Option<Id> {
    make(key & !EXTENDED_FLAG, key & EXTENDED_FLAG != 0)
}

/// `123 DE AD BE EF`: a hex id then hex bytes, separated by spaces or
/// commas. Ids above 0x7FF are extended; more than 8 bytes is CAN FD.
pub fn parse_frame(text: &str) -> Result<(Id, crate::transport::Payload), String> {
    let parts: Vec<&str> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    let Some((id_text, rest)) = parts.split_first() else {
        return Err("type an id and its bytes".into());
    };
    let Ok(raw) = u32::from_str_radix(id_text.trim_start_matches("0x"), 16) else {
        return Err(format!("{id_text:?} is not a hex id"));
    };
    let mut data = Vec::new();
    for byte in rest {
        match u8::from_str_radix(byte, 16) {
            Ok(b) => data.push(b),
            Err(_) => return Err(format!("{byte:?} is not a hex byte")),
        }
    }
    if data.len() > crate::transport::Payload::MAX {
        return Err("CAN FD carries at most 64 bytes".into());
    }
    let Some(id) = make(raw, raw > 0x7FF) else {
        return Err(format!("{raw:#X} is not a valid CAN id"));
    };
    Ok((id, crate::transport::Payload::new(&data)))
}
