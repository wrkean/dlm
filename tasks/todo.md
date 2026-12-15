# Tasks: dlm v1

Spec: `SPEC.md` · Plan: `tasks/plan.md`

Work top to bottom. A task is done only when its acceptance criteria and
verification pass; do not start a task whose dependencies are open.

---

## Phase 1: Foundation (walking skeleton)

## Task 1: Scaffold the cargo project, dependencies, config and XDG paths

**Description:** Initialize the Rust binary crate `dlm` with the dependency set
from the spec, module skeleton from the project structure, config loading from
`~/.config/dlm/config.toml` (TOML with defaults), and XDG path resolution for
config, data directory, socket, and default download dir. Torrent dependencies
are deferred to Task 10 to keep early builds fast.

**Acceptance criteria:**
- [ ] `cargo run -- --help` prints the clap help
- [ ] Missing config file yields documented defaults; a partial file overrides only given keys
- [ ] XDG paths honor `XDG_CONFIG_HOME` / `XDG_DATA_HOME` and fall back correctly
- [ ] Module skeleton exists (`cli`, `config`, `ipc`, `daemon`, `tui`, `core`)

**Verification:**
- [ ] `cargo test` (config parsing and path resolution unit tests)
- [ ] `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check`

**Dependencies:** None

**Files likely touched:** `Cargo.toml`, `src/main.rs`, `src/cli.rs`,
`src/config.rs`, `src/core/mod.rs`, `src/ipc.rs`, `src/daemon.rs`,
`src/tui/mod.rs`, `src/tui/ui.rs`

**Estimated scope:** Medium (3–5 files)

## Task 2: Core types and the SQLite store with queue ordering

**Description:** Define `Download`, `DownloadKind`, `Status`, `Segment` in
`core/types.rs` and implement `core/store.rs` over bundled SQLite: schema
creation, insert/list/get/update/delete, and queue-position operations
(`move up|down|top|bottom`) run in a single transaction with contiguous
positions. Store is synchronous and takes a connection; the daemon wraps it.

**Acceptance criteria:**
- [ ] Schema matches `SPEC.md` (downloads + http_segments, cascade delete)
- [ ] Reordering 10 items in any direction leaves positions contiguous and order correct
- [ ] Queue order survives closing and reopening the database
- [ ] Status/progress updates are reflected by `list`

**Verification:**
- [ ] `cargo test` (store unit tests in a temp dir)
- [ ] `cargo clippy --all-targets -- -D warnings`

**Dependencies:** Task 1

**Files likely touched:** `src/core/types.rs`, `src/core/store.rs`,
`src/core/mod.rs`

**Estimated scope:** Small (1–2 files)

## Task 3: Daemon, IPC protocol and CLI skeleton

**Description:** Implement the daemon process (single-instance lock, Unix
socket at the XDG path, stale-socket detection), a JSON-lines request/response
protocol in `ipc.rs`, and wire up clap subcommands `add`, `list`, `status`.
CLI auto-spawns the daemon if absent. `list` supports `--json`. No transfer
engine yet; `add` enqueues and `list` shows queued items.

**Acceptance criteria:**
- [ ] `dlm add <url>` enqueues a download; `dlm list` shows it in queue order
- [ ] Two clients see the same state; only the daemon writes to SQLite
- [ ] `dlm status --json` returns stable, documented JSON
- [ ] Second daemon invocation exits cleanly via the lock; stale socket is recovered
- [ ] Queue state survives daemon restart

**Verification:**
- [ ] `cargo test` (integration: spawn daemon on a temp socket, run client ops)
- [ ] Manual: `dlm add https://example.com/file` then `dlm list`

**Dependencies:** Task 2

**Files likely touched:** `src/daemon.rs`, `src/ipc.rs`, `src/cli.rs`,
`src/main.rs`, `tests/cli_smoke.rs`

**Estimated scope:** Medium (3–5 files)

### Checkpoint: Foundation

- [ ] `cargo fmt --check`, clippy, and `cargo test` clean
- [ ] `dlm add <url>` → `dlm list` shows it → restart daemon → still there
- [ ] Human review before Phase 2

---

## Phase 2: HTTP engine

## Task 4: Range probe, segment planning, single-stream fallback

**Description:** In `core/http.rs`, probe a URL (HEAD, falling back to a ranged
GET) for `Content-Length`, `Accept-Ranges`, `ETag`/`Last-Modified`, and final
URL after redirects. Plan segments with `plan_segments` (unit-tested for zero,
tiny, odd, and large sizes). If ranges are unsupported, plan a single stream.

**Acceptance criteria:**
- [ ] Range-capable server → N contiguous segments covering the whole file exactly
- [ ] No `Accept-Ranges` → single segment, no ranged requests issued
- [ ] Redirects are followed and the final URL recorded
- [ ] 404/500 surface as typed errors, not panics

