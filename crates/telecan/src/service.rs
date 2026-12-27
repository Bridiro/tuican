//! `telecan install`: run as a systemd service that starts with the machine.

use std::net::IpAddr;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

const UNIT: &str = "/etc/systemd/system/telecan.service";
const PROGRAM: &str = "/usr/local/bin/telecan";
/// Where the service keeps its key: `%S/telecan/key` in the unit.
pub const KEY: &str = "/var/lib/telecan/key";

pub fn installed() -> bool {
    Path::new(UNIT).exists()
}

/// Set up, or update, the service and start it. Returns once it has a key.
pub fn install(listen: Option<IpAddr>, port: u16, name: Option<&str>) -> anyhow::Result<()> {
    if !Path::new("/run/systemd/system").exists() {
        bail!(
            "this needs Linux with systemd; elsewhere, run `telecan` from whatever starts things"
        );
    }
    let unit = unit(listen, port, name)?;
    let me = std::env::current_exe().context("cannot find my own program file")?;
    if me != Path::new(PROGRAM) {
        // Renamed into place: a running program cannot be written over.
        let new = format!("{PROGRAM}.new");
        std::fs::copy(&me, &new)
            .and_then(|_| std::fs::rename(&new, PROGRAM))
            .with_context(|| format!("cannot install {PROGRAM} (run this with sudo)"))?;
    }
    std::fs::write(UNIT, unit)
        .with_context(|| format!("cannot write {UNIT} (run this with sudo)"))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "telecan"])?;
    systemctl(&["restart", "telecan"])?;

    // The service makes its key when it first runs.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !Path::new(KEY).exists() {
        if Instant::now() > deadline {
            bail!("the service does not start; see `journalctl -u telecan`");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Stop and remove the service. The key stays, so installing again keeps the
/// address.
pub fn uninstall() -> anyhow::Result<()> {
    if !installed() {
        bail!("telecan is not installed as a service");
    }
    systemctl(&["disable", "--now", "telecan"])?;
    std::fs::remove_file(UNIT).with_context(|| format!("cannot remove {UNIT}"))?;
    systemctl(&["daemon-reload"])
}

fn systemctl(args: &[&str]) -> anyhow::Result<()> {
    let status = Command::new("systemctl")
        .args(args)
        .status()
        .context("cannot run systemctl")?;
    if !status.success() {
        bail!("`systemctl {}` failed (run this with sudo)", args.join(" "));
    }
    Ok(())
}

/// The unit file with these options in its command line.
fn unit(listen: Option<IpAddr>, port: u16, name: Option<&str>) -> anyhow::Result<String> {
    let mut program = format!("{PROGRAM} --port {port}");
    if let Some(ip) = listen {
        program += &format!(" --listen {ip}");
    }
    if let Some(name) = name {
        if name.chars().any(char::is_control) {
            bail!("the name cannot contain line breaks");
        }
        // systemd expands % and $, and unquotes \ and ".
        let name = name
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$");
        program += &format!(" \"--name={name}\"");
    }
    Ok(include_str!("../telecan.service").replace(PROGRAM, &program))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_end_up_in_the_unit() {
        let text = unit("::1".parse().ok(), 5000, Some("50% \"bench\" $1")).unwrap();
        assert!(text.contains(
            "\nExecStart=/usr/local/bin/telecan --port 5000 --listen ::1 \
             \"--name=50%% \\\"bench\\\" $$1\" --key-file %S/telecan/key\n"
        ));
        assert!(unit(None, 1, Some("a\nExecStartPre=/bin/sh")).is_err());
    }
}
