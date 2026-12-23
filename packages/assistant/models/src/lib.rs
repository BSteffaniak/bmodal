#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! What bmodal and its assistant say to each other, without Bcode, so that
//! the TUI builds without the assistant.

pub use bcode_session_bridge_assistant_models::{
    ConversationSummary, ModelChoice, Transcript, TranscriptItem,
};
use bmodal_client::Client;
use bmodal_client::format::Offset;
use bmodal_client::logs::LogScope;

/// What the assistant reports.
pub type AssistantEvent = bcode_session_bridge_assistant_models::AssistantEvent<HostQuery>;
/// A tool's question, and where to answer it.
pub type HostRequest = bcode_session_bridge_assistant_models::HostRequest<HostQuery>;

/// The environment the assistant works in: the one on screen.
#[derive(Debug, Clone)]
pub struct Place {
    /// The connection.
    pub client: Client,
    /// What bmodal calls the environment.
    pub name: String,
    /// The Modal environment (`None`: not known yet).
    pub environment: Option<String>,
    /// Changes with the environment. A question from an earlier one is
    /// refused.
    pub epoch: u64,
    /// How far back calls are counted on screen.
    pub window: String,
    /// The local UTC offset.
    pub offset: Offset,
}

/// What a tool asks the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostQuery {
    /// What is on screen.
    Screen,
    /// Show something.
    Open {
        /// The [`Place::epoch`] it was found in.
        epoch: u64,
        /// What.
        view: View,
    },
    /// Change something. The TUI asks the user first.
    Write {
        /// The [`Place::epoch`] it was found in.
        epoch: u64,
        /// What.
        write: Write,
    },
}

/// Something the TUI can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    /// The apps, only those matching a filter.
    Apps(String),
    /// An app's functions and deployments.
    App(String),
    /// The failing functions, only those matching a filter.
    Failures(String),
    /// The running containers, only those matching a filter.
    Containers(String),
    /// A log.
    Log {
        /// Its title.
        title: String,
        /// Whose.
        scope: LogScope,
    },
}

/// A write, waiting for a yes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Write {
    /// Stop an app.
    StopApp {
        /// Which.
        app_id: String,
        /// Its name.
        name: String,
    },
    /// Stop a container.
    StopContainer {
        /// Which.
        id: String,
        /// Its app's name.
        app: String,
    },
    /// Redeploy an earlier version.
    RollBack {
        /// Of which app.
        app_id: String,
        /// Its name.
        name: String,
        /// To which version.
        version: u32,
    },
}

impl Write {
    /// The question to ask.
    #[must_use]
    pub fn question(&self) -> String {
        match self {
            Self::StopApp { name, .. } => format!("Stop app {name}?"),
            Self::StopContainer { app, .. } => format!("Stop this container of {app}?"),
            Self::RollBack { name, version, .. } => format!("Roll {name} back to v{version}?"),
        }
    }

    /// What it means.
    #[must_use]
    pub const fn consequence(&self) -> &'static str {
        match self {
            Self::StopApp { .. } => {
                "Its containers are terminated and its deployment is gone for good. \
                 It has to be deployed again to come back."
            }
            Self::StopContainer { .. } => {
                "Inputs it is running are reassigned to another container."
            }
            Self::RollBack { .. } => {
                "Modal deploys that version again, as a new deployment. New calls use it."
            }
        }
    }

    /// The id it is about.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::StopApp { app_id, .. } | Self::RollBack { app_id, .. } => app_id,
            Self::StopContainer { id, .. } => id,
        }
    }
}

/// What goes along with a message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnContext {
    /// What is on screen.
    pub screen: serde_json::Value,
    /// The text being looked at (a traceback, log lines).
    pub focus: Option<String>,
}
