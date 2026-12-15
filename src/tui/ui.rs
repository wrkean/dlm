//! Rendering for the TUI. Every function here is pure: no I/O, no terminal
//! access, so app state stays testable without a terminal.

use std::path::{Path, PathBuf};

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};

use super::{App, Mode};
use crate::core::types::{Download, Status};

pub fn draw(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(if app.show_details { 7 } else { 0 }),
            Constraint::Length(1),
        ])
        .split(frame.area());

    draw_list(frame, app, chunks[0]);
    if app.show_details {
        draw_details(frame, app, chunks[1]);
    }
    draw_footer(frame, app, chunks[2]);

    match &app.mode {
        Mode::Help => draw_help(frame, frame.area()),
        Mode::ConfirmPaste(content) => draw_paste_confirm(frame, content, frame.area()),
        Mode::ConfirmHook(source) => draw_hook_confirm(frame, source, frame.area()),
        Mode::HookPicker {
            entries, selected, ..
        } => draw_hook_picker(frame, entries, *selected, frame.area()),
        Mode::NameHook { name, .. } => draw_name_hook(frame, name, frame.area()),
        Mode::SaveHookPrompt { script, .. } => draw_save_hook(frame, script, frame.area()),
        Mode::NameNewHook { name, .. } => draw_name_hook(frame, name, frame.area()),
        _ => {}
    }
}

fn draw_list(frame: &mut Frame, app: &App, area: Rect) {
    let visible = app.visible();
    let items: Vec<ListItem> = visible
        .iter()
        .map(|download| ListItem::new(row(download, app.speed(download.id))))
        .collect();
    let title = match &app.filter {
        Some(filter) => format!("Downloads ({}) [filter: {filter}]", app.downloads.len()),
        None => format!("Downloads ({})", app.downloads.len()),
    };
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");

    let mut state = ListState::default();
    if !visible.is_empty() {
        state.select(Some(app.selected));
    }
    frame.render_stateful_widget(list, area, &mut state);
}

fn row(download: &Download, speed: Option<f64>) -> Line<'static> {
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
    let speed = speed.map_or_else(|| "-".to_owned(), format_rate);
    Line::from(vec![
        Span::styled(
            format!("{} #{:<3}", status_icon(download.status), download.id),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {:<12}", download.status.as_str()),
            Style::default().fg(status_color(download.status)),
        ),
        Span::raw(format!(" {progress:>8} {speed:>11}  ")),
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
    if let Some(speed) = app.speed(download.id) {
        lines.push(Line::from(format!("speed:  {}", format_rate(speed))));
    }
    frame.render_widget(
        Paragraph::new(lines).block(block).wrap(Wrap { trim: true }),
        area,
    );
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    frame.render_widget(Paragraph::new(footer_text(app)), area);
}

fn footer_text(app: &App) -> String {
    let hints = match &app.mode {
        Mode::Normal => {
            "a add · p pause/resume · d delete · h hook · J/K, g/G reorder · / filter · ? help · q quit"
                .to_owned()
        }
        Mode::Add(buffer) => format!("add: {buffer}_    Enter: add · Esc: cancel"),
        Mode::Filter(buffer) => format!("filter: {buffer}_    Enter: apply · Esc: clear"),
        Mode::ConfirmPaste(_) => {
            "add clipboard content to the queue?  Enter/y: add · n/Esc: cancel".to_owned()
        }
        Mode::ConfirmHook(_) => {
            "attach a completion hook?  y: edit script · l: saved hooks · n/Esc: download without"
                .to_owned()
        }
        Mode::HookPicker { .. } => {
            "j/k: choose · Enter: use hook · n: new saved hook · Esc: back".to_owned()
        }
        Mode::NameHook { name, .. } => {
            format!("save hook as: {name}_    Enter: save · Esc: cancel")
        }
        Mode::SaveHookPrompt { .. } => {
            "save this hook for reuse?  y: name it · n/Esc: use once".to_owned()
        }
        Mode::NameNewHook { name, .. } => {
            format!("save hook as: {name}_    Enter: save · Esc: back")
        }
        Mode::ConfirmDelete => {
            "delete selected? y: remove from queue · x: remove and delete files · n/Esc: cancel"
                .to_owned()
        }
        Mode::Help => "any key: close help".to_owned(),
    };
    match (&app.message, &app.daemon) {
        (Some(message), _) => format!("{hints}    {message}"),
        (None, Some(status)) => format!("{hints}    daemon {}", status.pid),
        _ => hints,
    }
}

fn draw_paste_confirm(frame: &mut Frame, content: &str, area: Rect) {
    let popup = centered(area, 70, 8);
    frame.render_widget(Clear, popup);
    let width = popup.width.saturating_sub(2) as usize;
    let paragraph = Paragraph::new(ellipsize(content, width))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title("Add to queue?"),
        )
        .wrap(Wrap { trim: true });
    frame.render_widget(paragraph, popup);
}

