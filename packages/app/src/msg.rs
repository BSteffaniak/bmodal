//! Messages from background work.

use bmodal_assistant_models::AssistantEvent;
use bmodal_client::feeds::FailuresEvent;
use bmodal_client::logs::LogLine;
use bmodal_client::models::{
    App, Container, Deployment, Environment, FailureReport, FunctionStats,
};
use bmodal_config::Loaded;

use crate::assistant::Backend;

/// Something happened. Answers carry the epoch or id they were asked in, so
/// late ones can be told apart.
#[derive(Debug)]
pub enum Msg {
    /// The program started.
    Start,
    /// An eighth of a second went by, while something on screen moves.
    Tick,
    /// A while went by: times on screen (`5m ago`) are out of date.
    Clock,
    /// Reading the terminal failed.
    InputError(std::io::Error),
    /// The configuration changed on disk.
    Config(Box<Result<Loaded, String>>),
    /// The workspace's name.
    Workspace(u64, Result<String, String>),
    /// Its environments.
    Environments(u64, Result<Vec<Environment>, String>),
    /// Apps.
    Apps(u64, Result<Vec<App>, String>),
    /// Containers.
    Containers(u64, Result<Vec<Container>, String>),
    /// An app's functions.
    Functions(String, Result<Vec<FunctionStats>, String>),
    /// An app's deployments.
    Deployments(String, Result<Vec<Deployment>, String>),
    /// Failure counts.
    Failing(u64, FailuresEvent),
    /// A function's failed calls.
    Failures(String, Result<FailureReport, String>),
    /// A log's first lines.
    LogLoaded(u64, Result<Vec<LogLine>, String>),
    /// New lines.
    LogLines(u64, Vec<LogLine>),
    /// No more are coming, and why if that is a problem.
    LogEnded(u64, Option<String>),
    /// The assistant is there, or why it is not.
    AssistantAttached(Result<Backend, String>),
    /// It reports something.
    Assistant(AssistantEvent),
    /// A write finished: what to say.
    Written(Result<String, String>),
}
