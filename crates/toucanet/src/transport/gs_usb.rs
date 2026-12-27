//! candleLight / gs_usb over libusb.
//!
//! This is the only transport that works on macOS: there is no kernel driver
//! for these adapters there, so libusb claims the interface directly. On Linux
//! the same devices are usually already bound to `gs_usb.ko` and exposed as a
//! SocketCAN interface; we detach the kernel driver rather than fight it, but
//! prefer SocketCAN there when it is available.
//!
//! Protocol per the mainline `gs_usb` driver and the candleLight firmware.
//!
//! Only one process can claim a USB interface, yet one adapter may carry
//! several CAN channels. So the instance that opens the device owns it and
//! shares the other channels over a Unix socket (see [`super::share`]); a
//! second instance asking for another channel becomes a client of the first.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rusb::{DeviceHandle, GlobalContext};

use super::{Frame, Payload, Transport, TransportError, dlc_to_len, len_to_dlc};
use crate::canid;

// Vendor control requests.
const BREQ_HOST_FORMAT: u8 = 0;
const BREQ_BITTIMING: u8 = 1;
const BREQ_MODE: u8 = 2;
const BREQ_BT_CONST: u8 = 4;
const BREQ_DEVICE_CONFIG: u8 = 5;
const BREQ_DATA_BITTIMING: u8 = 10;
const BREQ_BT_CONST_EXT: u8 = 11;

// Feature bits from BT_CONST, which are also the mode flags that enable them.
const FEATURE_FD: u32 = 1 << 8;
const FEATURE_BT_CONST_EXT: u32 = 1 << 10;

// `gs_host_frame.flags`.
const FLAG_FD: u8 = 1 << 1;
const FLAG_BRS: u8 = 1 << 2;

const RT_OUT: u8 = 0x41; // host->device, vendor, interface
const RT_IN: u8 = 0xC1; // device->host, vendor, interface

const MODE_RESET: u32 = 0;
const MODE_START: u32 = 1;

const EP_IN: u8 = 0x81;
const EP_OUT: u8 = 0x02;

const HOST_MAGIC: u32 = 0x0000_BEEF; // byte-order probe the firmware expects
const ECHO_NONE: u32 = 0xFFFF_FFFF; // echo_id of a genuinely received frame
const HEADER_LEN: usize = 12;
const CLASSIC_FRAME_LEN: usize = HEADER_LEN + 8;
const FD_FRAME_LEN: usize = HEADER_LEN + 64;
const CAN_EFF_FLAG: u32 = 0x8000_0000;
const CAN_RTR_FLAG: u32 = 0x4000_0000;
const CAN_ERR_FLAG: u32 = 0x2000_0000;

const CTRL_TIMEOUT: Duration = Duration::from_millis(500);

pub const PERMISSION_HINT: &str = "cannot claim the USB device. On Linux, install a udev rule \
     (run `tuican --print-udev-rule`) and replug; on macOS, unplug and replug the adapter.";

/// Adapters that speak gs_usb, for the interface picker.
pub const KNOWN: &[(u16, u16, &str)] = &[
    (0x1D50, 0x606F, "candleLight"),
    (0x1209, 0x2323, "CANable"),
    (0x1CD2, 0x606F, "CANable2"),
    (0x16D0, 0x117E, "CES CANext"),
    (0x1D50, 0x60A1, "cannectivity"),
];

pub fn describe_ids(vid: u16, pid: u16) -> String {
    KNOWN
        .iter()
        .find(|(v, p, _)| *v == vid && *p == pid)
        .map(|(_, _, name)| (*name).to_string())
        .unwrap_or_else(|| format!("{vid:04x}:{pid:04x}"))
}

/// What the device says it can do, from `GS_USB_BREQ_BT_CONST`.
#[derive(Clone, Copy, Debug)]
pub struct BtConst {
    pub fclk_can: u32,
    pub tseg1_min: u32,
    pub tseg1_max: u32,
    pub tseg2_min: u32,
    pub tseg2_max: u32,
    pub sjw_max: u32,
    pub brp_min: u32,
    pub brp_max: u32,
    pub brp_inc: u32,
}

