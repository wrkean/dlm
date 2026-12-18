# Spec: dlm — terminal download manager

Status: approved 2026-12-15 (all open questions resolved)
Date: 2026-12-15

## Objective

`dlm` is a terminal download manager that brings Free Download Manager's engine
to the command line:

- Segmented, multi-connection HTTP(S) downloads with resume.
- Torrent support (`.torrent` files and magnet links).
- A persistent download queue whose order the user controls by hand.
- A desktop tray icon (Linux) so the daemon is visible from the taskbar.

The TUI is the default experience; scriptable subcommands drive the same core.

**User:** the project owner, a developer working in the terminal, using it as
their daily downloader.

**Success:** paste a URL or magnet, watch progress, arrange a batch of downloads
in the desired order, and leave it running overnight unattended. The user stops
opening the FDM GUI.

**Non-goals for v1:** browser integration, a GUI, media-site scraping
(yt-dlp style), scheduling, download categories.

## Interaction Model

The app is entirely keyboard driven: every action is available as a
keybinding, no feature requires a mouse, and mouse capture stays disabled in
the TUI. The CLI covers the same actions for scripting.

v1 keymap (TUI):

| Key | Action |
| --- | --- |
| `a` | add download (prompt for URL or magnet) |
| `p` | pause / resume selected |
| `d` | delete selected (confirm; files kept by default) |
| `h` | edit the selected download's completion hook |
| `l` | view the selected download's log |
| `J` / `K` | move selected down / up in the queue |
| `g` / `G` | move selected to top / bottom |
| `Enter` | details pane for selected download |
| `Ctrl-V` | read the clipboard and confirm adding it to the queue |
| `/` | filter the queue |
| `?` | help overlay with the full keymap |
| `q` / `Ctrl-C` | quit the TUI (downloads keep running in the daemon) |

New TUI actions must ship with a keybinding and a row in the help overlay.

## Completion Hooks

`dlm add --on-complete <script>` attaches a script to a download. When the
download completes, the daemon runs it once, detached, with the final file path
as `$1` and `DLM_FILE`, `DLM_NAME`, `DLM_DIR`, and `DLM_DOWNLOAD_ID` in the
environment. Executable scripts run directly; anything else runs through `sh`.
The script runs as the daemon's user, so only attach trusted scripts.

The editor used to write hooks (`$EDITOR`, default `nano`) must block until the
file is closed. Terminal editors do; GUI editors usually need a wait flag such
as `code -w` or `subl -w`.

## Download Logs

Every transfer writes a log under `~/.local/share/dlm/logs/`. The file is named
after the downloaded file without its extension, plus the download's creation
timestamp: `<stem>-YYYY-MM-DD_HH-MM-SS.log`. The timestamp comes from the
download's stable `created_at`, so resumed transfers append to the same file;
when the server supplies a different filename, the log is renamed to match.

Logs contain the start, completion or error of the transfer with timestamps,
and the output of the completion hook (stdout and stderr), replacing the old
`<hook>.log` files next to hook scripts. `dlm` has no log subcommand: CLI users
read the files directly from the logs directory. In the TUI, highlight a
download and press `l` to open a scrollable, read-only viewer (`j`/`k`,
`PgUp`/`PgDn`, `g`/`G`, `q`/`Esc` to close).

## Desktop Tray

On Linux the daemon exposes a StatusNotifierItem (tray icon), so `dlm` appears
in the taskbar like a GUI download manager. The tray belongs to the daemon, not
the TUI: it is present whenever downloads can run, and quitting the TUI leaves
it untouched.

The icon's tooltip shows aggregate state (active downloads, overall percent,
queued and paused counts). Its menu offers a read-only progress line, Pause
all, Resume all, Open dlm, and Quit:

- **Pause all / Resume all** drive the same scheduler as the TUI and CLI.
- **Open dlm** launches the TUI in a terminal: `$TERMINAL` when set, otherwise
  `xdg-terminal-exec`, `x-terminal-emulator`, or `xterm`, whichever is on
  `PATH`. The item is hidden when no terminal can be found.
- **Quit** stops the daemon; queued and partial downloads stay resumable.

The tray is best effort and controlled by `tray = true` (the default). When no
D-Bus session or StatusNotifier host is available, or on non-Linux platforms,
the daemon runs unchanged with no icon. The tray never blocks or fails daemon
startup.

