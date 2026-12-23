#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Configuration for `bmodal`, composed with `bmux_config_composition`, and
//! the credentials Modal's own tools use ([`credentials`]).
//!
//! Layers, lowest first:
//!
//! 1. Built-in defaults.
//! 2. The user file, `~/.config/bmodal/config.toml` (or `$BMODAL_CONFIG`).
//! 3. Fragments: every `*.toml` in `config.d/` next to the user file, in
//!    filename order.
//! 4. A project file, `./bmodal.toml`, which is *restricted*: it may set only
//!    [`PROJECT_KEYS`], so a checked-out repository can neither pick
//!    credentials nor lift a protection.
//! 5. Explicit files (`--config`, repeatable), in order.
//!
//! Tables merge recursively; scalars and arrays replace.

pub mod credentials;
pub mod models;

use std::path::{Path, PathBuf};

use bmux_config_composition::{
    DecodeDetail, Layer, LoadContext, Loader, PathSegment, Requirement, TomlCodec,
};
use toml::Table;

pub use credentials::{Credentials, Profile};
pub use models::{
    AssistantConfig, AssistantTools, BcodeRuntime, ColorMode, Config, EnvConfig, GlyphMode, Target,
    UiConfig,
};

/// The user config file's environment override.
pub const CONFIG_ENV: &str = "BMODAL_CONFIG";
/// The fragments directory, next to the user config file.
pub const FRAGMENTS_DIR: &str = "config.d";
/// The project file name, looked up in the current directory.
pub const PROJECT_FILE: &str = "bmodal.toml";
/// Top-level keys a project file may set.
pub const PROJECT_KEYS: [&str; 2] = ["default_env", "ui"];

/// What `bmodal config init` writes.
pub const STARTER: &str = include_str!("starter.toml");

/// Errors loading configuration or credentials.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A file could not be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// Writing a file failed.
    #[error("cannot write {path}: {source}")]
    Write {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// A file is not valid TOML. Carries only the parser's message: its
    /// context could quote a token.
    #[error("{path}: {message}")]
    Parse {
        /// The file.
        path: PathBuf,
        /// What is wrong.
        message: String,
    },
    /// The merged configuration is invalid.
    #[error("invalid configuration: {0}")]
    Invalid(String),
    /// A layer could not be read or parsed.
    #[error("{origin}: {kind}{location}")]
    Layer {
        /// The file or layer.
        origin: String,
        /// What went wrong.
        kind: String,
        /// ` at line L, column C` for syntax errors.
        location: String,
    },
    /// A value has the wrong shape.
    #[error("{origin}: invalid value at `{key}`: {detail}")]
    Decode {
        /// The file or layer that set it.
        origin: String,
        /// Dotted key path.
        key: String,
        /// What is wrong.
        detail: String,
    },
    /// No config directory could be determined.
    #[error("cannot determine the config directory (is $HOME set?)")]
    NoConfigDir,
    /// The requested profile is not in the credentials file.
    #[error("no profile {name:?} in {path} (it has: {available})")]
    UnknownProfile {
        /// The requested name.
        name: String,
        /// The credentials file.
        path: PathBuf,
        /// What the file has.
        available: String,
    },
    /// No credentials anywhere.
    #[error(
        "no Modal credentials: run `modal token new`, or set MODAL_TOKEN_ID and \
         MODAL_TOKEN_SECRET (looked in {path})"
    )]
    NoCredentials {
        /// The credentials file looked for.
        path: PathBuf,
    },
}

/// A loaded configuration plus where it came from.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    /// The merged config.
    pub config: Config,
    /// Files that contributed, lowest layer first.
    pub sources: Vec<PathBuf>,
    /// Non-fatal problems (ignored project keys).
    pub warnings: Vec<String>,
}

/// The user config file path (`$BMODAL_CONFIG` overrides).
///
/// # Errors
///
/// * [`ConfigError::NoConfigDir`] if no config directory can be determined
pub fn user_config_path() -> Result<PathBuf, ConfigError> {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(path) = var(CONFIG_ENV) {
        return Ok(PathBuf::from(path));
    }
    var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .map(|dir| dir.join("bmodal").join("config.toml"))
        .ok_or(ConfigError::NoConfigDir)
}

