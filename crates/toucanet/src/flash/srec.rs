//! Motorola S-record files: the firmware images OpenBLT flashes.
//!
//! Records are merged into contiguous segments, which is what gets erased and
//! programmed. Every record's checksum is verified: flashing a corrupted image
//! is worse than refusing it.

use std::path::Path;

use anyhow::{Context, bail};

/// A run of bytes at consecutive addresses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub addr: u32,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct Firmware {
    /// Sorted by address, never overlapping, never touching (touching ones are
    /// merged).
    pub segments: Vec<Segment>,
}

impl Firmware {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Self::parse(&text)
            .with_context(|| format!("{} is not a valid S-record file", path.display()))
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let mut records: Vec<(u32, Vec<u8>)> = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let rec = record(line).with_context(|| format!("line {}", n + 1))?;
            if let Some(r) = rec {
                records.push(r);
            }
        }
        if records.is_empty() {
            bail!("it holds no data records");
        }
        records.sort_by_key(|(addr, _)| *addr);

        let mut segments: Vec<Segment> = Vec::new();
        for (addr, data) in records {
            if let Some(last) = segments.last_mut() {
                let end = last.addr as u64 + last.data.len() as u64;
                if (addr as u64) < end {
                    bail!("data at {addr:#010X} overlaps earlier data");
                }
                if addr as u64 == end {
                    last.data.extend_from_slice(&data);
                    continue;
                }
            }
            segments.push(Segment { addr, data });
        }
        segments.retain(|s| !s.data.is_empty());
        Ok(Self { segments })
    }

    pub fn total(&self) -> u64 {
        self.segments.iter().map(|s| s.data.len() as u64).sum()
    }
}

/// One line: `Some((address, data))` for a data record, `None` for the
/// header, count and start-address records.
fn record(line: &str) -> anyhow::Result<Option<(u32, Vec<u8>)>> {
    let Some(rest) = line.strip_prefix('S').or_else(|| line.strip_prefix('s')) else {
        bail!("does not start with S");
    };
    let mut chars = rest.chars();
    let kind = chars
        .next()
        .and_then(|c| c.to_digit(10))
        .context("no record type")?;
    let bytes = hex_bytes(chars.as_str())?;
    let (&count, body) = bytes.split_first().context("empty record")?;
    if count as usize != body.len() {
        bail!("byte count says {count}, the line has {}", body.len());
    }
    let sum = bytes[..bytes.len() - 1]
        .iter()
        .fold(0u8, |a, b| a.wrapping_add(*b));
    if !sum != bytes[bytes.len() - 1] {
        bail!("checksum mismatch");
    }
    let body = &body[..body.len() - 1];
    let addr_len = match kind {
        1 => 2,
        2 => 3,
        3 => 4,
        0 | 5 | 6 | 7 | 8 | 9 => return Ok(None),
        _ => bail!("unknown record type S{kind}"),
    };
    if body.len() < addr_len {
        bail!("record too short for its address");
    }
    let addr = body[..addr_len]
        .iter()
        .fold(0u32, |a, b| (a << 8) | *b as u32);
    Ok(Some((addr, body[addr_len..].to_vec())))
}

fn hex_bytes(hex: &str) -> anyhow::Result<Vec<u8>> {
    if !hex.len().is_multiple_of(2) || hex.len() < 4 {
        bail!("odd or missing hex digits");
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| {
            hex.get(i..i + 2)
                .and_then(|p| u8::from_str_radix(p, 16).ok())
                .context("not hex")
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn to_srec(segments: &[Segment]) -> String {
    let mut out = String::from("S00F000068656C6C6F202020202000003C\n");
    for s in segments {
        for (i, chunk) in s.data.chunks(16).enumerate() {
            let addr = s.addr + (i * 16) as u32;
            let mut bytes = vec![(chunk.len() + 5) as u8];
            bytes.extend_from_slice(&addr.to_be_bytes());
            bytes.extend_from_slice(chunk);
            let sum = bytes.iter().fold(0u8, |a, b| a.wrapping_add(*b));
            bytes.push(!sum);
            out.push_str("S3");
            out.extend(bytes.iter().map(|b| format!("{b:02X}")));
            out.push('\n');
        }
    }
    out.push_str("S70500000000FA\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_merge_into_segments_and_checksums_are_verified() {
        // Known-good S1 records (16-bit addresses), out of order, with a gap.
        let text = "S00600004844521B\n\
                    S1070010AABBCCDDDA\n\
                    S107000001020304EE\n\
                    S107000405060708DA\n\
                    S9030000FC\n";
        let fw = Firmware::parse(text).unwrap();
        assert_eq!(
            fw.segments,
            vec![
                Segment {
                    addr: 0,
                    data: vec![1, 2, 3, 4, 5, 6, 7, 8]
                },
                Segment {
                    addr: 0x10,
                    data: vec![0xAA, 0xBB, 0xCC, 0xDD]
                },
            ]
        );
        assert_eq!(fw.total(), 12);

        let corrupt = text.replace("S107000001020304EE", "S107000001020305EE");
        assert!(Firmware::parse(&corrupt).is_err(), "bad checksum accepted");
        assert!(Firmware::parse("S9030000FC\n").is_err(), "no data accepted");
        assert!(Firmware::parse("hello\n").is_err());
        let overlap = "S107000001020304EE\nS107000203040506E4\n";
        assert!(Firmware::parse(overlap).is_err(), "overlap accepted");
    }

    #[test]
    fn written_s3_records_read_back() {
        let segs = vec![Segment {
            addr: 0x0800_4000,
            data: (0..=255).collect(),
        }];
        let fw = Firmware::parse(&to_srec(&segs)).unwrap();
        assert_eq!(fw.segments, segs);
    }
}
