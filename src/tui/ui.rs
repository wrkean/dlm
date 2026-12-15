//! Rendering for the TUI. Every function here is pure: no I/O, no terminal
//! access, so app state stays testable without a terminal.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};

use super::App;
use crate::core::types::{Download, Status};

pub fn draw(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(7),
            Constraint::Length(1),
        ])
        .split(frame.area());

    draw_list(frame, app, chunks[0]);
    draw_details(frame, app, chunks[1]);
    draw_footer(frame, app, chunks[2]);
}

fn draw_list(frame: &mut Frame, app: &App, area: Rect) {
    let items: Vec<ListItem> = app
        .downloads
        .iter()
        .map(|download| ListItem::new(row(download)))
        .collect();
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!("Downloads ({})", app.downloads.len())),
        )
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");

    let mut state = ListState::default();
    if !app.downloads.is_empty() {
        state.select(Some(app.selected));
    }
    frame.render_stateful_widget(list, area, &mut state);
}

fn row(download: &Download) -> Line<'static> {
    let progress = match download.total_bytes {
        Some(total) if total > 0 => {
            format!(
                "{:>5.1}%",
                100.0 * download.done_bytes as f64 / total as f64
            )
        }
        Some(_) => "100.0%".to_owned(),
        None => format_bytes(download.done_bytes),
    };
    Line::from(vec![
        Span::styled(
            format!("{} #{:<3}", status_icon(download.status), download.id),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {:<12}", download.status.as_str()),
            Style::default().fg(status_color(download.status)),
        ),
        Span::raw(format!(" {progress:>8}  ")),
        Span::raw(download.name.clone()),
    ])
}

fn status_icon(status: Status) -> &'static str {
    match status {
        Status::Queued => "·",
        Status::Downloading => "↓",
        Status::Paused => "‖",
        Status::Completed => "✓",
        Status::Error => "✗",
    }
}

fn status_color(status: Status) -> Color {
    match status {
        Status::Queued => Color::Gray,
        Status::Downloading => Color::Cyan,
        Status::Paused => Color::Yellow,
        Status::Completed => Color::Green,
        Status::Error => Color::Red,
    }
}

fn draw_details(frame: &mut Frame, app: &App, area: Rect) {
    let block = Block::default().borders(Borders::ALL).title("Details");
    let Some(download) = app.selected_download() else {
        frame.render_widget(
            Paragraph::new("No downloads. Press 'a' to add one.").block(block),
            area,
        );
        return;
    };

    let mut lines = vec![
        Line::from(format!("{} (#{})", download.name, download.id)),
        Line::from(format!("source: {}", download.source)),
        Line::from(format!("dir:    {}", download.dir.display())),
        Line::from(format!(
            "size:   {} / {}",
            format_bytes(download.done_bytes),
            download
                .total_bytes
                .map_or_else(|| "-".to_owned(), format_bytes)
        )),
    ];
    if let Some(error) = &download.error {
        lines.push(Line::from(Span::styled(
            format!("error: {error}"),
            Style::default().fg(Color::Red),
        )));
    }
    frame.render_widget(
        Paragraph::new(lines).block(block).wrap(Wrap { trim: true }),
        area,
    );
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    let hint = "j/k: move  q: quit";
    let right = app.message.clone().or_else(|| {
        app.daemon.as_ref().map(|status| {
            format!(
                "daemon {} · {}/{} active",
                status.pid, status.active_downloads, status.total_downloads
            )
        })
    });
    let line = match right {
        Some(right) => format!("{hint}    {right}"),
        None => hint.to_owned(),
    };
    frame.render_widget(Paragraph::new(line), area);
}

/// Human-readable byte count.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_byte_counts() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }
}
