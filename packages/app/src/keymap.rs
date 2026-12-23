//! Every key binding, configurable.
//!
//! Each bindable behavior is an [`Action`] in a [`Scope`], with a hint, a
//! description and default keys. The user's `[keys.<scope>]` tables change
//! them; dispatch, hints, the help screen and `bmodal config keys` all read
//! the result.
//!
//! ```toml
//! [keys.global]
//! "ctrl+r" = "refresh"   # refresh is now ctrl+r (and r no longer is)
//! w = ""                 # unbind w
//! ```

use std::collections::BTreeMap;

use bmux_keyboard::{KeyCode, KeyStroke, parse_key_stroke};

/// Where an action applies. A key is looked up in a stack of scopes, most
/// specific first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// Everywhere outside text boxes and dialogs.
    Global,
    /// Moving through lists and text.
    Navigation,
    /// The apps screen.
    Apps,
    /// The failures screen.
    Failures,
    /// The containers screen.
    Containers,
    /// An open log.
    Logs,
    /// Yes/no questions.
    Confirm,
    /// Text boxes.
    Input,
}

impl Scope {
    /// Every scope, in help order.
    pub const ALL: [Self; 8] = [
        Self::Global,
        Self::Navigation,
        Self::Apps,
        Self::Failures,
        Self::Containers,
        Self::Logs,
        Self::Confirm,
        Self::Input,
    ];

    /// Its name in `[keys.<name>]`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Navigation => "navigation",
            Self::Apps => "apps",
            Self::Failures => "failures",
            Self::Containers => "containers",
            Self::Logs => "logs",
            Self::Confirm => "confirm",
            Self::Input => "input",
        }
    }
}

macro_rules! actions {
    ($($action:ident => $scope:ident, $name:literal, $hint:literal, $help:literal, [$($key:literal),*];)*) => {
        /// Something a key does.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub enum Action {
            $(#[doc = $help] $action,)*
        }

        impl Action {
            /// Every action.
            pub const ALL: &'static [Self] = &[$(Self::$action,)*];

            /// Where it applies.
            #[must_use]
            pub const fn scope(self) -> Scope {
                match self { $(Self::$action => Scope::$scope,)* }
            }

            /// Its name in the configuration.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self { $(Self::$action => $name,)* }
            }

            /// A word for key hints.
            #[must_use]
            pub const fn hint(self) -> &'static str {
                match self { $(Self::$action => $hint,)* }
            }

            /// What it does.
            #[must_use]
            pub const fn help(self) -> &'static str {
                match self { $(Self::$action => $help,)* }
            }

            const fn defaults(self) -> &'static [&'static str] {
                match self { $(Self::$action => &[$($key),*],)* }
            }
        }
    };
}

