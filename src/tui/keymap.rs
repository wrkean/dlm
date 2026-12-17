//! Normal-mode key bindings, with per-action overrides from config.

use std::collections::HashMap;
use std::str::FromStr;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::config;

/// A TUI action that can be rebound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Quit,
    Down,
    Up,
    First,
    Last,
    Details,
    Add,
    Paste,
    Pause,
    Delete,
    Hook,
    Log,
    MoveDown,
    MoveUp,
    MoveTop,
    MoveBottom,
    Filter,
    Help,
}

/// One key press: a key code plus modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeySpec {
    /// Does this spec match a terminal event?
    ///
    /// Shift is ignored for characters (`?` and `G` arrive shifted), while
    /// Ctrl and Alt must match.
    pub fn matches(self, key: KeyEvent) -> bool {
        if self.code != key.code {
            return false;
        }
        match self.code {
            KeyCode::Char(_) => key
                .modifiers
                .contains(self.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT)),
            _ => key.modifiers == self.modifiers,
        }
    }
}

impl FromStr for KeySpec {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let mut modifiers = KeyModifiers::NONE;
        let mut rest = value.trim();
        loop {
            let lower = rest.to_ascii_lowercase();
            if let Some(stripped) = lower.strip_prefix("ctrl-") {
                modifiers |= KeyModifiers::CONTROL;
                rest = &rest[rest.len() - stripped.len()..];
            } else if let Some(stripped) = lower.strip_prefix("alt-") {
                modifiers |= KeyModifiers::ALT;
                rest = &rest[rest.len() - stripped.len()..];
            } else if let Some(stripped) = lower.strip_prefix("shift-") {
                modifiers |= KeyModifiers::SHIFT;
                rest = &rest[rest.len() - stripped.len()..];
            } else {
                break;
            }
        }
        let code = match rest.to_ascii_lowercase().as_str() {
            "esc" | "escape" => KeyCode::Esc,
            "enter" | "return" => KeyCode::Enter,
            "tab" => KeyCode::Tab,
            "backspace" => KeyCode::Backspace,
            "delete" => KeyCode::Delete,
            "insert" => KeyCode::Insert,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" => KeyCode::PageUp,
            "pagedown" => KeyCode::PageDown,
            "space" => KeyCode::Char(' '),
            _ => {
                let mut chars = rest.chars();
                match (chars.next(), chars.next()) {
                    (Some(character), None) => KeyCode::Char(character),
                    _ => return Err(format!("unknown key: {value:?}")),
                }
            }
        };
        Ok(Self { code, modifiers })
    }
}

/// Action to key list, with defaults matching the documented keymap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    bindings: HashMap<Action, Vec<KeySpec>>,
}

impl Default for Keymap {
    fn default() -> Self {
        let mut bindings = HashMap::new();
        bindings.insert(Action::Quit, parse_all(&["q", "esc", "ctrl-c"]));
        bindings.insert(Action::Down, parse_all(&["j", "down"]));
        bindings.insert(Action::Up, parse_all(&["k", "up"]));
        bindings.insert(Action::First, parse_all(&["home"]));
        bindings.insert(Action::Last, parse_all(&["end"]));
        bindings.insert(Action::Details, parse_all(&["enter"]));
        bindings.insert(Action::Add, parse_all(&["a"]));
        bindings.insert(Action::Paste, parse_all(&["ctrl-v"]));
        bindings.insert(Action::Pause, parse_all(&["p"]));
        bindings.insert(Action::Delete, parse_all(&["d"]));
        bindings.insert(Action::Hook, parse_all(&["h"]));
        bindings.insert(Action::Log, parse_all(&["l"]));
        bindings.insert(Action::MoveDown, parse_all(&["J"]));
        bindings.insert(Action::MoveUp, parse_all(&["K"]));
        bindings.insert(Action::MoveTop, parse_all(&["g"]));
        bindings.insert(Action::MoveBottom, parse_all(&["G"]));
        bindings.insert(Action::Filter, parse_all(&["/"]));
        bindings.insert(Action::Help, parse_all(&["?"]));
        Self { bindings }
    }
}

