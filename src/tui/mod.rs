//! Terminal user interface: state, key mapping, and the event loop.

use std::time::Duration;

use anyhow::Context;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::config::RuntimePaths;
use crate::core::types::Download;
use crate::ipc::{self, DaemonStatus, Request, Response};

pub mod ui;

/// What a key press asks the app to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    SelectNext,
    SelectPrevious,
    SelectFirst,
    SelectLast,
}

/// Translate a key event into an action. Pure, so the keymap is unit-tested.
pub fn action_for(key: KeyEvent) -> Option<Action> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => Some(Action::Quit),
        KeyCode::Char('j') | KeyCode::Down => Some(Action::SelectNext),
        KeyCode::Char('k') | KeyCode::Up => Some(Action::SelectPrevious),
        KeyCode::Home => Some(Action::SelectFirst),
        KeyCode::End => Some(Action::SelectLast),
        _ => None,
    }
}

/// UI state. Mutations go through methods so behavior is testable without a
/// terminal.
#[derive(Debug)]
pub struct App {
    pub downloads: Vec<Download>,
    pub selected: usize,
    pub daemon: Option<DaemonStatus>,
    pub should_quit: bool,
    pub message: Option<String>,
}

impl App {
    pub fn new() -> Self {
        Self {
            downloads: Vec::new(),
            selected: 0,
            daemon: None,
            should_quit: false,
            message: None,
        }
    }

    pub fn apply(&mut self, action: Action) {
        match action {
            Action::Quit => self.should_quit = true,
            Action::SelectNext => self.select(1),
            Action::SelectPrevious => self.select(-1),
            Action::SelectFirst => self.selected = 0,
            Action::SelectLast => self.selected = self.downloads.len().saturating_sub(1),
        }
    }

    fn select(&mut self, delta: isize) {
        if self.downloads.is_empty() {
            self.selected = 0;
            return;
        }
        let last = self.downloads.len() - 1;
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }

    /// Replace the queue snapshot, keeping the selection in bounds.
    pub fn set_downloads(&mut self, downloads: Vec<Download>) {
        self.downloads = downloads;
        if self.selected >= self.downloads.len() {
            self.selected = self.downloads.len().saturating_sub(1);
        }
    }

    pub fn selected_download(&self) -> Option<&Download> {
        self.downloads.get(self.selected)
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

/// Run the interactive UI until the user quits.
pub async fn run(paths: RuntimePaths) -> anyhow::Result<()> {
    let mut app = App::new();
    refresh(&mut app, &paths).await;

    enable_raw_mode().context("enable raw mode")?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, crossterm::cursor::Hide)
        .context("enter alternate screen")?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout)).context("create terminal")?;

    let result = event_loop(&mut terminal, &mut app, &paths).await;

    disable_raw_mode().context("disable raw mode")?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        crossterm::cursor::Show
    )
    .context("leave alternate screen")?;
    result
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    paths: &RuntimePaths,
) -> anyhow::Result<()> {
    // Blocking terminal reads on a thread; the async loop consumes events.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        while let Ok(event) = crossterm::event::read() {
            if tx.send(event).is_err() {
                break;
            }
        }
    });

    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        terminal.draw(|frame| ui::draw(frame, app))?;

        tokio::select! {
            event = rx.recv() => match event {
                Some(Event::Key(key)) => {
                    if let Some(action) = action_for(key) {
                        app.apply(action);
                    }
                }
                Some(_) => {}
                None => app.should_quit = true,
            },
            _ = ticker.tick() => refresh(app, paths).await,
            result = tokio::signal::ctrl_c() => {
                result?;
                app.should_quit = true;
            }
        }

        if app.should_quit {
            return Ok(());
        }
    }
}

async fn refresh(app: &mut App, paths: &RuntimePaths) {
    match ipc::call(&paths.socket, &Request::List).await {
        Ok(Response::List { downloads }) => {
            app.set_downloads(downloads);
            app.message = None;
        }
        Ok(Response::Error { message }) => app.message = Some(message),
        Ok(_) => {}
        Err(error) => app.message = Some(error.to_string()),
    }
    if let Ok(Response::Status { status }) = ipc::call(&paths.socket, &Request::Status).await {
        app.daemon = Some(status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::{DownloadKind, Status};
    use std::path::PathBuf;

    fn download(id: i64) -> Download {
        Download {
            id,
            kind: DownloadKind::Http,
            source: format!("http://example.com/{id}"),
            name: format!("file-{id}"),
            dir: PathBuf::from("/tmp"),
            status: Status::Queued,
            queue_pos: id,
            total_bytes: Some(100),
            done_bytes: 0,
            error: None,
            created_at: "now".to_owned(),
            updated_at: "now".to_owned(),
        }
    }

    #[test]
    fn maps_keys_to_actions() {
        let key = |code| KeyEvent::new(code, crossterm::event::KeyModifiers::NONE);
        assert_eq!(action_for(key(KeyCode::Char('q'))), Some(Action::Quit));
        assert_eq!(action_for(key(KeyCode::Esc)), Some(Action::Quit));
        assert_eq!(
            action_for(key(KeyCode::Char('j'))),
            Some(Action::SelectNext)
        );
        assert_eq!(action_for(key(KeyCode::Down)), Some(Action::SelectNext));
        assert_eq!(
            action_for(key(KeyCode::Char('k'))),
            Some(Action::SelectPrevious)
        );
        assert_eq!(action_for(key(KeyCode::Home)), Some(Action::SelectFirst));
        assert_eq!(action_for(key(KeyCode::End)), Some(Action::SelectLast));
        assert_eq!(action_for(key(KeyCode::Char('z'))), None);
    }

    #[test]
    fn ignores_key_releases() {
        let mut key = KeyEvent::new(KeyCode::Char('q'), crossterm::event::KeyModifiers::NONE);
        key.kind = KeyEventKind::Release;
        assert_eq!(action_for(key), None);
    }

    #[test]
    fn selection_stays_in_bounds() {
        let mut app = App::new();
        app.set_downloads(vec![download(1), download(2), download(3)]);

        app.apply(Action::SelectPrevious);
        assert_eq!(app.selected, 0);
        for _ in 0..10 {
            app.apply(Action::SelectNext);
        }
        assert_eq!(app.selected, 2);
        app.apply(Action::SelectFirst);
        assert_eq!(app.selected, 0);
        app.apply(Action::SelectLast);
        assert_eq!(app.selected, 2);
    }

    #[test]
    fn shrinking_the_queue_clamps_the_selection() {
        let mut app = App::new();
        app.set_downloads(vec![download(1), download(2), download(3)]);
        app.apply(Action::SelectLast);
        app.set_downloads(vec![download(1)]);
        assert_eq!(app.selected, 0);
        app.set_downloads(Vec::new());
        assert_eq!(app.selected, 0);
        assert!(app.selected_download().is_none());
    }

    #[test]
    fn quitting_sets_the_flag() {
        let mut app = App::new();
        app.apply(Action::Quit);
        assert!(app.should_quit);
    }
}
