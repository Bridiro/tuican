//! The CAN engine shared by tuican (terminal) and pelican (desktop).
//!
//! One thread owns the adapter ([`bus`]); a front end owns everything else and
//! talks to it only through [`bus::command::Command`] and [`bus::event::Event`].
//! Nothing here draws anything or knows which front end is running it.

pub mod bus;
pub mod canid;
pub mod dbc;
pub mod flash;
pub mod plot;
pub mod remote;
pub mod rules;
pub mod rx_table;
pub mod session;
pub mod transport;

/// `1 Mbit/s`, `500 kbit/s`.
pub fn fmt_bitrate(bps: u32) -> String {
    if bps.is_multiple_of(1_000_000) {
        format!("{} Mbit/s", bps / 1_000_000)
    } else if bps.is_multiple_of(1_000) {
        format!("{} kbit/s", bps / 1_000)
    } else {
        format!("{bps} bit/s")
    }
}

/// `500 kbit/s`, or `500 kbit/s / 2 Mbit/s FD` when a CAN FD data rate is set.
pub fn fmt_rates(bitrate: u32, data_bitrate: Option<u32>) -> String {
    match data_bitrate {
        Some(d) => format!("{} / {} FD", fmt_bitrate(bitrate), fmt_bitrate(d)),
        None => fmt_bitrate(bitrate),
    }
}

/// Short decimal rendering: `3`, `2.5`, `0.125`, never `2.500000`.
pub fn trim(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}
