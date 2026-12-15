# Implementation Plan: dlm v1

Spec: `SPEC.md` (approved 2026-12-15).

## Overview

Build `dlm` as a daemon-backed terminal download manager: a Rust binary that
owns a persistent, user-orderable queue in SQLite, downloads over segmented
resumable HTTP(S) and torrents, and exposes the same state through a TUI
(default) and scriptable subcommands over a Unix socket. Work is sliced
vertically: each phase leaves a usable, tested tool.

## Architecture Decisions

- **Daemon owns all state.** The TUI and CLI are thin IPC clients; only the
  daemon writes to SQLite. This eliminates cross-process locking problems and
  keeps queue order authoritative in one place.
- **SQLite (bundled) is the single source of truth.** Queue order is an integer
  `queue_pos` column; reorders run in one transaction. Segments are rows, so
  resume state survives crashes without side files.
- **Resume is verified, not assumed.** Segments are planned from
  `Content-Length` + `Accept-Ranges`; on restart the server's `ETag`/
  `Last-Modified` is rechecked and per-segment byte offsets are reconciled
  before continuing. No Range support → single-stream fallback.
- **Torrents behind a trait.** `TorrentEngine` isolates librqbit so the HTTP
  engine, queue, and TUI compile and test without torrent complexity; torrents
  land after HTTP is solid.
- **Pure rendering.** TUI draw functions do no I/O; app state is a plain
  struct driven by IPC events and unit-testable without a terminal.
- **Tests never touch the public network.** Integration tests run against a
  local axum server that supports (and selectively breaks) ranged responses.

## Task List

### Phase 1: Foundation (walking skeleton)

- [x] Task 1: Scaffold the cargo project, dependencies, config loading, XDG paths
- [x] Task 2: Core types and the SQLite store with queue ordering
- [x] Task 3: Daemon + IPC protocol + CLI skeleton (`add`, `list`, `status`)

### Checkpoint: Foundation

- [x] `cargo test`, clippy clean
- [x] `dlm add <url>` enqueues, `dlm list` shows it, survives daemon restart
- [x] Human review before Phase 2

### Phase 2: HTTP engine

- [x] Task 4: Range probe, segment planning, single-stream fallback
- [x] Task 5: Parallel segmented download writing into `.part` files
- [x] Task 6: Resume reconciliation across kill/restart
- [x] Task 7: Scheduler: concurrency limit, pause/resume, error states

### Checkpoint: HTTP engine

- [x] Ranged-server integration tests pass, including dropped-connection resume
- [x] `max_concurrent` respected; pause/resume works from CLI
- [ ] Human review before Phase 3

### Phase 3: TUI

- [x] Task 8: TUI app state and queue list view with live progress
- [ ] Task 9: TUI actions and the full keyboard map: add, pause/resume, reorder, delete, filter, help

### Checkpoint: TUI

- [ ] TUI and CLI observe identical daemon state
- [ ] Every keybinding in the SPEC.md keymap works; app-state unit tests pass; manual render check done
- [ ] Human review before Phase 4

### Phase 4: Torrents

- [ ] Task 10: `TorrentEngine` trait and librqbit integration
- [ ] Task 11: Torrents in the queue: progress reporting, pause/resume

### Checkpoint: Torrents

- [ ] Magnet smoke test completes via DHT (manual, `#[ignore]` in CI)
- [ ] Torrents share queue ordering and concurrency with HTTP downloads
- [ ] Human review before Phase 5

### Phase 5: Hardening and release

- [ ] Task 12: Edge cases and retries: 404/redirects, disk full, backoff
- [ ] Task 13: Overnight soak, coverage check, README and install notes

### Checkpoint: Complete

- [ ] All SPEC.md success criteria verified
- [ ] Core module coverage ≥ 70%
- [ ] Ready for review

## Risks and Mitigations

| Risk | Impact | Mitigation |
|------|--------|------------|
| Torrent integration drags on | Med | Trait isolation; HTTP engine ships independently first |
| Silent resume corruption | High | Per-segment byte accounting, ETag validation, dropped-connection tests |
| Daemon spawn races / stale socket | Med | Lock file + single-instance guard; stale socket detection |
| SQLite contention | Low | All writes funnel through the daemon |
| TUI scope creep | Med | v1 keybindings from the spec only; pure render functions |
| Flaky network tests in CI | Med | Local axum server only; torrent tests `#[ignore]` |

## Parallelization Opportunities

- TUI against the daemon protocol once Task 3 lands (independent of HTTP engine).
- Torrent module after Phase 2 (depends only on the queue/store contract).
- README/docs at any point.

## Open Questions

None blocking; all spec questions are resolved in `SPEC.md` → Decisions.
