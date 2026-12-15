# AGENTS.md

## Project

`dlm` is a terminal download manager in Rust: segmented, resumable HTTP(S)
downloads, torrent support, and a user-orderable queue. TUI by default,
scriptable subcommands on top. `SPEC.md` is the source of truth for scope,
architecture, and success criteria. Read it before changing behavior.

## Commands

```
Build:  cargo build --release
Test:   cargo test
Lint:   cargo clippy --all-targets -- -D warnings
Format: cargo fmt
Run:    cargo run --            # TUI
        cargo run -- add <url>
```

Run fmt, clippy, and tests before every commit. Do not weaken or skip tests to
get to green.

## Layout

- `src/main.rs` — entrypoint and clap dispatch
- `src/cli.rs` — subcommand definitions
- `src/config.rs` — TOML config
- `src/ipc.rs`, `src/daemon.rs` — engine daemon and Unix socket protocol
- `src/tui/` — ratatui app state (`mod.rs`) and rendering (`ui.rs`)
- `src/core/` — types, SQLite store, queue scheduler, HTTP downloader, torrents
- `tests/` — integration tests (local axum server, daemon smoke tests)

Runtime state lives under `~/.local/share/dlm/`, config at
`~/.config/dlm/config.toml`, downloads default to `~/Downloads`.

## Conventions

- Rust edition 2024, rustfmt defaults, clippy clean with `-D warnings`.
- No `unwrap`/`expect` outside tests. `thiserror` for library errors,
  `anyhow` only in `main`.
- Async with tokio; TUI draw functions stay pure (no I/O) so app state remains
  testable.
- Conventional commit messages; commit after each small logical change.
- Update `SPEC.md` when a decision changes, before implementing it.

## Testing

- Unit tests for segment planning, resume math, queue ordering, config.
- Integration tests use a local axum HTTP server; never hit the public network
  in tests. Torrent network tests are `#[ignore]`.
- Every bug fix starts with a failing test. Coverage target: core modules
  ≥ 70%.

## Boundaries

- **Always:** fmt/clippy/test before commit; keep CLI `--json` output stable.
- **Ask first:** adding dependencies, changing the database schema or runtime
  paths, changing the IPC protocol, adding network-dependent tests.
- **Never:** commit secrets or large binary fixtures, add browser integration
  or a GUI, scrape media sites, delete failing tests without approval.
