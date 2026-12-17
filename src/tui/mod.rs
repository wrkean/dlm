//! Terminal user interface: state, key mapping, and the event loop.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;
use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::config::{Config, RuntimePaths};
use crate::core::types::{Download, Move, Status};
use crate::ipc::{self, DaemonStatus, Request, Response};

use self::keymap::{Action, Keymap};
use self::theme::Theme;

pub mod keymap;
pub mod theme;
pub mod ui;

/// What the UI is currently doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Normal,
    /// Typing a URL or magnet for a new download.
    Add(String),
    /// Typing a queue filter.
    Filter(String),
    /// Confirming clipboard content before adding it.
    ConfirmPaste(String),
    /// Asking whether to attach a completion hook to a new download.
    ConfirmHook(String),
    /// Choosing an existing hook script from disk.
    HookPicker {
        source: String,
        entries: Vec<PathBuf>,
        selected: usize,
    },
    /// Naming a hook before saving it for reuse.
    NameHook {
        source: String,
        name: String,
    },
    /// Offering to save a freshly written hook.
    SaveHookPrompt {
        source: String,
        script: PathBuf,
    },
    /// Naming a freshly written hook.
    NameNewHook {
        source: String,
        script: PathBuf,
        name: String,
    },
    /// Waiting for y/x/n on a delete.
    ConfirmDelete,
    /// Help overlay is open.
    Help,
    /// Read-only viewer for a download's log.
    LogView {
        path: PathBuf,
        lines: Vec<String>,
        scroll: usize,
    },
}

/// A side effect the UI asks the event loop to perform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Add {
        source: String,
        hook: Option<String>,
    },
    /// Open the editor for a new download's hook before adding it.
    EditNewHook {
        source: String,
    },
    /// List saved hook scripts for a new download.
    OpenHookPicker {
        source: String,
    },
    /// Create a named, reusable hook in the saved-hooks directory.
    EditSavedHook {
        source: String,
        name: String,
    },
    /// Save a written hook under a name, then add the download.
    SaveHookAndAdd {
        source: String,
        script: PathBuf,
        name: String,
    },
    /// Read the clipboard and show a confirmation popup.
    ReadClipboard,
    Pause {
        id: Option<i64>,
    },
    Resume {
        id: Option<i64>,
    },
    Move {
        id: i64,
        direction: Move,
    },
    Remove {
        id: i64,
        delete_files: bool,
    },
    /// Open the download's completion script in `$EDITOR`.
    EditHook {
        id: i64,
    },
    /// Show the download's log in a read-only viewer.
    ViewLog {
        id: i64,
    },
}

/// UI state. Mutations go through methods so behavior is testable without a
/// terminal.
#[derive(Debug)]
pub struct App {
    pub downloads: Vec<Download>,
    /// Index into the filtered view.
    pub selected: usize,
    pub daemon: Option<DaemonStatus>,
    pub should_quit: bool,
    pub message: Option<String>,
    pub mode: Mode,
    pub filter: Option<String>,
    /// Whether the details pane is expanded.
    pub show_details: bool,
    /// Resolved colors.
    pub theme: Theme,
    /// Normal-mode key bindings.
    pub keymap: Keymap,
    /// Smoothed per-download transfer speed, in bytes/second.
    speeds: HashMap<i64, SpeedSample>,
    /// Item to keep selected across a refresh (after a reorder).
    follow: Option<i64>,
}

impl App {
    pub fn new() -> Self {
        Self {
            downloads: Vec::new(),
            selected: 0,
            daemon: None,
            should_quit: false,
            message: None,
            mode: Mode::Normal,
            filter: None,
            show_details: true,
            theme: Theme::default(),
            keymap: Keymap::default(),
            speeds: HashMap::new(),
            follow: None,
        }
    }

    /// Downloads matching the current filter, in queue order.
    pub fn visible(&self) -> Vec<&Download> {
        match &self.filter {
            Some(filter) => {
                let needle = filter.to_lowercase();
                self.downloads
                    .iter()
                    .filter(|download| {
                        download.name.to_lowercase().contains(&needle)
                            || download.source.to_lowercase().contains(&needle)
                    })
                    .collect()
            }
            None => self.downloads.iter().collect(),
        }
    }

    pub fn selected_download(&self) -> Option<&Download> {
        self.visible().get(self.selected).copied()
    }

    /// Replace the queue snapshot, keeping the selection in bounds and
    /// following a just-moved download.
    pub fn set_downloads(&mut self, downloads: Vec<Download>) {
        self.downloads = downloads;
        if let Some(follow) = self.follow.take() {
            let position = self
                .visible()
                .iter()
                .position(|download| download.id == follow);
            if let Some(position) = position {
                self.selected = position;
            }
        }
        self.clamp_selection();
    }

    /// Apply a polled daemon snapshot.
    pub fn apply_snapshot(&mut self, snapshot: Snapshot) {
        self.set_downloads(snapshot.downloads);
        self.daemon = snapshot.daemon;
        self.message = None;
        self.update_speeds(Instant::now());
    }

    /// Current smoothed speed for a download, in bytes/second.
    pub fn speed(&self, id: i64) -> Option<f64> {
        self.speeds
            .get(&id)
            .map(|sample| sample.ema)
            .filter(|speed| *speed > 0.0)
    }

    /// Recompute speeds from the byte deltas since the previous snapshot.
    pub fn update_speeds(&mut self, now: Instant) {
        let downloading: Vec<(i64, u64)> = self
            .downloads
            .iter()
            .filter(|download| download.status == Status::Downloading)
            .map(|download| (download.id, download.done_bytes))
            .collect();
        let active: HashSet<i64> = downloading.iter().map(|(id, _)| *id).collect();
        // Paused/finished downloads lose their sample so resume starts fresh.
        self.speeds.retain(|id, _| active.contains(id));

        for (id, done) in downloading {
            match self.speeds.get_mut(&id) {
                Some(sample) => {
                    let elapsed = now.saturating_duration_since(sample.at).as_secs_f64();
                    if elapsed <= 0.0 {
                        continue;
                    }
                    let instant = done.saturating_sub(sample.bytes) as f64 / elapsed;
                    sample.ema = if sample.ema == 0.0 {
                        instant
                    } else {
                        // Exponentially smoothed: stable enough to read.
                        sample.ema * 0.7 + instant * 0.3
                    };
                    sample.bytes = done;
                    sample.at = now;
                }
                None => {
                    self.speeds.insert(
                        id,
                        SpeedSample {
                            bytes: done,
                            at: now,
                            ema: 0.0,
                        },
                    );
                }
            }
        }
    }

