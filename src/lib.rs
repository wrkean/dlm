//! `dlm` is a terminal download manager: segmented, resumable HTTP(S)
//! downloads, torrents, and a user-orderable queue, owned by a background
//! daemon and exposed through a TUI or scriptable subcommands.

pub mod cli;
pub mod config;
pub mod core;
pub mod daemon;
pub mod ipc;
#[cfg(target_os = "linux")]
pub mod tray;
pub mod tui;