## Tech Stack

Single static Rust binary.

| Concern        | Choice                                              |
| -------------- | --------------------------------------------------- |
| Language       | Rust, stable, edition 2024                           |
| Async runtime  | tokio                                               |
| HTTP           | reqwest (rustls)                                    |
| Torrents       | librqbit (magnet/DHT, embedded)                      |
| Persistence    | rusqlite (bundled SQLite)                            |
| TUI            | ratatui + crossterm                                  |
| Tray (Linux)   | ksni (StatusNotifierItem over D-Bus)                  |
| CLI parsing    | clap (derive)                                       |
| Config         | serde + toml                                        |
| Errors         | thiserror in libraries, anyhow at the binary edge    |
| IPC            | Unix domain socket, JSON-lines (serde_json)          |
| Tests          | cargo test, tempfile, a local axum HTTP server       |

Versions are pinned to latest stable at scaffold time and recorded in
`Cargo.lock`.

## Commands

Development:

```
Build:  cargo build --release
Test:   cargo test
Lint:   cargo clippy --all-targets -- -D warnings
Format: cargo fmt
Run:    cargo run --                # TUI
        cargo run -- add <url>
```

User-facing surface:

```
dlm                              # TUI (default when no subcommand)
dlm add <url|magnet> [--dir <path>] [--name <name>] [--on-complete <script>]
        [--output <path|->]     # "-" streams the body to stdout (CLI only)
dlm list [--json]                # queue order, status, progress
dlm pause <id|all>
dlm resume <id|all>
dlm remove <id> [--delete-files]
dlm move <id> up|down|top|bottom  # manual queue ordering
dlm status [--json]              # daemon health + aggregate progress
dlm daemon                       # run engine in foreground (auto-spawned otherwise)
```

Exit codes: `0` success, `1` runtime error, `2` usage error (clap default).
`--json` output is stable machine-readable JSON so the CLI composes in scripts.

`dlm add --output -` streams the response body to stdout as it arrives (like
`wget -O -`), for piping into another program. This path runs in the CLI
process and bypasses the queue, so it has no resume and is HTTP(S) only; the
TUI never offers it. `--output <path>` is the file equivalent and enqueues the
download with that destination.

## Project Structure

```
Cargo.toml
SPEC.md                       → this document, source of truth
AGENTS.md                     → agent working instructions
src/main.rs                   → entrypoint: clap dispatch, TUI vs subcommand
src/lib.rs                    → library root exporting the modules (enables integration tests)
src/cli.rs                    → clap command definitions
src/config.rs                 → TOML config loading and defaults
src/ipc.rs                    → Unix socket protocol: client + server
src/daemon.rs                 → background engine host
src/tray.rs                   → StatusNotifierItem tray icon for the daemon (Linux)
src/tui/mod.rs                → ratatui app state and event loop
src/tui/ui.rs                 → rendering only
src/tui/keymap.rs             → rebindable key map
src/tui/theme.rs              → resolved colors
src/core/mod.rs
src/core/types.rs             → Download, Status, Segment, DownloadKind
src/core/store.rs             → SQLite persistence, queue positions
src/core/queue.rs             → scheduler: ordering, concurrency limits
src/core/http.rs              → segmented downloader, resume
src/core/torrent.rs           → librqbit integration
tests/http_resume.rs          → integration: ranged server, dropped connections
tests/queue_order.rs          → integration: reorder + restart persistence
tests/cli_smoke.rs            → integration: subcommands against a daemon
```

Runtime paths (XDG):

```
~/.config/dlm/config.toml     → configuration
~/.local/share/dlm/dlm.db     → queue, segments, history
~/.local/share/dlm/socket     → daemon IPC socket
~/.local/share/dlm/logs/      → per-download logs
~/Downloads                  → default download directory
```

## Data Model