/// The file bmodal remembers things in between runs
/// (`~/.local/state/bmodal/state.toml`).
#[must_use]
pub fn state_path() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".local").join("state")))
        .map(|dir| dir.join("bmodal").join("state.toml"))
}

/// `path` with a leading `~/` replaced by the home directory.
#[must_use]
pub fn expand_home(path: &str) -> PathBuf {
    path.strip_prefix("~/")
        .and_then(|rest| dirs::home_dir().map(|home| home.join(rest)))
        .unwrap_or_else(|| PathBuf::from(path))
}

/// Write [`STARTER`] to the user config file unless there is one. Returns its
/// path and whether it was written.
///
/// # Errors
///
/// * [`ConfigError::NoConfigDir`] if no config directory can be determined
/// * [`ConfigError::Write`] if the file cannot be written
pub fn init() -> Result<(PathBuf, bool), ConfigError> {
    use std::io::Write as _;

    let path = user_config_path()?;
    let failed = |source| ConfigError::Write {
        path: path.clone(),
        source,
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    match std::fs::File::create_new(&path) {
        Ok(mut file) => {
            file.write_all(STARTER.as_bytes()).map_err(failed)?;
            Ok((path, true))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok((path, false)),
        Err(e) => Err(failed(e)),
    }
}

/// Which layers to load.
#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    /// The user file (`None` skips it).
    pub user: Option<PathBuf>,
    /// The fragments directory (`None` skips it).
    pub fragments: Option<PathBuf>,
    /// The project file (`None` skips it).
    pub project: Option<PathBuf>,
    /// Explicit files, applied last in order; each must exist.
    pub explicit: Vec<PathBuf>,
}

impl LoadOptions {
    /// The standard layers: user file, its `config.d/`, `./bmodal.toml`, and
    /// `explicit`.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::NoConfigDir`] if no config directory can be determined
    pub fn standard(explicit: Vec<PathBuf>) -> Result<Self, ConfigError> {
        let user = user_config_path()?;
        Ok(Self {
            fragments: user.parent().map(|dir| dir.join(FRAGMENTS_DIR)),
            user: Some(user),
            project: std::env::current_dir().ok().map(|d| d.join(PROJECT_FILE)),
            explicit,
        })
    }

    /// Modification times of every file that exists, to notice changes.
    #[must_use]
    pub fn fingerprint(&self) -> Vec<(PathBuf, Option<std::time::SystemTime>)> {
        let mut paths: Vec<PathBuf> = [&self.user, &self.project]
            .into_iter()
            .flatten()
            .chain(&self.explicit)
            .cloned()
            .collect();
        if let Some(entries) = self.fragments.as_ref().and_then(|d| d.read_dir().ok()) {
            paths.extend(entries.flatten().map(|entry| entry.path()));
        }
        paths.sort();
        paths
            .into_iter()
            .map(|path| {
                let modified = path.metadata().and_then(|m| m.modified()).ok();
                (path, modified)
            })
            .collect()
    }
}

/// Load the layers `options` names.
///
/// # Errors
///
/// * [`ConfigError`] if a file cannot be read or parsed, an explicit file
///   is missing, or the merged result is invalid
#[allow(clippy::too_many_lines)] // every layer, in order, in one place
pub fn load_with(options: &LoadOptions) -> Result<Loaded, ConfigError> {
    let defaults =
        toml::to_string(&Config::default()).map_err(|e| ConfigError::Invalid(e.to_string()))?;
    let mut builder = Loader::builder().layer("built-in defaults", Layer::Text(defaults));
    let mut warnings = Vec::new();

    if let Some(user) = &options.user {
        let requirement = if std::env::var_os(CONFIG_ENV).is_some() {
            must_exist(user)?;
            Requirement::Required
        } else {
            Requirement::Optional
        };
        builder = builder.layer(
            "user config",
            Layer::File {
                path: user.clone(),
                requirement,
            },
        );
    }
    if let Some(fragments) = &options.fragments {
        builder = builder.layer(
            "config.d",
            Layer::Fragments {
                directory: fragments.clone(),
                extension: "toml".to_owned(),
                requirement: Requirement::Optional,
            },
        );
    }
    if let Some(project) = &options.project
        && let Some(text) = restricted_project(project, options.user.as_deref(), &mut warnings)?
    {
        builder = builder.layer(project.display().to_string(), Layer::Text(text));
    }
    for (i, path) in options.explicit.iter().enumerate() {
        must_exist(path)?;
        builder = builder.layer(
            format!("--config #{}", i + 1),
            Layer::File {
                path: path.clone(),
                requirement: Requirement::Required,
            },
        );
    }

    let names = |sources: &[bmux_config_composition::Source],
                 id: Option<bmux_config_composition::SourceId>| {
        id.and_then(|id| sources.iter().find(|s| s.id == id))
            .map_or_else(
                || "configuration".to_owned(),
                |s| {
                    s.path
                        .as_ref()
                        .map_or_else(|| s.layer.clone(), |p| p.display().to_string())
                },
            )
    };
    let layer_error = |e: bmux_config_composition::Error,
                       sources: &[bmux_config_composition::Source]| {
        ConfigError::Layer {
            origin: names(sources, e.source),
            kind: format!("{:?}", e.kind),
            location: e
                .location
                .map_or_default(|l| format!(" at line {}, column {}", l.line, l.column)),
        }
    };
    let loader = builder.build().map_err(|e| layer_error(e, &[]))?;
    let cwd = std::env::current_dir().map_err(|source| ConfigError::Read {
        path: PathBuf::from("."),
        source,
    })?;
    let context =
        LoadContext::new(cwd, std::env::vars().collect()).map_err(|e| layer_error(e, &[]))?;
    let captured = loader.capture(&context).map_err(|e| layer_error(e, &[]))?;
    let sources = captured.sources().to_vec();
    let resolved = captured
        .resolve(&TomlCodec)
        .map_err(|e| layer_error(e, &sources))?;
    let config: Config = resolved
        .decode_located()
        .map_err(|failure| ConfigError::Decode {
            origin: names(&sources, failure.error.source),
            key: dotted(&failure.path),
            detail: describe(&failure.detail),
        })?;
    validate(&config)?;
    let sources = sources.iter().filter_map(|s| s.path.clone()).collect();
    Ok(Loaded {
        config,
        sources,
        warnings,
    })
}

/// A file someone named has to be there.
fn must_exist(path: &Path) -> Result<(), ConfigError> {
    if path.is_file() {
        return Ok(());
    }
    Err(ConfigError::Read {
        path: path.to_owned(),
        source: std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"),
    })
}

/// The project file's text with keys outside [`PROJECT_KEYS`] removed.
fn restricted_project(
    path: &Path,
    user: Option<&Path>,
    warnings: &mut Vec<String>,
) -> Result<Option<String>, ConfigError> {
    let Some(mut table) = read_table(path)? else {
        return Ok(None);
    };
    let ignored: Vec<String> = table
        .keys()
        .filter(|k| !PROJECT_KEYS.contains(&k.as_str()))
        .cloned()
        .collect();
    for key in &ignored {
        table.remove(key);
        warnings.push(format!(
            "{}: `{key}` is ignored in project files (set it in {})",
            path.display(),
            user.map_or_else(|| "the user config".to_owned(), |p| p.display().to_string())
        ));
    }
    toml::to_string(&table)
        .map(Some)
        .map_err(|e| ConfigError::Invalid(e.to_string()))
}

fn read_table(path: &Path) -> Result<Option<Table>, ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    text.parse::<Table>()
        .map(Some)
        .map_err(|e| ConfigError::Parse {
            path: path.to_owned(),
            message: e.message().to_owned(),
        })
}

