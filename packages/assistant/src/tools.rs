//! What the assistant can do: read Modal directly, and ask the TUI for the
//! rest. A write is found in the environment on screen, so that the question
//! the user answers is about the right one, and done by the TUI.

use std::fmt::Write as _;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use bcode_session_bridge_assistant::tools::{run, schema};
use bcode_session_bridge_assistant::{Host, ToolError, ToolSpec, Tools};
use bmodal_assistant_models::{HostQuery, Place, View, Write};
use bmodal_client::format::{ago, datetime, log_time, now, parse_span, parse_when};
use bmodal_client::logs::{LogLine, LogScope, LogSource, last_exception};
use bmodal_client::models::{App, Call, Container, FunctionStats};
use bmodal_client::{ClientError, MAX_LOG_WINDOW, MAX_STATS_WINDOW, Window, sort_worst_first};
use futures_util::StreamExt as _;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

/// How long counting every app's failures may take. The rest is reported as
/// not read.
const SWEEP: Duration = Duration::from_secs(100);
/// Most rows of one list.
const MAX_ROWS: usize = 200;
/// Failed calls looked up unless asked for more, and at most.
const CALLS: (usize, usize) = (5, 20);
/// Log entries read unless asked for more, and at most.
const ENTRIES: (u32, u32) = (200, 2000);

/// bmodal's tools. Cloning shares them.
#[derive(Debug, Clone)]
pub struct ModalTools {
    host: Host<HostQuery>,
    place: Arc<RwLock<Place>>,
}

#[derive(Deserialize, JsonSchema)]
struct Nothing {}

