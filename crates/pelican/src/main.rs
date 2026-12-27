//! Pelican: a desktop CAN bench on the toucanet engine.
//!
//! One [`bench::Bench`] entity owns a channel for each network and is fed by
//! their bus threads; every view reads it and asks it to act. The pages are gpui
//! entities of their own, so a busy traffic table re-renders without
//! touching the rule editor or the flash form.

mod assets;
mod bench;
mod connect;
mod flash;
mod map;
mod menu;
mod palette;
mod plot;
mod rules;
mod settings;
mod theme;
mod traffic;
mod ui;
mod workspace;

use gpui::{
    App, Bounds, KeyBinding, Menu, MenuItem, QuitMode, WindowBounds, WindowOptions, actions,
    prelude::*, px, size,
};
use gpui_component::{Root, TitleBar};

actions!(
    pelican,
    [
        Quit,
        OpenDbc,
        OpenRules,
        Connect,
        Palette,
        Help,
        ToggleLog,
        SendSelected,
        ShowTraffic,
        ShowPlot,
        ShowRules,
        ShowFlash,
        SaveRules,
        DeleteSelected,
        ZoomIn,
        ZoomOut,
        FocusFilter,
        TogglePause,
        StepBack,
        StepForward,
        SelectPrev,
        SelectNext,
        PickPrev,
        PickNext,
        PickConfirm,
        PickClose,
    ]
);

/// The top bar's height; the window buttons sit centred in it.
pub const BAR_H: f32 = 44.;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let files: Vec<std::path::PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();

    gpui_platform::application()
        .with_assets(assets::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            #[cfg(target_os = "macos")]
            dock_icon();
            theme::apply(cx);
            bind_keys(cx);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.set_menus(menus());

            let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
            let mut titlebar = TitleBar::title_bar_options();
            titlebar.title = Some("Pelican".into());
            titlebar.traffic_light_position = Some(gpui::point(px(14.), px(BAR_H / 2. - 7.)));
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(900.), px(560.))),
                    titlebar: Some(titlebar),
                    app_id: Some("pelican".into()),
                    ..TitleBar::window_options()
                },
                move |window, cx| {
                    let view = cx.new(|cx| workspace::Workspace::new(files, window, cx));
                    cx.new(|cx| Root::new(view, window, cx))
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

/// `primary!("o")`: cmd-o on macOS, ctrl-o elsewhere. Spelled out because
/// gpui only resolves its own `secondary-` when told the OS.
macro_rules! primary {
    ($keys:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $keys)
        } else {
            concat!("ctrl-", $keys)
        }
    };
}

fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(primary!("q"), Quit, None),
        KeyBinding::new(primary!("o"), OpenDbc, Some("Workspace")),
        KeyBinding::new(primary!("shift-o"), OpenRules, Some("Workspace")),
        KeyBinding::new(primary!("k"), Palette, Some("Workspace")),
        KeyBinding::new(primary!("shift-k"), Connect, Some("Workspace")),
        KeyBinding::new(primary!("l"), ToggleLog, Some("Workspace")),
        KeyBinding::new(primary!("enter"), SendSelected, Some("Workspace")),
        KeyBinding::new(primary!("1"), ShowTraffic, Some("Workspace")),
        KeyBinding::new(primary!("2"), ShowPlot, Some("Workspace")),
        KeyBinding::new(primary!("3"), ShowRules, Some("Workspace")),
        KeyBinding::new(primary!("4"), ShowFlash, Some("Workspace")),
        KeyBinding::new(primary!("/"), Help, Some("Workspace")),
        // Single keys only where no text field has focus.
        KeyBinding::new("?", Help, Some("Keys")),
        KeyBinding::new("/", FocusFilter, Some("Keys")),
        KeyBinding::new("space", TogglePause, Some("Keys")),
        KeyBinding::new("up", SelectPrev, Some("Keys")),
        KeyBinding::new("k", SelectPrev, Some("Keys")),
        KeyBinding::new("down", SelectNext, Some("Keys")),
        KeyBinding::new("j", SelectNext, Some("Keys")),
        KeyBinding::new(primary!("s"), SaveRules, Some("Rules")),
        KeyBinding::new("backspace", DeleteSelected, Some("Rules")),
        KeyBinding::new("delete", DeleteSelected, Some("Rules")),
        KeyBinding::new("escape", PickClose, Some("Rules")),
        KeyBinding::new("escape", PickClose, Some("Rules > Input")),
        // Over the arrows and return of the search field inside.
        KeyBinding::new("up", PickPrev, Some("Picker")),
        KeyBinding::new("down", PickNext, Some("Picker")),
        KeyBinding::new("enter", PickConfirm, Some("Picker")),
        KeyBinding::new("escape", PickClose, Some("Picker")),
        KeyBinding::new("up", PickPrev, Some("Picker > Input")),
        KeyBinding::new("down", PickNext, Some("Picker > Input")),
        KeyBinding::new("enter", PickConfirm, Some("Picker > Input")),
        KeyBinding::new("escape", PickClose, Some("Picker > Input")),
        KeyBinding::new(primary!("="), ZoomIn, Some("Plot")),
        KeyBinding::new(primary!("-"), ZoomOut, Some("Plot")),
        KeyBinding::new("left", StepBack, Some("Plot")),
        KeyBinding::new("right", StepForward, Some("Plot")),
    ]);
}

fn menus() -> Vec<Menu> {
    vec![
        Menu::new("Pelican").items([MenuItem::action("Quit Pelican", Quit)]),
        Menu::new("File").items([
            MenuItem::action("Add DBC…", OpenDbc),
            MenuItem::action("Open Rules…", OpenRules),
            MenuItem::separator(),
            MenuItem::action("Start/Stop Log", ToggleLog),
        ]),
        Menu::new("Bus").items([
            MenuItem::action("Connect…", Connect),
            MenuItem::separator(),
            MenuItem::action("Send Selected Message", SendSelected),
        ]),
        Menu::new("View").items([
            MenuItem::action("Command Palette…", Palette),
            MenuItem::separator(),
            MenuItem::action("Traffic", ShowTraffic),
            MenuItem::action("Plot", ShowPlot),
            MenuItem::action("Rules", ShowRules),
            MenuItem::action("Flash", ShowFlash),
            MenuItem::separator(),
            MenuItem::action("Keyboard Shortcuts", Help),
        ]),
    ]
}

/// The Dock shows a bundle's icon; a bare binary (cargo run, cargo install)
/// has none, so set it at startup. The release .app carries it as well.
#[cfg(target_os = "macos")]
fn dock_icon() {
    use objc2::{AllocAnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(include_bytes!("../assets/icon.png"));
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        unsafe { NSApplication::sharedApplication(main).setApplicationIconImage(Some(&image)) };
    }
}