impl BtConst {
    /// The clock is at byte 4. Nominal limits start at byte 8; in the extended
    /// reply the data-phase ones follow at byte 40, in the same order.
    fn parse(b: &[u8], at: usize) -> Self {
        let w = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Self {
            fclk_can: w(4),
            tseg1_min: w(at),
            tseg1_max: w(at + 4),
            tseg2_min: w(at + 8),
            tseg2_max: w(at + 12),
            sjw_max: w(at + 16),
            brp_min: w(at + 20),
            brp_max: w(at + 24),
            brp_inc: w(at + 28).max(1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitTiming {
    pub prop_seg: u32,
    pub phase_seg1: u32,
    pub phase_seg2: u32,
    pub sjw: u32,
    pub brp: u32,
}

impl BitTiming {
    fn to_le_bytes(self) -> [u8; 20] {
        let mut out = [0u8; 20];
        for (i, v) in [
            self.prop_seg,
            self.phase_seg1,
            self.phase_seg2,
            self.sjw,
            self.brp,
        ]
        .into_iter()
        .enumerate()
        {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        out
    }

    /// Solve for a bitrate, so the user types `500000` and never sees a segment.
    ///
    /// Same sample-point targets SocketCAN uses, so a bus configured with `ip
    /// link` and one configured here agree.
    pub fn solve(bt: &BtConst, bitrate: u32) -> Option<Self> {
        if bitrate == 0 || bt.fclk_can == 0 {
            return None;
        }
        let target_sp = if bitrate > 800_000 {
            750
        } else if bitrate > 500_000 {
            800
        } else {
            875
        };

        let mut best: Option<(u64, u32, Self)> = None; // (bitrate error, |sp error|, timing)
        let mut brp = bt.brp_min.max(1);
        while brp <= bt.brp_max {
            // Total time quanta per bit at this prescaler.
            let nbt = (bt.fclk_can as f64 / (bitrate as f64 * brp as f64)).round() as u32;
            if nbt >= 1 + bt.tseg1_min + bt.tseg2_min && nbt <= 1 + bt.tseg1_max + bt.tseg2_max {
                let actual = bt.fclk_can as f64 / (brp as f64 * nbt as f64);
                let err = ((actual - bitrate as f64).abs() / bitrate as f64 * 1e9) as u64;

                // Place the sample point, then clamp both segments into range.
                let mut tseg1 = ((nbt as u64 * target_sp) / 1000) as u32;
                tseg1 = tseg1.saturating_sub(1).clamp(bt.tseg1_min, bt.tseg1_max);
                let mut tseg2 = nbt.saturating_sub(1).saturating_sub(tseg1);
                if tseg2 < bt.tseg2_min {
                    tseg2 = bt.tseg2_min;
                    tseg1 = nbt.saturating_sub(1).saturating_sub(tseg2);
                }
                if tseg1 >= bt.tseg1_min && tseg1 <= bt.tseg1_max && tseg2 <= bt.tseg2_max {
                    let sp = ((1 + tseg1) as u64 * 1000 / nbt as u64) as u32;
                    let sp_err = sp.abs_diff(target_sp as u32);
                    // The hardware only sees prop_seg + phase_seg1; split evenly.
                    let phase_seg1 = tseg1.div_ceil(2).max(1);
                    let cand = Self {
                        prop_seg: tseg1 - phase_seg1,
                        phase_seg1,
                        phase_seg2: tseg2,
                        sjw: bt.sjw_max.min(tseg2).max(1),
                        brp,
                    };
                    if best
                        .as_ref()
                        .is_none_or(|(e, s, _)| (err, sp_err) < (*e, *s))
                    {
                        best = Some((err, sp_err, cand));
                    }
                }
            }
            brp += bt.brp_inc;
        }
        // Reject anything worse than 0.5%: a bus at that error will not stay up.
        best.filter(|(err, _, _)| *err <= 5_000_000)
            .map(|(_, _, t)| t)
    }
}

/// Open a channel: as the owner of the USB device, or, when another instance
/// already owns it, as a client of that instance.
pub fn open(
    bus: u8,
    address: u8,
    vid: u16,
    pid: u16,
    channel: u8,
    bitrate: u32,
    data_bitrate: Option<u32>,
) -> Result<Box<dyn Transport>, TransportError> {
    #[cfg(unix)]
    if let Some(client) =
        super::share::Client::connect(bus, address, vid, pid, channel, bitrate, data_bitrate)?
    {
        return Ok(Box::new(client));
    }
    Ok(Box::new(GsUsb::open(
        bus,
        address,
        vid,
        pid,
        channel,
        bitrate,
        data_bitrate,
    )?))
}

/// How many CAN channels an adapter has, asking the device or, when another
/// instance owns it, that instance. Discovery only: `None` means unknown.
pub fn channel_count(device: &rusb::Device<GlobalContext>) -> Option<u8> {
    let from_usb = device.open().ok().and_then(|h| read_channel_count(&h).ok());
    #[cfg(unix)]
    let from_usb = from_usb.or_else(|| {
        let desc = device.device_descriptor().ok()?;
        super::share::channel_count(
            device.bus_number(),
            device.address(),
            desc.vendor_id(),
            desc.product_id(),
        )
    });
    from_usb
}

/// On Linux, a device the kernel's gs_usb driver holds is already a SocketCAN
/// interface per channel; taking it over would cut off everyone using those.
pub fn kernel_owned(device: &rusb::Device<GlobalContext>) -> bool {
    cfg!(target_os = "linux")
        && device
            .open()
            .ok()
            .and_then(|h| h.kernel_driver_active(0).ok())
            .unwrap_or(false)
}

fn read_channel_count(handle: &DeviceHandle<GlobalContext>) -> Result<u8, TransportError> {
    let mut cfg = [0u8; 12];
    handle
        .read_control(RT_IN, BREQ_DEVICE_CONFIG, 1, 0, &mut cfg, CTRL_TIMEOUT)
        .map_err(usb_err)?;
    Ok(cfg[3].saturating_add(1)) // `icount` is the highest channel index
}

/// Per-channel state the owner keeps.
#[derive(Clone, Copy, Default)]
struct Channel {
    started: bool,
    /// FD mode changes the size of every frame sent on the channel.
    fd: bool,
}

pub struct GsUsb {
    handle: DeviceHandle<GlobalContext>,
    name: String,
    channel: u8,
    bitrate: u32,
    data_bitrate: Option<u32>,
    channels: Vec<Channel>,
    /// Incremented per send, purely so the echo is recognisable in a log.
    echo_seq: u32,
    /// Other instances using the other channels of this adapter.
    #[cfg(unix)]
    host: Option<super::share::Host>,
}

impl GsUsb {
    pub fn open(
        bus: u8,
        address: u8,
        vid: u16,
        pid: u16,
        channel: u8,
        bitrate: u32,
        data_bitrate: Option<u32>,
    ) -> Result<Self, TransportError> {
        // Match on vendor/product, preferring the exact slot we were given.
        // A board that has just been reset comes back at a different address,
        // and the old one may since have been handed to something else, so
        // neither "the same slot" nor "the same ids" is sufficient alone.
        let devices = usb_devices().map_err(usb_err)?;
        let matching: Vec<_> = devices
            .iter()
            .filter(|d| {
                d.device_descriptor()
                    .is_ok_and(|desc| desc.vendor_id() == vid && desc.product_id() == pid)
            })
            .collect();
        let device = matching
            .iter()
            .find(|d| d.bus_number() == bus && d.address() == address)
            .or_else(|| matching.first())
            .ok_or_else(|| TransportError::NotFound(describe_ids(vid, pid)))?
            .clone();

        let handle = device.open().map_err(usb_err)?;
        // Linux only; everywhere else this is a no-op and the error is expected.
        let _ = handle.set_auto_detach_kernel_driver(true);
        handle.claim_interface(0).map_err(usb_err)?;

        let name = device
            .device_descriptor()
            .ok()
            .and_then(|d| handle.read_product_string_ascii(&d).ok())
            .unwrap_or_else(|| describe_ids(vid, pid));

        // 1. Tell the firmware our byte order.
        handle
            .write_control(
                RT_OUT,
                BREQ_HOST_FORMAT,
                1,
                0,
                &HOST_MAGIC.to_le_bytes(),
                CTRL_TIMEOUT,
            )
            .map_err(usb_err)?;
        let count = read_channel_count(&handle).unwrap_or(1);
        if channel >= count {
            return Err(TransportError::NotFound(format!(
                "{name} has no channel {channel} ({count} channel{})",
                if count == 1 { "" } else { "s" }
            )));
        }

        let mut me = Self {
            handle,
            name,
            channel,
            bitrate,
            data_bitrate,
            channels: vec![Channel::default(); count as usize],
            echo_seq: 0,
            #[cfg(unix)]
            host: None,
        };
        me.start_channel(channel, bitrate, data_bitrate)?;
        #[cfg(unix)]
        if count > 1 {
            // Sharing is a convenience: failing to offer it must not fail the
            // connection we were asked for.
            me.host =
                super::share::Host::bind(device.bus_number(), device.address(), vid, pid, count)
                    .inspect_err(|e| tracing::warn!(error = %e, "cannot share the adapter"))
                    .ok();
        }
        Ok(me)
    }

    /// Bit timing, optional data-phase timing, then start. Each channel of the
    /// device has its own.
    fn start_channel(
        &mut self,
        ch: u8,
        bitrate: u32,
        data_bitrate: Option<u32>,
    ) -> Result<(), TransportError> {
        let wvalue = ch as u16;
        let mut raw = [0u8; 40];
        self.handle
            .read_control(RT_IN, BREQ_BT_CONST, wvalue, 0, &mut raw, CTRL_TIMEOUT)
            .map_err(usb_err)?;
        let features = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let bt = BtConst::parse(&raw, 8);
        let timing = BitTiming::solve(&bt, bitrate).ok_or(TransportError::Bitrate(bitrate))?;
        tracing::info!(?bt, ?timing, bitrate, ch, "gs_usb bit timing");
        self.handle
            .write_control(
                RT_OUT,
                BREQ_BITTIMING,
                wvalue,
                0,
                &timing.to_le_bytes(),
                CTRL_TIMEOUT,
            )
            .map_err(usb_err)?;

        let mut flags = 0;
        if let Some(rate) = data_bitrate {
            if features & FEATURE_FD == 0 {
                return Err(TransportError::Other(format!(
                    "{} does not do CAN FD; pick classic CAN",
                    self.name
                )));
            }
            // Firmware without the extended reply uses one set of limits for
            // both phases.
            let dbt = if features & FEATURE_BT_CONST_EXT != 0 {
                let mut ext = [0u8; 72];
                self.handle
                    .read_control(RT_IN, BREQ_BT_CONST_EXT, wvalue, 0, &mut ext, CTRL_TIMEOUT)
                    .map_err(usb_err)?;
                BtConst::parse(&ext, 40)
            } else {
                bt
            };
            let data = BitTiming::solve(&dbt, rate).ok_or(TransportError::Bitrate(rate))?;
            tracing::info!(?dbt, ?data, rate, ch, "gs_usb data bit timing");
            self.handle
                .write_control(
                    RT_OUT,
                    BREQ_DATA_BITTIMING,
                    wvalue,
                    0,
                    &data.to_le_bytes(),
                    CTRL_TIMEOUT,
                )
                .map_err(usb_err)?;
            flags |= FEATURE_FD;
        }

        self.set_mode(ch, MODE_START, flags)?;
        self.channels[ch as usize] = Channel {
            started: true,
            fd: data_bitrate.is_some(),
        };
        Ok(())
    }

    fn set_mode(&self, ch: u8, mode: u32, flags: u32) -> Result<(), TransportError> {
        let mut payload = [0u8; 8];
        payload[..4].copy_from_slice(&mode.to_le_bytes());
        payload[4..].copy_from_slice(&flags.to_le_bytes());
        self.handle
            .write_control(RT_OUT, BREQ_MODE, ch as u16, 0, &payload, CTRL_TIMEOUT)
            .map_err(usb_err)?;
        Ok(())
    }

    fn stop_channel(&mut self, ch: u8) {
        if let Some(c) = self.channels.get_mut(ch as usize)
            && c.started
        {
            c.started = false;
            let _ = self.set_mode(ch, MODE_RESET, 0);
        }
    }

    fn send_on(&mut self, ch: u8, frame: &Frame) -> Result<(), TransportError> {
        let fd_mode = self.channels.get(ch as usize).is_some_and(|c| c.fd);
        if frame.fd && !fd_mode {
            return Err(TransportError::Other(
                "a frame over 8 bytes needs CAN FD; reconnect with a data bitrate".into(),
            ));
        }
        self.echo_seq = self.echo_seq.wrapping_add(1) & 0x00FF_FFFF;

        let mut buf = [0u8; FD_FRAME_LEN];
        buf[0..4].copy_from_slice(&self.echo_seq.to_le_bytes());
        buf[4..8].copy_from_slice(&packed_id(frame.id).to_le_bytes());
        buf[8] = len_to_dlc(frame.data.len());
        buf[9] = ch;
        if frame.fd {
            buf[10] = FLAG_FD | if frame.brs { FLAG_BRS } else { 0 };
        }
        buf[HEADER_LEN..HEADER_LEN + frame.data.len()].copy_from_slice(&frame.data);
        // A channel in FD mode takes full-size frames, even for classic ones.
        let len = if fd_mode {
            FD_FRAME_LEN
        } else {
            CLASSIC_FRAME_LEN
        };

        match self
            .handle
            .write_bulk(EP_OUT, &buf[..len], Duration::from_millis(500))
        {
            Ok(_) => Ok(()),
            Err(rusb::Error::NoDevice) => Err(TransportError::Disconnected),
            Err(e) => Err(usb_err(e)),
        }
    }

    /// Serve the instances sharing this adapter: new connections, channel
    /// requests, frames they want sent, and channels they let go of.
    #[cfg(unix)]
    fn serve(&mut self) {
        let Some(mut host) = self.host.take() else {
            return;
        };
        for req in host.poll() {
            use super::share::Request;
            match req {
                Request::Open {
                    client,
                    channel,
                    bitrate,
                    data_bitrate,
                } => {
                    let taken = channel == self.channel || host.channel_taken(channel, client);
                    let result = if channel as usize >= self.channels.len() {
                        Err(format!("this adapter has no channel {channel}"))
                    } else if taken {
                        Err(format!("channel {channel} is in use by another tuican"))
                    } else {
                        self.start_channel(channel, bitrate, data_bitrate)
                            .map_err(|e| e.to_string())
                    };
                    let who = format!(
                        "{} ch{channel} @ {} (shared)",
                        self.name,
                        crate::fmt_rates(bitrate, data_bitrate)
                    );
                    host.reply_open(client, result.map(|()| who));
                }
                Request::Send { channel, frame } => {
                    if let Err(e) = self.send_on(channel, &frame) {
                        tracing::debug!(error = %e, channel, "shared send failed");
                    }
                }
                Request::Closed { channel } => self.stop_channel(channel),
            }
        }
        self.host = Some(host);
    }
}

impl Transport for GsUsb {
    fn send(&mut self, frame: &Frame) -> Result<(), TransportError> {
        self.send_on(self.channel, frame)
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Frame>, TransportError> {
        // libusb reads a zero timeout as "block forever"; never let that through.
        let deadline = Instant::now() + timeout.max(Duration::from_millis(1));
        loop {
            #[cfg(unix)]
            self.serve();
            let left = deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1));
            let mut buf = [0u8; FD_FRAME_LEN + 4]; // room for a hardware timestamp
            let n = match self.handle.read_bulk(EP_IN, &mut buf, left) {
                Ok(n) => n,
                Err(rusb::Error::Timeout) => return Ok(None),
                Err(rusb::Error::NoDevice) => return Err(TransportError::Disconnected),
                Err(e) => return Err(usb_err(e)),
            };
            match parse_host_frame(&buf[..n]) {
                Some((ch, frame)) if ch == self.channel => return Ok(Some(frame)),
                // Another channel's traffic belongs to whoever opened it.
                #[cfg(unix)]
                Some((ch, frame)) => {
                    if let Some(host) = self.host.as_mut() {
                        host.deliver(ch, &frame);
                    }
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
        }
    }

    fn describe(&self) -> String {
        let ch = if self.channels.len() > 1 {
            format!(" ch{}", self.channel)
        } else {
            String::new()
        };
        format!(
            "{}{ch} @ {}",
            self.name,
            crate::fmt_rates(self.bitrate, self.data_bitrate)
        )
    }
}

impl Drop for GsUsb {
    fn drop(&mut self) {
        // Leave the adapter off the bus; otherwise it keeps ACKing after we
        // exit. Shared channels go too: their clients see the link drop, and
        // their retry makes one of them the new owner.
        for ch in 0..self.channels.len() as u8 {
            self.stop_channel(ch);
        }
        let _ = self.handle.release_interface(0);
    }
}

fn packed_id(id: embedded_can::Id) -> u32 {
    canid::raw(id)
        | if canid::is_extended(id) {
            CAN_EFF_FLAG
        } else {
            0
        }
}

/// The channel a frame arrived on, and the frame.
fn parse_host_frame(b: &[u8]) -> Option<(u8, Frame)> {
    if b.len() < HEADER_LEN {
        return None;
    }
    let echo_id = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let can_id = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    if can_id & CAN_ERR_FLAG != 0 {
        return None; // error frames are surfaced through the bus, not the RX table
    }
    let (dlc, channel, flags) = (b[8], b[9], b[10]);
    let fd = flags & FLAG_FD != 0;
    let len = if fd {
        dlc_to_len(dlc)
    } else {
        (dlc as usize).min(8)
    };
    let id = canid::make(can_id & 0x1FFF_FFFF, can_id & CAN_EFF_FLAG != 0)?;
    let data = if can_id & CAN_RTR_FLAG != 0 {
        &[][..]
    } else {
        b.get(HEADER_LEN..HEADER_LEN + len)?
    };
    Some((
        channel,
        Frame {
            id,
            data: Payload::new(data),
            echo: echo_id != ECHO_NONE,
            fd,
            brs: flags & FLAG_BRS != 0,
        },
    ))
}

/// Every USB device. rusb's shared context panics where USB does not work at
/// all (a container, some virtual machines), so try one that reports it first.
pub fn usb_devices() -> rusb::Result<rusb::DeviceList<GlobalContext>> {
    static WORKS: OnceLock<()> = OnceLock::new();
    if WORKS.get().is_none() {
        rusb::Context::new()?;
        WORKS.get_or_init(|| ());
    }
    rusb::devices()
}

fn usb_err(e: rusb::Error) -> TransportError {
    match e {
        rusb::Error::Access => TransportError::Permission(PERMISSION_HINT.into()),
        rusb::Error::NoDevice => TransportError::Disconnected,
        rusb::Error::Busy => TransportError::Permission(
            "the device is claimed by another program (or by gs_usb.ko, use SocketCAN instead)"
                .into(),
        ),
        other => TransportError::Other(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The clock every candleLight-class adapter runs at.
    const CANDLELIGHT: BtConst = BtConst {
        fclk_can: 48_000_000,
        tseg1_min: 1,
        tseg1_max: 16,
        tseg2_min: 1,
        tseg2_max: 8,
        sjw_max: 4,
        brp_min: 1,
        brp_max: 1024,
        brp_inc: 1,
    };

    #[test]
    fn solves_the_common_bitrates_exactly() {
        for bitrate in [125_000, 250_000, 500_000, 1_000_000] {
            let t = BitTiming::solve(&CANDLELIGHT, bitrate)
                .unwrap_or_else(|| panic!("no timing for {bitrate}"));
            let nbt = 1 + t.prop_seg + t.phase_seg1 + t.phase_seg2;
            let actual = CANDLELIGHT.fclk_can / (t.brp * nbt);
            assert_eq!(actual, bitrate, "{bitrate}: got {actual} from {t:?}");
            assert!(t.sjw >= 1 && t.sjw <= CANDLELIGHT.sjw_max);
            assert!(t.phase_seg2 >= CANDLELIGHT.tseg2_min);
        }
    }

    #[test]
    fn sample_point_lands_where_socketcan_puts_it() {
        // 500k wants 87.5%, 1M wants 75%.
        for (bitrate, want) in [(500_000u32, 875u32), (1_000_000, 750)] {
            let t = BitTiming::solve(&CANDLELIGHT, bitrate).unwrap();
            let nbt = 1 + t.prop_seg + t.phase_seg1 + t.phase_seg2;
            let sp = (1 + t.prop_seg + t.phase_seg1) * 1000 / nbt;
            assert!(
                sp.abs_diff(want) <= 40,
                "{bitrate}: sample point {sp}, wanted ~{want}"
            );
        }
    }

    #[test]
    fn refuses_a_bitrate_the_clock_cannot_reach() {
        assert!(BitTiming::solve(&CANDLELIGHT, 7_000_000).is_none());
        assert!(BitTiming::solve(&CANDLELIGHT, 0).is_none());
    }

    #[test]
    fn echo_frames_are_flagged_and_received_ones_are_not() {
        let mut b = [0u8; 20];
        b[0..4].copy_from_slice(&ECHO_NONE.to_le_bytes());
        b[4..8].copy_from_slice(&0x123u32.to_le_bytes());
        b[8] = 2;
        b[12] = 0xAB;
        b[13] = 0xCD;
        let (ch, f) = parse_host_frame(&b).unwrap();
        assert_eq!(ch, 0);
        assert!(!f.echo);
        assert_eq!(&*f.data, &[0xAB, 0xCD]);
        assert_eq!(canid::raw(f.id), 0x123);

        b[0..4].copy_from_slice(&7u32.to_le_bytes());
        assert!(parse_host_frame(&b).unwrap().1.echo);
    }

    #[test]
    fn extended_ids_round_trip_through_the_packed_form() {
        let id = canid::make(0x18FF_1234, true).unwrap();
        let packed = packed_id(id);
        assert_eq!(packed & CAN_EFF_FLAG, CAN_EFF_FLAG);
        let mut b = [0u8; 20];
        b[0..4].copy_from_slice(&ECHO_NONE.to_le_bytes());
        b[4..8].copy_from_slice(&packed.to_le_bytes());
        assert_eq!(parse_host_frame(&b).unwrap().1.id, id);
    }

    #[test]
    fn fd_frames_carry_their_length_flags_and_channel() {
        let mut b = [0u8; FD_FRAME_LEN];
        b[0..4].copy_from_slice(&ECHO_NONE.to_le_bytes());
        b[4..8].copy_from_slice(&0x456u32.to_le_bytes());
        b[8] = 13; // DLC 13 is 32 bytes
        b[9] = 1;
        b[10] = FLAG_FD | FLAG_BRS;
        b[HEADER_LEN + 31] = 0x5A;
        let (ch, f) = parse_host_frame(&b).unwrap();
        assert_eq!(ch, 1);
        assert!(f.fd && f.brs);
        assert_eq!(f.data.len(), 32);
        assert_eq!(f.data[31], 0x5A);
        // A short read must not be trusted for a length it cannot hold.
        assert!(parse_host_frame(&b[..30]).is_none());
    }

    #[test]
    fn the_data_phase_constants_are_read_from_the_extended_block() {
        let mut ext = [0u8; 72];
        let put = |b: &mut [u8], i: usize, v: u32| b[i..i + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut ext, 4, 80_000_000);
        put(&mut ext, 8, 2); // nominal tseg1_min
        put(&mut ext, 40, 1); // data tseg1_min
        put(&mut ext, 44, 32);
        put(&mut ext, 68, 1);
        let nominal = BtConst::parse(&ext, 8);
        let data = BtConst::parse(&ext, 40);
        assert_eq!(nominal.tseg1_min, 2);
        assert_eq!(data.tseg1_min, 1);
        assert_eq!(data.tseg1_max, 32);
        assert_eq!(data.fclk_can, 80_000_000, "the clock is shared");
    }
}
