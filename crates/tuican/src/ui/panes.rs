//! The individual panes. Each one renders from `&App` and never writes to it.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph};

use crate::app::action::Pane;
use crate::app::editor::{Editor, Row, Slot};
use crate::app::flash::{self, FlashForm};
use crate::app::{App, Detail, DetailRow, Link, Picker, PickerKind, Prompt};
use crate::canid;
use crate::dbc::mux;
use crate::ui::layout::{elide, fit, wrap};
use crate::ui::theme;

/// Draw a pane that has a column header: the title bar, the header, and the
/// body, each in its own rect.
///
/// Rendering a header *over* a list that already occupies the row silently
/// hides the list's first item, so the three never share a row here.
fn with_header(f: &mut Frame, area: Rect, title: String, active: bool, header: &str) -> Rect {
    f.render_widget(block(title, active), area);
    if area.height < 2 {
        return Rect { height: 0, ..area };
    }
    let header_row = Rect {
        y: area.y + 1,
        height: 1,
        ..area
    };
    f.render_widget(
        Paragraph::new(fit(header, area.width as usize)).style(theme::dim()),
        header_row,
    );
    Rect {
        y: area.y + 2,
        height: area.height.saturating_sub(2),
        ..area
    }
}

fn block(title: String, active: bool) -> Block<'static> {
    Block::default()
        .borders(Borders::TOP)
        .border_style(theme::border(active))
        .title(Span::styled(format!(" {title} "), theme::title(active)))
}

pub fn header(f: &mut Frame, area: Rect, app: &App) {
    let mut link = match app.session.link {
        Link::Up => format!(" ● {} ", app.session.link_label),
        Link::Retrying => format!(" ◐ {} ", app.session.link_label),
        Link::Down => " ○ not connected ".to_string(),
    };
    // Recording is the one state you must never forget is on.
    if app.session.logging.is_some() {
        link.push_str(&format!("│ REC {} ", app.session.stats.logged));
    }
    // Least important last: a narrow terminal drops fields off the end rather
    // than clipping one mid-word.
    let fields = [
        format!(
            "{} · {} msgs",
            app.session.db.label(),
            app.session.db.messages.len()
        ),
        format!("tx {} rx {}", app.session.stats.tx, app.session.stats.rx),
        format!("ids {}", app.session.rx.len()),
        format!("cyclic {}", app.session.cyclic.len()),
    ];
    let mut text = link;
    for field in fields {
        if text.chars().count() + field.chars().count() + 3 > area.width as usize {
            break;
        }
        text.push_str(&format!("│ {field} "));
    }
    f.render_widget(
        Paragraph::new(format!("{text:<width$}", width = area.width as usize))
            .style(theme::header()),
        area,
    );
}

pub fn messages(f: &mut Frame, area: Rect, app: &App) {
    let active = app.pane == Pane::Messages;
    let title = if app.filter.is_empty() {
        "messages".to_string()
    } else {
        format!("messages  /{}", app.filter)
    };
    let inner = area.height.saturating_sub(1) as usize;
    let shown = app.visible_messages();
    let width = area.width.saturating_sub(2) as usize;

    let items: Vec<ListItem> = shown
        .iter()
        .enumerate()
        .skip(app.msg_scroll.offset)
        .take(inner)
        .map(|(i, m)| {
            let live = app.session.cyclic.contains_key(&m.name);
            let name_width = width.saturating_sub(canid::display(m.id).len() + 3);
            let text = format!(
                "{}{} {}",
                if live { "~" } else { " " },
                canid::display(m.id),
                elide(&m.name, name_width.max(4)),
            );
            let style = if i == app.msg_index {
                theme::selected(active)
            } else if live {
                theme::accent()
            } else {
                theme::normal()
            };
            ListItem::new(Line::from(Span::styled(fit(&text, width), style)))
        })
        .collect();

    let empty = shown.is_empty();
    f.render_widget(List::new(items).block(block(title, active)), area);
    if empty {
        let hint = if app.session.db.is_empty() {
            "no DBC loaded, press F3"
        } else {
            "nothing matches this filter"
        };
        let row = Rect {
            y: area.y + 1,
            height: 1,
            ..area
        };
        f.render_widget(Paragraph::new(hint).style(theme::dim()), row);
    }
}

