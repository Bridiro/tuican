//! Drawing. A pure function of `&App` and the terminal's current size: nothing
//! here mutates state except the scroll offsets, which depend on the height we
//! were actually given this frame.

pub mod input;
pub mod layout;
pub mod mouse;
pub mod panes;
pub mod plot;
pub mod theme;

use ratatui::Frame;
use ratatui::widgets::{Clear, Paragraph};

use crate::app::{App, Mode};

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();

    if area.width < layout::MIN_WIDTH || area.height < layout::MIN_HEIGHT {
        let msg = format!(
            "terminal too small\nneed {}x{}, have {}x{}",
            layout::MIN_WIDTH,
            layout::MIN_HEIGHT,
            area.width,
            area.height
        );
        f.render_widget(Paragraph::new(msg).centered(), area);
        return;
    }

    // The panels borrow their rows from the receive table; with both closed the
    // band is the one-line summary strip instead.
    let stacked = app.show_cyclic_panel && app.show_rules_panel && area.width < 120;
    let wanted = |open: bool, rows: usize| if open { layout::panel_height(rows) } else { 0 };
    let cyclic_rows = wanted(app.show_cyclic_panel, app.session.cyclic.len());
    let rules_rows = wanted(app.show_rules_panel, app.session.rules.rules.len());
    let band_height = match (app.show_cyclic_panel, app.show_rules_panel) {
        (false, false) => 1,
        _ if stacked => (cyclic_rows + rules_rows).min(12),
        _ => cyclic_rows.max(rules_rows),
    };
    let mut frames = layout::split(area, band_height);
    // The plot borrows the lower part of the receive area, which is the pane
    // that absorbs spare height anyway.
    let plot_area = if app.session.plot.show {
        let parts = ratatui::layout::Layout::vertical([
            ratatui::layout::Constraint::Percentage(40),
            ratatui::layout::Constraint::Min(6),
        ])
        .split(frames.rx);
        frames.rx = parts[0];
        Some(parts[1])
    } else {
        None
    };
    let (cyclic_area, rules_area) =
        layout::split_band(frames.band, app.show_cyclic_panel, app.show_rules_panel);
    let visible_count = app.visible_messages().len();
    let rx_count = app.visible_rx().len();
    let cyclic_count = app.session.cyclic.len();
    let rules_count = app.session.rules.rules.len();
    app.layout = layout::LayoutMap {
        messages: frames.messages,
        signals: frames.signals,
        rx: frames.rx,
        cyclic: cyclic_area,
        rules: rules_area,
    };

    // Reconcile the scroll offsets against the height this frame actually has.
    // Doing it here rather than on resize is why there is no resize handler.
    let signal_count = app.current_message().map_or(0, |m| m.signals.len());
    for (scroll, cursor, rows, total) in [
        (
            &mut app.msg_scroll,
            app.msg_index,
            frames.messages.height.saturating_sub(1) as usize,
            visible_count,
        ),
        (
            &mut app.sig_scroll,
            app.sig_index,
            frames.signals.height.saturating_sub(1) as usize,
            signal_count,
        ),
        (
            &mut app.rx_scroll,
            app.rx_index,
            frames.rx.height.saturating_sub(2) as usize,
            rx_count,
        ),
        (
            &mut app.cyclic_scroll,
            app.cyclic_index,
            cyclic_area.height.saturating_sub(2) as usize,
            cyclic_count,
        ),
        (
            &mut app.rules_scroll,
            app.rules_index,
            rules_area.height.saturating_sub(2) as usize,
            rules_count,
        ),
    ] {
        scroll.offset = if scroll.follow {
            layout::scroll_to_show(scroll.offset, cursor, rows, total)
        } else {
            // Detached by the wheel: leave it where the user put it, but never
            // past the end of a list that has since shrunk.
            scroll.offset.min(total.saturating_sub(rows))
        };
    }

    panes::header(f, frames.header, app);
    panes::messages(f, frames.messages, app);
    panes::signals(f, frames.signals, app);
    panes::rx(f, frames.rx, app);
    if let Some(rect) = plot_area {
        plot::draw(f, rect, app);
    }
    if app.show_cyclic_panel {
        panes::cyclic_panel(f, cyclic_area, app);
    }
    if app.show_rules_panel {
        panes::rules_panel(f, rules_area, app);
    }
    if !app.show_cyclic_panel && !app.show_rules_panel {
        panes::cyclic_strip(f, frames.band, app);
    }
    panes::status(f, frames.status, app);
    panes::hints(f, frames.hints, app);

    // Drawn under whatever picker or prompt it opened, so the form stays in
    // view while a field is being chosen.
    if let Some(ed) = &app.editor {
        let w = area.width.saturating_sub(8).clamp(40, 90);
        let h = (panes::editor_height(ed) + 2).min(area.height.saturating_sub(2));
        let rect = layout::centred(area, w, h);
        f.render_widget(Clear, rect);
        let file = app.session.rules.path.as_ref().map_or_else(
            || crate::rules::load::DEFAULT_NAME.to_string(),
            |_| app.session.rules.label(),
        );
        panes::editor(f, rect, ed, matches!(app.mode, Mode::Editor), &file);
    }

    if app.flash.is_some() {
        let w = area.width.saturating_sub(8).clamp(40, 90);
        let h = (panes::flash_height(app, w) + 2).min(area.height.saturating_sub(2));
        let rect = layout::centred(area, w, h);
        f.render_widget(Clear, rect);
        panes::flash_form(f, rect, app, matches!(app.mode, Mode::Flash));
    }

    match &app.mode {
        Mode::Editor | Mode::Flash => {}
        Mode::Prompt(p) => panes::prompt(f, frames.status, p),
        Mode::Picker(p) => {
            let rect = layout::centred(area, 72, p.rows.len().max(1) as u16 + 2);
            f.render_widget(Clear, rect);
            panes::picker(f, rect, p);
        }
        Mode::Detail(detail) => {
            // Wide, because the overlay exists precisely because a line did not
            // fit, but only as tall as the content actually needs.
            let w = area.width.saturating_sub(8).clamp(20, 96);
            let wanted = panes::detail_lines(detail, w.saturating_sub(4) as usize).len() as u16;
            let h = (wanted + 2).clamp(5, area.height.saturating_sub(2));
            let rect = layout::centred(area, w, h);
            f.render_widget(Clear, rect);
            if let Mode::Detail(detail) = &mut app.mode {
                panes::detail(f, rect, detail);
            }
        }
        Mode::Help => {
            let (w, h) = panes::help_size();
            let rect = layout::centred(area, w, h);
            f.render_widget(Clear, rect);
            panes::help(f, rect);
        }
        Mode::Normal => {}
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::app::action::{Action, Pane};
    use crate::config::Config;
    use crate::transport::{Frame, Payload};

    fn screen(app: &mut App) -> String {
        let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    + "\n"
            })
            .collect()
    }

    /// The new views draw from real state without panicking, and show what
    /// they are for.
    #[test]
    fn plot_editor_and_search_render() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut app = App::new(tx, Config::default());
        app.load_dbc(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/demo.dbc"
        )));
        let status = app
            .session
            .db
            .messages
            .iter()
            .find(|m| m.name == "MotorStatus")
            .unwrap();
        let (id, sigs) = (status.id, status.signals.clone());
        let now = Instant::now();
        for i in 0..50u8 {
            let at = now - Duration::from_millis(100 * (50 - i as u64));
            let frame = Frame::new(id, Payload::new(&[i, i / 2, 0, 0, 0, 0, 0, 0]));
            app.on_bus_event(crate::bus::event::Event::Rx(frame, at));
            if i == 0 {
                for s in &sigs[..2] {
                    app.session.plot.toggle("MotorStatus", &s.name, &s.unit);
                }
                app.session.plot.show = true;
            }
        }
        let text = screen(&mut app);
        assert!(text.contains("plot  last"), "plot missing");
        assert!(text.contains("MotorStatus."), "legend missing");

        app.pane = Pane::Rx;
        app.update(Action::BeginFilter);
        for c in "motor".chars() {
            app.update(Action::PromptChar(c));
        }
        app.update(Action::PromptSubmit);
        let text = screen(&mut app);
        assert!(text.contains("/motor"), "search not shown");

        app.update(Action::NewRule);
        let text = screen(&mut app);
        assert!(text.contains("new rule") && text.contains("+ add a condition"));
    }

    /// The flash form shows its fields, takes a typed id where the DBC has
    /// none, and turns into a progress panel that follows the bus.
    #[test]
    fn flash_form_and_progress_render() {
        use crate::bus::command::Command;
        use crate::bus::event::Event;
        use crate::flash::{Phase, Progress};

        let dir = std::env::temp_dir().join(format!("tuican-flashui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fw = dir.join("app.srec");
        std::fs::write(&fw, "S107000001020304EE\n").unwrap();

        let (tx, rx) = crossbeam_channel::unbounded();
        let mut app = App::new(tx, Config::default());
        app.load_dbc(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/demo.dbc"
        )));
        app.config.flash.firmware = Some(fw.clone());
        app.update(Action::Flash);
        let text = screen(&mut app);
        assert!(text.contains("flash (OpenBLT)"), "form missing");
        assert!(text.contains("app.srec  (1 segment, 0.0 KiB)"), "{text}");
        assert!(text.contains("request id    0x667"));

        // Request id: nothing in the DBC matches, so the typed id is taken.
        app.update(Action::Move(1));
        app.update(Action::PickerAccept);
        for c in "18DA00F1".chars() {
            app.update(Action::PromptChar(c));
        }
        assert!(screen(&mut app).contains("⏎ uses 18DA00F1"));
        app.update(Action::PickerAccept);
        assert!(screen(&mut app).contains("request id    0x18DA00F1"));

        app.session.link = crate::app::Link::Up;
        app.update(Action::End);
        app.update(Action::Move(-1));
        app.update(Action::PickerAccept);
        let sent = rx.try_iter().any(|c| {
            matches!(c, Command::Flash { options, .. } if crate::canid::raw(options.tx_id) == 0x18DA_00F1)
        });
        assert!(sent, "flash not started with the chosen id");

        app.on_bus_event(Event::Flash(Progress {
            phase: Phase::Programming,
            done: 2,
            total: 4,
        }));
        let text = screen(&mut app);
        assert!(
            text.contains("programming") && text.contains("50%"),
            "{text}"
        );
        app.on_bus_event(Event::FlashDone(Ok(())));
        let text = screen(&mut app);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            text.contains("flashed") && text.contains("done in"),
            "{text}"
        );
    }

    /// Adding a server: from the interface picker to a prompt that says what is
    /// wrong with an address, and never stores a bad one.
    #[test]
    fn a_server_is_added_from_the_interface_picker() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut app = App::new(tx, Config::default());
        app.update(Action::OpenInterfacePicker);
        let Mode::Picker(p) = &app.mode else {
            panic!("no picker");
        };
        let row = p.rows.iter().position(|r| r.label == "add a server…");
        let down = row.expect("offered") - p.index;
        app.update(Action::PickerMove(down as i32));
        app.update(Action::PickerAccept);
        for c in format!("telecan://{}@pi", "a".repeat(200)).chars() {
            app.update(Action::PromptChar(c));
        }
        assert!(
            screen(&mut app).contains("aaa@pi"),
            "the end is not in view"
        );
        app.update(Action::PromptSubmit);
        assert!(screen(&mut app).contains("a telecan key is 64 hex digits"));
    }
}