actions! {
    Quit => Global, "quit", "quit", "Quit", ["q", "ctrl+c"];
    Help => Global, "help", "help", "Show every key", ["?"];
    ShowApps => Global, "apps", "apps", "Go to apps", ["1"];
    ShowFailures => Global, "failures", "failures", "Go to failures", ["2"];
    ShowContainers => Global, "containers", "containers", "Go to containers", ["3"];
    Env => Global, "env", "env", "Switch environment", ["e"];
    Filter => Global, "filter", "filter", "Filter what is on screen", ["/"];
    Window => Global, "window", "window", "Change how far back calls are counted", ["w"];
    Refresh => Global, "refresh", "refresh", "Reload what is on screen", ["r"];
    Copy => Global, "copy", "copy id", "Copy the selection's id (or the log line)", ["y"];
    Browse => Global, "browse", "dashboard", "Open the app in Modal's dashboard", ["o"];
    Theme => Global, "theme", "theme", "Next theme, for this session", ["shift+t"];
    Back => Global, "back", "back", "Go back, or clear the filter", ["escape", "backspace"];
    Up => Navigation, "up", "up", "Move up", ["k", "up"];
    Down => Navigation, "down", "down", "Move down", ["j", "down"];
    PageUp => Navigation, "page-up", "page up", "Move up a page", ["ctrl+u", "page_up"];
    PageDown => Navigation, "page-down", "page down", "Move down a page", ["ctrl+d", "page_down", "space"];
    Top => Navigation, "top", "top", "Go to the top", ["g", "home"];
    Bottom => Navigation, "bottom", "bottom", "Go to the bottom", ["shift+g", "end"];
    Open => Navigation, "open", "open", "Open the selection", ["enter"];
    SwitchPane => Navigation, "switch-pane", "pane", "Move between the list and its details", ["tab"];
    AppLogs => Apps, "logs", "logs", "Open the app's or function's log", ["l"];
    StopApp => Apps, "stop", "stop app", "Stop the app for good", ["shift+x"];
    RollBack => Apps, "roll-back", "roll back", "Redeploy the selected deployment", ["shift+r"];
    FailureLogs => Failures, "logs", "logs", "Open the function's or call's log", ["l"];
    ContainerLogs => Containers, "logs", "logs", "Open the container's log", ["l"];
    StopContainer => Containers, "stop", "stop container", "Stop the container", ["shift+x"];
    Follow => Logs, "follow", "follow", "Stay at the newest line", ["f"];
    Source => Logs, "source", "source", "Show stdout, stderr, system or all", ["s"];
    Timestamps => Logs, "timestamps", "times", "Show or hide times", ["t"];
    NextError => Logs, "next-error", "next error", "Go to the next traceback", ["n"];
    PreviousError => Logs, "previous-error", "previous error", "Go to the previous traceback", ["shift+n"];
    ScrollLeft => Logs, "scroll-left", "left", "Scroll long lines left", ["h", "left"];
    ScrollRight => Logs, "scroll-right", "right", "Scroll long lines right", ["l", "right"];
    Yes => Confirm, "yes", "yes", "Do it", ["y"];
    No => Confirm, "no", "cancel", "Do not", ["n", "escape", "q", "ctrl+c"];
    InputSubmit => Input, "submit", "done", "Finish", ["enter"];
    InputCancel => Input, "cancel", "cancel", "Discard", ["escape", "ctrl+c"];
    InputBackspace => Input, "backspace", "delete", "Delete the previous character", ["backspace"];
    InputDelete => Input, "delete", "delete", "Delete the next character", ["delete"];
    InputDeleteWord => Input, "delete-word", "delete word", "Delete the previous word", ["ctrl+w", "alt+backspace"];
    InputDeleteToStart => Input, "delete-to-start", "clear", "Delete to the start", ["ctrl+u"];
    InputDeleteToEnd => Input, "delete-to-end", "delete to end", "Delete to the end", ["ctrl+k"];
    InputLeft => Input, "left", "left", "Move left", ["left"];
    InputRight => Input, "right", "right", "Move right", ["right"];
    InputStart => Input, "start", "start", "Go to the start", ["home", "ctrl+a"];
    InputEnd => Input, "end", "end", "Go to the end", ["end", "ctrl+e"];
}

/// A `[keys]` table that makes no sense.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeymapError {
    /// No such scope.
    #[error("[keys.{0}]: no such scope (see `bmodal config keys`)")]
    Scope(String),
    /// No such action in the scope.
    #[error("[keys.{scope}]: no action {action:?} (see `bmodal config keys`)")]
    Action {
        /// The scope.
        scope: String,
        /// What was asked for.
        action: String,
    },
    /// Not a key.
    #[error("[keys.{scope}]: {key:?} is not a key: {reason}")]
    Key {
        /// The scope.
        scope: String,
        /// The text.
        key: String,
        /// Why.
        reason: String,
    },
}

/// What each key does.
#[derive(Debug, Clone)]
pub struct Keymap {
    /// In help order; the first key of an action is the one hints show.
    bindings: Vec<(KeyStroke, String, Action)>,
}