fn draw_hook_confirm(frame: &mut Frame, source: &str, area: Rect) {
    let popup = centered(area, 70, 8);
    frame.render_widget(Clear, popup);
    let width = popup.width.saturating_sub(2) as usize;
    let text = format!(
        "{}\n\nAttach a completion hook?\n\ny: new script   l: load saved hook   n / Esc: download without",
        ellipsize(source, width)
    );
    let paragraph = Paragraph::new(text)
        .block(Block::default().borders(Borders::ALL).title("Add hook"))
        .wrap(Wrap { trim: true });
    frame.render_widget(paragraph, popup);
}

fn draw_hook_picker(frame: &mut Frame, entries: &[PathBuf], selected: usize, area: Rect) {
    let popup = centered(area, 70, 14);
    frame.render_widget(Clear, popup);
    let items: Vec<ListItem> = if entries.is_empty() {
        vec![ListItem::new(
            "No saved hooks yet. Press 'n' to create one.",
        )]
    } else {
        entries
            .iter()
            .map(|path| {
                ListItem::new(
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string()),
                )
            })
            .collect()
    };
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title("Saved hooks"))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
    let mut state = ListState::default();
    if !entries.is_empty() {
        state.select(Some(selected));
    }
    frame.render_stateful_widget(list, popup, &mut state);
}

fn draw_save_hook(frame: &mut Frame, script: &Path, area: Rect) {
    let popup = centered(area, 70, 8);
    frame.render_widget(Clear, popup);
    let width = popup.width.saturating_sub(2) as usize;
    let text = format!(
        "{}\n\nSave this hook for reuse?\n\ny: name it   n / Esc: use once",
        ellipsize(&script.display().to_string(), width)
    );
    let paragraph = Paragraph::new(text)
        .block(Block::default().borders(Borders::ALL).title("Hook written"))
        .wrap(Wrap { trim: true });
    frame.render_widget(paragraph, popup);
}

fn draw_name_hook(frame: &mut Frame, name: &str, area: Rect) {
    let popup = centered(area, 60, 5);
    frame.render_widget(Clear, popup);
    let paragraph = Paragraph::new(format!("{name}_"))
        .block(Block::default().borders(Borders::ALL).title("Save hook as"))
        .wrap(Wrap { trim: true });
    frame.render_widget(paragraph, popup);
}

fn draw_help(frame: &mut Frame, area: Rect) {
    let popup = centered(area, 46, 12);
    frame.render_widget(Clear, popup);
    let lines = [
        "a       add a download",
        "p       pause / resume",
        "d       delete (confirm)",
        "h       edit completion hook",
        "J / K   move down / up",
        "g / G   move to top / bottom",
        "j / k   select next / previous",
        "Enter   toggle details",
        "Ctrl-V  add from clipboard",
        "/       filter",
        "?       close help",
        "q       quit",
    ];
    let paragraph = Paragraph::new(lines.join("\n"))
        .block(Block::default().borders(Borders::ALL).title("Keys"))
        .wrap(Wrap { trim: true });
    frame.render_widget(paragraph, popup);
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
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

/// Shorten `text` to at most `max` characters, adding an ellipsis.
fn ellipsize(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut shortened: String = text.chars().take(max - 1).collect();
    shortened.push('…');
    shortened
}

/// Human-readable transfer rate.
pub fn format_rate(bytes_per_second: f64) -> String {
    if !bytes_per_second.is_finite() || bytes_per_second <= 0.0 {
        return "-".to_owned();
    }
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes_per_second;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0} B/s")
    } else {
        format!("{value:.1} {}/s", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ellipsizes_long_text_by_characters() {
        assert_eq!(ellipsize("short", 10), "short");
        assert_eq!(ellipsize("exactly-10", 10), "exactly-10");
        assert_eq!(ellipsize("this is too long", 10), "this is t…");
        assert_eq!(ellipsize("ünïcode är också tecken", 8), "ünïcode…");
        assert_eq!(ellipsize("anything", 0), "");
    }

    #[test]
    fn formats_transfer_rates() {
        assert_eq!(format_rate(0.0), "-");
        assert_eq!(format_rate(-1.0), "-");
        assert_eq!(format_rate(512.0), "512 B/s");
        assert_eq!(format_rate(1024.0), "1.0 KiB/s");
        assert_eq!(format_rate(1.5 * 1024.0 * 1024.0), "1.5 MiB/s");
    }

    #[test]
    fn formats_byte_counts() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }

    #[test]
    fn centers_without_overflowing_small_areas() {
        let area = Rect::new(0, 0, 20, 5);
        let popup = centered(area, 46, 12);
        assert_eq!(popup.width, 20);
        assert_eq!(popup.height, 5);
        assert_eq!(popup.x, 0);
        assert_eq!(popup.y, 0);
    }
}
