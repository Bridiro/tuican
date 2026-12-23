//! tuican: a terminal CAN bench.
//!
//! This thread owns the UI and all application state. One background thread
//! owns the adapter. They exchange `Command` and `Event` values over channels,
//! so nothing is shared and nothing is locked.

mod app;
mod cli;
mod config;
mod ui;

// The engine lives in toucanet; these keep `crate::transport` and friends
// meaning what they always did inside this crate.
use toucanet::{bus, canid, dbc, flash, rules, transport};
pub use toucanet::{fmt_bitrate, fmt_rates};

use std::io::{Stdout, stdout};
use std::time::{Duration, Instant};

use clap::Parser;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event as CEvent, KeyEventKind, poll, read,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use app::App;
use bus::command::Command;
use bus::event::Event;
use config::Config;
use transport::TransportSpec;

/// ~30 fps. A busy bus produces far more events than frames; they are coalesced
/// into whatever the next draw shows.
const FRAME: Duration = Duration::from_millis(33);

fn main() -> anyhow::Result<()> {
    let args = cli::Cli::parse();
    if args.print_udev_rule {
        print!("{}", transport::discover::UDEV_RULE);
        return Ok(());
    }
    let _log_guard = init_logging();
    if let Some(cli::Command::Flash(flash_args)) = &args.command {
        return flash_cli(&args, flash_args);
    }

    let mut config = Config::load();
    if let Some(b) = args.bitrate {
        config.bitrate = b;
    }

    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let (evt_tx, evt_rx) = crossbeam_channel::unbounded();
    let bus = bus::spawn(cmd_rx, evt_tx);

    let mut app = App::new(cmd_tx, config);
    let startup = plan_startup(&mut app, &args);

    let mut terminal = setup(app.mouse)?;
    let result = run(&mut terminal, &mut app, &evt_rx, startup);
    restore()?;

    app.config.mouse = app.mouse;
    app.config.save();
    let _ = bus.join();

    if let Err(e) = &result {
        eprintln!("tuican: {e:#}");
    }
    result
}

/// What the user still has to choose on launch. Each flag is independent, so
/// `--dbc` alone skips only the DBC picker.
struct Startup {
    need_dbc: bool,
    need_interface: bool,
}

fn plan_startup(app: &mut App, args: &cli::Cli) -> Startup {
    // 1. A DBC, from the flag, from --last, or not at all.
    let dbc = args
        .dbc
        .clone()
        .or_else(|| args.last.then(|| app.config.dbc.clone()).flatten());
    if let Some(path) = dbc {
        app.load_dbc(&path);
    }

    // 2. Rules, after the DBC, so the loader can check message and signal
    //    names against it.
    let rules = args
        .rules
        .clone()
        .or_else(|| args.last.then(|| app.config.rules.clone()).flatten())
        .filter(|p| p.is_file())
        .or_else(|| rules::load::discover(app.config.dbc.as_deref()));
    if let Some(path) = rules {
        app.load_rules(&path);
    }

    // 3. An interface, if the arguments fully describe one.
    let from_args = match remote_from_args(args) {
        Ok(Some(Remote::Interface(spec))) => Some(spec),
        // It is asked on a thread, and its list shows when the answer is in.
        Ok(Some(Remote::Server(server))) => {
            app.ask_server(server, true);
            return Startup {
                need_dbc: app.session.db.is_empty(),
                need_interface: false,
            };
        }
        Ok(None) => spec_from_args(args),
        Err(e) => {
            app.session.status = e.to_string();
            None
        }
    };
    let spec = from_args.or_else(|| {
        args.last
            .then(|| app.config.interface.clone())
            .flatten()
            .map(|s| s.with_bitrate(app.config.bitrate))
    });
    let need_interface = match spec {
        Some(spec) => {
            app.connect_to(spec);
            false
        }
        None => true,
    };

    Startup {
        need_dbc: app.session.db.is_empty(),
        need_interface,
    }
}

/// What `--server` came to.
enum Remote {
    Interface(TransportSpec),
    /// No `--channel`: the user picks from what this server has.
    Server(String),
}

fn remote_from_args(args: &cli::Cli) -> anyhow::Result<Option<Remote>> {
    use anyhow::{Error, bail};
    use toucanet::remote::{self, Address, servers};

    let Some(text) = &args.server else {
        return Ok(None);
    };
    let server = if text.contains('@') {
        let address: Address = text.parse().map_err(Error::msg)?;
        servers::add(&address).map_err(Error::msg)?;
        address.server
    } else {
        remote::with_port(text).map_err(Error::msg)?
    };
    let Some(want) = &args.channel else {
        return Ok(Some(Remote::Server(server)));
    };
    let found = remote::scan(&server).map_err(Error::msg)?;
    let ids: Vec<&str> = found
        .iter()
        .filter_map(|c| match &c.spec {
            TransportSpec::Remote { interface, .. } => Some(interface.as_str()),
            _ => None,
        })
        .collect();
    // The whole id, or its last part when only one ends that way.
    let mut hits = (0..ids.len()).filter(|&i| ids[i] == want);
    let hit = hits.next().or_else(|| {
        let mut short = (0..ids.len()).filter(|&i| ids[i].rsplit(':').next() == Some(want));
        short.next().filter(|_| short.next().is_none())
    });
    let Some(hit) = hit else {
        bail!(
            "{text} has no single interface {want:?}; it has {}",
            ids.join(", ")
        );
    };
    let spec = found[hit].spec.clone();
    Ok(Some(Remote::Interface(
        spec.with_bitrate(args.bitrate.unwrap_or(500_000))
            .with_data_bitrate(args.data_bitrate),
    )))
}