```sql
downloads(
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,          -- 'http' | 'torrent'
  source TEXT NOT NULL,        -- URL, magnet, or torrent path
  name TEXT NOT NULL,
  dir TEXT NOT NULL,
  status TEXT NOT NULL,        -- queued|downloading|paused|completed|error
  queue_pos INTEGER NOT NULL,  -- user-controlled order
  total_bytes INTEGER,
  done_bytes INTEGER NOT NULL DEFAULT 0,
  error TEXT,
  hook TEXT,                  -- script run on completion
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

http_segments(
  download_id INTEGER NOT NULL REFERENCES downloads(id) ON DELETE CASCADE,
  idx INTEGER NOT NULL,
  start INTEGER NOT NULL,
  end INTEGER NOT NULL,        -- inclusive
  done_bytes INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (download_id, idx)
);
```

Config keys (defaults): `download_dir = "~/Downloads"`,
`max_concurrent = 3`, `connections_per_download = 8`,
`listen_port = <random>` (torrent), `seed = false`, `tray = true`,
`editor = <$EDITOR or nano>`, plus `[theme]` colors and `[keys]` rebinds.

## Code Style

rustfmt defaults, clippy clean with `-D warnings`. No `unwrap`/`expect` outside
tests. Errors are typed with `thiserror`; `anyhow` only in `main`.

```rust
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("server does not support range requests")]
    NoRangeSupport,
    #[error(transparent)]
    Http(#[from] reqwest::Error),
}

/// Split `total` bytes into at most `connections` contiguous segments.
pub fn plan_segments(total: u64, connections: u8) -> Vec<Segment> {
    let count = u64::from(connections).min(total.max(1));
    let chunk = total.div_ceil(count);
    (0..count)
        .map(|i| {
            let start = i * chunk;
            let end = (start + chunk - 1).min(total.saturating_sub(1));
            Segment { idx: i, start, end }
        })
        .filter(|s| s.start <= s.end)
        .collect()
}
```

Conventions: modules by domain, `snake_case`, async tokio; TUI rendering is pure
(no I/O in draw functions) so app state stays testable.

## Testing Strategy

- **Unit:** segment planning math (zero/odd/small sizes), resume offset
  reconciliation, queue reordering, config parsing and defaults.
- **Integration (local axum server):** serves ranged responses; tests kill the
  connection mid-transfer and assert resume continues instead of restarting;
  server without `Accept-Ranges` falls back to single stream.
- **Queue:** add 10 downloads, reorder, restart the daemon, assert order and
  concurrency limit are respected.
- **Torrent:** one `#[ignore]` smoke test with a locally seeded file; network
  DHT tests never run in CI.
- **TUI:** logic lives in app state and is unit-tested; rendering is checked
  manually.
- Coverage: core modules ≥ 70% (cargo-llvm-cov); no gate on the TUI.
- Every bug fix starts with a failing test.

## Boundaries

- **Always:** run fmt, clippy, and tests before committing; update `SPEC.md`
  when a decision changes; conventional commit messages.
- **Ask first:** adding dependencies, changing the database schema or runtime
  path layout, changing the IPC protocol, adding network-dependent tests.
- **Never:** commit secrets or large binary fixtures, use `unwrap` in library
  code, delete or ignore failing tests without approval, add browser
  integration or a GUI, scrape media sites.

## Success Criteria

1. `dlm add <url>` downloads a multi-GB file over N connections; after
   `kill -9` mid-download and restart, it resumes from verified offsets instead
   of restarting.
2. A server without Range support falls back to a single stream and completes.
3. A magnet link completes via DHT.
4. Ten queued downloads can be arranged in any order; `max_concurrent` is
   respected; order survives a restart.
5. The TUI shows live progress and supports pause/resume/reorder/delete; CLI
   subcommands see the same state (single shared daemon).
6. Running overnight: no crash, no connection leak; finished downloads release
   their slots.
7. Ships as one binary with no external runtime services.
8. Every TUI action is reachable from the keyboard; the app never requires a
   mouse, and the help overlay lists the complete keymap.
9. On a Linux desktop the daemon shows a tray icon with aggregate progress
   whose menu can pause/resume the queue and stop the daemon; without a
   desktop session the daemon runs exactly as before.

## Decisions

1. **Daemon architecture:** an always-available daemon owns the queue; the TUI
   and CLI are clients over the Unix socket.
2. **Torrent seeding:** off after completion (`seed = false`).
3. **Name:** binary is `dlm`.
4. **Speed limits:** out of v1.
5. **Tray ownership:** the tray lives in the daemon (not the TUI), because the
   daemon is the long-running process that owns the queue; the TUI is just a
   client that may come and go.
