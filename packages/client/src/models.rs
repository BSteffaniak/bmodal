//! What bmodal shows, independent of the wire format.

use bmodal_proto::api;
use serde::Serialize;

/// Seconds since the Unix epoch; Modal sends `0` for "never".
pub type Timestamp = f64;

/// An app's lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppState {
    /// Deployed.
    Deployed,
    /// Running while its client is connected.
    Ephemeral,
    /// Running on its own.
    Detached,
    /// Being set up.
    Initializing,
    /// Winding down.
    Stopping,
    /// Stopped.
    Stopped,
    /// Disabled.
    Disabled,
    /// Something newer than this client.
    Unknown,
}

impl AppState {
    pub(crate) fn from_wire(state: i32) -> Self {
        use api::AppState as Wire;
        match Wire::try_from(state) {
            Ok(Wire::Deployed) => Self::Deployed,
            Ok(Wire::Ephemeral) => Self::Ephemeral,
            Ok(Wire::Detached | Wire::DetachedDisconnected) => Self::Detached,
            Ok(Wire::Initializing) => Self::Initializing,
            Ok(Wire::Stopping) => Self::Stopping,
            Ok(Wire::Stopped | Wire::Undeployed) => Self::Stopped,
            Ok(Wire::Disabled) => Self::Disabled,
            _ => Self::Unknown,
        }
    }

    /// The state's name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Deployed => "deployed",
            Self::Ephemeral => "ephemeral",
            Self::Detached => "detached",
            Self::Initializing => "initializing",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Disabled => "disabled",
            Self::Unknown => "unknown",
        }
    }

    /// Whether it can run anything.
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Deployed | Self::Ephemeral | Self::Detached)
    }
}

/// A Modal environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Environment {
    /// Its name.
    pub name: String,
    /// Whether it is the workspace's default.
    pub default: bool,
}

/// An app.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct App {
    /// `ap-…`.
    pub id: String,
    /// Its name (or description, for unnamed runs).
    pub name: String,
    /// Its state.
    pub state: AppState,
    /// Running containers.
    pub containers: i32,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it stopped (`0`: it has not).
    pub stopped_at: Timestamp,
}

/// A running container.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Container {
    /// `ta-…`.
    pub id: String,
    /// Its app.
    pub app_id: String,
    /// Its app's name.
    pub app: String,
    /// When it was requested.
    pub enqueued_at: Timestamp,
    /// When it started (`0`: still pending).
    pub started_at: Timestamp,
}

/// One function's calls and containers over a time window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FunctionStats {
    /// Its app.
    pub app_id: String,
    /// Its app's name.
    pub app: String,
    /// `fu-…`.
    pub function_id: String,
    /// Its name.
    pub function: String,
    /// Calls that finished.
    pub calls: u64,
    /// Calls that did not succeed, timeouts included.
    pub failed: u64,
    /// Containers that were active.
    pub containers: u64,
    /// Containers that ended with an error.
    pub container_errors: u64,
}

impl FunctionStats {
    /// Whether anything went wrong.
    #[must_use]
    pub const fn has_failures(&self) -> bool {
        self.failed > 0 || self.container_errors > 0
    }
}

/// One deployment of an app.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Deployment {
    /// Version number.
    pub version: u32,
    /// When.
    pub deployed_at: Timestamp,
    /// By whom.
    pub deployed_by: String,
    /// The version this one rolled back to, if it is a rollback.
    pub rolled_back_to: Option<u32>,
    /// Whether Modal allows rolling back to it.
    pub can_roll_back: bool,
    /// The commit it was deployed from.
    pub commit: Option<String>,
    /// Whether that checkout had uncommitted changes.
    pub dirty: bool,
}

/// How a call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CallOutcome {
    /// Every input succeeded.
    Succeeded,
    /// At least one input raised.
    Failed,
    /// At least one input ran out of time.
    TimedOut,
    /// Canceled.
    Canceled,
    /// Not finished.
    Running,
}

impl CallOutcome {
    /// The outcome's name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::TimedOut => "timed out",
            Self::Canceled => "canceled",
            Self::Running => "running",
        }
    }
}

/// One function call.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Call {
    /// `fc-…`.
    pub id: String,
    /// How it ended.
    pub outcome: CallOutcome,
    /// When it was made.
    pub created_at: Timestamp,
    /// When the shown input started.
    pub started_at: Timestamp,
    /// When it finished (`0`: it has not).
    pub finished_at: Timestamp,
    /// The container that ran it.
    pub container_id: String,
    /// All inputs, and how many did not succeed.
    pub inputs: i32,
    /// Inputs that failed or timed out.
    pub failed_inputs: i32,
}

impl Call {
    pub(crate) fn from_wire(info: api::FunctionCallInfo) -> Self {
        let total = |c: &Option<api::InputCategoryInfo>| c.as_ref().map_or(0, |c| c.total);
        let (failed, timeout, canceled, pending) = (
            total(&info.failed_inputs),
            total(&info.timeout_inputs),
            total(&info.cancelled_inputs),
            total(&info.pending_inputs),
        );
        let (outcome, inputs) = if failed > 0 {
            (CallOutcome::Failed, info.failed_inputs)
        } else if timeout > 0 {
            (CallOutcome::TimedOut, info.timeout_inputs)
        } else if canceled > 0 {
            (CallOutcome::Canceled, info.cancelled_inputs)
        } else if pending > 0 {
            (CallOutcome::Running, info.pending_inputs)
        } else {
            (CallOutcome::Succeeded, info.succeeded_inputs)
        };
        let input = inputs
            .and_then(|c| c.latest.into_iter().next())
            .unwrap_or_default();
        Self {
            id: info.function_call_id,
            outcome,
            created_at: info.created_at,
            started_at: input.started_at,
            finished_at: input.finished_at,
            container_id: input.task_id,
            inputs: info.total_inputs,
            failed_inputs: failed + timeout,
        }
    }

    /// Whether it ended badly.
    #[must_use]
    pub const fn is_failure(&self) -> bool {
        matches!(self.outcome, CallOutcome::Failed | CallOutcome::TimedOut)
    }
}

/// A failed call, with what its log says went wrong.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Failure {
    /// The call.
    pub call: Call,
    /// The exception (`ValueError: …`).
    pub error: String,
    /// Its traceback.
    pub traceback: Vec<String>,
}

/// Failed calls found for a function.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FailureReport {
    /// Newest first.
    pub failures: Vec<Failure>,
    /// Whether the search stopped at its limit, so older ones may exist.
    pub truncated: bool,
}