fn spec_from_args(args: &cli::Cli) -> Option<TransportSpec> {
    let bitrate = args.bitrate.unwrap_or(500_000);
    match args.interface.as_deref()? {
        "virtual" | "vcan" => Some(TransportSpec::Virtual),
        "replay" => args
            .channel
            .clone()
            .map(|path| TransportSpec::Replay { path: path.into() }),
        "slcan" => args.channel.clone().map(|port| TransportSpec::Slcan {
            port,
            bitrate,
            data_bitrate: args.data_bitrate,
        }),
        #[cfg(target_os = "linux")]
        "socketcan" => args
            .channel
            .clone()
            .map(|iface| TransportSpec::SocketCan { iface }),
        // gs_usb has no stable device name, so we still have to look for it.
        "gs_usb" | "candlelight" => {
            let want: u8 = args
                .channel
                .as_deref()
                .and_then(|c| c.parse().ok())
                .unwrap_or(0);
            transport::discover::scan(bitrate)
                .into_iter()
                .map(|c| c.spec)
                .find(|s| matches!(s, TransportSpec::GsUsb { channel, .. } if *channel == want))
                .map(|s| s.with_data_bitrate(args.data_bitrate))
        }
        _ => None,
    }
}

/// `tuican flash`: the flash job on a bus thread, local or a server's, with
/// progress on stderr.
fn flash_cli(args: &cli::Cli, f: &cli::FlashArgs) -> anyhow::Result<()> {
    use std::io::IsTerminal;

    use anyhow::Context;

    let fw = flash::Firmware::load(&f.firmware)?;
    let config = Config::load();
    let remote = match remote_from_args(args)? {
        Some(Remote::Interface(spec)) => Some(spec),
        Some(Remote::Server(_)) => anyhow::bail!("which interface of the server? Pass --channel"),
        None => None,
    };
    let spec = remote
        .or_else(|| spec_from_args(args))
        .or_else(|| {
            let last = args.last.then(|| config.interface.clone()).flatten()?;
            Some(last.with_bitrate(args.bitrate.unwrap_or(config.bitrate)))
        })
        .context(
            "which adapter? Pass --interface or --server (and --channel, --bitrate), or --last",
        )?;
    let id = |raw| canid::make(raw, f.xid).with_context(|| format!("{raw:X} is not a CAN id"));
    let ms = |v: Option<u64>, d: Duration| v.map_or(d, Duration::from_millis);
    let t = flash::Timeouts::default();
    let data = args.data_bitrate.or(spec.data_bitrate());
    let nominal = args.bitrate.or(spec.bitrate()).unwrap_or(500_000);
    let options = flash::Options {
        tx_id: id(f.tid)?,
        rx_id: id(f.rid)?,
        fd: f.fd || data.is_some(),
        // BootCommander's rule: switch bit rate only for a faster data phase.
        brs: !f.no_brs && data.is_none_or(|d| d > nominal),
        connect_mode: f.connect_mode,
        timeouts: flash::Timeouts {
            t1: ms(f.t1, t.t1),
            t3: ms(f.t3, t.t3),
            t4: ms(f.t4, t.t4),
            t5: ms(f.t5, t.t5),
            t6: ms(f.t6, t.t6),
            t7: ms(f.t7, t.t7),
        },
        seed_key: f.seed_key.clone().map(flash::SeedKey::Library),
        start: !f.no_start,
    };
    let (commands, bus_commands) = crossbeam_channel::unbounded();
    let (bus_events, events) = crossbeam_channel::unbounded();
    let bus = bus::spawn(bus_commands, bus_events);
    commands.send(Command::Connect(spec))?;
    let who = loop {
        match events.recv()? {
            Event::Connected { who, .. } => break who,
            Event::ConnectFailed(e) => anyhow::bail!(e),
            _ => {}
        }
    };

    let say = |text: String| {
        if !f.quiet {
            eprintln!("{text}");
        }
    };
    say(format!(
        "{}: {} segment(s), {} bytes, via {}{}",
        f.firmware.display(),
        fw.segments.len(),
        fw.total(),
        who,
        match (options.fd, options.brs) {
            (false, _) => "",
            (true, true) => ", CAN FD with bit rate switch",
            (true, false) => ", CAN FD without bit rate switch",
        }
    ));
    // On a terminal one line per phase counts up; in a pipe each phase is
    // one line, so logs stay readable.
    let live = !f.quiet && std::io::stderr().is_terminal();
    let mut phase = None;
    let mut shown = u64::MAX;
    let started = Instant::now();
    let firmware = f.firmware.display().to_string();
    commands.send(Command::Flash {
        firmware: fw,
        options: Box::new(options),
    })?;
    let result = loop {
        let p = match events.recv()? {
            Event::Flash(p) => p,
            Event::FlashDone(result) => break result,
            _ => continue,
        };
        if phase != Some(p.phase) {
            if live && phase.is_some() {
                eprintln!();
            }
            phase = Some(p.phase);
            shown = u64::MAX;
            if p.phase == flash::Phase::Connecting {
                say("waiting for the bootloader; reset the board if it does not answer".into());
            } else if !live {
                say(p.phase.label().into());
            }
        }
        if live && p.total > 0 {
            let pct = p.done * 100 / p.total;
            if pct != shown {
                shown = pct;
                eprint!("\r{:<12} {pct:>3}%", p.phase.label());
            }
        } else if live && p.phase != flash::Phase::Connecting && shown == u64::MAX {
            shown = 0;
            eprint!("{}", p.phase.label());
        }
    };
    // Takes the adapter off the bus cleanly before we exit.
    commands.send(Command::Shutdown)?;
    let _ = bus.join();
    if live && phase.is_some() {
        eprintln!();
    }
    result
        .map_err(anyhow::Error::msg)
        .with_context(|| format!("flashing {firmware}"))?;
    say(format!("done in {:.1} s", started.elapsed().as_secs_f64()));
    Ok(())
}

