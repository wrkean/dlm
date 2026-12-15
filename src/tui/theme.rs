//! Resolved TUI colors, from config names or hex values.

use ratatui::style::Color;

use crate::config;
use crate::core::types::Status;

/// Colors used by the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub queued: Color,
    pub downloading: Color,
    pub paused: Color,
    pub completed: Color,
    pub error: Color,
    /// Titles and borders.
    pub accent: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            queued: Color::DarkGray,
            downloading: Color::LightGreen,
            paused: Color::Yellow,
            completed: Color::Green,
            error: Color::Red,
            accent: Color::Green,
        }
    }
}

impl Theme {
    pub fn from_config(config: &config::Theme) -> Self {
        let defaults = Self::default();
        Self {
            queued: resolve(config.queued.as_deref(), defaults.queued),
            downloading: resolve(config.downloading.as_deref(), defaults.downloading),
            paused: resolve(config.paused.as_deref(), defaults.paused),
            completed: resolve(config.completed.as_deref(), defaults.completed),
            error: resolve(config.error.as_deref(), defaults.error),
            accent: resolve(config.accent.as_deref(), defaults.accent),
        }
    }

    pub fn status(&self, status: Status) -> Color {
        match status {
            Status::Queued => self.queued,
            Status::Downloading => self.downloading,
            Status::Paused => self.paused,
            Status::Completed => self.completed,
            Status::Error => self.error,
        }
    }
}

fn resolve(value: Option<&str>, fallback: Color) -> Color {
    value.and_then(parse_color).unwrap_or(fallback)
}

/// Parse a color name or `#rgb` / `#rrggbb`.
pub fn parse_color(value: &str) -> Option<Color> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#') {
        let digits: Vec<u8> = hex
            .chars()
            .map(|character| character.to_digit(16).map(|digit| digit as u8))
            .collect::<Option<_>>()?;
        return match digits[..] {
            [r, g, b] => Some(Color::Rgb(r * 17, g * 17, b * 17)),
            [r1, r2, g1, g2, b1, b2] => Some(Color::Rgb(r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2)),
            _ => None,
        };
    }
    let color = match value.to_ascii_lowercase().replace('-', "_").as_str() {
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "gray" | "grey" => Color::Gray,
        "dark_gray" | "dark_grey" => Color::DarkGray,
        "light_red" => Color::LightRed,
        "light_green" => Color::LightGreen,
        "light_yellow" => Color::LightYellow,
        "light_blue" => Color::LightBlue,
        "light_magenta" => Color::LightMagenta,
        "light_cyan" => Color::LightCyan,
        "white" => Color::White,
        _ => return None,
    };
    Some(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_named_colors_case_insensitively() {
        assert_eq!(parse_color("cyan"), Some(Color::Cyan));
        assert_eq!(parse_color("Dark-Gray"), Some(Color::DarkGray));
        assert_eq!(parse_color("nope"), None);
    }

    #[test]
    fn parses_hex_colors() {
        assert_eq!(parse_color("#f00"), Some(Color::Rgb(255, 0, 0)));
        assert_eq!(parse_color("#ff8800"), Some(Color::Rgb(255, 136, 0)));
        assert_eq!(parse_color("#ff88"), None);
        assert_eq!(parse_color("#zz0000"), None);
    }

    #[test]
    fn config_overrides_only_the_given_colors() {
        let config = config::Theme {
            downloading: Some("magenta".to_owned()),
            ..config::Theme::default()
        };
        let theme = Theme::from_config(&config);
        assert_eq!(theme.downloading, Color::Magenta);
        assert_eq!(theme.error, Color::Red);
    }

    #[test]
    fn invalid_colors_fall_back_to_defaults() {
        let config = config::Theme {
            error: Some("not-a-color".to_owned()),
            ..config::Theme::default()
        };
        assert_eq!(Theme::from_config(&config).error, Color::Red);
    }

    #[test]
    fn default_theme_uses_a_green_accent() {
        assert_eq!(Theme::default().accent, Color::Green);
    }

    #[test]
    fn maps_status_to_its_color() {
        let theme = Theme::default();
        assert_eq!(theme.status(Status::Downloading), Color::LightGreen);
        assert_eq!(theme.status(Status::Paused), Color::Yellow);
        assert_eq!(theme.status(Status::Error), Color::Red);
    }
}
