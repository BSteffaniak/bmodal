//! What can be configured.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Colors to draw in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMode {
    /// What the terminal reports.
    #[default]
    Auto,
    /// 24-bit.
    Truecolor,
    /// The 256-color palette.
    #[serde(rename = "256")]
    Ansi256,
    /// The 16 ANSI colors.
    #[serde(rename = "16")]
    Ansi16,
    /// Monochrome.
    None,
}

/// Glyphs to draw with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlyphMode {
    /// By locale and terminal.
    #[default]
    Auto,
    /// Unicode.
    Unicode,
    /// Plain ASCII.
    Ascii,
}

/// `[ui]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    /// A theme: vault, midnight, aurora or paper.
    pub theme: String,
    /// Colors.
    pub color: ColorMode,
    /// Glyphs.
    pub glyphs: GlyphMode,
    /// Remember where panes are between runs.
    pub remember_layout: bool,
    /// How far back to count calls and failures at first (`24h`, `7d`).
    pub window: String,
    /// Seconds between reloads of apps and containers.
    pub refresh_secs: u64,
    /// Seconds between reloads of failure counts (one request per
    /// app, at most five a second).
    pub stats_refresh_secs: u64,
    /// Failed calls to look up for a function.
    pub failed_calls: usize,
    /// Log entries to load when opening a log.
    pub log_tail: u32,
    /// Log lines to keep while following.
    pub log_buffer: usize,
    /// Show the time of each log line at first.
    pub log_timestamps: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: "vault".to_owned(),
            color: ColorMode::default(),
            glyphs: GlyphMode::default(),
            remember_layout: true,
            window: "24h".to_owned(),
            refresh_secs: 15,
            stats_refresh_secs: 300,
            failed_calls: 20,
            log_tail: 1000,
            log_buffer: 50_000,
            log_timestamps: true,
        }
    }
}

/// `[env.<name>]`: a Modal environment under a name of your choosing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EnvConfig {
    /// The Modal environment (default: the table's name).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// The `~/.modal.toml` profile, for another workspace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Whether writes need the name typed (default: only in the workspace's
    /// default environment).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected: Option<bool>,
    /// Refuse writes here.
    pub read_only: bool,
}

/// Which Bcode the assistant uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BcodeRuntime {
    /// The installed one `bcode` names, or else the one built in.
    #[default]
    Auto,
    /// An installed one.
    Installed,
    /// The one built in.
    Embedded,
}

/// `[assistant.tools]`: groups of Bcode's own tools the assistant may use
/// beside bmodal's. Bcode's permission rules still apply to every call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // independent switches, one key each
pub struct AssistantTools {
    /// Read and search files, starting in the current directory.
    pub file_reads: bool,
    /// Write and edit files.
    pub file_writes: bool,
    /// Run shell commands. `modal` there would go around bmodal's questions.
    pub shell: bool,
    /// Fetch and search the web.
    pub web: bool,
    /// More Bcode tools, by name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extra: Vec<String>,
}

impl Default for AssistantTools {
    fn default() -> Self {
        Self {
            file_reads: true,
            file_writes: false,
            shell: false,
            web: true,
            extra: Vec::new(),
        }
    }
}

impl AssistantTools {
    /// The names of the tools chosen, as Bcode knows them.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let groups: [(bool, &[&str]); 4] = [
            (
                self.file_reads,
                &[
                    "filesystem.read",
                    "filesystem.list",
                    "filesystem.find",
                    "filesystem.grep",
                    "filesystem.stat",
                    "filesystem.exists",
                ],
            ),
            (
                self.file_writes,
                &[
                    "filesystem.write",
                    "filesystem.edit",
                    "filesystem.multi_edit",
                ],
            ),
            (self.shell, &["shell.run"]),
            (
                self.web,
                &["web.fetch", "web.search", "web.inspect", "web.status"],
            ),
        ];
        groups
            .into_iter()
            .filter(|(on, _)| *on)
            .flat_map(|(_, names)| names.iter().map(|n| (*n).to_owned()))
            .chain(self.extra.iter().cloned())
            .collect()
    }
}

/// `[assistant]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AssistantConfig {
    /// Do without it.
    pub disabled: bool,
    /// Which Bcode to use.
    pub runtime: BcodeRuntime,
    /// An installed Bcode (`~` works).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bcode: Option<String>,
    /// The model at first, as `provider/model` (default: Bcode's).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How hard it thinks, for models that offer a choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// What it should know about your apps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// A file with more of that (`~` works).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions_file: Option<String>,
    /// Which of Bcode's own tools it may use.
    pub tools: AssistantTools,
}

/// bmodal's settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The `~/.modal.toml` profile (default: its active one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The env to start in: an `[env]` name or a Modal environment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_env: Option<String>,
    /// Refuse every write.
    pub read_only: bool,
    /// Appearance and behavior of the TUI.
    pub ui: UiConfig,
    /// The assistant.
    pub assistant: AssistantConfig,
    /// Named environments.
    pub env: BTreeMap<String, EnvConfig>,
    /// Key bindings: `[keys.<scope>] key = "action"`.
    pub keys: BTreeMap<String, BTreeMap<String, String>>,
}

/// An environment to work in.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Target {
    /// What to call it (`None`: the workspace's default, not known yet).
    pub name: Option<String>,
    /// The Modal environment (`None`: the workspace's default).
    pub environment: Option<String>,
    /// The credentials profile (`None`: the active one).
    pub profile: Option<String>,
    /// Whether it is configured as protected.
    pub protected: Option<bool>,
    /// Refuse writes.
    pub read_only: bool,
}

impl Target {
    /// Whether writes need the name typed, given whether this is the
    /// workspace's default environment.
    #[must_use]
    pub fn needs_typed_name(&self, is_default: bool) -> bool {
        self.protected.unwrap_or(is_default)
    }
}

impl Config {
    /// The environment called `name`: an `[env]` table, or else a Modal
    /// environment of that name.
    #[must_use]
    pub fn target(&self, name: Option<&str>) -> Target {
        let env = name.and_then(|n| self.env.get(n)).cloned();
        let env = env.unwrap_or_default();
        Target {
            name: name.map(str::to_owned),
            environment: env.environment.or_else(|| name.map(str::to_owned)),
            profile: env.profile.or_else(|| self.profile.clone()),
            protected: env.protected,
            read_only: self.read_only || env.read_only,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_come_from_tables_or_are_modal_environments() {
        let config: Config = toml::from_str(
            "profile = \"work\"\n[env.prod]\nenvironment = \"main\"\nprotected = true\n\
             [env.lab]\nprofile = \"home\"\nread_only = true\n",
        )
        .unwrap();
        let prod = config.target(Some("prod"));
        assert_eq!(prod.environment.as_deref(), Some("main"));
        assert_eq!(prod.profile.as_deref(), Some("work"));
        assert!(prod.needs_typed_name(false));
        let lab = config.target(Some("lab"));
        assert_eq!(lab.environment.as_deref(), Some("lab"));
        assert_eq!(lab.profile.as_deref(), Some("home"));
        assert!(lab.read_only);
        let dev = config.target(Some("dev"));
        assert_eq!(dev.environment.as_deref(), Some("dev"));
        assert!(!dev.needs_typed_name(false));
        // The workspace's default environment is guarded unless told not to.
        assert!(config.target(None).needs_typed_name(true));
    }
}
