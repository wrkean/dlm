# dlm

A terminal download manager: segmented, resumable HTTP(S) downloads, a
persistent queue you can reorder by hand, and a keyboard-driven TUI with
scriptable subcommands on top.

`dlm` runs a small background daemon that owns the queue and the transfers;
the TUI and CLI are thin clients over a Unix socket. On Linux desktops the
daemon also shows a tray icon with queue progress and pause/resume/quit
actions, so downloads stay reachable after the TUI is closed. Torrent support
is planned (see `SPEC.md`) but not implemented yet.

## Install

Prebuilt binaries are published on every
[release](https://github.com/wrkean/dlm/releases) for Linux (x86_64, aarch64)
and macOS (Intel and Apple Silicon). No Rust toolchain is needed. Windows is
not supported yet: the daemon communicates over a Unix socket.

### Linux / macOS

```sh
curl -fsSL https://raw.githubusercontent.com/wrkean/dlm/main/install.sh | sh
```

Installs to `~/.local/bin`. Override with `DLM_INSTALL_DIR`, or pin a release
with `DLM_VERSION=0.1.0`. On minimal Linux systems, use a glibc-based distro
(Ubuntu 22.04 or newer, Debian 12 or newer); the prebuilt binary links against
glibc.

### From source

```sh
cargo install --git https://github.com/wrkean/dlm
# or, with prebuilt binaries and no compile:
cargo binstall dlm
```

Requires a recent stable Rust toolchain. The result is a single binary with no
external runtime services.

## Usage

Run `dlm` with no arguments to open the TUI (when stdout is a terminal), or use
a subcommand:

```
dlm                                   # TUI
dlm add <url|magnet> [--dir <path>] [--name <name>] [--on-complete <script>] [-o <path|->]
dlm list [--json]
dlm status [--json]
dlm pause <id|all>
dlm resume <id|all>
dlm move <id> up|down|top|bottom
dlm remove <id> [--delete-files]
dlm daemon                            # run the daemon in the foreground
```

Client commands start the daemon automatically when it is not running.
`--json` output is stable and meant for scripting. A global `--config <path>`
selects an alternative configuration file.

`dlm add -o -` streams the body to stdout while it downloads, like
`wget -O -`, so you can pipe it (`dlm add -o - <url> | tar xz`). It runs in the
CLI process without the queue (no resume) and supports HTTP(S) sources only.
`-o <path>` writes to that exact file through the queue instead. The TUI has no
equivalent; this is a CLI-only feature.

### TUI keys

| Key | Action |
| --- | --- |
| `a` | add a download (then decide whether to attach a hook) |
| `p` | pause / resume the selected download |
| `d` | delete the selected download (`y` queue only, `x` also files) |
| `h` | edit the selected download's completion hook |
| `J` / `K` | move the selected download down / up |
| `g` / `G` | move it to the top / bottom |
| `j` / `k` | select next / previous |
| `Enter` | toggle the details pane |
| `Ctrl-V` | add the clipboard contents (with confirmation) |
| `/` | filter the queue |
| `?` | help overlay |
| `q` / `Ctrl-C` | quit the TUI (transfers keep running) |

These are the defaults; every normal-mode binding can be remapped under
`[keys]` in the config.

The TUI is entirely keyboard driven; mouse input is never required.

## Configuration

`~/.config/dlm/config.toml`, all keys optional:

```toml
download_dir = "~/Downloads"   # where files are written
max_concurrent = 3             # simultaneous downloads
connections_per_download = 8   # parallel HTTP connections per download
listen_port = 0                # torrent listen port (0 = random)
seed = false                   # keep seeding completed torrents
tray = true                    # tray icon while the daemon runs (Linux)
editor = "code -w"             # hook editor (default: $EDITOR, then nano)

[theme]
accent = "green"               # panel titles; the default green palette
queued = "dark-gray"
downloading = "light-green"
paused = "yellow"
completed = "green"
error = "red"

[keys]
down = ["j", "down"]           # remap normal-mode actions
quit = ["q", "esc"]
```

Theme keys: `queued`, `downloading`, `paused`, `completed`, `error`, `accent`.
Key actions: `quit`, `down`, `up`, `first`, `last`, `details`, `add`, `paste`,
`pause`, `delete`, `hook`, `move_down`, `move_up`, `move_top`, `move_bottom`,
`filter`, `help`. Specs look like `j`, `G`, `ctrl-v`, `esc`, `enter`, `down`,
`home`. Unparsable specs keep the default binding.

Runtime state lives in `~/.local/share/dlm/` (`dlm.db`, the socket, and hook
scripts). `XDG_CONFIG_HOME` / `XDG_DATA_HOME` are honored. On first run the
config file is created with the defaults and a comment for every key.

## Completion hooks

A download can carry a script that runs once when it completes:

- CLI: `dlm add <url> --on-complete ./script.sh`
- TUI: press `h` on a download, or answer `y` in the Add hook dialog.

The daemon runs the script detached, with the final file path as `$1` and
`DLM_FILE`, `DLM_NAME`, `DLM_DIR`, `DLM_DOWNLOAD_ID` in the environment.
Output is appended to a `.log` file next to the script. Scripts with no
commands are discarded; hooks are only kept in the reuse library when you
explicitly name and save them.

When editing a hook, `$EDITOR` (default `nano`) must block until you close the
file. Terminal editors do. Most GUI editors return immediately instead, which
means the hook is read before you finish writing it. Use a wait flag for
those, for example `EDITOR='code -w'` (VS Code) or `EDITOR='subl -w'`
(Sublime Text), or the equivalent `--wait` / `--block` option of your editor.

## Development

```
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
```

`SPEC.md` is the source of truth for scope and design; `tasks/plan.md` and
`tasks/todo.md` track the implementation plan.

Layout: `src/core/` holds the store, HTTP engine, and scheduler;
`src/daemon.rs` and `src/ipc.rs` the daemon and its JSON-lines protocol;
`src/tui/` the terminal UI; `tests/` integration tests against a local HTTP
server (never the public network).