fn run(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    events: &crossbeam_channel::Receiver<Event>,
    startup: Startup,
) -> anyhow::Result<()> {
    // The DBC comes first: choosing an interface is more meaningful once the
    // message list is populated.
    if startup.need_dbc {
        app.open_dbc_picker_chaining(true, startup.need_interface);
    } else if startup.need_interface {
        app.open_interface_picker(true);
    }

    let mut mouse_on = app.mouse;
    let mut next = Instant::now();
    loop {
        // Coalesce: many frames may have arrived since the last draw.
        while let Ok(event) = events.try_recv() {
            app.on_bus_event(event);
        }
        // Rules see the batch as one state, so a rule that watches two messages
        // does not fire on a half-updated picture.
        app.run_rules();
        app.refresh_detail();
        app.poll_remote();

        while poll(Duration::ZERO)? {
            match read()? {
                CEvent::Key(k) if k.kind == KeyEventKind::Press => {
                    let action = ui::input::map(k, &app.mode, app.pending);
                    app.update(action);
                }
                CEvent::Mouse(m) if app.mouse => {
                    let action = ui::mouse::map(m, &app.layout, &app.mode);
                    app.update(action);
                }
                // Nothing to do: the next draw lays out from the new size.
                CEvent::Resize(..) => {}
                _ => {}
            }
        }

        if app.should_quit {
            return Ok(());
        }
        if app.mouse != mouse_on {
            mouse_on = app.mouse;
            if mouse_on {
                execute!(stdout(), EnableMouseCapture)?;
            } else {
                // Releasing capture hands the terminal's own text selection
                // back to the user, which is why this is a toggle at all.
                execute!(stdout(), DisableMouseCapture)?;
            }
        }
        terminal.draw(|f| ui::draw(f, app))?;

        next += FRAME;
        let now = Instant::now();
        if next < now {
            next = now; // we fell behind; do not spin trying to catch up
        }
        std::thread::sleep(next.saturating_duration_since(now));
    }
}

fn setup(mouse: bool) -> anyhow::Result<Terminal<CrosstermBackend<Stdout>>> {
    // Without this, a panic leaves the user in a raw-mode alternate screen with
    // no echo and no obvious way back.
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = restore();
        previous(info);
    }));

    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen)?;
    if mouse {
        execute!(stdout(), EnableMouseCapture)?;
    }
    Ok(Terminal::new(CrosstermBackend::new(stdout()))?)
}

fn restore() -> anyhow::Result<()> {
    execute!(stdout(), DisableMouseCapture, LeaveAlternateScreen)?;
    disable_raw_mode()?;
    Ok(())
}

/// stdout is the TUI, so everything goes to a file. `RUST_LOG=debug tuican`.
fn init_logging() -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let dir = directories::ProjectDirs::from("", "", "tuican")?
        .state_dir()
        .map(|d| d.to_path_buf())
        .unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&dir).ok()?;
    let file = tracing_appender::rolling::never(&dir, "tuican.log");
    let (writer, guard) = tracing_appender::non_blocking(file);
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "tuican=info".into()),
        )
        .init();
    Some(guard)
}