pub fn signals(f: &mut Frame, area: Rect, app: &App) {
    let active = app.pane == Pane::Signals;
    let Some(msg) = app.current_message() else {
        f.render_widget(block("signals".into(), active), area);
        return;
    };
    let title = format!("signals  {} ({} B)", msg.name, msg.len);
    let values = app.values_of(&msg.name);
    let live: Vec<&str> = mux::active_signals(msg, &values)
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    let inner = area.height.saturating_sub(1) as usize;
    let width = area.width.saturating_sub(2) as usize;
    let name_width = (width / 2).clamp(8, 24);

    let items: Vec<ListItem> = msg
        .signals
        .iter()
        .enumerate()
        .skip(app.sig_scroll.offset)
        .take(inner)
        .map(|(i, sig)| {
            let value = values.get(&sig.name).copied().unwrap_or(0.0);
            let raw = ((value - sig.offset) / sig.factor).round() as i64;
            let shown = crate::dbc::codec::format_value(sig, raw, value);
            let included = live.contains(&sig.name.as_str());
            let mut text = format!(
                "{:<name_width$} {shown}",
                elide(&sig.name, name_width),
                name_width = name_width
            );
            if !included {
                // Say why it is greyed out rather than leaving the user guessing.
                text.push_str("   (not in this mux)");
            }
            let style = if i == app.sig_index {
                theme::selected(active)
            } else if included {
                theme::normal()
            } else {
                theme::dim()
            };
            ListItem::new(Line::from(Span::styled(fit(&text, width), style)))
        })
        .collect();

    f.render_widget(List::new(items).block(block(title, active)), area);
}

pub fn rx(f: &mut Frame, area: Rect, app: &App) {
    let active = app.pane == Pane::Rx;
    let width = area.width as usize;
    let now = app.now();

    // Shed columns rather than truncate: the decoded text is the point of the
    // pane, so it is the last thing to lose room.
    let show_period = width >= 100;
    let show_hex = width >= 80;

    let mut header = format!("  {:>10} {:<24} {:>8}", "id", "name", "count");
    if show_period {
        header.push_str(&format!(" {:>7}", "ms"));
    }
    if show_hex {
        header.push_str(&format!("  {:<23}", "data"));
    }
    header.push_str("  decoded");

    let inner = area.height.saturating_sub(2) as usize;
    let shown = app.visible_rx();
    let items: Vec<ListItem> = shown
        .iter()
        .enumerate()
        .skip(app.rx_scroll.offset)
        .take(inner)
        .map(|(i, row)| {
            let mut text = format!(
                "  {:>10} {:<24} {:>8}",
                canid::display(row.id),
                elide(&row.name, 24),
                row.count
            );
            if show_period {
                text.push_str(&format!(" {:>7.1}", row.period_ms));
            }
            if show_hex {
                text.push_str(&format!("  {:<23}", elide(&row.data.hex(), 23)));
            }
            text.push_str(&format!("  {}", row.decoded));

            let style = if i == app.rx_index {
                theme::selected(active)
            } else if row.stale(now) {
                // A node that stopped talking, judged against its own rate.
                theme::dim()
            } else if row.known {
                theme::normal()
            } else {
                theme::accent()
            };
            ListItem::new(Line::from(Span::styled(fit(&text, width), style)))
        })
        .collect();

    // Three separate widgets rather than one List with a block: the block owns
    // row 0, the column header owns row 1, and the rows start at row 2.
    let title = if app.rx_filter.is_empty() {
        format!("receive  {} ids", app.session.rx.len())
    } else {
        format!(
            "receive  {} of {} ids  /{}",
            shown.len(),
            app.session.rx.len(),
            app.rx_filter
        )
    };
    f.render_widget(block(title, active), area);
    f.render_widget(
        Paragraph::new(header).style(theme::dim()),
        Rect {
            y: area.y + 1,
            height: 1,
            ..area
        },
    );
    f.render_widget(
        List::new(items),
        Rect {
            y: area.y + 2,
            height: area.height.saturating_sub(2),
            ..area
        },
    );
}

