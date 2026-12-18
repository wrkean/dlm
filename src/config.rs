//! Configuration loading and XDG path resolution.

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Runtime configuration, loaded from `~/.config/dlm/config.toml`.
///
/// Every field is optional in the file: missing keys keep their defaults.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Directory downloads are written to.
    pub download_dir: PathBuf,
    /// Maximum number of simultaneous downloads.
    pub max_concurrent: usize,
    /// Parallel connections per HTTP download.
    pub connections_per_download: u8,
    /// Torrent listen port; `0` picks a random free port.
    pub listen_port: u16,
    /// Keep seeding completed torrents.
    pub seed: bool,
    /// Show a tray icon while the daemon runs (Linux desktops).
    pub tray: bool,
    /// Editor for writing hooks; falls back to `$EDITOR`, then `nano`.
    pub editor: Option<String>,
    /// TUI colors.
    pub theme: Theme,
    /// Normal-mode key overrides.
    pub keys: Keys,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            max_concurrent: 3,
            connections_per_download: 8,
            listen_port: 0,
            seed: false,
            tray: true,
            editor: None,
            theme: Theme::default(),
            keys: Keys::default(),
        }
    }
}

/// TUI colors, as terminal color names or `#rgb` / `#rrggbb`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    pub queued: Option<String>,
    pub downloading: Option<String>,
    pub paused: Option<String>,
    pub completed: Option<String>,
    pub error: Option<String>,
    /// Titles and borders.
    pub accent: Option<String>,
}

/// Normal-mode key overrides: action name to a list of key specs.
///
/// Specs look like `j`, `G`, `ctrl-v`, `esc`, `enter`, `down`, `home`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Keys {
    pub quit: Option<Vec<String>>,
    pub down: Option<Vec<String>>,
    pub up: Option<Vec<String>>,
    pub first: Option<Vec<String>>,
    pub last: Option<Vec<String>>,
    pub details: Option<Vec<String>>,
    pub add: Option<Vec<String>>,
    pub paste: Option<Vec<String>>,
    pub pause: Option<Vec<String>>,
    pub delete: Option<Vec<String>>,
    pub hook: Option<Vec<String>>,
    pub log: Option<Vec<String>>,
    pub move_down: Option<Vec<String>>,
    pub move_up: Option<Vec<String>>,
    pub move_top: Option<Vec<String>>,
    pub move_bottom: Option<Vec<String>>,
    pub filter: Option<Vec<String>>,
    pub help: Option<Vec<String>>,
}

