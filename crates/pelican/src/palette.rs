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

use crate::bench::Channel;
use crate::workspace::Workspace;
use crate::{
    Connect, Help, OpenDbc, OpenRules, SendSelected, ShowFlash, ShowPlot, ShowRules, ShowTraffic,
    ToggleLog,
};

/// What a palette row does once chosen. Messages come with their channel.
pub enum Cmd {
    Action(Box<dyn Action>),
    /// Show a message in the traffic table and inspector.
    Select(u32, String),
    /// Put a message on the transmit list and select it.
    Transmit(u32, String),
    SendOnce(u32, String),
    StopCyclic(u32, String),
    Plot {
        channel: u32,
        message: String,
        signal: String,
        unit: String,
    },
    ToggleRule(u16),
    EditRule(u16),
    AddChannel,
    /// Open the settings of a channel.
    Channel(u32),
    AddDbc(u32),
}

impl Clone for Cmd {
    fn clone(&self) -> Self {
        match self {
            Cmd::Action(a) => Cmd::Action(a.boxed_clone()),
            Cmd::Select(c, n) => Cmd::Select(*c, n.clone()),
            Cmd::Transmit(c, n) => Cmd::Transmit(*c, n.clone()),
            Cmd::SendOnce(c, n) => Cmd::SendOnce(*c, n.clone()),
            Cmd::StopCyclic(c, n) => Cmd::StopCyclic(*c, n.clone()),
            Cmd::Plot {
                channel,
                message,
                signal,
                unit,
            } => Cmd::Plot {
                channel: *channel,
                message: message.clone(),
                signal: signal.clone(),
                unit: unit.clone(),
            },
            Cmd::ToggleRule(i) => Cmd::ToggleRule(*i),
            Cmd::EditRule(i) => Cmd::EditRule(*i),
            Cmd::AddChannel => Cmd::AddChannel,
            Cmd::Channel(c) => Cmd::Channel(*c),
            Cmd::AddDbc(c) => Cmd::AddDbc(*c),
        }
    }
}

/// Every row for the current state, each with what it runs.
fn entries(workspace: &Entity<Workspace>, cx: &App) -> Vec<(CommandItem, Cmd)> {
    let bench = workspace.read(cx).bench(cx);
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
            if bench.logging() {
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
        action("Open rules…", IconName::File, Box::new(OpenRules)),
        action("Keyboard shortcuts", IconName::Keyboard, Box::new(Help)),
    ];
    let several = bench.several();
    if !several {
        out.push(action("Add a DBC…", IconName::FileText, Box::new(OpenDbc)));
    }
    out.push((
        CommandItem::new()
            .label("Add a channel")
            .icon(IconName::Plus)
            .keywords(["network", "adapter"]),
        Cmd::AddChannel,
    ));
    for c in &bench.channels {
        if several {
            let name = &c.cfg.name;
            out.push((
                CommandItem::new()
                    .label(format!("Add a DBC to {name}…"))
                    .icon(IconName::FileText),
                Cmd::AddDbc(c.id),
            ));
            out.push((
                CommandItem::new()
                    .label(format!("Channel {name}…"))
                    .icon(IconName::Plug)
                    .keywords(["connect", "adapter"]),
                Cmd::Channel(c.id),
            ));
        }
        messages(c, several, &mut out);
    }
    for r in &bench.rules {
        let (on, name) = (r.rule.enabled, &r.rule.name);
        out.push((
            CommandItem::new()
                .label(format!(
                    "{} rule {name}",
                    if on { "Disable" } else { "Enable" }
                ))
                .icon(IconName::Workflow)
                .checked(on),
            Cmd::ToggleRule(r.id),
        ));
        out.push((
            CommandItem::new()
                .label(format!("Edit rule {name}"))
                .icon(IconName::Workflow),
            Cmd::EditRule(r.id),
        ));
    }
    out
}

/// What can be done with each message and signal of a channel.
fn messages(c: &Channel, several: bool, out: &mut Vec<(CommandItem, Cmd)>) {
    let s = &c.session;
    let transmit = c.transmit();
    for m in &s.db.messages {
        let name = if several {
            format!("{} {}", c.cfg.name, m.name)
        } else {
            m.name.clone()
        };
        let id = toucanet::canid::display(m.id);
        out.push((
            CommandItem::new()
                .label(format!("Select {name}"))
                .icon(IconName::Search)
                .keywords([id.clone()]),
            Cmd::Select(c.id, m.name.clone()),
        ));
        if !transmit.contains(&m.name) {
            out.push((
                CommandItem::new()
                    .label(format!("Transmit {name}"))
                    .icon(IconName::SendHorizontal)
                    .keywords([id.clone(), "send".into(), "add".into()]),
                Cmd::Transmit(c.id, m.name.clone()),
            ));
        }
        out.push((
            CommandItem::new()
                .label(format!("Send {name} once"))
                .icon(IconName::Send)
                .keywords([id.clone()]),
            Cmd::SendOnce(c.id, m.name.clone()),
        ));
        if s.cyclic.contains_key(&m.name) {
            out.push((
                CommandItem::new()
                    .label(format!("Stop repeating {name}"))
                    .icon(IconName::Pause),
                Cmd::StopCyclic(c.id, m.name.clone()),
            ));
        }
        for sig in &m.signals {
            let on = s.plot.has(&m.name, &sig.name);
            out.push((
                CommandItem::new()
                    .label(format!(
                        "{} {name}.{}",
                        if on { "Unplot" } else { "Plot" },
                        sig.name
                    ))
                    .icon(IconName::ChartSpline)
                    .checked(on),
                Cmd::Plot {
                    channel: c.id,
                    message: m.name.clone(),
                    signal: sig.name.clone(),
                    unit: sig.unit.clone(),
                },
            ));
        }
    }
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