    /// Handle one key press, returning an action for the event loop.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<Command> {
        if key.kind != KeyEventKind::Press {
            return None;
        }
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Normal => self.normal_key(key),
            Mode::Help => None,
            Mode::ConfirmDelete => self.confirm_delete_key(key),
            Mode::Add(buffer) => self.add_key(key, buffer),
            Mode::Filter(buffer) => self.filter_key(key, buffer),
            Mode::ConfirmPaste(source) => self.paste_confirm_key(key, source),
            Mode::ConfirmHook(source) => self.hook_confirm_key(key, source),
            Mode::HookPicker {
                source,
                entries,
                selected,
            } => self.hook_picker_key(key, source, entries, selected),
            Mode::NameHook { source, name } => self.name_hook_key(key, source, name),
            Mode::SaveHookPrompt { source, script } => self.save_hook_key(key, source, script),
            Mode::NameNewHook {
                source,
                script,
                name,
            } => self.name_new_hook_key(key, source, script, name),
            Mode::LogView {
                path,
                lines,
                scroll,
            } => self.log_view_key(key, path, lines, scroll),
        }
    }

    fn normal_key(&mut self, key: KeyEvent) -> Option<Command> {
        if self.keymap.matches(Action::Quit, key) {
            self.should_quit = true;
            return None;
        }
        if self.keymap.matches(Action::Down, key) {
            self.select(1);
            return None;
        }
        if self.keymap.matches(Action::Up, key) {
            self.select(-1);
            return None;
        }
        if self.keymap.matches(Action::First, key) {
            self.selected = 0;
            return None;
        }
        if self.keymap.matches(Action::Last, key) {
            self.selected = self.visible().len().saturating_sub(1);
            return None;
        }
        if self.keymap.matches(Action::Details, key) {
            self.show_details = !self.show_details;
            return None;
        }
        if self.keymap.matches(Action::Add, key) {
            self.mode = Mode::Add(String::new());
            return None;
        }
        if self.keymap.matches(Action::Paste, key) {
            return Some(Command::ReadClipboard);
        }
        if self.keymap.matches(Action::Filter, key) {
            self.mode = Mode::Filter(self.filter.clone().unwrap_or_default());
            return None;
        }
        if self.keymap.matches(Action::Help, key) {
            self.mode = Mode::Help;
            return None;
        }
        if self.keymap.matches(Action::Pause, key) {
            return self.toggle_pause();
        }
        if self.keymap.matches(Action::Delete, key) {
            if self.selected_download().is_some() {
                self.mode = Mode::ConfirmDelete;
            }
            return None;
        }
        if self.keymap.matches(Action::Hook, key) {
            return self.hook_key();
        }
        if self.keymap.matches(Action::Log, key) {
            return self
                .selected_download()
                .map(|download| Command::ViewLog { id: download.id });
        }
        if self.keymap.matches(Action::MoveDown, key) {
            return self.move_selected(Move::Down);
        }
        if self.keymap.matches(Action::MoveUp, key) {
            return self.move_selected(Move::Up);
        }
        if self.keymap.matches(Action::MoveTop, key) {
            return self.move_selected(Move::Top);
        }
        if self.keymap.matches(Action::MoveBottom, key) {
            return self.move_selected(Move::Bottom);
        }
        None
    }

    fn hook_key(&mut self) -> Option<Command> {
        match self
            .selected_download()
            .map(|download| (download.id, download.status))
        {
            Some((_, Status::Completed)) => {
                self.message = Some("download already completed".to_owned());
                None
            }
            Some((id, _)) => Some(Command::EditHook { id }),
            None => None,
        }
    }

    fn add_key(&mut self, key: KeyEvent, buffer: String) -> Option<Command> {
        match edit(key.code, key.modifiers, buffer) {
            Edited::Pending(buffer) => {
                self.mode = Mode::Add(buffer);
                None
            }
            Edited::Cancel => None,
            Edited::Submit(source) => {
                if source.trim().is_empty() {
                    None
                } else {
                    // Ask about a hook before the download can start.
                    self.mode = Mode::ConfirmHook(source);
                    None
                }
            }
        }
    }

    fn filter_key(&mut self, key: KeyEvent, buffer: String) -> Option<Command> {
        match edit(key.code, key.modifiers, buffer) {
            Edited::Pending(buffer) => {
                self.filter = (!buffer.is_empty()).then(|| buffer.clone());
                self.mode = Mode::Filter(buffer);
                self.clamp_selection();
                None
            }
            Edited::Cancel => {
                self.filter = None;
                self.clamp_selection();
                None
            }
            Edited::Submit(buffer) => {
                self.filter = (!buffer.is_empty()).then_some(buffer);
                self.clamp_selection();
                None
            }
        }
    }

    fn confirm_delete_key(&mut self, key: KeyEvent) -> Option<Command> {
        let id = self.selected_download()?.id;
        match key.code {
            KeyCode::Char('y') => Some(Command::Remove {
                id,
                delete_files: false,
            }),
            KeyCode::Char('x') => Some(Command::Remove {
                id,
                delete_files: true,
            }),
            _ => None,
        }
    }

    /// Offer clipboard content for adding, after a Ctrl-V read.
    pub fn show_paste(&mut self, text: String) {
        let text = text.trim().to_owned();
        if text.is_empty() {
            self.message = Some("clipboard is empty".to_owned());
            return;
        }
        self.mode = Mode::ConfirmPaste(text);
    }

    fn paste_confirm_key(&mut self, key: KeyEvent, source: String) -> Option<Command> {
        match key.code {
            KeyCode::Enter | KeyCode::Char('y') => {
                self.mode = Mode::ConfirmHook(source);
                None
            }
            KeyCode::Esc => None,
            _ => {
                self.mode = Mode::ConfirmPaste(source);
                None
            }
        }
    }

    /// Hook decision for a new download: y edits a script, l picks a saved
    /// one, n/Esc skips.
    fn hook_confirm_key(&mut self, key: KeyEvent, source: String) -> Option<Command> {
        match key.code {
            KeyCode::Char('y') => Some(Command::EditNewHook { source }),
            KeyCode::Char('l') => Some(Command::OpenHookPicker { source }),
            KeyCode::Enter | KeyCode::Char('n') | KeyCode::Esc => {
                Some(Command::Add { source, hook: None })
            }
            _ => {
                self.mode = Mode::ConfirmHook(source);
                None
            }
        }
    }

    /// Show the saved hooks for `source`.
    pub fn open_hook_picker(&mut self, source: String, entries: Vec<PathBuf>) {
        self.mode = Mode::HookPicker {
            source,
            entries,
            selected: 0,
        };
    }

    fn hook_picker_key(
        &mut self,
        key: KeyEvent,
        source: String,
        entries: Vec<PathBuf>,
        selected: usize,
    ) -> Option<Command> {
        let last = entries.len().saturating_sub(1);
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.mode = Mode::HookPicker {
                    source,
                    entries,
                    selected: (selected + 1).min(last),
                };
                None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.mode = Mode::HookPicker {
                    source,
                    entries,
                    selected: selected.saturating_sub(1),
                };
                None
            }
            KeyCode::Enter => match entries.get(selected) {
                Some(path) => Some(Command::Add {
                    source,
                    hook: Some(path.to_string_lossy().into_owned()),
                }),
                None => {
                    self.mode = Mode::NameHook {
                        source,
                        name: String::new(),
                    };
                    None
                }
            },
            KeyCode::Char('n') => {
                self.mode = Mode::NameHook {
                    source,
                    name: String::new(),
                };
                None
            }
            KeyCode::Esc => {
                self.mode = Mode::ConfirmHook(source);
                None
            }
            _ => {
                self.mode = Mode::HookPicker {
                    source,
                    entries,
                    selected,
                };
                None
            }
        }
    }

    /// Name a hook that will be saved for reuse.
    fn name_hook_key(&mut self, key: KeyEvent, source: String, name: String) -> Option<Command> {
        match edit(key.code, key.modifiers, name) {
            Edited::Pending(name) => {
                self.mode = Mode::NameHook { source, name };
                None
            }
            Edited::Cancel => {
                self.mode = Mode::ConfirmHook(source);
                None
            }
            Edited::Submit(name) => {
                if name.trim().is_empty() {
                    self.mode = Mode::NameHook { source, name };
                    None
                } else {
                    Some(Command::EditSavedHook { source, name })
                }
            }
        }
    }

    /// After writing a new hook: name it for reuse, or use it once.
    fn save_hook_key(&mut self, key: KeyEvent, source: String, script: PathBuf) -> Option<Command> {
        match key.code {
            KeyCode::Char('y') => {
                self.mode = Mode::NameNewHook {
                    source,
                    script,
                    name: String::new(),
                };
                None
            }
            KeyCode::Enter | KeyCode::Char('n') | KeyCode::Esc => Some(Command::Add {
                source,
                hook: Some(script.to_string_lossy().into_owned()),
            }),
            _ => {
                self.mode = Mode::SaveHookPrompt { source, script };
                None
            }
        }
    }

    fn name_new_hook_key(
        &mut self,
        key: KeyEvent,
        source: String,
        script: PathBuf,
        name: String,
    ) -> Option<Command> {
        match edit(key.code, key.modifiers, name) {
            Edited::Pending(name) => {
                self.mode = Mode::NameNewHook {
                    source,
                    script,
                    name,
                };
                None
            }
            Edited::Cancel => {
                self.mode = Mode::SaveHookPrompt { source, script };
                None
            }
            Edited::Submit(name) => {
                if name.trim().is_empty() {
                    self.mode = Mode::NameNewHook {
                        source,
                        script,
                        name,
                    };
                    None
                } else {
                    Some(Command::SaveHookAndAdd {
                        source,
                        script,
                        name,
                    })
                }
            }
        }
    }

    /// Scroll or close the log viewer. `q`/Esc leave it without quitting the app.
    fn log_view_key(
        &mut self,
        key: KeyEvent,
        path: PathBuf,
        lines: Vec<String>,
        scroll: usize,
    ) -> Option<Command> {
        const PAGE: usize = 10;
        let last = lines.len().saturating_sub(1);
        let next = match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return None,
            KeyCode::Down | KeyCode::Char('j') => (scroll + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => scroll.saturating_sub(1),
            KeyCode::PageDown => (scroll + PAGE).min(last),
            KeyCode::PageUp => scroll.saturating_sub(PAGE),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => last,
            _ => scroll,
        };
        self.mode = Mode::LogView {
            path,
            lines,
            scroll: next,
        };
        None
    }

    fn toggle_pause(&mut self) -> Option<Command> {
        let download = self.selected_download()?;
        match download.status {
            Status::Downloading | Status::Queued => Some(Command::Pause {
                id: Some(download.id),
            }),
            Status::Paused | Status::Error => Some(Command::Resume {
                id: Some(download.id),
            }),
            Status::Completed => None,
        }
    }

    fn move_selected(&mut self, direction: Move) -> Option<Command> {
        let id = self.selected_download()?.id;
        self.follow = Some(id);
        Some(Command::Move { id, direction })
    }

    fn select(&mut self, delta: isize) {
        let len = self.visible().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        self.selected = self.selected.saturating_add_signed(delta).min(len - 1);
    }

    fn clamp_selection(&mut self) {
        let len = self.visible().len();
        if self.selected >= len {
            self.selected = len.saturating_sub(1);
        }
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

/// One speed sample for a running download.
#[derive(Debug, Clone, Copy)]
struct SpeedSample {
    bytes: u64,
    at: Instant,
    ema: f64,
}

/// Result of editing an input buffer.
enum Edited {
    Pending(String),
    Submit(String),
    Cancel,
}

fn edit(code: KeyCode, modifiers: KeyModifiers, mut buffer: String) -> Edited {
    // Ctrl chords are shortcuts, never literal text.
    if modifiers.contains(KeyModifiers::CONTROL) {
        return Edited::Pending(buffer);
    }
    match code {
        KeyCode::Enter => Edited::Submit(buffer),
        KeyCode::Esc => Edited::Cancel,
        KeyCode::Backspace => {
            buffer.pop();
            Edited::Pending(buffer)
        }
        KeyCode::Char(character) => {
            buffer.push(character);
            Edited::Pending(buffer)
        }
        _ => Edited::Pending(buffer),
    }
}

/// Run the interactive UI until the user quits.
pub async fn run(paths: RuntimePaths, config: Config) -> anyhow::Result<()> {
    let mut app = App::new();
    app.theme = Theme::from_config(&config.theme);
    app.keymap = Keymap::from_config(&config.keys);
    refresh(&mut app, &paths).await;

    enable_raw_mode().context("enable raw mode")?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, crossterm::cursor::Hide)
        .context("enter alternate screen")?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout)).context("create terminal")?;

    let result = event_loop(&mut terminal, &mut app, &paths, &config).await;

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
    config: &Config,
) -> anyhow::Result<()> {
    // Demand-driven event stream: it never reads the terminal while we are
    // not polling it, so an external editor can own the tty.
    let mut events = EventStream::new();

    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Polls run off the event loop: a busy daemon must never delay key handling.
    let (refresh_tx, mut refresh_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut refresh_in_flight = false;

    loop {
        terminal.draw(|frame| ui::draw(frame, app))?;

        tokio::select! {
            event = events.next() => match event {
                Some(Ok(Event::Key(key))) => {
                    if let Some(command) = app.handle_key(key) {
                        match command {
                            Command::ReadClipboard => {
                                match tokio::task::spawn_blocking(read_clipboard).await {
                                    Ok(Ok(text)) => app.show_paste(text),
                                    Ok(Err(message)) => app.message = Some(message),
                                    Err(error) => {
                                        app.message =
                                            Some(format!("clipboard task failed: {error}"));
                                    }
                                }
                            }
                            Command::EditHook { id } => {
                                if let Err(message) = edit_hook(terminal, paths, id, config).await {
                                    app.message = Some(message);
                                }
                                refresh(app, paths).await;
                            }
                            Command::ViewLog { id } => {
                                open_log(app, paths, id).await;
                            }
                            Command::EditNewHook { source } => {
                                match edit_pending_hook(terminal, paths, config).await {
                                    Ok(Some(script)) => {
                                        app.mode = Mode::SaveHookPrompt { source, script };
                                    }
                                    Ok(None) => {
                                        app.message = Some("hook has no commands".to_owned());
                                        app.mode = Mode::ConfirmHook(source);
                                    }
                                    Err(message) => {
                                        app.message = Some(message);
                                        app.mode = Mode::ConfirmHook(source);
                                    }
                                }
                                refresh(app, paths).await;
                            }
                            Command::SaveHookAndAdd { source, script, name } => {
                                let saved = saved_hook_path(paths, &name);
                                let created = match saved.parent() {
                                    Some(parent) => tokio::fs::create_dir_all(parent).await,
                                    None => Ok(()),
                                };
                                let copied = match created {
                                    Ok(()) => tokio::fs::copy(&script, &saved).await,
                                    Err(error) => Err(error),
                                };
                                let hook = match copied {
                                    Ok(_) => {
                                        let _ = tokio::fs::remove_file(&script).await;
                                        saved
                                    }
                                    Err(error) => {
                                        app.message = Some(format!("save hook: {error}"));
                                        script
                                    }
                                };
                                execute(
                                    Command::Add {
                                        source,
                                        hook: Some(hook.to_string_lossy().into_owned()),
                                    },
                                    paths,
                                )
                                .await;
                                refresh(app, paths).await;
                            }
                            Command::OpenHookPicker { source } => {
                                let entries = saved_hooks(paths).await;
                                app.open_hook_picker(source, entries);
                            }
                            Command::EditSavedHook { source, name } => {
                                match edit_saved_hook(terminal, paths, &name, config).await {
                                    Ok(Some(hook)) => {
                                        execute(Command::Add { source, hook: Some(hook) }, paths)
                                            .await;
                                    }
                                    Ok(None) => {
                                        app.message =
                                            Some("hook not saved: no commands".to_owned());
                                    }
                                    Err(message) => app.message = Some(message),
                                }
                                refresh(app, paths).await;
                            }
                            command => {
                                execute(command, paths).await;
                                refresh(app, paths).await;
                            }
                        }
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => app.message = Some(format!("terminal event error: {error}")),
                None => app.should_quit = true,
            },
            _ = ticker.tick(), if !refresh_in_flight => {
                refresh_in_flight = true;
                let paths = paths.clone();
                let refresh_tx = refresh_tx.clone();
                tokio::spawn(async move {
                    let _ = refresh_tx.send(fetch_snapshot(&paths).await);
                });
            }
            result = refresh_rx.recv() => {
                refresh_in_flight = false;
                if let Some(result) = result {
                    match result {
                        Ok(snapshot) => app.apply_snapshot(snapshot),
                        Err(message) => app.message = Some(message),
                    }
                }
            }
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

/// Read the latest clipboard text (blocking; call from a blocking task).
fn read_clipboard() -> Result<String, String> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.get_text())
        .map_err(|error| format!("clipboard: {error}"))
}

async fn execute(command: Command, paths: &RuntimePaths) {
    let request = match command {
        // Handled by the event loop, which reads the clipboard off-thread.
        Command::ReadClipboard => return,
        // Handled by the event loop, which suspends the TUI for the editor.
        Command::EditHook { .. }
        | Command::EditNewHook { .. }
        | Command::OpenHookPicker { .. }
        | Command::EditSavedHook { .. }
        | Command::SaveHookAndAdd { .. } => {
            return;
        }
        // Handled by the event loop, which reads the log from disk.
        Command::ViewLog { .. } => return,
        Command::Add { source, hook } => Request::Add {
            source,
            dir: None,
            name: None,
            hook,
        },
        Command::Pause { id } => Request::Pause { id },
        Command::Resume { id } => Request::Resume { id },
        Command::Move { id, direction } => Request::Move { id, direction },
        Command::Remove { id, delete_files } => Request::Remove { id, delete_files },
    };
    let _ = ipc::call(&paths.socket, &request).await;
}

/// Editor program and arguments: config, then `$EDITOR`, then `nano`.
fn editor_command_from(
    configured: Option<&str>,
    environment: Option<&str>,
) -> (String, Vec<String>) {
    let editor = configured
        .filter(|value| !value.trim().is_empty())
        .or_else(|| environment.filter(|value| !value.trim().is_empty()))
        .unwrap_or("nano");
    let mut words = editor.split_whitespace().map(str::to_owned);
    let program = words.next().unwrap_or_else(|| "nano".to_owned());
    (program, words.collect())
}

fn editor_command(config: &Config) -> (String, Vec<String>) {
    let environment = std::env::var("EDITOR").ok();
    editor_command_from(config.editor.as_deref(), environment.as_deref())
}

/// Leave the TUI so an external program can own the terminal.
fn suspend(terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>) -> std::io::Result<()> {
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        crossterm::cursor::Show
    )
}

/// Re-enter the TUI after an external program exits.
fn restore(terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>) -> std::io::Result<()> {
    enable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        EnterAlternateScreen,
        crossterm::cursor::Hide
    )?;
    terminal.clear()
}

async fn run_editor(file: &Path, config: &Config) -> std::io::Result<()> {
    let (program, arguments) = editor_command(config);
    let status = tokio::process::Command::new(program)
        .args(arguments)
        .arg(file)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .await?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "editor exited with {status}"
        )))
    }
}