**Verification:**
- [ ] `cargo test` (unit + local axum server with and without range support)

**Dependencies:** Task 3

**Files likely touched:** `src/core/http.rs`, `src/core/types.rs`,
`tests/http_resume.rs`

**Estimated scope:** Small (1–2 files)

## Task 5: Parallel segmented download into `.part` files

**Description:** Download segments concurrently (semaphore-bounded), writing
each at its absolute offset into a `.part` file via positioned writes, updating
`http_segments.done_bytes` and `downloads.done_bytes` periodically. On
completion, fsync and rename to the final path. Failures cancel sibling
segments cleanly.

**Acceptance criteria:**
- [ ] Multi-segment file downloads correctly and byte-compares equal to the source
- [ ] Progress in the store advances monotonically during transfer
- [ ] Cancellation on error leaves no half-written final file
- [ ] Completed download renames `.part` → final name and releases slots

**Verification:**
- [ ] `cargo test` (local server; checksum comparison)
- [ ] Manual against a large real file, killed with Ctrl-C mid-way

**Dependencies:** Task 4

**Files likely touched:** `src/core/http.rs`, `src/core/queue.rs`,
`tests/http_resume.rs`

**Estimated scope:** Medium (3–5 files)

## Task 6: Resume reconciliation across kill/restart

**Description:** On daemon start, for every `downloading`/`paused` download:
re-probe the server, compare `ETag`/`Last-Modified` (restart if changed), verify
`.part` length, and reconcile each segment's `done_bytes` before continuing.
Handle the server-now-lacks-range-support case.

**Acceptance criteria:**
- [ ] `kill -9` mid-download, restart → resumes from verified offsets, not zero
- [ ] Changed `ETag` → download restarts from scratch
- [ ] Truncated/corrupt `.part` is detected and the affected segments restart
- [ ] No overlapping or gapped byte ranges after reconciliation

**Verification:**
- [ ] `cargo test` (dropped-connection and kill/restart integration tests)
- [ ] Manual: download, kill -9, restart, compare checksum

**Dependencies:** Task 5

**Files likely touched:** `src/core/http.rs`, `src/core/store.rs`,
`tests/http_resume.rs`

**Estimated scope:** Medium (3–5 files)

## Task 7: Scheduler: concurrency limit, pause/resume, error states

**Description:** `core/queue.rs` dispatches queued downloads in `queue_pos`
order up to `max_concurrent`, moves items through
`queued → downloading → completed|error`, supports pause/resume from CLI and
error capture with `error` text. Reordering a queued item takes effect on the
next dispatch.

**Acceptance criteria:**
- [ ] Never more than `max_concurrent` transfers active
- [ ] `dlm pause <id>` stops a transfer and keeps resume state; `resume` continues it
- [ ] Error downloads keep their position and message; retry via resume
- [ ] Reorder while running changes which queued item starts next

**Verification:**
- [ ] `cargo test` (`tests/queue_order.rs`)
- [ ] Manual with 6 downloads and `max_concurrent = 2`

**Dependencies:** Task 6

**Files likely touched:** `src/core/queue.rs`, `src/daemon.rs`, `src/cli.rs`,
`tests/queue_order.rs`

**Estimated scope:** Medium (3–5 files)

### Checkpoint: HTTP engine

- [ ] Ranged-server tests pass, including dropped-connection resume
- [ ] `max_concurrent` respected; pause/resume from CLI works
- [ ] Human review before Phase 3

---

## Phase 3: TUI

## Task 8: TUI app state and queue list view with live progress

**Description:** Build the ratatui event loop: app state struct fed by daemon events
(subscribe/poll over IPC), queue table with name, status, progress bar, speed,
and order, plus a details pane. Rendering functions stay pure.

**Acceptance criteria:**
- [ ] TUI opens, lists downloads in queue order, updates progress live
- [ ] Details pane shows segments/connections, destination, error text
- [ ] App state transitions are unit-tested without a terminal
- [ ] Quitting the TUI leaves downloads running in the daemon

**Verification:**
- [ ] `cargo test` (app-state unit tests)
- [ ] Manual render check in a real terminal

**Dependencies:** Task 7

**Files likely touched:** `src/tui/mod.rs`, `src/tui/ui.rs`, `src/ipc.rs`

**Estimated scope:** Medium (3–5 files)

## Task 9: TUI actions and the full keyboard map

**Description:** Implement the keymap from `SPEC.md`: add prompt, pause/resume,
delete with confirm, reorder (`J`/`K`, `g`/`G`), details, filter, help overlay,
quit. Every action goes through the same IPC calls as the CLI. Mouse capture
stays disabled.

