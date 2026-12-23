//! The credentials Modal's own tools use, from `~/.modal.toml` (or
//! `$MODAL_CONFIG_PATH`), which `modal token new` writes. bmodal only reads
//! it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::ConfigError;

/// Modal's API server.
pub const DEFAULT_SERVER_URL: &str = "https://api.modal.com";

/// A Modal API token. Its `Debug` output never shows the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    /// `ak-…`.
    pub token_id: String,
    /// `as-…`.
    pub token_secret: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials").finish_non_exhaustive()
    }
}

/// What to connect with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// The profile's name, or `environment variables`.
    pub name: String,
    /// The token.
    pub credentials: Credentials,
    /// The API server.
    pub server_url: String,
    /// The profile's Modal environment, if it names one.
    pub environment: Option<String>,
}

/// One section of `~/.modal.toml`. Other settings in it are Modal's own.
#[derive(Deserialize)]
struct Section {
    token_id: Option<String>,
    token_secret: Option<String>,
    server_url: Option<String>,
    environment: Option<String>,
    #[serde(default)]
    active: bool,
}

impl Profile {
    /// Where Modal keeps credentials.
    #[must_use]
    pub fn path() -> PathBuf {
        env("MODAL_CONFIG_PATH").map_or_else(
            || dirs::home_dir().unwrap_or_default().join(".modal.toml"),
            PathBuf::from,
        )
    }

    /// The profile named `name`, or the one Modal's tools would use:
    /// `MODAL_TOKEN_ID` and `MODAL_TOKEN_SECRET`, then `MODAL_PROFILE`, then
    /// the active section of `~/.modal.toml`.
    ///
    /// # Errors
    ///
    /// * [`ConfigError`] if the file is unreadable or there is no such profile
    pub fn load(name: Option<&str>) -> Result<Self, ConfigError> {
        Self::load_from(&Self::path(), name, env)
    }

    /// [`Self::load`] with an explicit file and environment.
    ///
    /// # Errors
    ///
    /// * [`ConfigError`] if the file is unreadable or there is no such profile
    pub fn load_from(
        path: &Path,
        name: Option<&str>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        let server_url = env("MODAL_SERVER_URL");
        // A profile asked for by name beats a token in the environment.
        if name.is_none()
            && let (Some(token_id), Some(token_secret)) =
                (env("MODAL_TOKEN_ID"), env("MODAL_TOKEN_SECRET"))
        {
            return Ok(Self {
                name: "environment variables".to_owned(),
                credentials: Credentials {
                    token_id,
                    token_secret,
                },
                server_url: server_url.unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned()),
                environment: None,
            });
        }
        let missing = || ConfigError::NoCredentials {
            path: path.to_owned(),
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(missing()),
            Err(source) => {
                return Err(ConfigError::Read {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        let mut sections: BTreeMap<String, Section> =
            toml::from_str(&text).map_err(|e| ConfigError::Parse {
                path: path.to_owned(),
                message: e.message().to_owned(),
            })?;
        let wanted = name.map(str::to_owned).or_else(|| env("MODAL_PROFILE"));
        let name = match wanted {
            Some(name) if sections.contains_key(&name) => name,
            Some(name) => {
                return Err(ConfigError::UnknownProfile {
                    name,
                    path: path.to_owned(),
                    available: sections.into_keys().collect::<Vec<_>>().join(", "),
                });
            }
            None => sections
                .iter()
                .find(|(_, section)| section.active)
                .map(|(name, _)| name.clone())
                .or_else(|| {
                    sections
                        .contains_key("default")
                        .then(|| "default".to_owned())
                })
                .ok_or_else(missing)?,
        };
        let section = sections.remove(&name).ok_or_else(missing)?;
        let (Some(token_id), Some(token_secret)) = (section.token_id, section.token_secret) else {
            return Err(missing());
        };
        Ok(Self {
            name,
            credentials: Credentials {
                token_id,
                token_secret,
            },
            server_url: server_url
                .or(section.server_url)
                .unwrap_or_else(|| DEFAULT_SERVER_URL.to_owned()),
            environment: section.environment,
        })
    }
}

/// A non-empty environment variable.
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODAL_TOML: &str = r#"
[work]
token_id = "ak-work"
token_secret = "as-work"
environment = "dev"
active = true

[home]
token_id = "ak-home"
token_secret = "as-home"
loglevel = "DEBUG"
"#;

    fn file(text: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f.toml"), text).unwrap();
        dir
    }

    #[test]
    fn profiles_resolve_like_modals_own_tools() {
        let dir = file(MODAL_TOML);
        let path = dir.path().join("f.toml");
        let none = |_: &str| None;
        let active = Profile::load_from(&path, None, none).unwrap();
        assert_eq!(active.name, "work");
        assert_eq!(active.environment.as_deref(), Some("dev"));
        assert_eq!(active.server_url, DEFAULT_SERVER_URL);
        let vars = |key: &str| match key {
            "MODAL_TOKEN_ID" => Some("ak-env".to_owned()),
            "MODAL_TOKEN_SECRET" => Some("as-env".to_owned()),
            _ => None,
        };
        let from_env = Profile::load_from(&path, None, vars).unwrap();
        assert_eq!(from_env.credentials.token_id, "ak-env");
        let named = Profile::load_from(&path, Some("home"), vars).unwrap();
        assert_eq!(named.credentials.token_id, "ak-home");
        let error = Profile::load_from(&path, Some("nope"), none).unwrap_err();
        assert!(error.to_string().contains("home, work"), "{error}");
    }

    #[test]
    fn secrets_stay_out_of_debug_output_and_errors() {
        let dir = file("[work]\ntoken_id = \"ak-1\"\ntoken_secret = \"as-hidden\" oops\n");
        let path = dir.path().join("f.toml");
        let error = Profile::load_from(&path, None, |_| None).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("as-hidden"));
        let dir = file(MODAL_TOML);
        let profile = Profile::load_from(&dir.path().join("f.toml"), None, |_| None).unwrap();
        assert!(!format!("{profile:?}").contains("as-work"));
    }
}