async fn run_editor_session(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    file: &Path,
    config: &Config,
) -> Result<(), String> {
    suspend(terminal).map_err(|error| format!("suspend TUI: {error}"))?;
    let outcome = run_editor(file, config).await;
    restore(terminal).map_err(|error| format!("restore TUI: {error}"))?;
    outcome.map_err(|error| format!("editor: {error}"))
}

/// Whether a hook script contains anything that actually runs.
///
/// A template saved untouched is only comments and blank lines: it is not a
/// hook and must not be kept.
async fn script_has_commands(file: &Path) -> bool {
    let Ok(contents) = tokio::fs::read_to_string(file).await else {
        return false;
    };
    contents
        .lines()
        .any(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
}

async fn set_hook(paths: &RuntimePaths, id: i64, hook: Option<String>) -> Result<(), String> {
    match ipc::call(&paths.socket, &Request::SetHook { id, hook }).await {
        Ok(Response::Ok) => Ok(()),
        Ok(Response::Error { message }) => Err(message),
        Ok(_) => Err("unexpected response from daemon".to_owned()),
        Err(error) => Err(error.to_string()),
    }
}

/// Edit a download's hook script in `$EDITOR`, then attach it. A script
/// without commands is deleted and the hook detached.
async fn edit_hook(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    paths: &RuntimePaths,
    id: i64,
    config: &Config,
) -> Result<(), String> {
    let dir = paths.hooks_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|error| format!("create hooks directory: {error}"))?;
    let file = dir.join(format!("{id}.sh"));
    if !file.exists() {
        let template = format!(
            "#!/bin/sh\n\
             # Runs when download #{id} completes.\n\
             # $1 is the downloaded file; DLM_FILE, DLM_NAME and DLM_DIR are set.\n\
             # Output is appended to the download's log.\n\
             # Add no commands to detach the hook.\n\n"
        );
        tokio::fs::write(&file, template)
            .await
            .map_err(|error| format!("write hook script: {error}"))?;
    }

    run_editor_session(terminal, &file, config).await?;

    if script_has_commands(&file).await {
        set_hook(paths, id, Some(file.to_string_lossy().into_owned())).await
    } else {
        let _ = tokio::fs::remove_file(&file).await;
        set_hook(paths, id, None).await
    }
}