#[derive(Deserialize, JsonSchema)]
struct ListApps {
    /// Only apps whose name contains this.
    search: Option<String>,
    /// Also apps that stopped.
    stopped: Option<bool>,
    /// The Modal environment (default: the one on screen).
    environment: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct GetApp {
    /// Its name or `ap-` id.
    app: String,
    /// How far back to count calls: `1h`, `24h`, at most `7d` (default: as on screen).
    window: Option<String>,
    /// The Modal environment (default: the one on screen).
    environment: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct ListContainers {
    /// Only this app's: its name or `ap-` id.
    app: Option<String>,
    /// The Modal environment (default: the one on screen).
    environment: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct ListFailures {
    /// How far back to count: `1h`, `24h`, at most `7d` (default: as on screen).
    window: Option<String>,
    /// The Modal environment (default: the one on screen).
    environment: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct FailedCalls {
    /// The app's name or `ap-` id.
    app: String,
    /// The function's name or `fu-` id.
    function: String,
    /// How far back to look: `1h`, `24h`, at most `7d` (default: as on screen).
    window: Option<String>,
    /// How many calls, newest first (default 5, at most 20).
    limit: Option<u32>,
    /// The Modal environment (default: the one on screen).
    environment: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct GetCall {
    /// Its `fc-` id.
    call: String,
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Source {
    Stdout,
    Stderr,
    System,
}

#[derive(Deserialize, JsonSchema)]
struct ReadLog {
    /// Whose: an app's name, or an app (`ap-`), function (`fu-`), call (`fc-`) or container
    /// (`ta-`) id.
    target: String,
    /// From when: a span ago (`2h`) or local time (`2026-01-31T14:05`). Default: the newest.
    since: Option<String>,
    /// Until when, written the same way (default: now).
    until: Option<String>,
    /// Only entries containing this text.
    search: Option<String>,
    /// Only this source.
    source: Option<Source>,
    /// How many entries, the newest of the period (default 200, at most 2000).
    limit: Option<u32>,
    /// The Modal environment (default: the one on screen).
    environment: Option<String>,
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum What {
    /// The apps matching `target`, or all.
    Apps,
    /// The functions and deployments of the app `target`.
    App,
    /// The failing functions matching `target`, or all.
    Failures,
    /// The containers matching `target`, or all.
    Containers,
    /// The log of `target`: an app's name, or an app, function, call or container id.
    Log,
}

#[derive(Deserialize, JsonSchema)]
struct Open {
    /// What to show.
    view: What,
    /// Of what, or a filter.
    target: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct StopApp {
    /// Its name or `ap-` id.
    app: String,
}

#[derive(Deserialize, JsonSchema)]
struct StopContainer {
    /// Its `ta-` id.
    container: String,
}

#[derive(Deserialize, JsonSchema)]
struct RollBack {
    /// The app's name or `ap-` id.
    app: String,
    /// The version to deploy again, from `get_app`.
    version: u32,
}

const fn spec(
    name: &'static str,
    read_only: bool,
    description: &'static str,
    schema: fn() -> Value,
) -> ToolSpec {
    ToolSpec {
        name,
        description,
        read_only,
        schema,
    }
}

const SPECS: &[ToolSpec] = &[
    spec(
        "read_screen",
        true,
        "What the user has on screen in bmodal now.",
        schema::<Nothing>,
    ),
    spec(
        "open",
        true,
        "Show something in the user's bmodal: a list, an app or a log.",
        schema::<Open>,
    ),
    spec(
        "list_environments",
        true,
        "The workspace's Modal environments.",
        schema::<Nothing>,
    ),
    spec(
        "list_apps",
        true,
        "An environment's apps with their running containers, busiest first.",
        schema::<ListApps>,
    ),
    spec(
        "get_app",
        true,
        "An app's functions (calls, failures, containers) and its deployments, newest first.",
        schema::<GetApp>,
    ),
    spec(
        "list_containers",
        true,
        "Running containers, newest first.",
        schema::<ListContainers>,
    ),
    spec(
        "list_failures",
        true,
        "Every function with failed calls or crashed containers, worst first. Reads five apps a \
         second; use get_app for one app.",
        schema::<ListFailures>,
    ),
    spec(
        "failed_calls",
        true,
        "A function's newest failed calls with their exceptions and tracebacks.",
        schema::<FailedCalls>,
    ),
    spec(
        "get_call",
        true,
        "One function call: how it ended, when, and the exception it logged.",
        schema::<GetCall>,
    ),
    spec(
        "read_log",
        true,
        "The newest log lines of an app, function, call or container, oldest first.",
        schema::<ReadLog>,
    ),
    spec(
        "stop_app",
        false,
        "Stop an app on screen's environment for good, once the user confirms.",
        schema::<StopApp>,
    ),
    spec(
        "stop_container",
        false,
        "Stop a container in the environment on screen, once the user confirms. Its inputs go to \
         another one.",
        schema::<StopContainer>,
    ),
    spec(
        "roll_back",
        false,
        "Deploy an earlier version of an app again in the environment on screen, once the user \
         confirms.",
        schema::<RollBack>,
    ),
];

fn failed(error: &ClientError) -> ToolError {
    let code = match error {
        ClientError::NotFound(_) => "NOT_FOUND",
        _ => "MODAL",
    };
    ToolError::new(code, error.to_string())
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new("INVALID_ARGUMENTS", message)
}

/// `2026-01-31 14:05:09 (5m ago)`, or nothing for never.
fn when(place: &Place, time: f64) -> Option<String> {
    (time > 0.0).then(|| format!("{} ({})", datetime(time, place.offset), ago(time, now())))
}

fn window(place: &Place, asked: Option<&str>) -> Result<(String, Window), ToolError> {
    let text = asked.unwrap_or(&place.window);
    let span = parse_span(text)
        .filter(|span| *span <= MAX_STATS_WINDOW)
        .ok_or_else(|| invalid(format!("window {text:?} is not a span of at most 7d")))?;
    Ok((text.to_owned(), Window::last(span)))
}

/// Containing `search`, ignoring case.
fn matches(text: &str, search: Option<&str>) -> bool {
    search.is_none_or(|s| text.to_lowercase().contains(&s.to_lowercase()))
}

/// The one app called `name`, or with that id. A live one is meant before one
/// that stopped.
fn find_app<'a>(apps: &'a [App], name: &str) -> Result<&'a App, ToolError> {
    let mut found: Vec<&App> = apps
        .iter()
        .filter(|a| a.id == name || a.name == name)
        .collect();
    if found.iter().any(|a| a.state.is_live()) {
        found.retain(|a| a.state.is_live());
    }
    match found[..] {
        [app] => Ok(app),
        [] => {
            let near: Vec<&str> = apps
                .iter()
                .filter(|a| matches(&a.name, Some(name)))
                .map(|a| a.name.as_str())
                .take(10)
                .collect();
            let hint = if near.is_empty() {
                String::new()
            } else {
                format!(" (there is {})", near.join(", "))
            };
            Err(ToolError::new(
                "NOT_FOUND",
                format!("no app {name:?} in this environment{hint}"),
            ))
        }
        _ => {
            let ids: Vec<&str> = found.iter().map(|a| a.id.as_str()).collect();
            Err(ToolError::new(
                "AMBIGUOUS",
                format!("several apps are called {name:?}: {}", ids.join(", ")),
            ))
        }
    }
}

fn app_row(place: &Place, app: &App) -> Value {
    json!({
        "id": app.id,
        "name": app.name,
        "state": app.state.label(),
        "containers": app.containers,
        "created": when(place, app.created_at),
        "stopped": when(place, app.stopped_at),
    })
}

fn container_row(place: &Place, container: &Container) -> Value {
    json!({
        "id": container.id,
        "app": container.app,
        "app_id": container.app_id,
        "requested": when(place, container.enqueued_at),
        "started": when(place, container.started_at),
    })
}

fn function_row(function: &FunctionStats) -> Value {
    json!({
        "app": function.app,
        "function": function.function,
        "id": function.function_id,
        "calls": function.calls,
        "failed": function.failed,
        "containers": function.containers,
        "container_errors": function.container_errors,
    })
}

fn call_row(place: &Place, call: &Call) -> Value {
    json!({
        "id": call.id,
        "outcome": call.outcome.label(),
        "made": when(place, call.created_at),
        "started": when(place, call.started_at),
        "finished": when(place, call.finished_at),
        "container": call.container_id,
        "inputs": call.inputs,
        "failed_inputs": call.failed_inputs,
    })
}

/// The first rows of a list, and how many there are.
fn rows(name: &str, all: &[Value]) -> Value {
    let shown = &all[..all.len().min(MAX_ROWS)];
    json!({ name: shown, "total": all.len(), "cut": shown.len() < all.len() })
}

fn log_text(place: &Place, lines: &[LogLine]) -> String {
    let mut out = String::new();
    for line in lines {
        let time = log_time(line.time, place.offset);
        let source = line.source.label();
        let _ = writeln!(out, "{time} {source} {}", line.text);
    }
    out
}

impl ModalTools {
    /// Tools that work in `place` and ask through `host`.
    #[must_use]
    pub fn new(host: Host<HostQuery>, place: Place) -> Self {
        Self {
            host,
            place: Arc::new(RwLock::new(place)),
        }
    }

    /// Work somewhere else from now on.
    pub fn set_place(&self, place: Place) {
        *self.place.write().unwrap_or_else(PoisonError::into_inner) = place;
    }

    fn place(&self) -> Place {
        self.place
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The place, and the environment asked for or else its own.
    fn within(&self, asked: Option<String>) -> Result<(Place, String), ToolError> {
        let place = self.place();
        let environment = asked
            .filter(|e| !e.is_empty())
            .or_else(|| place.environment.clone())
            .ok_or_else(|| {
                ToolError::new("UNAVAILABLE", "bmodal is still loading the environments")
            })?;
        Ok((place, environment))
    }

    async fn environments(&self) -> Result<Value, ToolError> {
        let place = self.place();
        let all = place.client.environments().await.map_err(|e| failed(&e))?;
        Ok(json!({ "environments": all, "on_screen": place.environment }))
    }

    async fn list_apps(&self, input: ListApps) -> Result<Value, ToolError> {
        let (place, environment) = self.within(input.environment)?;
        let apps = place.client.apps(&environment).await;
        let found: Vec<Value> = apps
            .map_err(|e| failed(&e))?
            .iter()
            .filter(|a| input.stopped.unwrap_or(false) || a.state.is_live())
            .filter(|a| matches(&a.name, input.search.as_deref()))
            .map(|a| app_row(&place, a))
            .collect();
        Ok(rows("apps", &found))
    }

    async fn get_app(&self, input: GetApp) -> Result<Value, ToolError> {
        let (place, environment) = self.within(input.environment)?;
        let (over, window) = window(&place, input.window.as_deref())?;
        let client = &place.client;
        let apps = client.apps(&environment).await.map_err(|e| failed(&e))?;
        let app = find_app(&apps, &input.app)?;
        let functions = client
            .function_stats(&app.id, &app.name, window)
            .await
            .map_err(|e| failed(&e))?;
        let deployments = client.deployments(&app.id).await.map_err(|e| failed(&e))?;
        let deployments: Vec<Value> = deployments
            .iter()
            .take(20)
            .map(|d| {
                json!({
                    "version": d.version,
                    "deployed": when(&place, d.deployed_at),
                    "by": d.deployed_by,
                    "commit": d.commit,
                    "uncommitted_changes": d.dirty,
                    "rollback_to": d.rolled_back_to,
                    "can_roll_back": d.can_roll_back,
                })
            })
            .collect();
        Ok(json!({
            "app": app_row(&place, app),
            "window": over,
            "functions": functions.iter().map(function_row).collect::<Vec<_>>(),
            "deployments": deployments,
        }))
    }

    async fn list_containers(&self, input: ListContainers) -> Result<Value, ToolError> {
        let (place, environment) = self.within(input.environment)?;
        let client = &place.client;
        let app_id = match &input.app {
            Some(app) => {
                let apps = client.apps(&environment).await.map_err(|e| failed(&e))?;
                Some(find_app(&apps, app)?.id.clone())
            }
            None => None,
        };
        let containers = client.containers(&environment, app_id.as_deref()).await;
        let containers: Vec<Value> = containers
            .map_err(|e| failed(&e))?
            .iter()
            .map(|c| container_row(&place, c))
            .collect();
        Ok(rows("containers", &containers))
    }

    async fn list_failures(&self, input: ListFailures) -> Result<Value, ToolError> {
        let (place, environment) = self.within(input.environment)?;
        let (over, window) = window(&place, input.window.as_deref())?;
        let apps = place.client.apps(&environment).await;
        let apps = apps.map_err(|e| failed(&e))?;
        let live = apps.iter().filter(|a| a.state.is_live()).count();
        let mut stats = std::pin::pin!(place.client.stats(&apps, window));
        let deadline = tokio::time::Instant::now() + SWEEP;
        let (mut functions, mut errors, mut read) = (Vec::new(), Vec::new(), 0);
        while let Ok(Some(app)) = tokio::time::timeout_at(deadline, stats.next()).await {
            read += 1;
            match app.functions {
                Ok(all) => functions.extend(all.into_iter().filter(FunctionStats::has_failures)),
                Err(e) => errors.push(format!("{}: {e}", app.app)),
            }
        }
        sort_worst_first(&mut functions);
        let found: Vec<Value> = functions.iter().map(function_row).collect();
        let mut out = rows("functions", &found);
        out["window"] = json!(over);
        out["apps_read"] = json!(read);
        out["apps_live"] = json!(live);
        out["errors"] = json!(errors);
        Ok(out)
    }

    async fn failed_calls(&self, input: FailedCalls) -> Result<Value, ToolError> {
        let (place, environment) = self.within(input.environment)?;
        let (over, window) = window(&place, input.window.as_deref())?;
        let client = &place.client;
        let apps = client.apps(&environment).await.map_err(|e| failed(&e))?;
        let app = find_app(&apps, &input.app)?;
        let functions = client
            .function_stats(&app.id, &app.name, window)
            .await
            .map_err(|e| failed(&e))?;
        let function = functions
            .iter()
            .find(|f| [&f.function, &f.function_id].contains(&&input.function))
            .ok_or_else(|| {
                let names: Vec<&str> = functions.iter().map(|f| f.function.as_str()).collect();
                let has = names.join(", ");
                let message = format!("{} has no function {:?}: {has}", app.name, input.function);
                ToolError::new("NOT_FOUND", message)
            })?;
        let limit = input.limit.map_or(CALLS.0, |n| {
            usize::try_from(n).unwrap_or(CALLS.1).clamp(1, CALLS.1)
        });
        let report = client
            .failures(&app.id, &function.function_id, window, limit)
            .await
            .map_err(|e| failed(&e))?;
        let calls: Vec<Value> = report
            .failures
            .iter()
            .map(|f| {
                let mut row = call_row(&place, &f.call);
                row["error"] = json!(f.error);
                row["traceback"] = json!(f.traceback.join("\n"));
                row
            })
            .collect();
        Ok(json!({
            "function": function_row(function),
            "window": over,
            "calls": calls,
            "older_ones_may_exist": report.truncated,
        }))
    }

    async fn get_call(&self, input: GetCall) -> Result<Value, ToolError> {
        let (place, environment) = self.within(None)?;
        let client = &place.client;
        let scope = client.resolve(&input.call, &environment).await;
        let scope = scope.map_err(|e| failed(&e))?.scope;
        let (Some(function_id), Some(call_id)) = (&scope.function_id, &scope.call_id) else {
            return Err(invalid(format!("{:?} is not a call id (fc-…)", input.call)));
        };
        let call = client.call(function_id, call_id).await;
        let mut row = call_row(&place, &call.map_err(|e| failed(&e))?);
        row["function_id"] = json!(function_id);
        row["app_id"] = json!(scope.app_id);
        let log = client.tail(&scope, ENTRIES.1).await;
        if let Some((error, traceback)) = last_exception(&log.map_err(|e| failed(&e))?.lines) {
            row["error"] = json!(error);
            row["traceback"] = json!(traceback.join("\n"));
        }
        Ok(row)
    }

    async fn read_log(&self, input: ReadLog) -> Result<Value, ToolError> {
        let (place, environment) = self.within(input.environment)?;
        let moment = |text: &Option<String>| -> Result<Option<SystemTime>, ToolError> {
            text.as_deref()
                .map(|text| {
                    parse_when(text, place.offset).ok_or_else(|| {
                        invalid(format!(
                            "cannot read time {text:?} (try 2h or 2026-01-31T14:05)"
                        ))
                    })
                })
                .transpose()
        };
        let (since, until) = (moment(&input.since)?, moment(&input.until)?);
        let resolved = place.client.resolve(&input.target, &environment).await;
        let scope = LogScope {
            source: input.source.map(|source| match source {
                Source::Stdout => LogSource::Stdout,
                Source::Stderr => LogSource::Stderr,
                Source::System => LogSource::System,
            }),
            search: input.search,
            ..resolved.map_err(|e| failed(&e))?.scope
        };
        let limit = input.limit.unwrap_or(ENTRIES.0).clamp(1, ENTRIES.1);
        let page = if since.is_none() && until.is_none() {
            place.client.tail(&scope, limit).await
        } else {
            let until = until.unwrap_or_else(SystemTime::now);
            let earliest = until.checked_sub(MAX_LOG_WINDOW).unwrap_or(until);
            let since = since.unwrap_or(earliest);
            if since < earliest || since >= until {
                return Err(invalid("since must come before until, by at most 35 days"));
            }
            place
                .client
                .logs(&scope, Window { since, until }, limit)
                .await
        };
        let lines = page.map_err(|e| failed(&e))?.lines;
        if lines.is_empty() {
            return Ok(json!("nothing was logged"));
        }
        Ok(json!(log_text(&place, &lines)))
    }

    async fn open(&self, input: Open) -> Result<Value, ToolError> {
        let (place, environment) = self.within(None)?;
        let target = input.target.unwrap_or_default();
        let view = match input.view {
            What::Apps => View::Apps(target),
            What::Failures => View::Failures(target),
            What::Containers => View::Containers(target),
            What::App => {
                let apps = place.client.apps(&environment).await;
                View::App(
                    find_app(&apps.map_err(|e| failed(&e))?, &target)?
                        .id
                        .clone(),
                )
            }
            What::Log => {
                let found = place.client.resolve(&target, &environment).await;
                let found = found.map_err(|e| failed(&e))?;
                View::Log {
                    title: found.title,
                    scope: found.scope,
                }
            }
        };
        let epoch = place.epoch;
        self.host.ask(HostQuery::Open { epoch, view }).await
    }

    /// An app in the environment on screen, to change.
    async fn own_app(&self, name: &str) -> Result<(Place, App), ToolError> {
        let (place, environment) = self.within(None)?;
        let apps = place.client.apps(&environment).await;
        let app = find_app(&apps.map_err(|e| failed(&e))?, name)?.clone();
        Ok((place, app))
    }

    async fn write(&self, place: &Place, write: Write) -> Result<Value, ToolError> {
        let epoch = place.epoch;
        self.host.ask(HostQuery::Write { epoch, write }).await
    }

    async fn stop_app(&self, input: StopApp) -> Result<Value, ToolError> {
        let (place, app) = self.own_app(&input.app).await?;
        if !app.state.is_live() {
            let message = format!("{} is not running ({})", app.name, app.state.label());
            return Err(ToolError::new("NOT_RUNNING", message));
        }
        let write = Write::StopApp {
            app_id: app.id,
            name: app.name,
        };
        self.write(&place, write).await
    }

    async fn stop_container(&self, input: StopContainer) -> Result<Value, ToolError> {
        let (place, environment) = self.within(None)?;
        let containers = place.client.containers(&environment, None).await;
        let container = containers
            .map_err(|e| failed(&e))?
            .into_iter()
            .find(|c| c.id == input.container)
            .ok_or_else(|| {
                let message = format!("no container {} runs here", input.container);
                ToolError::new("NOT_FOUND", message)
            })?;
        let write = Write::StopContainer {
            id: container.id,
            app: container.app,
        };
        self.write(&place, write).await
    }

    async fn roll_back(&self, input: RollBack) -> Result<Value, ToolError> {
        let (place, app) = self.own_app(&input.app).await?;
        let deployments = place.client.deployments(&app.id).await;
        let allowed = deployments
            .map_err(|e| failed(&e))?
            .iter()
            .any(|d| d.version == input.version && d.can_roll_back);
        if !allowed {
            let message = format!("Modal cannot roll {} back to v{}", app.name, input.version);
            return Err(ToolError::new("NOT_ALLOWED", message));
        }
        let write = Write::RollBack {
            app_id: app.id,
            name: app.name,
            version: input.version,
        };
        self.write(&place, write).await
    }
}

impl Tools for ModalTools {
    type Query = HostQuery;

    fn specs(&self) -> Vec<ToolSpec> {
        SPECS.to_vec()
    }

    async fn call(&self, name: &str, arguments: Value) -> Result<Value, ToolError> {
        match name {
            "read_screen" => self.host.ask(HostQuery::Screen).await,
            "open" => run(arguments, |i| self.open(i)).await,
            "list_environments" => self.environments().await,
            "list_apps" => run(arguments, |i| self.list_apps(i)).await,
            "get_app" => run(arguments, |i| self.get_app(i)).await,
            "list_containers" => run(arguments, |i| self.list_containers(i)).await,
            "list_failures" => run(arguments, |i| self.list_failures(i)).await,
            "failed_calls" => run(arguments, |i| self.failed_calls(i)).await,
            "get_call" => run(arguments, |i| self.get_call(i)).await,
            "read_log" => run(arguments, |i| self.read_log(i)).await,
            "stop_app" => run(arguments, |i| self.stop_app(i)).await,
            "stop_container" => run(arguments, |i| self.stop_container(i)).await,
            "roll_back" => run(arguments, |i| self.roll_back(i)).await,
            _ => Err(ToolError::new("UNKNOWN_TOOL", format!("no tool {name}"))),
        }
    }

    fn context(&self) -> Option<String> {
        Some(self.place().name)
    }
}

#[cfg(test)]
mod tests {
    use bmodal_client::models::AppState;

    use super::*;

    fn app(id: &str, name: &str, state: AppState) -> App {
        App {
            id: id.to_owned(),
            name: name.to_owned(),
            state,
            containers: 0,
            created_at: 1.0,
            stopped_at: 0.0,
        }
    }

    #[test]
    fn a_name_means_one_app() {
        let apps = [
            app("ap-1", "orders", AppState::Stopped),
            app("ap-2", "orders", AppState::Deployed),
            app("ap-3", "import", AppState::Ephemeral),
            app("ap-4", "import", AppState::Ephemeral),
        ];
        let id = |name| find_app(&apps, name).map(|a| a.id.as_str());
        assert_eq!(id("orders"), Ok("ap-2"));
        assert_eq!(id("ap-1"), Ok("ap-1"));
        assert!(id("import").unwrap_err().message.contains("ap-3, ap-4"));
        assert!(id("order").unwrap_err().message.contains("there is orders"));
    }

    #[test]
    fn long_lists_say_so() {
        let all = vec![json!(1); MAX_ROWS + 1];
        let cut = rows("apps", &all);
        assert_eq!(cut["apps"].as_array().map(Vec::len), Some(MAX_ROWS));
        assert_eq!((&cut["total"], &cut["cut"]), (&json!(201), &json!(true)));
    }
}