**Acceptance criteria:**
- [ ] Every keybinding in the spec's table works
- [ ] Help overlay lists the complete keymap
- [ ] TUI and CLI observe identical state after any action
- [ ] No action requires a mouse

**Verification:**
- [ ] `cargo test` (key → command mapping unit tests)
- [ ] Manual: perform each action, cross-check with `dlm list`

**Dependencies:** Task 8

**Files likely touched:** `src/tui/mod.rs`, `src/tui/ui.rs`, `src/ipc.rs`

**Estimated scope:** Medium (3–5 files)

### Checkpoint: TUI

- [ ] TUI and CLI observe identical daemon state
- [ ] Every keybinding works; app-state unit tests pass
- [ ] Human review before Phase 4

---

## Phase 4: Torrents

## Task 10: `TorrentEngine` trait and librqbit integration

**Description:** Define a `TorrentEngine` trait (add from magnet/`.torrent`,
pause, resume, stats) and implement it with librqbit in `core/torrent.rs`.
DHT enabled, `seed = false` by default, files under the download dir.

**Acceptance criteria:**
- [ ] Magnet and `.torrent` add successfully and report progress
- [ ] Pause/resume works; seeding stays off by default
- [ ] Engine is behind the trait; HTTP path compiles without torrent code running
- [ ] Network smoke test is `#[ignore]`

**Verification:**
- [ ] `cargo test` (ignored test compiles; unit tests for trait wiring)
- [ ] Manual magnet smoke test

**Dependencies:** Task 7

**Files likely touched:** `src/core/torrent.rs`, `src/core/types.rs`,
`Cargo.toml`, `tests/torrent_smoke.rs`

**Estimated scope:** Medium (3–5 files)

## Task 11: Torrents in the queue: progress, pause/resume

**Description:** Integrate torrents as `kind = 'torrent'` downloads in the same
queue and scheduler: shared `max_concurrent`, reorderable, pause/resume from CLI
and TUI, progress written to the store.

**Acceptance criteria:**
- [ ] Torrent and HTTP downloads share queue ordering and concurrency limits
- [ ] Progress and status appear in `dlm list --json` and the TUI
- [ ] Pause/resume from both CLI and TUI works
- [ ] Completed torrent releases its slot

**Verification:**
- [ ] `cargo test` (queue integration with a fake torrent engine)
- [ ] Manual magnet download end-to-end

**Dependencies:** Tasks 9, 10

**Files likely touched:** `src/core/queue.rs`, `src/daemon.rs`,
`src/core/torrent.rs`, `src/tui/mod.rs`

**Estimated scope:** Medium (3–5 files)

### Checkpoint: Torrents

- [ ] Magnet smoke test completes via DHT (manual)
- [ ] Torrents share queue ordering and concurrency with HTTP downloads
- [ ] Human review before Phase 5

---

## Phase 5: Hardening and release

## Task 12: Edge cases and retries

**Description:** Handle 404/410, redirect chains, disk full, permission
errors, connection resets with bounded exponential backoff, and downloads
whose server ignores `Range` mid-transfer. Errors are user-readable and
persisted.

**Acceptance criteria:**
- [ ] Transient failures retry with backoff; permanent ones fail fast with a clear message
- [ ] Disk-full and permission errors do not panic or corrupt the queue
- [ ] Server that stops honoring ranges mid-download falls back safely
- [ ] Queue remains consistent after every error path

**Verification:**
- [ ] `cargo test` (fault-injecting local server)
- [ ] Manual: 404 URL, read-only download dir

**Dependencies:** Task 11

**Files likely touched:** `src/core/http.rs`, `src/core/queue.rs`,
`src/core/store.rs`, `tests/http_resume.rs`

**Estimated scope:** Medium (3–5 files)

## Task 13: Overnight soak, coverage, README and install notes

**Description:** Run a long soak with a mixed queue, check for leaks and slot
release, measure core coverage (≥ 70%), and write the README (usage, keymap,
config, install via `cargo build --release`).

**Acceptance criteria:**
- [ ] Overnight run with ≥ 10 mixed downloads: no crash, no leaked connections, slots released
- [ ] Core-module coverage ≥ 70% via cargo-llvm-cov
- [ ] README documents commands, keymap, config keys, and runtime paths
- [ ] All SPEC.md success criteria verified and checked off

**Verification:**
- [ ] `cargo llvm-cov --ignore-filename-regex 'src/tui/ui.rs'` reports ≥ 70% for core
- [ ] Fresh-clone build: `cargo build --release` then run the binary

**Dependencies:** Task 12

**Files likely touched:** `README.md`, `SPEC.md`, `tasks/plan.md`, tests

**Estimated scope:** Small (1–2 files)

### Checkpoint: Complete

- [ ] All SPEC.md success criteria verified
- [ ] Core coverage ≥ 70%
- [ ] Ready for review