impl Keymap {
    /// The defaults with the user's `[keys]` applied. Binding a key to an
    /// action replaces that action's default keys; an empty action unbinds
    /// the key.
    ///
    /// # Errors
    ///
    /// * [`KeymapError`] if a scope, action or key does not exist
    pub fn new(keys: &BTreeMap<String, BTreeMap<String, String>>) -> Result<Self, KeymapError> {
        // (scope, key) → action, or `None` to unbind.
        let mut custom: Vec<(Scope, KeyStroke, String, Option<Action>)> = Vec::new();
        for (scope_name, table) in keys {
            let scope = Scope::ALL
                .into_iter()
                .find(|s| s.name() == scope_name)
                .ok_or_else(|| KeymapError::Scope(scope_name.clone()))?;
            for (key, name) in table {
                let action = if name.is_empty() {
                    None
                } else {
                    let found = Action::ALL
                        .iter()
                        .find(|a| a.scope() == scope && a.name() == name);
                    Some(*found.ok_or_else(|| KeymapError::Action {
                        scope: scope_name.clone(),
                        action: name.clone(),
                    })?)
                };
                let stroke = parse(key).map_err(|reason| KeymapError::Key {
                    scope: scope_name.clone(),
                    key: key.clone(),
                    reason,
                })?;
                custom.push((scope, stroke, key.clone(), action));
            }
        }
        let mut bindings = Vec::new();
        for &action in Action::ALL {
            let mine: Vec<_> = custom.iter().filter(|c| c.3 == Some(action)).collect();
            if mine.is_empty() {
                for key in action.defaults() {
                    let stroke = parse(key).map_err(|reason| KeymapError::Key {
                        scope: action.scope().name().to_owned(),
                        key: (*key).to_owned(),
                        reason,
                    })?;
                    let taken = custom
                        .iter()
                        .any(|c| c.0 == action.scope() && c.1 == stroke);
                    if !taken {
                        bindings.push((stroke, label(key), action));
                    }
                }
            }
            bindings.extend(mine.into_iter().map(|c| (c.1, label(&c.2), action)));
        }
        Ok(Self { bindings })
    }

    /// What `stroke` does in the first of `scopes` that binds it.
    #[must_use]
    pub fn action(&self, stroke: KeyStroke, scopes: &[Scope]) -> Option<Action> {
        let stroke = normalize(stroke);
        scopes.iter().find_map(|scope| {
            self.bindings
                .iter()
                .find(|(key, _, action)| action.scope() == *scope && *key == stroke)
                .map(|(.., action)| *action)
        })
    }

    /// The key to show for `action` (`None`: unbound).
    #[must_use]
    pub fn key(&self, action: Action) -> Option<&str> {
        self.bindings
            .iter()
            .find(|(.., a)| *a == action)
            .map(|(_, label, _)| label.as_str())
    }

    /// Every action with its keys, in help order.
    #[must_use]
    pub fn list(&self) -> Vec<(Action, String)> {
        Action::ALL
            .iter()
            .map(|&action| {
                let keys: Vec<&str> = self
                    .bindings
                    .iter()
                    .filter(|(.., a)| *a == action)
                    .map(|(_, label, _)| label.as_str())
                    .collect();
                (action, keys.join(", "))
            })
            .collect()
    }
}

fn parse(key: &str) -> Result<KeyStroke, String> {
    let key = key.trim();
    // A lone uppercase letter means it with shift.
    let mut chars = key.chars();
    let text = match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_uppercase() => format!("shift+{}", c.to_ascii_lowercase()),
        _ => key.to_owned(),
    };
    parse_key_stroke(&text)
        .map(normalize)
        .map_err(|e| e.to_string())
}

/// One spelling per key press: letters as [`KeyStroke::binding`] writes
/// them, symbols without the shift some terminals report for typing them.
fn normalize(stroke: KeyStroke) -> KeyStroke {
    let mut stroke = stroke.binding();
    match stroke.key {
        KeyCode::Char(' ') => stroke.key = KeyCode::Space,
        KeyCode::Char(c) if !c.is_alphabetic() => stroke.modifiers.shift = false,
        _ => {}
    }
    stroke
}