fn dotted(path: &[PathSegment]) -> String {
    let mut out = String::new();
    for segment in path {
        match segment {
            PathSegment::Key(key) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(key);
            }
            PathSegment::Index(i) => {
                out.push('[');
                out.push_str(&i.to_string());
                out.push(']');
            }
        }
    }
    if out.is_empty() {
        out.push_str("<root>");
    }
    out
}

fn describe(detail: &DecodeDetail) -> String {
    match detail {
        DecodeDetail::UnknownField { field, expected } => {
            format!("unknown field `{field}`, expected one of {expected:?}")
        }
        DecodeDetail::MissingField { field } => format!("missing field `{field}`"),
        DecodeDetail::InvalidType { expected } => format!("invalid type, expected {expected}"),
        DecodeDetail::InvalidValue { expected } => format!("invalid value, expected {expected}"),
        DecodeDetail::UnknownVariant { expected } => {
            format!("unknown variant, expected one of {expected:?}")
        }
        _ => "invalid value".to_owned(),
    }
}

fn validate(config: &Config) -> Result<(), ConfigError> {
    for (key, value) in [
        ("ui.refresh_secs", config.ui.refresh_secs),
        ("ui.stats_refresh_secs", config.ui.stats_refresh_secs),
        ("ui.failed_calls", config.ui.failed_calls as u64),
        ("ui.log_tail", u64::from(config.ui.log_tail)),
        ("ui.log_buffer", config.ui.log_buffer as u64),
    ] {
        if value == 0 {
            return Err(ConfigError::Invalid(format!("{key} must be at least 1")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn layers_merge_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let user = write(
            dir.path(),
            "config.toml",
            "default_env = \"dev\"\n[env.prod]\nenvironment = \"main\"\nprotected = true\n",
        );
        write(
            dir.path(),
            "config.d/10-a.toml",
            "[ui]\ntheme = \"paper\"\n",
        );
        write(
            dir.path(),
            "config.d/20-b.toml",
            "[env.prod]\nread_only = true\n[ui]\ntheme = \"aurora\"\n",
        );
        let explicit = write(dir.path(), "x.toml", "default_env = \"prod\"\n");
        let loaded = load_with(&LoadOptions {
            user: Some(user),
            fragments: Some(dir.path().join(FRAGMENTS_DIR)),
            project: None,
            explicit: vec![explicit],
        })
        .unwrap();
        let config = loaded.config;
        assert_eq!(config.default_env.as_deref(), Some("prod"));
        assert_eq!(config.ui.theme, "aurora");
        let prod = &config.env["prod"];
        assert_eq!(prod.environment.as_deref(), Some("main"));
        assert_eq!((prod.protected, prod.read_only), (Some(true), true));
        assert_eq!(loaded.sources.len(), 4);
    }

    #[test]
    fn a_project_file_cannot_pick_credentials_or_lift_protection() {
        let dir = tempfile::tempdir().unwrap();
        let project = write(
            dir.path(),
            PROJECT_FILE,
            "profile = \"other\"\ndefault_env = \"dev\"\n[env.prod]\nprotected = false\n\
             [keys.global]\nstop = \"enter\"\n",
        );
        let loaded = load_with(&LoadOptions {
            project: Some(project),
            ..LoadOptions::default()
        })
        .unwrap();
        assert_eq!(loaded.config.default_env.as_deref(), Some("dev"));
        assert_eq!(loaded.config.profile, None);
        assert!(loaded.config.env.is_empty());
        assert!(loaded.config.keys.is_empty());
        assert_eq!(loaded.warnings.len(), 3, "{:?}", loaded.warnings);
    }

    #[test]
    fn mistakes_are_named() {
        let dir = tempfile::tempdir().unwrap();
        for (text, expected) in [
            ("readonly = true\n", "readonly"),
            ("[ui]\ncolor = \"pink\"\n", "ui.color"),
            ("[ui]\nrefresh_secs = 0\n", "ui.refresh_secs"),
        ] {
            let path = write(dir.path(), "c.toml", text);
            let error = load_with(&LoadOptions {
                explicit: vec![path],
                ..LoadOptions::default()
            })
            .unwrap_err()
            .to_string();
            assert!(error.contains(expected), "{text:?}: {error}");
        }
        let missing = load_with(&LoadOptions {
            explicit: vec![dir.path().join("gone.toml")],
            ..LoadOptions::default()
        });
        assert!(missing.unwrap_err().to_string().contains("gone.toml"));
    }

    #[test]
    fn the_starter_file_changes_nothing_and_its_examples_are_valid() {
        let defaults: Config = toml::from_str("").unwrap();
        assert_eq!(toml::from_str::<Config>(STARTER).unwrap(), defaults);
        // Uncomment every setting (`#key` or `#[table]`; prose has a space).
        let all: String = STARTER
            .lines()
            .map(|l| match l.strip_prefix('#') {
                Some(rest) if !rest.starts_with(' ') => format!("{rest}\n"),
                _ => format!("{l}\n"),
            })
            .collect();
        let config: Config = toml::from_str(&all).unwrap();
        assert!(!config.env.is_empty() && !config.keys.is_empty());
    }
}