pub fn cyclic_strip(f: &mut Frame, area: Rect, app: &App) {
    let text = if app.session.stats.cyclic.is_empty() {
        " cyclic: none".to_string()
    } else {
        let parts: Vec<String> = app
            .session
            .stats
            .cyclic
            .iter()
            .map(|(name, count)| format!("{name}({count})"))
            .collect();
        format!(" cyclic: {}", parts.join(", "))
    };
    f.render_widget(
        Paragraph::new(fit(&text, area.width as usize)).style(theme::dim()),
        area,
    );
}

/// The periodic sends in full: what is going out, how fast, and how many have
/// gone. The strip above only has room for names.
pub fn cyclic_panel(f: &mut Frame, area: Rect, app: &App) {
    let active = app.pane == Pane::Cyclic;
    let width = area.width as usize;
    let counts: std::collections::HashMap<&str, u64> = app
        .session
        .stats
        .cyclic
        .iter()
        .map(|(name, count)| (name.as_str(), *count))
        .collect();

    let header = format!(
        "  {:<28} {:>10} {:>9} {:>8}  {}",
        "message", "id", "period", "sent", "data"
    );
    let inner = area.height.saturating_sub(2) as usize;
    let items: Vec<ListItem> = app
        .session
        .cyclic
        .iter()
        .enumerate()
        .skip(app.cyclic_scroll.offset)
        .take(inner)
        .map(|(i, (name, entry))| {
            let text = format!(
                "  {:<28} {:>10} {:>7.0}ms {:>8}  {}",
                elide(name, 28),
                canid::display(entry.id),
                entry.period.as_secs_f64() * 1000.0,
                counts.get(name.as_str()).copied().unwrap_or(0),
                entry.data.hex(),
            );
            let style = if i == app.cyclic_index {
                theme::selected(active)
            } else {
                theme::accent()
            };
            ListItem::new(Line::from(Span::styled(fit(&text, width), style)))
        })
        .collect();

    let title = format!("cyclic  {} running", app.session.cyclic.len());
    let body = with_header(f, area, title, active, &header);
    if app.session.cyclic.is_empty() {
        f.render_widget(
            Paragraph::new("  nothing running, select a message and press p").style(theme::dim()),
            body,
        );
    } else {
        f.render_widget(List::new(items), body);
    }
}

/// The reaction rules: what each one watches, whether it is armed, and how
/// many times it has fired.
pub fn rules_panel(f: &mut Frame, area: Rect, app: &App) {
    let active = app.pane == Pane::Rules;
    let width = area.width as usize;
    let header = format!(
        "  {:<3} {:<26} {:>7} {:>6}  {}",
        "on", "rule", "state", "fired", "when"
    );

    let inner = area.height.saturating_sub(2) as usize;
    let items: Vec<ListItem> = app
        .session
        .rules
        .rules
        .iter()
        .enumerate()
        .skip(app.rules_scroll.offset)
        .take(inner)
        .map(|(i, rule)| {
            let state = if rule.warning.is_some() {
                "bad"
            } else if !rule.enabled {
                "off"
            } else if rule.holding {
                // Condition currently true: it has fired and is waiting for the
                // condition to fall before it can fire again.
                "held"
            } else {
                "armed"
            };
            let text = format!(
                "  {:<3} {:<26} {:>7} {:>6}  {}",
                if rule.enabled { "[x]" } else { "[ ]" },
                elide(&rule.name, 26),
                state,
                rule.fired,
                rule.warning.clone().unwrap_or_else(|| rule.summary()),
            );
            let style = if i == app.rules_index {
                theme::selected(active)
            } else if rule.warning.is_some() {
                theme::error()
            } else if !rule.enabled {
                theme::dim()
            } else if rule.holding {
                theme::accent()
            } else {
                theme::normal()
            };
            ListItem::new(Line::from(Span::styled(fit(&text, width), style)))
        })
        .collect();

    let bad = app
        .session
        .rules
        .rules
        .iter()
        .filter(|r| r.warning.is_some())
        .count();
    let title = if bad > 0 {
        format!(
            "rules  {}  ({bad} need{} attention)",
            app.session.rules.label(),
            if bad == 1 { "s" } else { "" }
        )
    } else {
        format!("rules  {}", app.session.rules.label())
    };
    let body = with_header(f, area, title, active, &header);
    if app.session.rules.rules.is_empty() {
        f.render_widget(
            Paragraph::new("  no rules yet: a writes one, or start with --rules FILE")
                .style(theme::dim()),
            body,
        );
    } else {
        f.render_widget(List::new(items), body);
    }
}

