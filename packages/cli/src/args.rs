//! Command-line arguments.

use std::path::PathBuf;

use bmodal_client::logs::LogSource;
use clap::{Args, Parser, Subcommand, ValueEnum};

/// A terminal client for Modal.
///
/// Run without a command to open the full-screen interface.
#[derive(Debug, Parser)]
#[command(name = "bmodal", version, about, long_about = None)]
pub struct Cli {
    /// An `[env]` name from your config, or a Modal environment (default:
    /// `default_env`, your profile's, then the workspace's default).
    #[arg(short, long, global = true, env = "BMODAL_ENV")]
    pub env: Option<String>,
    /// Profile in ~/.modal.toml (default: the active one).
    #[arg(short, long, global = true)]
    pub profile: Option<String>,
    /// Refuse every write.
    #[arg(long, global = true)]
    pub read_only: bool,
    /// Print JSON instead of tables.
    #[arg(long, global = true)]
    pub json: bool,
    /// Apply this config file after the others (repeatable; later files win).
    #[arg(short, long, value_name = "FILE", global = true)]
    pub config: Vec<PathBuf>,
    /// The command (none opens the TUI).
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// `bmodal` commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Check credentials, the connection and the environment.
    Doctor,
    /// List the workspace's environments.
    Envs,
    /// List apps.
    Apps,
    /// Show an app's functions, with calls and failures, and its deployments.
    App {
        /// The app's name or id.
        app: String,
        /// How far back to count calls (at most 7d).
        #[arg(long, default_value = "24h")]
        since: String,
    },
    /// List running containers.
    Containers {
        /// Only this app's (name or id).
        app: Option<String>,
    },
    /// Show what is failing: every function with failures, or one app's
    /// failed calls with their exceptions.
    Failures {
        /// The app's name or id.
        app: Option<String>,
        /// Only this function.
        #[arg(short, long, requires = "app")]
        function: Option<String>,
        /// How far back to look (at most 7d).
        #[arg(long, default_value = "24h")]
        since: String,
        /// How many calls to show per function.
        #[arg(short = 'n', long, default_value_t = 5)]
        limit: usize,
        /// Print whole tracebacks.
        #[arg(short, long)]
        traceback: bool,
    },
    /// Print or follow logs.
    Logs(LogArgs),
    /// Stop an app for good.
    Stop {
        /// The app's name or id.
        app: String,
        /// Do not ask.
        #[arg(short, long)]
        yes: bool,
    },
    /// Stop a container (Modal reassigns its running inputs).
    StopContainer {
        /// The container's id (ta-…).
        container: String,
        /// Do not ask.
        #[arg(short, long)]
        yes: bool,
    },
    /// Redeploy an earlier version of an app.
    Rollback {
        /// The app's name or id.
        app: String,
        /// The version (see `bmodal app`).
        version: u32,
        /// Do not ask.
        #[arg(short, long)]
        yes: bool,
    },
    /// Show or create configuration.
    Config {
        /// What to do.
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

/// `bmodal config`.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print the config file and fragments directory paths.
    Path,
    /// Write a commented starter config if none exists.
    Init,
    /// Print the merged configuration; the files it came from go to stderr.
    Show,
    /// Print every scope and action with its keys (your `[keys]` applied).
    Keys,
}

/// `bmodal logs`.
#[derive(Debug, Args)]
pub struct LogArgs {
    /// An app's name, or an app, function, call or container id.
    pub target: String,
    /// Keep printing new lines.
    #[arg(short, long, conflicts_with = "until")]
    pub follow: bool,
    /// Start: a span ago (2h, 7d) or a local time (2026-01-31T14:05).
    #[arg(long)]
    pub since: Option<String>,
    /// End, like --since.
    #[arg(long)]
    pub until: Option<String>,
    /// The newest N entries (default: 100, or all with --since).
    #[arg(short = 'n', long)]
    pub tail: Option<u32>,
    /// Only entries containing this text.
    #[arg(long)]
    pub search: Option<String>,
    /// Only this source.
    #[arg(short, long)]
    pub source: Option<Source>,
    /// Prefix lines with their time and container.
    #[arg(short, long)]
    pub timestamps: bool,
}

/// `--source`.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Source {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
    /// Modal itself.
    System,
}

impl From<Source> for LogSource {
    fn from(source: Source) -> Self {
        match source {
            Source::Stdout => Self::Stdout,
            Source::Stderr => Self::Stderr,
            Source::System => Self::System,
        }
    }
}