/// Path of a named hook in the saved-hooks directory.
fn saved_hook_path(paths: &RuntimePaths, name: &str) -> PathBuf {
    let name = crate::core::http::sanitize_filename(name).unwrap_or_else(|| "hook".to_owned());
    let name = if name.ends_with(".sh") {
        name
    } else {
        format!("{name}.sh")
    };
    paths.saved_hooks_dir().join(name)
}

/// Hook scripts saved on disk, sorted by path.
async fn saved_hooks(paths: &RuntimePaths) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    if let Ok(mut dir) = tokio::fs::read_dir(paths.saved_hooks_dir()).await {
        while let Ok(Some(entry)) = dir.next_entry().await {
            let path = entry.path();
            if path.extension().is_some_and(|extension| extension == "sh") {
                entries.push(path);
            }
        }
    }
    entries.sort();
    entries
}

/// Create or edit a named, reusable hook. Returns its path when it has
/// commands; an untouched new file is removed.
async fn edit_saved_hook(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    paths: &RuntimePaths,
    name: &str,
    config: &Config,
) -> Result<Option<String>, String> {
    let file = saved_hook_path(paths, name);
    if let Some(parent) = file.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| format!("create saved hooks directory: {error}"))?;
    }
    let existed = file.exists();
    if !existed {
        let template = "#!/bin/sh\n\
                        # Runs when the download completes.\n\
                        # $1 is the downloaded file; DLM_FILE, DLM_NAME and DLM_DIR are set.\n\
                        # Output is appended to the download's log.\n\n";
        tokio::fs::write(&file, template)
            .await
            .map_err(|error| format!("write hook script: {error}"))?;
    }

    run_editor_session(terminal, &file, config).await?;
    if script_has_commands(&file).await {
        return Ok(Some(file.to_string_lossy().into_owned()));
    }
    if !existed {
        let _ = tokio::fs::remove_file(&file).await;
    }
    Ok(None)
}