impl Config {
    /// Load configuration from `explicit`, or the default path when `None`.
    ///
    /// A missing default file yields defaults; a missing explicit file is an
    /// error.
    pub fn load(explicit: Option<&Path>) -> Result<Self, ConfigError> {
        let path = explicit.map_or_else(config_path, Path::to_path_buf);
        if explicit.is_none() {
            // First run: leave a commented config behind, best effort.
            write_default_if_missing(&path, &Self::default());
        }
        let mut config = match fs::read_to_string(&path) {
            Ok(contents) => toml::from_str(&contents).map_err(|source| ConfigError::Parse {
                path: path.clone(),
                source,
            })?,
            Err(error) if error.kind() == ErrorKind::NotFound && explicit.is_none() => {
                Self::default()
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(ConfigError::NotFound(path));
            }
            Err(source) => return Err(ConfigError::Read { path, source }),
        };
        config.download_dir = expand_tilde(&config.download_dir);
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self.max_concurrent == 0 {
            return Err(ConfigError::Invalid(
                "max_concurrent must be at least 1".to_owned(),
            ));
        }
        if self.connections_per_download == 0 {
            return Err(ConfigError::Invalid(
                "connections_per_download must be at least 1".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Errors produced while loading configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("invalid config: {0}")]
    Invalid(String),
    #[error("config file not found: {0}")]
    NotFound(PathBuf),
}

/// Default configuration as a commented TOML document.
fn default_config_toml(config: &Config) -> String {
    format!(
        "\
# dlm configuration.
# Every key is optional; the values below are the defaults.

# Directory downloads are written to.
download_dir = \"{download_dir}\"

# Maximum number of downloads running at the same time.
max_concurrent = {max_concurrent}

# Parallel HTTP connections per download.
connections_per_download = {connections_per_download}

# Torrent listen port; 0 picks a random free port.
listen_port = {listen_port}

# Keep seeding finished torrents.
seed = {seed}

# Show a tray icon while the daemon runs (Linux desktops).
tray = {tray}

# Editor used to write completion hooks.
# Falls back to $EDITOR, then nano. GUI editors need a wait flag:
# editor = \"code -w\"

# TUI colors: terminal color names or #rrggbb.
# [theme]
# accent = \"green\"
# queued = \"dark-gray\"
# downloading = \"light-green\"
# paused = \"yellow\"
# completed = \"green\"
# error = \"red\"

# Rebind normal-mode keys (action = [key specs]).
# [keys]
# down = [\"j\", \"down\"]
# log = [\"l\"]
# quit = [\"q\", \"esc\"]
",
        download_dir = toml_string(&config.download_dir.to_string_lossy()),
        max_concurrent = config.max_concurrent,
        connections_per_download = config.connections_per_download,
        listen_port = config.listen_port,
        seed = config.seed,
        tray = config.tray,
    )
}

fn toml_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Create the config file with defaults when it does not exist yet.
///
/// Uses `create_new`, so concurrent first runs (CLI and daemon) cannot
/// clobber each other or an existing file.
fn write_default_if_missing(path: &Path, config: &Config) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut file| {
            std::io::Write::write_all(&mut file, default_config_toml(config).as_bytes())
        });
}

/// The user's home directory (`.` when `HOME` is unset).
pub fn home_dir() -> PathBuf {
    env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// Keep only absolute XDG values; the spec says relative ones are ignored.
fn xdg_dir_from(raw: Option<PathBuf>) -> Option<PathBuf> {
    raw.filter(|path| path.is_absolute())
}

fn xdg_dir(variable: &str) -> Option<PathBuf> {
    xdg_dir_from(env::var_os(variable).map(PathBuf::from))
}

fn config_dir_from(xdg_config_home: Option<PathBuf>, home: &Path) -> PathBuf {
    xdg_config_home
        .unwrap_or_else(|| home.join(".config"))
        .join("dlm")
}

fn data_dir_from(xdg_data_home: Option<PathBuf>, home: &Path) -> PathBuf {
    xdg_data_home
        .unwrap_or_else(|| home.join(".local/share"))
        .join("dlm")
}

/// `$XDG_CONFIG_HOME/dlm` (default `~/.config/dlm`).
pub fn config_dir() -> PathBuf {
    config_dir_from(xdg_dir("XDG_CONFIG_HOME"), &home_dir())
}

/// The configuration file path.
pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// `$XDG_DATA_HOME/dlm` (default `~/.local/share/dlm`).
pub fn data_dir() -> PathBuf {
    data_dir_from(xdg_dir("XDG_DATA_HOME"), &home_dir())
}

/// Files the daemon and its clients share at runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePaths {
    /// Unix socket used for IPC.
    pub socket: PathBuf,
    /// SQLite database holding the queue.
    pub database: PathBuf,
    /// Lock file ensuring a single daemon.
    pub lock: PathBuf,
}

impl RuntimePaths {
    /// Paths under the XDG data directory.
    pub fn from_env() -> Self {
        Self::in_dir(&data_dir())
    }

    /// Paths under an explicit directory (tests, alternate profiles).
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            socket: dir.join("socket"),
            database: dir.join("dlm.db"),
            lock: dir.join("daemon.lock"),
        }
    }

    /// Directory holding per-download hook scripts.
    pub fn hooks_dir(&self) -> PathBuf {
        self.database
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("hooks")
    }

    /// Directory holding hooks explicitly saved for reuse.
    pub fn saved_hooks_dir(&self) -> PathBuf {
        self.hooks_dir().join("saved")
    }

    /// Directory holding per-download logs.
    pub fn logs_dir(&self) -> PathBuf {
        self.database
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("logs")
    }
}

/// The default download directory (`~/Downloads`).
pub fn default_download_dir() -> PathBuf {
    home_dir().join("Downloads")
}

