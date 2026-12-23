//! Arguments. Every one is optional: with none, the tool discovers what is
//! plugged in and asks. That is the whole point of the rewrite.

use std::path::PathBuf;

use clap::Parser;

#[derive(Parser, Debug)]
#[command(
    name = "tuican",
    about = "A terminal CAN bench: pick an adapter, load a DBC, send and watch traffic.",
    version
)]
pub struct Cli {
    /// DBC file to load. Without it, tuican offers the ones it finds here.
    #[arg(long, value_name = "FILE")]
    pub dbc: Option<PathBuf>,

    /// Reaction rules to load. Without it, tuican looks for
    /// `tuican.rules.toml` beside the DBC and in the working directory.
    #[arg(long, value_name = "FILE")]
    pub rules: Option<PathBuf>,

    /// Use an adapter of a telecan server: its `telecan://KEY@HOST` address
    /// the first time, then just HOST. Name the interface with --channel
    /// (`can0`, `virtual`), or pick it from a list.
    #[arg(
        long,
        value_name = "ADDRESS",
        global = true,
        conflicts_with = "interface"
    )]
    pub server: Option<String>,

    /// Adapter to use: gs_usb, socketcan, slcan, virtual, or replay.
    #[arg(long, value_name = "KIND", global = true)]
    pub interface: Option<String>,

    /// Channel for the chosen adapter: `can0`, a serial port for slcan, a
    /// channel number (`1`) for a multi-channel gs_usb adapter, or a log file
    /// for replay.
    #[arg(long, value_name = "NAME", global = true)]
    pub channel: Option<String>,

    /// Nominal bitrate (gs_usb and slcan).
    #[arg(long, value_name = "BPS", global = true)]
    pub bitrate: Option<u32>,

    /// CAN FD data-phase bitrate. Without it the link is classic CAN.
    #[arg(long, value_name = "BPS", global = true)]
    pub data_bitrate: Option<u32>,

    /// Reconnect to the last session and skip both pickers.
    #[arg(long, global = true)]
    pub last: bool,

    /// Print the udev rule that fixes permission errors on Linux, then exit.
    #[arg(long)]
    pub print_udev_rule: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
pub enum Command {
    /// Flash a board running the OpenBLT bootloader, as BootCommander does,
    /// without the TUI. Pick the adapter with --interface (or --last); waits
    /// for the bootloader until it answers, Ctrl+C gives up.
    Flash(FlashArgs),
}

#[derive(clap::Args, Debug)]
pub struct FlashArgs {
    /// The firmware, as a Motorola S-record file.
    pub firmware: PathBuf,

    /// Host-to-target CAN id, in hex.
    #[arg(long, value_name = "HEX", default_value = "667", value_parser = hex)]
    pub tid: u32,

    /// Target-to-host CAN id, in hex.
    #[arg(long, value_name = "HEX", default_value = "7E1", value_parser = hex)]
    pub rid: u32,

    /// Both ids are 29-bit extended ids.
    #[arg(long)]
    pub xid: bool,

    /// Send CAN FD frames. Implied by --data-bitrate.
    #[arg(long)]
    pub fd: bool,

    /// CAN FD frames without bit rate switching, for a bootloader built with
    /// no BRS rate. Implied when --data-bitrate equals --bitrate.
    #[arg(long)]
    pub no_brs: bool,

    /// The byte sent with XCP CONNECT; some boards use it to pick a node.
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub connect_mode: u8,

    /// Command response timeout, ms [default: 1000].
    #[arg(long, value_name = "MS")]
    pub t1: Option<u64>,
    /// Start programming timeout, ms [default: 2000].
    #[arg(long, value_name = "MS")]
    pub t3: Option<u64>,
    /// Erase timeout, ms [default: 10000].
    #[arg(long, value_name = "MS")]
    pub t4: Option<u64>,
    /// Program and reset timeout, ms [default: 1000].
    #[arg(long, value_name = "MS")]
    pub t5: Option<u64>,
    /// Timeout of each connect attempt, ms [default: 50].
    #[arg(long, value_name = "MS")]
    pub t6: Option<u64>,
    /// Accepted and ignored, as BootCommander does.
    #[arg(long, value_name = "MS")]
    pub t7: Option<u64>,

    /// Seed/key library exporting XCP_ComputeKeyFromSeed, for locked targets.
    #[arg(long, value_name = "FILE")]
    pub seed_key: Option<PathBuf>,

    /// Leave the board in its bootloader instead of starting the new firmware.
    #[arg(long)]
    pub no_start: bool,

    /// Print nothing but errors.
    #[arg(long)]
    pub quiet: bool,
}

fn hex(s: &str) -> Result<u32, String> {
    let digits = s.trim_start_matches("0x").trim_start_matches("0X");
    u32::from_str_radix(digits, 16).map_err(|_| format!("{s:?} is not a hex number"))
}