/// Edit a hook script for a download that has not been enqueued yet.
async fn edit_pending_hook(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    paths: &RuntimePaths,
    config: &Config,
) -> Result<Option<PathBuf>, String> {
    let dir = paths.hooks_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|error| format!("create hooks directory: {error}"))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    let file = dir.join(format!("hook-{stamp}.sh"));
    let template = "#!/bin/sh\n\
                    # Runs when the download completes.\n\
                    # $1 is the downloaded file; DLM_FILE, DLM_NAME and DLM_DIR are set.\n\
                    # Output is appended to the download's log.\n\n";
    tokio::fs::write(&file, template)
        .await
        .map_err(|error| format!("write hook script: {error}"))?;

    run_editor_session(terminal, &file, config).await?;
    if !script_has_commands(&file).await {
        let _ = tokio::fs::remove_file(&file).await;
        return Ok(None);
    }
    Ok(Some(file))
}

/// One poll of the daemon's state.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub downloads: Vec<Download>,
    pub daemon: Option<DaemonStatus>,
}

async fn fetch_snapshot(paths: &RuntimePaths) -> Result<Snapshot, String> {
    let downloads = match ipc::call(&paths.socket, &Request::List).await {
        Ok(Response::List { downloads }) => downloads,
        Ok(Response::Error { message }) => return Err(message),
        Ok(_) => return Err("unexpected list response".to_owned()),
        Err(error) => return Err(error.to_string()),
    };
    let daemon = match ipc::call(&paths.socket, &Request::Status).await {
        Ok(Response::Status { status }) => Some(status),
        _ => None,
    };
    Ok(Snapshot { downloads, daemon })
}

async fn refresh(app: &mut App, paths: &RuntimePaths) {
    match fetch_snapshot(paths).await {
        Ok(snapshot) => app.apply_snapshot(snapshot),
        Err(message) => app.message = Some(message),
    }
}