fn expand_tilde(path: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => home_dir().join(rest),
        Err(_) => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_config_home_takes_precedence() {
        let dir = config_dir_from(Some(PathBuf::from("/xdg/config")), Path::new("/home/user"));
        assert_eq!(dir, Path::new("/xdg/config/dlm"));
    }

    #[test]
    fn config_dir_falls_back_to_home() {
        let dir = config_dir_from(None, Path::new("/home/user"));
        assert_eq!(dir, Path::new("/home/user/.config/dlm"));
    }

    #[test]
    fn data_dir_falls_back_to_home() {
        let dir = data_dir_from(None, Path::new("/home/user"));
        assert_eq!(dir, Path::new("/home/user/.local/share/dlm"));
    }

    #[test]
    fn relative_or_empty_xdg_values_are_ignored() {
        assert_eq!(xdg_dir_from(Some(PathBuf::from("relative/dir"))), None);
        assert_eq!(xdg_dir_from(Some(PathBuf::from(""))), None);
        assert_eq!(
            xdg_dir_from(Some(PathBuf::from("/absolute"))),
            Some(PathBuf::from("/absolute"))
        );
    }

    #[test]
    fn defaults_match_the_spec() {
        let config = Config::default();
        assert_eq!(config.max_concurrent, 3);
        assert_eq!(config.connections_per_download, 8);
        assert_eq!(config.listen_port, 0);
        assert!(!config.seed);
        assert!(config.tray);
        assert_eq!(config.editor, None);
        assert!(config.download_dir.ends_with("Downloads"));
    }

    #[test]
    fn partial_toml_overrides_only_given_keys() {
        let config: Config = toml::from_str("max_concurrent = 5").expect("valid toml");
        assert_eq!(config.max_concurrent, 5);
        assert_eq!(config.connections_per_download, 8);
        assert_eq!(config.listen_port, 0);
    }

    #[test]
    fn load_reads_file_and_expands_tilde() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.toml");
        fs::write(&path, "download_dir = \"~/dl\"\nmax_concurrent = 2\n").expect("write config");

        let config = Config::load(Some(&path)).expect("load config");

        assert_eq!(config.max_concurrent, 2);
        assert_eq!(config.download_dir, home_dir().join("dl"));
    }

    #[test]
    fn default_config_template_roundtrips() {
        let defaults = Config::default();
        let template = default_config_toml(&defaults);
        assert!(template.contains("# Maximum number of downloads running at the same time."));

        let parsed: Config = toml::from_str(&template).expect("template parses");
        assert_eq!(parsed.download_dir, defaults.download_dir);
        assert_eq!(parsed.max_concurrent, defaults.max_concurrent);
        assert_eq!(
            parsed.connections_per_download,
            defaults.connections_per_download
        );
        assert_eq!(parsed.listen_port, defaults.listen_port);
        assert_eq!(parsed.seed, defaults.seed);
        assert_eq!(parsed.tray, defaults.tray);
        assert_eq!(parsed.editor, defaults.editor);
    }

    #[test]
    fn tray_can_be_disabled() {
        let config: Config = toml::from_str("tray = false").expect("valid toml");
        assert!(!config.tray);
    }

    #[test]
    fn default_config_is_written_only_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("dlm/config.toml");
        let config = Config::default();

        write_default_if_missing(&path, &config);
        assert!(path.exists());

        fs::write(&path, "max_concurrent = 7\n").expect("modify");
        write_default_if_missing(&path, &config);
        assert_eq!(
            fs::read_to_string(&path).expect("read"),
            "max_concurrent = 7\n"
        );
    }

    #[test]
    fn parses_theme_and_keys() {
        let config: Config =
            toml::from_str("[theme]\ndownloading = \"magenta\"\n\n[keys]\ndown = [\"n\"]\n")
                .expect("valid toml");
        assert_eq!(config.theme.downloading.as_deref(), Some("magenta"));
        assert_eq!(config.theme.paused, None);
        assert_eq!(config.keys.down, Some(vec!["n".to_owned()]));
        assert_eq!(config.keys.up, None);
    }

    #[test]
    fn rejects_unknown_theme_and_key_options() {
        assert!(toml::from_str::<Config>("[theme]\nnope = \"red\"\n").is_err());
        assert!(toml::from_str::<Config>("[keys]\nnope = [\"x\"]\n").is_err());
    }

    #[test]
    fn load_missing_explicit_file_is_an_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("missing.toml");
        assert!(matches!(
            Config::load(Some(&path)),
            Err(ConfigError::NotFound(_))
        ));
    }

    #[test]
    fn load_rejects_zero_concurrency() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.toml");
        fs::write(&path, "max_concurrent = 0\n").expect("write config");
        assert!(matches!(
            Config::load(Some(&path)),
            Err(ConfigError::Invalid(_))
        ));
    }
}
