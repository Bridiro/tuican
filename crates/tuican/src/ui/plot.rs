//! The plot under the receive table. One chart per unit, stacked, so signals in
//! volts and in degrees each keep a real y axis instead of sharing a
//! meaningless one.

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::symbols::Marker;
use ratatui::text::Span;
use ratatui::widgets::{Axis, Block, Borders, Chart, Dataset, GraphType, Paragraph};

use crate::app::App;
use crate::ui::theme;
use toucanet::plot::Series;

/// Colour by position in the plot, so a series keeps its colour when others
/// are added after it.
const PALETTE: &[Color] = &[
    Color::Cyan,
    Color::Yellow,
    Color::Magenta,
    Color::Green,
    Color::LightRed,
    Color::LightBlue,
    Color::White,
    Color::LightGreen,
];

pub fn draw(f: &mut Frame, area: Rect, app: &App) {
    let window = app.session.plot.window().as_secs_f64();
    let title = format!(
        " plot  last {}s · + - zoom · P add/remove · F9 hide ",
        window as u64
    );
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(theme::border(false))
        .title(Span::styled(title, theme::title(false)));
    let inner = block.inner(area);
    f.render_widget(block, area);

    if app.session.plot.series.is_empty() {
        f.render_widget(
            Paragraph::new(
                "  nothing plotted: P on a signal, or on a message or receive row to pick some",
            )
            .style(theme::dim()),
            inner,
        );
        return;
    }

    // Group by unit, keeping the order series were added in.
    let mut groups: Vec<(&str, Vec<(usize, &Series)>)> = Vec::new();
    for (i, s) in app.session.plot.series.iter().enumerate() {
        match groups.iter_mut().find(|(u, _)| *u == s.unit) {
            Some((_, list)) => list.push((i, s)),
            None => groups.push((s.unit.as_str(), vec![(i, s)])),
        }
    }
    let rows = Layout::vertical(vec![Constraint::Fill(1); groups.len()]).split(inner);
    let now = Instant::now();
    let last = groups.len() - 1;
    for (g, (unit, list)) in groups.into_iter().enumerate() {
        chart(f, rows[g], unit, &list, now, window, g == last);
    }
}

fn chart(
    f: &mut Frame,
    area: Rect,
    unit: &str,
    series: &[(usize, &Series)],
    now: Instant,
    window: f64,
    x_labels: bool,
) {
    // x is seconds before now, so the newest sample sits at the right edge.
    let points: Vec<Vec<(f64, f64)>> = series
        .iter()
        .map(|(_, s)| {
            s.points
                .iter()
                .map(|(t, v)| (-now.duration_since(*t).as_secs_f64(), *v))
                .filter(|(x, _)| *x >= -window)
                .collect()
        })
        .collect();

    let (mut lo, mut hi) = points
        .iter()
        .flatten()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), (_, y)| {
            (lo.min(*y), hi.max(*y))
        });
    if !lo.is_finite() {
        (lo, hi) = (0.0, 1.0);
    }
    // A flat line still needs a band to sit in.
    let pad = ((hi - lo) * 0.05).max(if hi == lo { 1.0 } else { 0.0 });
    let (lo, hi) = (lo - pad, hi + pad);

    let datasets = series
        .iter()
        .zip(&points)
        .map(|((i, s), data)| {
            Dataset::default()
                .name(format!("{}.{}", s.message, s.signal))
                .marker(Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::default().fg(PALETTE[i % PALETTE.len()]))
                .data(data)
        })
        .collect();

    let x_axis = Axis::default().bounds([-window, 0.0]).style(theme::dim());
    let x_axis = if x_labels {
        x_axis.labels([
            format!("-{}s", window as u64),
            format!("-{}s", crate::app::trim(window / 2.0)),
            "now".to_string(),
        ])
    } else {
        x_axis
    };
    let y_title = if unit.is_empty() { "(no unit)" } else { unit };
    let y_axis = Axis::default()
        .title(Span::styled(y_title.to_string(), theme::dim()))
        .bounds([lo, hi])
        .style(theme::dim())
        .labels([fmt(lo), fmt((lo + hi) / 2.0), fmt(hi)]);

    f.render_widget(
        Chart::new(datasets)
            .x_axis(x_axis)
            .y_axis(y_axis)
            // Always show which line is which, as long as it fits at all.
            .hidden_legend_constraints((Constraint::Percentage(60), Constraint::Percentage(90))),
        area,
    );
}

/// Axis labels: few digits, so they never crowd out the plot.
fn fmt(v: f64) -> String {
    let a = v.abs();
    if a >= 1000.0 || a == 0.0 {
        format!("{v:.0}")
    } else if a >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}