/// Read the selected download's log into the viewer.
async fn open_log(app: &mut App, paths: &RuntimePaths, id: i64) {
    let Some(download) = app.downloads.iter().find(|download| download.id == id) else {
        return;
    };
    let path = crate::core::logs::log_path(&paths.logs_dir(), &download.name, &download.created_at);
    match tokio::fs::read_to_string(&path).await {
        Ok(contents) => {
            app.mode = Mode::LogView {
                path,
                lines: contents.lines().map(str::to_owned).collect(),
                scroll: 0,
            };
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            app.message = Some(format!("no log yet for #{id} ({})", path.display()));
        }
        Err(error) => app.message = Some(format!("read log: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::DownloadKind;
    use crossterm::event::KeyModifiers;
    use std::path::PathBuf;

    fn download(id: i64, name: &str, status: Status) -> Download {
        Download {
            id,
            kind: DownloadKind::Http,
            source: format!("http://example.com/{name}"),
            name: name.to_owned(),
            dir: PathBuf::from("/tmp"),
            status,
            queue_pos: id,
            total_bytes: Some(100),
            done_bytes: 0,
            error: None,
            hook: None,
            created_at: "now".to_owned(),
            updated_at: "now".to_owned(),
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn app_with(downloads: Vec<Download>) -> App {
        let mut app = App::new();
        app.set_downloads(downloads);
        app
    }

    #[test]
    fn ignores_key_releases() {
        let mut app = App::new();
        let mut event = key(KeyCode::Char('q'));
        event.kind = KeyEventKind::Release;
        assert_eq!(app.handle_key(event), None);
        assert!(!app.should_quit);
    }

    #[test]
    fn q_quits_and_esc_quits() {
        let mut app = App::new();
        app.handle_key(key(KeyCode::Char('q')));
        assert!(app.should_quit);

        let mut app = App::new();
        app.handle_key(key(KeyCode::Esc));
        assert!(app.should_quit);
    }

    #[test]
    fn navigates_the_visible_list() {
        let mut app = app_with(vec![
            download(1, "a", Status::Queued),
            download(2, "b", Status::Queued),
            download(3, "c", Status::Queued),
        ]);
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.selected, 1);
        app.handle_key(key(KeyCode::Char('k')));
        assert_eq!(app.selected, 0);
        app.handle_key(key(KeyCode::End));
        assert_eq!(app.selected, 2);
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.selected, 2, "selection must not run past the end");
    }

    #[test]
    fn add_mode_collects_text_and_asks_about_a_hook() {
        let mut app = App::new();
        app.handle_key(key(KeyCode::Char('a')));
        assert_eq!(app.mode, Mode::Add(String::new()));

        for character in "https://example.com/f.bin".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
        assert_eq!(
            app.mode,
            Mode::ConfirmHook("https://example.com/f.bin".to_owned())
        );

        assert_eq!(
            app.handle_key(key(KeyCode::Char('n'))),
            Some(Command::Add {
                source: "https://example.com/f.bin".to_owned(),
                hook: None,
            })
        );
    }

    #[test]
    fn hook_dialog_can_open_the_editor() {
        let mut app = App::new();
        app.mode = Mode::ConfirmHook("https://example.com/f.bin".to_owned());
        assert_eq!(
            app.handle_key(key(KeyCode::Char('y'))),
            Some(Command::EditNewHook {
                source: "https://example.com/f.bin".to_owned()
            })
        );
    }

    #[test]
    fn hook_dialog_ignores_other_keys() {
        let mut app = App::new();
        app.mode = Mode::ConfirmHook("https://example.com/f.bin".to_owned());
        assert_eq!(app.handle_key(key(KeyCode::Char('z'))), None);
        assert_eq!(
            app.mode,
            Mode::ConfirmHook("https://example.com/f.bin".to_owned())
        );
    }

    #[test]
    fn add_mode_cancels_on_escape() {
        let mut app = App::new();
        app.handle_key(key(KeyCode::Char('a')));
        app.handle_key(key(KeyCode::Char('x')));
        assert_eq!(app.handle_key(key(KeyCode::Esc)), None);
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn filter_narrows_the_visible_list() {
        let mut app = app_with(vec![
            download(1, "alpha.bin", Status::Queued),
            download(2, "beta.bin", Status::Queued),
        ]);
        app.handle_key(key(KeyCode::Char('/')));
        app.handle_key(key(KeyCode::Char('b')));
        app.handle_key(key(KeyCode::Char('e')));
        assert_eq!(app.visible().len(), 1);
        assert_eq!(app.selected_download().map(|download| download.id), Some(2));

        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.filter.as_deref(), Some("be"));

        // Escape clears the filter.
        app.handle_key(key(KeyCode::Char('/')));
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.filter, None);
        assert_eq!(app.visible().len(), 2);
    }

    #[test]
    fn p_pauses_or_resumes_by_status() {
        let mut app = app_with(vec![download(1, "a", Status::Downloading)]);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('p'))),
            Some(Command::Pause { id: Some(1) })
        );

        let mut app = app_with(vec![download(1, "a", Status::Paused)]);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('p'))),
            Some(Command::Resume { id: Some(1) })
        );

        let mut app = app_with(vec![download(1, "a", Status::Completed)]);
        assert_eq!(app.handle_key(key(KeyCode::Char('p'))), None);
    }

    #[test]
    fn reorder_commands_keep_the_item_selected() {
        let mut app = app_with(vec![
            download(1, "a", Status::Queued),
            download(2, "b", Status::Queued),
            download(3, "c", Status::Queued),
        ]);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('J'))),
            Some(Command::Move {
                id: 1,
                direction: Move::Down
            })
        );
        // The daemon reorders; the refresh keeps the moved item selected.
        app.set_downloads(vec![
            download(2, "b", Status::Queued),
            download(1, "a", Status::Queued),
            download(3, "c", Status::Queued),
        ]);
        assert_eq!(app.selected_download().map(|download| download.id), Some(1));
    }

    #[test]
    fn delete_asks_for_confirmation() {
        let mut app = app_with(vec![download(7, "a", Status::Queued)]);
        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.mode, Mode::ConfirmDelete);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('y'))),
            Some(Command::Remove {
                id: 7,
                delete_files: false
            })
        );

        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(
            app.handle_key(key(KeyCode::Char('x'))),
            Some(Command::Remove {
                id: 7,
                delete_files: true
            })
        );

        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(app.handle_key(key(KeyCode::Esc)), None);
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn ctrl_v_asks_for_the_clipboard() {
        let mut app = App::new();
        let event = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert_eq!(app.handle_key(event), Some(Command::ReadClipboard));
    }

    #[test]
    fn pasted_clipboard_content_needs_confirmation() {
        let mut app = App::new();
        app.show_paste("  https://example.com/file.bin \n".to_owned());
        assert_eq!(
            app.mode,
            Mode::ConfirmPaste("https://example.com/file.bin".to_owned())
        );

        let event = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
        assert_eq!(app.handle_key(event), None);
        assert_eq!(
            app.mode,
            Mode::ConfirmHook("https://example.com/file.bin".to_owned())
        );

        app.show_paste("https://example.com/other.bin".to_owned());
        assert_eq!(app.handle_key(key(KeyCode::Esc)), None);
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn empty_clipboard_shows_a_message() {
        let mut app = App::new();
        app.show_paste("   \n".to_owned());
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.message.as_deref(), Some("clipboard is empty"));
    }

    #[test]
    fn ctrl_v_does_not_type_v_into_input_buffers() {
        let mut app = App::new();
        app.handle_key(key(KeyCode::Char('a')));
        let event = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert_eq!(app.handle_key(event), None);
        assert_eq!(app.mode, Mode::Add(String::new()));
    }

    #[test]
    fn applies_a_snapshot() {
        let mut app = App::new();
        app.apply_snapshot(Snapshot {
            downloads: vec![download(1, "a", Status::Queued)],
            daemon: Some(DaemonStatus {
                pid: 42,
                version: "0.1.0".to_owned(),
                uptime_secs: 1,
                total_downloads: 1,
                active_downloads: 0,
            }),
        });
        assert_eq!(app.downloads.len(), 1);
        assert_eq!(app.daemon.as_ref().map(|status| status.pid), Some(42));
        assert!(app.message.is_none());
    }

    #[test]
    fn enter_toggles_the_details_pane() {
        let mut app = App::new();
        assert!(app.show_details);
        app.handle_key(key(KeyCode::Enter));
        assert!(!app.show_details);
        app.handle_key(key(KeyCode::Enter));
        assert!(app.show_details);
    }

    #[test]
    fn computes_and_smooths_speed() {
        let mut app = app_with(vec![download(1, "a", Status::Downloading)]);
        let t0 = Instant::now();
        app.update_speeds(t0);
        assert_eq!(app.speed(1), None, "first sample is only a baseline");

        app.downloads[0].done_bytes = 2000;
        app.update_speeds(t0 + Duration::from_secs(1));
        let first = app.speed(1).expect("speed");
        assert!((first - 2000.0).abs() < 1.0, "{first}");

        app.downloads[0].done_bytes = 3000;
        app.update_speeds(t0 + Duration::from_secs(2));
        let smoothed = app.speed(1).expect("speed");
        assert!((smoothed - 1700.0).abs() < 1.0, "{smoothed}");
    }

    #[test]
    fn speed_resets_when_the_download_stops() {
        let mut app = app_with(vec![download(1, "a", Status::Downloading)]);
        let t0 = Instant::now();
        app.update_speeds(t0);
        app.downloads[0].done_bytes = 1000;
        app.update_speeds(t0 + Duration::from_secs(1));
        assert!(app.speed(1).is_some());

        app.downloads[0].status = Status::Paused;
        app.update_speeds(t0 + Duration::from_secs(2));
        assert_eq!(app.speed(1), None);
    }

    #[test]
    fn h_edits_the_hook_of_the_selected_download() {
        let mut app = app_with(vec![download(3, "a", Status::Queued)]);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('h'))),
            Some(Command::EditHook { id: 3 })
        );

        let mut app = app_with(vec![download(3, "a", Status::Completed)]);
        assert_eq!(app.handle_key(key(KeyCode::Char('h'))), None);
        assert_eq!(app.message.as_deref(), Some("download already completed"));
    }

    #[test]
    fn parses_the_editor_command() {
        assert_eq!(
            editor_command_from(None, None),
            ("nano".to_owned(), Vec::new())
        );
        assert_eq!(
            editor_command_from(Some("  "), Some("")),
            ("nano".to_owned(), Vec::new())
        );
        assert_eq!(
            editor_command_from(None, Some("vim")),
            ("vim".to_owned(), Vec::new())
        );
        assert_eq!(
            editor_command_from(Some("code -w"), Some("vim")),
            ("code".to_owned(), vec!["-w".to_owned()])
        );
    }

    #[test]
    fn hook_dialog_can_open_the_saved_hooks() {
        let mut app = App::new();
        app.mode = Mode::ConfirmHook("https://example.com/f.bin".to_owned());
        assert_eq!(
            app.handle_key(key(KeyCode::Char('l'))),
            Some(Command::OpenHookPicker {
                source: "https://example.com/f.bin".to_owned()
            })
        );
    }

    #[test]
    fn hook_picker_reuses_the_selected_hook() {
        let mut app = App::new();
        let entries = vec![PathBuf::from("/hooks/a.sh"), PathBuf::from("/hooks/b.sh")];
        app.open_hook_picker("https://example.com/f.bin".to_owned(), entries.clone());

        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Some(Command::Add {
                source: "https://example.com/f.bin".to_owned(),
                hook: Some(entries[1].to_string_lossy().into_owned()),
            })
        );
    }

    #[test]
    fn hook_picker_clamps_selection_and_goes_back() {
        let mut app = App::new();
        app.open_hook_picker("u".to_owned(), vec![PathBuf::from("/hooks/a.sh")]);
        app.handle_key(key(KeyCode::Char('j')));
        app.handle_key(key(KeyCode::Char('j')));
        match &app.mode {
            Mode::HookPicker { selected, .. } => assert_eq!(*selected, 0),
            other => panic!("unexpected mode: {other:?}"),
        }
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.mode, Mode::ConfirmHook("u".to_owned()));
    }

    #[test]
    fn hook_picker_can_start_a_new_saved_hook() {
        let mut app = App::new();
        app.open_hook_picker("u".to_owned(), Vec::new());
        assert_eq!(app.handle_key(key(KeyCode::Char('n'))), None);
        assert!(matches!(app.mode, Mode::NameHook { .. }));
    }

    #[tokio::test]
    async fn comment_only_scripts_are_not_hooks() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("hook.sh");
        tokio::fs::write(&file, "#!/bin/sh\n# just a comment\n\n")
            .await
            .expect("write");
        assert!(!script_has_commands(&file).await);

        tokio::fs::write(&file, "#!/bin/sh\necho done\n")
            .await
            .expect("write");
        assert!(script_has_commands(&file).await);

        assert!(!script_has_commands(&dir.path().join("missing.sh")).await);
    }

    #[test]
    fn naming_a_hook_creates_a_saved_hook_command() {
        let mut app = App::new();
        app.open_hook_picker("u".to_owned(), Vec::new());
        app.handle_key(key(KeyCode::Char('n')));
        assert_eq!(
            app.mode,
            Mode::NameHook {
                source: "u".to_owned(),
                name: String::new()
            }
        );

        for character in "nightly".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Some(Command::EditSavedHook {
                source: "u".to_owned(),
                name: "nightly".to_owned()
            })
        );
    }

    #[test]
    fn an_empty_hook_name_keeps_the_prompt_open() {
        let mut app = App::new();
        app.mode = Mode::NameHook {
            source: "u".to_owned(),
            name: String::new(),
        };
        assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
        assert!(matches!(app.mode, Mode::NameHook { .. }));
    }

    #[test]
    fn hook_name_prompt_returns_to_the_dialog_on_escape() {
        let mut app = App::new();
        app.mode = Mode::NameHook {
            source: "u".to_owned(),
            name: "x".to_owned(),
        };
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.mode, Mode::ConfirmHook("u".to_owned()));
    }

    #[test]
    fn saved_hook_paths_are_sanitized_and_have_an_sh_extension() {
        let paths = RuntimePaths::in_dir(Path::new("/tmp/dlm-test"));
        assert_eq!(
            saved_hook_path(&paths, "nightly"),
            Path::new("/tmp/dlm-test/hooks/saved/nightly.sh")
        );
        assert_eq!(
            saved_hook_path(&paths, "../evil.sh"),
            Path::new("/tmp/dlm-test/hooks/saved/evil.sh")
        );
        assert_eq!(
            saved_hook_path(&paths, "already.sh"),
            Path::new("/tmp/dlm-test/hooks/saved/already.sh")
        );
    }

    #[test]
    fn a_written_hook_can_be_named_or_used_once() {
        let script = PathBuf::from("/hooks/hook-1.sh");
        let mut app = App::new();
        app.mode = Mode::SaveHookPrompt {
            source: "u".to_owned(),
            script: script.clone(),
        };
        app.handle_key(key(KeyCode::Char('y')));
        assert!(matches!(app.mode, Mode::NameNewHook { .. }));

        for character in "nightly".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Some(Command::SaveHookAndAdd {
                source: "u".to_owned(),
                script: script.clone(),
                name: "nightly".to_owned()
            })
        );
    }

    #[test]
    fn a_written_hook_can_skip_naming() {
        let script = PathBuf::from("/hooks/hook-1.sh");
        let mut app = App::new();
        app.mode = Mode::SaveHookPrompt {
            source: "u".to_owned(),
            script: script.clone(),
        };
        assert_eq!(
            app.handle_key(key(KeyCode::Char('n'))),
            Some(Command::Add {
                source: "u".to_owned(),
                hook: Some(script.to_string_lossy().into_owned())
            })
        );
    }

    #[test]
    fn naming_a_written_hook_can_go_back() {
        let mut app = App::new();
        app.mode = Mode::NameNewHook {
            source: "u".to_owned(),
            script: PathBuf::from("/hooks/a.sh"),
            name: "x".to_owned(),
        };
        app.handle_key(key(KeyCode::Esc));
        assert!(matches!(app.mode, Mode::SaveHookPrompt { .. }));
    }

    #[test]
    fn l_opens_the_selected_download_log() {
        let mut app = app_with(vec![download(7, "file.zip", Status::Completed)]);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('l'))),
            Some(Command::ViewLog { id: 7 })
        );

        let mut empty = App::new();
        assert_eq!(empty.handle_key(key(KeyCode::Char('l'))), None);
    }

    #[test]
    fn log_view_scrolls_and_closes_without_quitting() {
        let mut app = App::new();
        app.mode = Mode::LogView {
            path: PathBuf::from("/tmp/file.log"),
            lines: (0..30).map(|index| format!("line {index}")).collect(),
            scroll: 0,
        };

        app.handle_key(key(KeyCode::Char('j')));
        assert!(matches!(app.mode, Mode::LogView { scroll: 1, .. }));
        app.handle_key(key(KeyCode::PageDown));
        assert!(matches!(app.mode, Mode::LogView { scroll: 11, .. }));
        app.handle_key(key(KeyCode::End));
        assert!(matches!(app.mode, Mode::LogView { scroll: 29, .. }));
        app.handle_key(key(KeyCode::Char('g')));
        assert!(matches!(app.mode, Mode::LogView { scroll: 0, .. }));

        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.mode, Mode::Normal);
        assert!(!app.should_quit, "closing the log must not quit the app");
    }

    #[test]
    fn remapped_keys_drive_the_ui() {
        let mut app = app_with(vec![
            download(1, "a", Status::Queued),
            download(2, "b", Status::Queued),
        ]);
        app.keymap = Keymap::from_config(&crate::config::Keys {
            down: Some(vec!["n".to_owned()]),
            ..crate::config::Keys::default()
        });

        app.handle_key(key(KeyCode::Char('n')));
        assert_eq!(app.selected, 1);
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.selected, 1, "the default binding was replaced");
    }

    #[test]
    fn enter_takes_the_default_in_dialogs() {
        // Hook dialog: Enter downloads without a hook.
        let mut app = App::new();
        app.mode = Mode::ConfirmHook("u".to_owned());
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Some(Command::Add {
                source: "u".to_owned(),
                hook: None
            })
        );

        // Picker with no saved hooks: Enter starts a new one.
        let mut app = App::new();
        app.open_hook_picker("u".to_owned(), Vec::new());
        assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
        assert!(matches!(app.mode, Mode::NameHook { .. }));

        // Save prompt: Enter uses the hook once.
        let script = PathBuf::from("/hooks/a.sh");
        let mut app = App::new();
        app.mode = Mode::SaveHookPrompt {
            source: "u".to_owned(),
            script: script.clone(),
        };
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Some(Command::Add {
                source: "u".to_owned(),
                hook: Some(script.to_string_lossy().into_owned())
            })
        );
    }

    #[test]
    fn paste_dialog_stays_open_on_unknown_keys() {
        let mut app = App::new();
        app.mode = Mode::ConfirmPaste("u".to_owned());
        assert_eq!(app.handle_key(key(KeyCode::Char('z'))), None);
        assert_eq!(app.mode, Mode::ConfirmPaste("u".to_owned()));
        assert_eq!(app.handle_key(key(KeyCode::Esc)), None);
        assert_eq!(app.mode, Mode::Normal);
    }

    #[test]
    fn help_closes_on_any_key() {
        let mut app = App::new();
        app.handle_key(key(KeyCode::Char('?')));
        assert_eq!(app.mode, Mode::Help);
        app.handle_key(key(KeyCode::Char('z')));
        assert_eq!(app.mode, Mode::Normal);
    }
}
