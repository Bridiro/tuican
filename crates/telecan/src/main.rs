//! telecan: a machine's CAN adapters, for tuican and pelican elsewhere.

mod server;
mod service;

use std::io::IsTerminal;
use std::net::{IpAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use clap::Parser;
use toucanet::remote::{Address, Key, PORT, servers, with_port};

#[derive(Parser)]
#[command(
    name = "telecan",
    about = "Serves this machine's CAN adapters to tuican and pelican over the network.",
    version
)]
struct Cli {
    /// Address to listen on [default: every address].
    #[arg(long, value_name = "IP", global = true)]
    listen: Option<IpAddr>,

    #[arg(long, value_name = "PORT", default_value_t = PORT, global = true)]
    port: u16,

    /// Where the key is kept; made on first use.
    #[arg(long, value_name = "FILE", global = true)]
    key_file: Option<PathBuf>,

    /// What clients see this machine called [default: its host name].
    #[arg(long, global = true)]
    name: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Print the address to paste into tuican or pelican. It contains the key.
    Key {
        /// Make a new key first, locking out everyone who has the old one
        /// once the server is restarted.
        #[arg(long)]
        new: bool,
    },
    /// Run in the background from now on, and whenever this machine starts.
    /// Needs sudo and systemd. Takes the same options as running it; run it
    /// again to change them or after an update.
    Install,
    /// Stop running in the background. The key is kept.
    Uninstall,
}

fn main() -> anyhow::Result<()> {
    let args = Cli::parse();
    if args.key_file.is_some() && matches!(args.command, Some(Command::Install)) {
        bail!(
            "--key-file does not go with install: the service keeps its own key in {}",
            service::KEY
        );
    }
    let service = matches!(args.command, Some(Command::Key { .. })) && service::installed();
    let key_file = match args.key_file {
        Some(p) => p,
        None if service => service::KEY.into(),
        None => directories::ProjectDirs::from("", "", "telecan")
            .context("no home directory; pass --key-file")?
            .config_dir()
            .join("key"),
    };

    match args.command {
        None => {}
        Some(Command::Key { new }) => {
            let key = if new {
                make_key(&key_file)?
            } else {
                load_key(&key_file)?
            };
            println!("{}", address(key, args.port).to_url());
            if new && service {
                eprintln!("In use after `sudo systemctl restart telecan`.");
            }
            return Ok(());
        }
        Some(Command::Install) => {
            service::install(args.listen, args.port, args.name.as_deref())?;
            let key = load_key(Path::new(service::KEY))?;
            println!("telecan is running, and will start with this machine.\n");
            println!("Paste this into tuican or pelican (it contains the key):\n");
            println!("  {}\n", address(key, args.port).to_url());
            println!("`sudo telecan key` shows it again, `journalctl -u telecan` what it does.");
            return Ok(());
        }
        Some(Command::Uninstall) => {
            service::uninstall()?;
            println!(
                "telecan no longer runs in the background. Its key is still in {}.",
                service::KEY
            );
            return Ok(());
        }
    }

    // The journal adds its own time and level colours.
    let tty = std::io::stderr().is_terminal();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(tty)
        .with_target(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "telecan=info,toucanet=info".into()),
        )
        .init();

    let key = load_key(&key_file)?;
    let listener = listen(args.listen, args.port)?;
    tracing::info!("listening on {}", listener.local_addr()?);
    // Not when output is collected: a log is no place for the key.
    if tty {
        eprintln!("\nPaste this into tuican or pelican (it contains the key):\n");
        eprintln!("  {}\n", address(key.clone(), args.port).to_url());
        eprintln!("From outside this network, put its public name in place of the address.\n");
    } else {
        tracing::info!("`telecan key` prints the address clients need");
    }
    server::serve(listener, key, args.name.unwrap_or_else(host_name));
    Ok(())
}

fn listen(ip: Option<IpAddr>, port: u16) -> anyhow::Result<TcpListener> {
    let bind = |ip: IpAddr| {
        TcpListener::bind((ip, port)).with_context(|| format!("cannot listen on {ip} port {port}"))
    };
    match ip {
        Some(ip) => bind(ip),
        // `::` takes IPv4 too, unless the machine has no IPv6 at all.
        None => bind(IpAddr::from([0u16; 8])).or_else(|_| bind(IpAddr::from([0u8; 4]))),
    }
}

/// The saved key, or a new one the first time.
fn load_key(path: &Path) -> anyhow::Result<Key> {
    match std::fs::read_to_string(path) {
        Ok(text) => match text.parse() {
            Ok(key) => Ok(key),
            Err(e) => bail!("{}: {e}", path.display()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => make_key(path),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn make_key(path: &Path) -> anyhow::Result<Key> {
    let key = Key::generate();
    servers::write_private(path, &format!("{}\n", key.to_hex()))
        .with_context(|| format!("cannot write {}", path.display()))?;
    // Made with sudo for the service, it has to be the service's to read.
    #[cfg(unix)]
    if let Some(Ok(dir)) = path.parent().map(std::fs::metadata) {
        use std::os::unix::fs::{MetadataExt, chown};
        if std::fs::metadata(path).is_ok_and(|f| f.uid() != dir.uid()) {
            chown(path, Some(dir.uid()), Some(dir.gid()))
                .with_context(|| format!("cannot hand over {}", path.display()))?;
        }
    }
    Ok(key)
}

fn address(key: Key, port: u16) -> Address {
    let host = local_ip().map_or_else(host_name, |ip| ip.to_string());
    Address {
        server: with_port(&format!("{host}:{port}")).unwrap_or(host),
        key,
    }
}

/// The address this machine reaches others from. Connecting a UDP socket only
/// picks a route; nothing is sent.
fn local_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "telecan".into())
}
