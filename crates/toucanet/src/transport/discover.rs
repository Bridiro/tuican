//! What is plugged in right now, as a list the interface picker can show.

use super::gs_usb;
use super::spec::TransportSpec;

/// One row of the interface picker.
pub struct Candidate {
    pub spec: TransportSpec,
    /// Left column: what the thing is.
    pub label: String,
    /// Right column: where it is, or why it might not work.
    pub detail: String,
}

/// Everything we can see, best guess first.
pub fn scan(default_bitrate: u32) -> Vec<Candidate> {
    let mut out = Vec::new();
    #[cfg(target_os = "linux")]
    out.extend(socketcan_ifaces());
    out.extend(gs_usb_devices(default_bitrate));
    out.extend(serial_ports(default_bitrate));
    out.push(Candidate {
        spec: TransportSpec::Virtual,
        label: "virtual".into(),
        detail: "loopback, no hardware needed".into(),
    });
    out.extend(logs());
    out
}

/// Recorded sessions in the working directory, newest first, to replay.
fn logs() -> Vec<Candidate> {
    let Ok(entries) = std::fs::read_dir(".") else {
        return Vec::new();
    };
    let mut found: Vec<_> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "log"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found
        .into_iter()
        .map(|(_, path)| Candidate {
            label: format!(
                "replay {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ),
            detail: "recorded traffic, played back as received".into(),
            spec: TransportSpec::Replay { path },
        })
        .collect()
}

/// One row per CAN channel, so a two-channel adapter offers both, and two
/// instances can each take one.
fn gs_usb_devices(bitrate: u32) -> Vec<Candidate> {
    let Ok(devices) = gs_usb::usb_devices() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for d in devices.iter() {
        let Ok(desc) = d.device_descriptor() else {
            continue;
        };
        let (vid, pid) = (desc.vendor_id(), desc.product_id());
        if !gs_usb::KNOWN.iter().any(|(v, p, _)| *v == vid && *p == pid) {
            continue;
        }
        // Already listed as SocketCAN interfaces, which can be shared freely.
        if gs_usb::kernel_owned(&d) {
            continue;
        }
        let count = gs_usb::channel_count(&d).unwrap_or(1);
        for channel in 0..count {
            let name = gs_usb::describe_ids(vid, pid);
            out.push(Candidate {
                spec: TransportSpec::GsUsb {
                    bus: d.bus_number(),
                    address: d.address(),
                    vid,
                    pid,
                    channel,
                    bitrate,
                    data_bitrate: None,
                },
                label: if count > 1 {
                    format!("{name} ch{channel}")
                } else {
                    name
                },
                detail: format!(
                    "usb {:03}:{:03}  {vid:04x}:{pid:04x}",
                    d.bus_number(),
                    d.address()
                ),
            });
        }
    }
    out
}

fn serial_ports(bitrate: u32) -> Vec<Candidate> {
    let Ok(ports) = serialport::available_ports() else {
        return Vec::new();
    };
    ports
        .into_iter()
        .filter(|p| {
            // Skip the Bluetooth and console pseudo-ports macOS always lists.
            let n = p.port_name.to_lowercase();
            !n.contains("bluetooth")
                && !n.contains("debug-console")
                && matches!(p.port_type, serialport::SerialPortType::UsbPort(_))
        })
        .map(|p| {
            let detail = match &p.port_type {
                serialport::SerialPortType::UsbPort(info) => info
                    .product
                    .clone()
                    .unwrap_or_else(|| format!("{:04x}:{:04x}", info.vid, info.pid)),
                _ => "serial".into(),
            };
            Candidate {
                spec: TransportSpec::Slcan {
                    port: p.port_name.clone(),
                    bitrate,
                    data_bitrate: None,
                },
                label: format!("slcan {}", p.port_name),
                detail,
            }
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn socketcan_ifaces() -> Vec<Candidate> {
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return Vec::new();
    };
    let mut found: Vec<_> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with("can") && !name.starts_with("vcan") {
                return None;
            }
            let state = super::socketcan::state_of(&name);
            let detail = match super::socketcan::bitrate_of(&name) {
                Some(b) => format!("{state}, {}", crate::fmt_bitrate(b)),
                None => format!("{state}, bring it up with `ip link`"),
            };
            Some(Candidate {
                spec: TransportSpec::SocketCan {
                    iface: name.clone(),
                },
                label: format!("socketcan {name}"),
                detail,
            })
        })
        .collect();
    found.sort_by(|a, b| a.label.cmp(&b.label));
    found
}

/// Printed by `--print-udev-rule`; the fix for the most common Linux failure.
pub const UDEV_RULE: &str = r#"# /etc/udev/rules.d/99-tuican.rules
# Lets a normal user talk to gs_usb / candleLight adapters.
SUBSYSTEM=="usb", ATTRS{idVendor}=="1d50", ATTRS{idProduct}=="606f", MODE="0666", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1209", ATTRS{idProduct}=="2323", MODE="0666", TAG+="uaccess"
SUBSYSTEM=="usb", ATTRS{idVendor}=="1cd2", ATTRS{idProduct}=="606f", MODE="0666", TAG+="uaccess"
# then: sudo udevadm control --reload-rules && sudo udevadm trigger
"#;