/// How a key is written in hints: `X` for `shift+x`, `^r` for `ctrl+r`.
fn label(key: &str) -> String {
    let key = key.trim().to_owned();
    if let Some(rest) = key.strip_prefix("shift+")
        && rest.len() == 1
    {
        return rest.to_ascii_uppercase();
    }
    if let Some(rest) = key.strip_prefix("ctrl+") {
        return format!("^{rest}");
    }
    match key.as_str() {
        "escape" => "esc".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        _ => key,
    }
}

#[cfg(test)]
mod tests {
    use bmux_keyboard::Modifiers;

    use super::*;

    fn keys(toml: &[(&str, &str, &str)]) -> BTreeMap<String, BTreeMap<String, String>> {
        let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (scope, key, action) in toml {
            out.entry((*scope).to_owned())
                .or_default()
                .insert((*key).to_owned(), (*action).to_owned());
        }
        out
    }

    fn press(c: char) -> KeyStroke {
        KeyStroke::simple(KeyCode::Char(c))
    }

    #[test]
    fn defaults_are_valid_and_do_not_collide() {
        let keymap = Keymap::new(&BTreeMap::new()).unwrap();
        for (i, (key, label, action)) in keymap.bindings.iter().enumerate() {
            for (other, _, second) in &keymap.bindings[i + 1..] {
                assert!(
                    key != other || action.scope() != second.scope(),
                    "{label} is both {action:?} and {second:?}"
                );
            }
        }
        for (action, keys) in keymap.list() {
            assert!(!keys.is_empty(), "{action:?} has no key");
        }
    }

    #[test]
    fn shifted_keys_match_however_the_terminal_reports_them() {
        let keymap = Keymap::new(&BTreeMap::new()).unwrap();
        let shift = Modifiers {
            shift: true,
            ..Modifiers::NONE
        };
        let scopes = [Scope::Apps, Scope::Navigation, Scope::Global];
        for stroke in [
            press('X'),
            KeyStroke::with_modifiers(KeyCode::Char('X'), shift),
            KeyStroke::with_modifiers(KeyCode::Char('x'), shift),
        ] {
            assert_eq!(keymap.action(stroke, &scopes), Some(Action::StopApp));
        }
        for stroke in [
            press('?'),
            KeyStroke::with_modifiers(KeyCode::Char('?'), shift),
        ] {
            assert_eq!(keymap.action(stroke, &scopes), Some(Action::Help));
        }
        assert_eq!(keymap.action(press('x'), &scopes), None);
    }

    #[test]
    fn the_configuration_rebinds_and_unbinds() {
        let keymap = Keymap::new(&keys(&[
            ("global", "ctrl+r", "refresh"),
            ("global", "w", ""),
            ("apps", "Z", "stop"),
            ("global", "q", "help"),
        ]))
        .unwrap();
        let global = [Scope::Global];
        assert_eq!(keymap.action(press('r'), &global), None);
        assert_eq!(keymap.key(Action::Refresh), Some("^r"));
        assert_eq!(keymap.action(press('w'), &global), None);
        assert_eq!(
            keymap.action(press('Z'), &[Scope::Apps]),
            Some(Action::StopApp)
        );
        assert_eq!(keymap.action(press('X'), &[Scope::Apps]), None);
        // Taking q for help leaves quit its other key.
        assert_eq!(keymap.action(press('q'), &global), Some(Action::Help));
        assert_eq!(keymap.key(Action::Quit), Some("^c"));
    }

    #[test]
    fn mistakes_are_reported() {
        let error = |k| Keymap::new(&keys(&[k])).unwrap_err().to_string();
        assert!(error(("nowhere", "x", "stop")).contains("nowhere"));
        assert!(error(("global", "x", "explode")).contains("explode"));
        assert!(error(("global", "hyperspace+x", "quit")).contains("hyperspace"));
    }
}
