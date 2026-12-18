//! ⌘K: one search box over everything pelican can do, built fresh from the
//! current state each time it opens (connect, pages, every message to select
//! or send, every signal to plot, every rule to switch).

use std::rc::Rc;

use gpui::{Action, App, Entity, Window, prelude::*, px};
use gpui_component::{
    WindowExt,
    command::{Command, CommandItem, CommandState},
};
use gpui_kit_assets::IconName;

use crate::workspace::Workspace;
use crate::{
    Connect, Help, OpenDbc, OpenRules, SendSelected, ShowFlash, ShowPlot, ShowRules, ShowTraffic,
    ToggleLog,
};

/// What a palette row does once chosen.
pub enum Cmd {
    Action(Box<dyn Action>),
    /// Show a message in the traffic table and inspector.
    Select(String),
    /// Put a message on the transmit list and select it.
    Transmit(String),
    SendOnce(String),
    StopCyclic(String),
    Plot {
        message: String,
        signal: String,
        unit: String,
    },
    ToggleRule(usize),
}

impl Clone for Cmd {
    fn clone(&self) -> Self {
        match self {
            Cmd::Action(a) => Cmd::Action(a.boxed_clone()),
            Cmd::Select(n) => Cmd::Select(n.clone()),
            Cmd::Transmit(n) => Cmd::Transmit(n.clone()),
            Cmd::SendOnce(n) => Cmd::SendOnce(n.clone()),
            Cmd::StopCyclic(n) => Cmd::StopCyclic(n.clone()),
            Cmd::Plot {
                message,
                signal,
                unit,
            } => Cmd::Plot {
                message: message.clone(),
                signal: signal.clone(),
                unit: unit.clone(),
            },
            Cmd::ToggleRule(i) => Cmd::ToggleRule(*i),
        }
    }
}

/// Every row for the current state, each with what it runs.
fn entries(workspace: &Entity<Workspace>, cx: &App) -> Vec<(CommandItem, Cmd)> {
    let bench = workspace.read(cx).bench(cx);
    let s = &bench.session;
    let action = |label: &str, icon: IconName, a: Box<dyn Action>| {
        (
            CommandItem::new()
                .label(label.to_string())
                .icon(icon)
                .action(a.boxed_clone()),
            Cmd::Action(a),
        )
    };
    let mut out = vec![
        action("Connect…", IconName::Plug, Box::new(Connect)),
        action(
            if s.logging.is_some() {
                "Stop recording"
            } else {
                "Start recording"
            },
            IconName::Circle,
            Box::new(ToggleLog),
        ),
        action("Go to Traffic", IconName::Activity, Box::new(ShowTraffic)),
        action("Go to Plot", IconName::ChartLine, Box::new(ShowPlot)),
        action("Go to Rules", IconName::Workflow, Box::new(ShowRules)),
        action("Go to Flash", IconName::Zap, Box::new(ShowFlash)),
        action(
            "Send selected message once",
            IconName::Send,
            Box::new(SendSelected),
        ),
        action("Open a DBC…", IconName::FileText, Box::new(OpenDbc)),
        action("Open rules…", IconName::File, Box::new(OpenRules)),
        action("Keyboard shortcuts", IconName::Keyboard, Box::new(Help)),
    ];
    let transmit = bench.transmit();
    for m in &s.db.messages {
        let id = toucanet::canid::display(m.id);
        out.push((
            CommandItem::new()
                .label(format!("Select {}", m.name))
                .icon(IconName::Search)
                .keywords([id.clone()]),
            Cmd::Select(m.name.clone()),
        ));
        if !transmit.contains(&m.name) {
            out.push((
                CommandItem::new()
                    .label(format!("Transmit {}", m.name))
                    .icon(IconName::SendHorizontal)
                    .keywords([id.clone(), "send".into(), "add".into()]),
                Cmd::Transmit(m.name.clone()),
            ));
        }
        out.push((
            CommandItem::new()
                .label(format!("Send {} once", m.name))
                .icon(IconName::Send)
                .keywords([id.clone()]),
            Cmd::SendOnce(m.name.clone()),
        ));
        if s.cyclic.contains_key(&m.name) {
            out.push((
                CommandItem::new()
                    .label(format!("Stop repeating {}", m.name))
                    .icon(IconName::Pause),
                Cmd::StopCyclic(m.name.clone()),
            ));
        }
        for sig in &m.signals {
            let on = s.plot.has(&m.name, &sig.name);
            out.push((
                CommandItem::new()
                    .label(format!(
                        "{} {}.{}",
                        if on { "Unplot" } else { "Plot" },
                        m.name,
                        sig.name
                    ))
                    .icon(IconName::ChartSpline)
                    .checked(on),
                Cmd::Plot {
                    message: m.name.clone(),
                    signal: sig.name.clone(),
                    unit: sig.unit.clone(),
                },
            ));
        }
    }
    for (i, r) in s.rules.rules.iter().enumerate() {
        out.push((
            CommandItem::new()
                .label(format!(
                    "{} rule {}",
                    if r.enabled { "Disable" } else { "Enable" },
                    r.name
                ))
                .icon(IconName::Workflow)
                .checked(r.enabled),
            Cmd::ToggleRule(i),
        ));
    }
    out
}

/// Open the palette, starting with `query` typed in.
/// Called from inside the workspace's own update: reading the workspace for
/// the entries would borrow it twice, so the dialog opens right after.
pub fn open(workspace: Entity<Workspace>, query: &str, window: &mut Window, cx: &mut App) {
    let query = query.to_string();
    window.defer(cx, move |window, cx| show(workspace, &query, window, cx));
}

fn show(workspace: Entity<Workspace>, query: &str, window: &mut Window, cx: &mut App) {
    let (items, cmds): (Vec<CommandItem>, Vec<Cmd>) = entries(&workspace, cx).into_iter().unzip();
    let cmds = Rc::new(cmds);
    let state = cx.new(|cx| CommandState::new(window, cx));
    if !query.is_empty() {
        let query = query.to_string();
        state.update(cx, |s, cx| s.set_query(query, window, cx));
    }
    let focus = state.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let workspace = workspace.clone();
        let cmds = cmds.clone();
        dialog
            .w(px(580.))
            .p_0()
            .close_button(false)
            .margin_top(px(96.))
            .child(
                Command::new(&state)
                    .items(items.clone())
                    .placeholder("Search messages, signals, rules and commands")
                    .max_h(px(420.))
                    .on_confirm(move |ix, window, cx| {
                        let Some(cmd) = cmds.get(ix.row).cloned() else {
                            return;
                        };
                        window.close_dialog(cx);
                        workspace.update(cx, |w, cx| w.run(cmd, window, cx));
                    }),
            )
    });
    focus.update(cx, |s, cx| s.focus(window, cx));
}