impl Keymap {
    /// Defaults with the actions listed in `config` replaced.
    ///
    /// Unparsable specs and empty lists are ignored, keeping the default.
    pub fn from_config(config: &config::Keys) -> Self {
        let mut keymap = Self::default();
        let overrides = [
            (Action::Quit, &config.quit),
            (Action::Down, &config.down),
            (Action::Up, &config.up),
            (Action::First, &config.first),
            (Action::Last, &config.last),
            (Action::Details, &config.details),
            (Action::Add, &config.add),
            (Action::Paste, &config.paste),
            (Action::Pause, &config.pause),
            (Action::Delete, &config.delete),
            (Action::Hook, &config.hook),
            (Action::Log, &config.log),
            (Action::MoveDown, &config.move_down),
            (Action::MoveUp, &config.move_up),
            (Action::MoveTop, &config.move_top),
            (Action::MoveBottom, &config.move_bottom),
            (Action::Filter, &config.filter),
            (Action::Help, &config.help),
        ];
        for (action, values) in overrides {
            if let Some(values) = values {
                let specs: Vec<KeySpec> = values
                    .iter()
                    .filter_map(|value| value.parse().ok())
                    .collect();
                if !specs.is_empty() {
                    keymap.bindings.insert(action, specs);
                }
            }
        }
        keymap
    }

    pub fn matches(&self, action: Action, key: KeyEvent) -> bool {
        self.bindings
            .get(&action)
            .is_some_and(|specs| specs.iter().any(|spec| spec.matches(key)))
    }
}

fn parse_all(values: &[&str]) -> Vec<KeySpec> {
    values
        .iter()
        .filter_map(|value| value.parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn parses_key_specs() {
        assert_eq!(
            "j".parse::<KeySpec>(),
            Ok(KeySpec {
                code: KeyCode::Char('j'),
                modifiers: KeyModifiers::NONE
            })
        );
        assert_eq!(
            "ctrl-v".parse::<KeySpec>(),
            Ok(KeySpec {
                code: KeyCode::Char('v'),
                modifiers: KeyModifiers::CONTROL
            })
        );
        assert_eq!(
            "esc".parse::<KeySpec>(),
            Ok(KeySpec {
                code: KeyCode::Esc,
                modifiers: KeyModifiers::NONE
            })
        );
        assert_eq!(
            "down".parse::<KeySpec>(),
            Ok(KeySpec {
                code: KeyCode::Down,
                modifiers: KeyModifiers::NONE
            })
        );
        assert!("nonsense".parse::<KeySpec>().is_err());
    }

    #[test]
    fn defaults_match_the_documented_keymap() {
        let keymap = Keymap::default();
        assert!(keymap.matches(Action::Quit, key(KeyCode::Char('q'))));
        assert!(keymap.matches(Action::Quit, key(KeyCode::Esc)));
        assert!(keymap.matches(Action::MoveTop, key(KeyCode::Char('g'))));
        assert!(keymap.matches(Action::MoveBottom, key(KeyCode::Char('G'))));
        assert!(keymap.matches(Action::Down, key(KeyCode::Down)));
        assert!(keymap.matches(Action::Log, key(KeyCode::Char('l'))));
        assert!(!keymap.matches(Action::Quit, key(KeyCode::Char('c'))));
    }

    #[test]
    fn shifted_characters_match_without_shift_in_the_spec() {
        let keymap = Keymap::default();
        let shifted = KeyEvent::new(KeyCode::Char('?'), KeyModifiers::SHIFT);
        assert!(keymap.matches(Action::Help, shifted));
    }

    #[test]
    fn ctrl_specs_require_the_modifier() {
        let keymap = Keymap::default();
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(keymap.matches(Action::Quit, ctrl_c));
        assert!(!keymap.matches(Action::Quit, key(KeyCode::Char('c'))));
    }

    #[test]
    fn config_overrides_replace_the_defaults() {
        let config = config::Keys {
            down: Some(vec!["n".to_owned()]),
            ..config::Keys::default()
        };
        let keymap = Keymap::from_config(&config);
        assert!(keymap.matches(Action::Down, key(KeyCode::Char('n'))));
        assert!(!keymap.matches(Action::Down, key(KeyCode::Char('j'))));
        // Untouched actions keep their defaults.
        assert!(keymap.matches(Action::Up, key(KeyCode::Char('k'))));
    }

    #[test]
    fn invalid_overrides_keep_the_default() {
        let config = config::Keys {
            down: Some(vec!["not a key".to_owned()]),
            ..config::Keys::default()
        };
        let keymap = Keymap::from_config(&config);
        assert!(keymap.matches(Action::Down, key(KeyCode::Char('j'))));
    }
}