pub fn status(f: &mut Frame, area: Rect, app: &App) {
    let mut spans = vec![
        Span::styled(format!(" [{}] ", app.pane.name()), theme::dim()),
        Span::raw(app.session.status.clone()),
    ];
    if let Some(err) = &app.session.last_error {
        spans.push(Span::styled(format!("   error: {err}"), theme::error()));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

pub fn hints(f: &mut Frame, area: Rect, app: &App) {
    let mouse = if app.mouse { "mouse:on" } else { "mouse:off" };
    let full = format!(
        " tab pane · / filter · ⏎ edit · s send · p cyclic · x stop · r raw · c clear · \
         P plot · F flash · F3 dbc · F4 iface · F5 cyclic · F6 rules · F8 log · F9 plot · F2 {mouse} · \
         ? help · q quit "
    );
    let short = format!(
        " tab · / · ⏎ · s · p · x · r · c · P · F · F3 · F4 · F5 · F6 · F8 · F9 · ? · q  [{mouse}] "
    );
    let text = if full.len() <= area.width as usize {
        full
    } else {
        short
    };
    f.render_widget(
        Paragraph::new(format!("{text:<width$}", width = area.width as usize))
            .style(theme::hints()),
        area,
    );
}

pub fn prompt(f: &mut Frame, area: Rect, prompt: &Prompt) {
    // The prompt replaces the status line, so wipe what was there first.
    f.render_widget(Clear, area);
    let label = format!(" {} ", prompt.label);
    // A long entry, such as a server address, keeps its end in view.
    let room = (area.width as usize).saturating_sub(label.chars().count() + 1);
    let hidden = prompt.buffer.chars().count().saturating_sub(room);
    let mut spans = vec![
        Span::styled(label, theme::accent()),
        Span::raw(prompt.buffer.chars().skip(hidden).collect::<String>()),
        Span::styled("▏", theme::accent()),
    ];
    // The default sits after the cursor, greyed: visible, but plainly not text
    // you are about to append to.
    if prompt.buffer.is_empty()
        && let Some(default) = &prompt.default
    {
        spans.push(Span::styled(
            format!("{default}  (enter keeps this)"),
            theme::dim(),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

pub fn picker(f: &mut Frame, area: Rect, picker: &Picker) {
    let hint = match picker.kind {
        PickerKind::Interface(_) => "↑↓ choose · ⏎ connect · d forget server · esc skip",
        PickerKind::Bitrate(_) => "↑↓ choose · ⏎ next · esc back",
        PickerKind::DataBitrate(_) => "↑↓ choose · ⏎ connect · esc back",
        PickerKind::Dbc(_) => "↑↓ choose · ⏎ load · esc skip",
        PickerKind::Plot(_) => "↑↓ choose · ⏎ or space toggles · esc done",
        PickerKind::Editor(_) => "↑↓ choose · ⏎ pick · esc back",
        PickerKind::Flash(..) => "↑↓ choose · ⏎ pick, or take what you typed · esc back",
    };
    let width = area.width.saturating_sub(2) as usize;
    let label_width = width / 2;
    let visible = picker.visible();

    let mut items: Vec<ListItem> = visible
        .iter()
        .map(|&r| &picker.rows[r])
        .enumerate()
        .map(|(i, row)| {
            let text = format!(
                " {:<label_width$}  {}",
                elide(&row.label, label_width),
                elide(&row.detail, width.saturating_sub(label_width + 3)),
                label_width = label_width
            );
            let style = if i == picker.index {
                theme::selected(true)
            } else {
                theme::normal()
            };
            ListItem::new(Line::from(Span::styled(fit(&text, width), style)))
        })
        .collect();
    if items.is_empty() && matches!(picker.kind, PickerKind::Flash(..)) && !picker.query.is_empty()
    {
        items.push(ListItem::new(Line::from(Span::styled(
            fit(&format!(" ⏎ uses {}", picker.query.trim()), width),
            theme::selected(true),
        ))));
    }

    let title = if picker.filterable {
        format!(" {}  type to filter: {}▏ ", picker.title, picker.query)
    } else {
        format!(" {} ", picker.title)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border(true))
        .title(Span::styled(title, theme::title(true)))
        .title_bottom(Span::styled(format!(" {hint} "), theme::dim()));
    // Stateful so a long list scrolls to keep the cursor in view.
    let mut state = ratatui::widgets::ListState::default().with_selected(Some(picker.index));
    f.render_stateful_widget(List::new(items).block(block), area, &mut state);
}

const KEYS: &[(&str, &str)] = &[
    ("tab / shift-tab, h l", "move between panes"),
    ("j k, ↑ ↓", "move within a pane"),
    ("5j, 12k", "repeat a motion"),
    ("gg / G / 42G", "top, bottom, that row"),
    ("ctrl-d / ctrl-u", "half page down / up"),
    ("ctrl-f / ctrl-b", "page down / up"),
    ("H / M / L", "top, middle, bottom of the screen"),
    ("/", "filter messages; in the receive pane, search it"),
    ("enter", "edit signal, or act on the panel row"),
    ("i", "show the row under the cursor in full"),
    ("s", "send the selected message once"),
    ("p", "start or stop sending it periodically"),
    (
        "d",
        "stop the periodic send; in rules, delete (press twice)",
    ),
    ("x", "stop every periodic send"),
    ("r", "raw send, e.g.  4E5 11 22 33"),
    ("c", "clear the receive table"),
    ("P", "plot a signal, or pick a message's signals"),
    ("+ / -", "plot: shorter / longer time window"),
    ("a / e", "new rule / edit the selected rule"),
    ("F2", "mouse on/off (off restores text selection)"),
    ("F3 / F4", "change DBC / change interface or server"),
    ("F5 / F6", "cyclic panel / rules panel"),
    ("F7", "reload the rules file"),
    ("F8", "start / stop logging every frame to a .log"),
    ("F9", "show / hide the plot"),
    ("F", "flash a board's OpenBLT bootloader (.srec)"),
    ("q", "quit"),
];

/// Width of the key column: the widest key plus a gap, so a long binding
/// cannot run into its own description.
fn key_column() -> usize {
    KEYS.iter()
        .map(|(key, _)| key.chars().count())
        .max()
        .unwrap_or(0)
        + 2
}

/// Sized from the content, so the box has no dead rows and clips nothing.
pub fn help_size() -> (u16, u16) {
    let widest = KEYS
        .iter()
        .map(|(_, what)| what.chars().count())
        .max()
        .unwrap_or(0);
    ((key_column() + widest + 4) as u16, KEYS.len() as u16 + 2)
}

/// Lay the overlay out. Long values wrap with a hanging indent rather than
/// being cut, which is the whole point of it.
pub fn detail_lines(detail: &Detail, inner_width: usize) -> Vec<Line<'static>> {
    let label_width = detail
        .rows
        .iter()
        .filter_map(|r| match r {
            DetailRow::Pair(label, _) => Some(label.chars().count()),
            _ => None,
        })
        .max()
        .unwrap_or(0)
        .min(inner_width / 2)
        .max(1);

    let mut lines: Vec<Line> = Vec::new();
    for row in &detail.rows {
        match row {
            DetailRow::Blank => lines.push(Line::from("")),
            DetailRow::Heading(text) => {
                for part in wrap(text, inner_width) {
                    lines.push(Line::from(Span::styled(part, theme::title(true))));
                }
            }
            DetailRow::Text(text) => {
                // Keep whatever indent the builder chose.
                let indent = text.len() - text.trim_start().len();
                let pad = " ".repeat(indent);
                for part in wrap(text, inner_width.saturating_sub(indent)) {
                    lines.push(Line::from(format!("{pad}{part}")));
                }
            }
            DetailRow::Pair(label, value) => {
                let value_width = inner_width.saturating_sub(label_width + 2).max(1);
                for (i, part) in wrap(value, value_width).into_iter().enumerate() {
                    let head = if i == 0 {
                        format!("{label:<label_width$}  ")
                    } else {
                        " ".repeat(label_width + 2)
                    };
                    lines.push(Line::from(vec![
                        Span::styled(head, theme::dim()),
                        Span::raw(part),
                    ]));
                }
            }
        }
    }
    lines
}

pub fn detail(f: &mut Frame, area: Rect, detail: &mut Detail) {
    let lines = detail_lines(detail, area.width.saturating_sub(4) as usize);
    let total = lines.len();
    let visible = area.height.saturating_sub(2) as usize;
    detail.scroll = detail.scroll.min(total.saturating_sub(visible));
    let shown: Vec<Line> = lines
        .into_iter()
        .skip(detail.scroll)
        .take(visible)
        .collect();

    let hint = if total > visible {
        format!(
            " j k scroll  ({} of {})  any other key closes ",
            detail.scroll + visible.min(total),
            total
        )
    } else {
        " any key closes ".to_string()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border(true))
        .title(Span::styled(
            format!(" {} ", detail.title),
            theme::title(true),
        ))
        .title_bottom(Span::styled(hint, theme::dim()))
        .padding(ratatui::widgets::Padding::horizontal(1));
    f.render_widget(Paragraph::new(shown).block(block), area);
}

pub fn help(f: &mut Frame, area: Rect) {
    let lines: Vec<Line> = KEYS
        .iter()
        .map(|(key, what)| {
            Line::from(vec![
                Span::styled(
                    format!(" {key:<width$}", width = key_column()),
                    theme::accent(),
                ),
                Span::raw((*what).to_string()),
            ])
        })
        .collect();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border(true))
        .title(Span::styled(" keys ", theme::title(true)))
        .title_bottom(Span::styled(" any key closes ", theme::dim()));
    f.render_widget(Paragraph::new(lines).block(block), area);
}

/// The editor form as lines, with a section heading wherever the kind of row
/// changes. Also returns which line the cursor is on, for scrolling.
fn editor_lines(ed: &Editor, focused: bool, file: &str) -> (Vec<Line<'static>>, usize) {
    let section = |row: Row| match row {
        Row::Cond(Slot::All, _) | Row::AddCond(Slot::All) => Some("when all of these hold"),
        Row::Cond(Slot::Any, _) | Row::AddCond(Slot::Any) => Some("and any one of these"),
        Row::Act(_) | Row::AddAct => Some("then"),
        Row::Save => Some(""),
        _ => None,
    };
    let selected = ed.selected();
    let mut lines = Vec::new();
    let mut cursor_line = 0;
    let mut current = None;
    for row in ed.rows() {
        let s = section(row);
        if s.is_some() && s != current {
            lines.push(Line::from(""));
            if let Some(title) = s.filter(|t| !t.is_empty()) {
                lines.push(Line::from(Span::styled(title.to_string(), theme::dim())));
            }
            current = s;
        }
        let indent = if s.is_some_and(|t| !t.is_empty()) {
            "  "
        } else {
            ""
        };
        let mut text = format!("{indent}{}", ed.text(row));
        if row == Row::Save {
            text.push_str(&format!("   writes {file}"));
        }
        let style = if row == selected {
            cursor_line = lines.len();
            theme::selected(focused)
        } else if matches!(
            row,
            Row::AddCond(_) | Row::AddAct | Row::Save | Row::Discard
        ) {
            theme::accent()
        } else {
            theme::normal()
        };
        lines.push(Line::from(Span::styled(text, style)));
    }
    (lines, cursor_line)
}

pub fn editor_height(ed: &Editor) -> u16 {
    editor_lines(ed, true, "").0.len() as u16
}

pub fn editor(f: &mut Frame, area: Rect, ed: &Editor, focused: bool, file: &str) {
    let (lines, cursor) = editor_lines(ed, focused, file);
    let visible = area.height.saturating_sub(2) as usize;
    let scroll = (cursor + 1).saturating_sub(visible);
    let title = match (ed.index, ed.dirty) {
        (None, _) => " new rule ",
        (Some(_), true) => " edit rule (changed) ",
        (Some(_), false) => " edit rule ",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border(focused))
        .title(Span::styled(title, theme::title(true)))
        .title_bottom(Span::styled(
            " j k move · ⏎ change · d remove · esc close ",
            theme::dim(),
        ))
        .padding(ratatui::widgets::Padding::horizontal(1));
    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .scroll((scroll as u16, 0)),
        area,
    );
}

/// The flash form as lines, or while a flash runs, its progress. Also returns
/// the cursor's line, for scrolling.
fn flash_lines(
    app: &App,
    form: &FlashForm,
    focused: bool,
    width: usize,
) -> (Vec<Line<'static>>, usize) {
    if let Some(run) = &app.session.flash {
        let (text, ratio) = run.summary();
        let failed = matches!(run.result, Some((Err(_), _)));
        let mut lines = vec![
            Line::from(vec![
                Span::styled("firmware  ", theme::dim()),
                Span::raw(run.file.clone()),
            ]),
            Line::from(""),
        ];
        let style = if failed {
            theme::error()
        } else {
            theme::normal()
        };
        lines.extend(
            wrap(&text, width)
                .into_iter()
                .map(|l| Line::from(Span::styled(l, style))),
        );
        if let Some(r) = ratio {
            let pct = format!(" {:>3.0}%", r * 100.0);
            let cells = width.saturating_sub(pct.len());
            let filled = ((r.clamp(0.0, 1.0)) * cells as f64).round() as usize;
            lines.push(Line::from(vec![
                Span::styled("█".repeat(filled), theme::accent()),
                Span::styled("░".repeat(cells - filled), theme::dim()),
                Span::raw(pct),
            ]));
        }
        return (lines, 0);
    }
    let selected = form.selected();
    let mut lines = Vec::new();
    let mut cursor = 0;
    for row in FlashForm::rows() {
        if matches!(
            row,
            flash::Row::Timeout(0) | flash::Row::SeedKey | flash::Row::Go
        ) {
            lines.push(Line::from(""));
        }
        let style = if row == selected {
            cursor = lines.len();
            theme::selected(focused)
        } else if matches!(row, flash::Row::Go | flash::Row::Close) {
            theme::accent()
        } else {
            theme::normal()
        };
        lines.push(Line::from(Span::styled(app.flash_row_text(row), style)));
    }
    (lines, cursor)
}

pub fn flash_height(app: &App, width: u16) -> u16 {
    app.flash.as_ref().map_or(0, |form| {
        flash_lines(app, form, true, width.saturating_sub(4) as usize)
            .0
            .len() as u16
    })
}

pub fn flash_form(f: &mut Frame, area: Rect, app: &App, focused: bool) {
    let Some(form) = &app.flash else { return };
    let width = area.width.saturating_sub(4) as usize;
    let (lines, cursor) = flash_lines(app, form, focused, width);
    let visible = area.height.saturating_sub(2) as usize;
    let scroll = (cursor + 1).saturating_sub(visible);
    let (title, hint) = match &app.session.flash {
        None => (" flash (OpenBLT) ", " j k move · ⏎ change · esc close "),
        Some(run) => match (&run.result, run.cancelling) {
            (Some((Ok(()), _)), _) => (" flashed ", " ⏎ or esc back to the form "),
            (Some((Err(_), _)), _) => (" flash failed ", " ⏎ or esc back to the form "),
            (None, true) => (" flashing ", " cancelling… "),
            (None, false) => (" flashing ", " esc cancels "),
        },
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border(focused))
        .title(Span::styled(title, theme::title(true)))
        .title_bottom(Span::styled(hint, theme::dim()))
        .padding(ratatui::widgets::Padding::horizontal(1));
    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .scroll((scroll as u16, 0)),
        area,
    );
}
