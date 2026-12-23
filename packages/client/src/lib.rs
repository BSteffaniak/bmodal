#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! A client for Modal's API.
//!
//! It speaks the same gRPC API as Modal's own Python client, with the token
//! from `~/.modal.toml`. Modal does not document that API as stable;
//! `bmodal_proto` pins the version this follows.
//!
//! Reads retry when the server is briefly unavailable. Writes never do.

/// `$client.method(request)` as a retried read.
macro_rules! read {
    ($client:expr, $method:ident, $request:expr) => {{
        let request = $request;
        $crate::read(|| {
            let mut stub = $client.stub.clone();
            #[allow(clippy::clone_on_copy)] // some requests are `()`
            let request = request.clone();
            async move { stub.$method(request).await }
        })
        .await
    }};
}

// For its `tokio` feature: bmux_feeds keeps time with switchy_async, which then
// uses the Tokio runtime the requests run on.
use switchy_async as _;

pub mod feeds;
pub mod format;
pub mod logs;
pub mod models;
mod rate;
mod resolve;
mod transport;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bmodal_config::Profile;
use bmodal_proto::api;
use futures_util::{Stream, StreamExt, stream};

pub use bmodal_proto::CLIENT_VERSION;
use logs::{Assembler, LogEntry, LogLine, LogPage, LogScope, LogSource, TRACEBACK};
use models::{
    App, AppState, Call, Container, Deployment, Environment, Failure, FailureReport, FunctionStats,
    Timestamp,
};
use rate::RateLimit;
pub use resolve::Resolved;
use transport::Stub;

/// The longest window Modal computes stats for.
pub const MAX_STATS_WINDOW: Duration = Duration::from_hours(7 * 24);
/// The longest window Modal returns logs for.
pub const MAX_LOG_WINDOW: Duration = Duration::from_hours(35 * 24);
/// The most entries one log request returns.
const FETCH_LIMIT: u32 = 20_000;
/// Requests in flight at once when asking about many things.
const CONCURRENCY: usize = 16;
/// How long the server holds a log stream open: for an app, for a call or
/// container (which may finish, and that is only checked between streams),
/// and to pick up the last lines of one that has.
const STREAM_SECS: (f32, f32, f32) = (55.0, 10.0, 2.0);

/// Errors from Modal's API.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The server address or token cannot be used at all.
    #[error("{0}")]
    Setup(String),
    /// Modal rejected the token.
    #[error("Modal rejected the token: {0}")]
    Unauthenticated(String),
    /// Nothing by that name or id.
    #[error("{0}")]
    NotFound(String),
    /// The server could not be reached.
    #[error("cannot reach Modal: {0}")]
    Unreachable(String),
    /// Anything else the server answered.
    #[error("Modal: {0}")]
    Api(String),
}

impl From<tonic::Status> for ClientError {
    fn from(status: tonic::Status) -> Self {
        let message = logs::clean(status.message());
        match status.code() {
            tonic::Code::Unauthenticated => Self::Unauthenticated(message),
            tonic::Code::NotFound => Self::NotFound(message),
            tonic::Code::Unavailable | tonic::Code::DeadlineExceeded => Self::Unreachable(message),
            code => Self::Api(if message.is_empty() {
                code.description().to_owned()
            } else {
                message
            }),
        }
    }
}

type Result<T> = std::result::Result<T, ClientError>;

/// One app's answer from [`Client::stats`].
#[derive(Debug)]
pub struct AppStats {
    /// The app's name.
    pub app: String,
    /// Its functions, or why they could not be read.
    pub functions: Result<Vec<FunctionStats>>,
}

/// A period of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// Start.
    pub since: SystemTime,
    /// End.
    pub until: SystemTime,
}

impl Window {
    /// The last `duration`.
    #[must_use]
    pub fn last(duration: Duration) -> Self {
        let until = SystemTime::now();
        Self {
            since: until.checked_sub(duration).unwrap_or(until),
            until,
        }
    }
}

/// A connection to Modal. Cheap to clone; clones share it.
#[derive(Clone)]
pub struct Client {
    stub: Stub,
    /// Modal allows 6 stats requests a second; clones share the allowance.
    stats_rate: Arc<RateLimit>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").finish_non_exhaustive()
    }
}

/// Run a read, again if the server is briefly unavailable or wants us to slow
/// down.
async fn read<T, F>(mut call: impl FnMut() -> F) -> Result<T>
where
    F: Future<Output = std::result::Result<tonic::Response<T>, tonic::Status>>,
{
    let mut delay = Duration::from_millis(400);
    for _ in 0..2 {
        match call().await {
            Err(status)
                if matches!(
                    status.code(),
                    tonic::Code::Unavailable | tonic::Code::ResourceExhausted
                ) =>
            {
                tokio::time::sleep(delay).await;
                delay *= 3;
            }
            other => return Ok(other?.into_inner()),
        }
    }
    Ok(call().await?.into_inner())
}

impl Client {
    /// Prepare a connection (made on the first request).
    ///
    /// # Errors
    ///
    /// * [`ClientError::Setup`] if the server address or token is malformed
    pub fn new(profile: &Profile) -> Result<Self> {
        Ok(Self {
            stub: transport::connect(profile)?,
            stats_rate: Arc::new(RateLimit::per_second(5)),
        })
    }

    /// The workspace's name.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if the request fails
    pub async fn workspace(&self) -> Result<String> {
        Ok(read!(self, workspace_name_lookup, ())?.username)
    }

    /// The workspace's environments, the default first.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if the request fails
    pub async fn environments(&self) -> Result<Vec<Environment>> {
        let mut out: Vec<Environment> = read!(self, environment_list, ())?
            .items
            .into_iter()
            .map(|e| Environment {
                name: e.name,
                default: e.default,
            })
            .collect();
        out.sort_by(|a, b| b.default.cmp(&a.default).then_with(|| a.name.cmp(&b.name)));
        Ok(out)
    }

    /// An environment's apps: live ones first, busiest first.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if the request fails
    pub async fn apps(&self, environment: &str) -> Result<Vec<App>> {
        let request = api::AppListRequest {
            environment_name: environment.to_owned(),
        };
        let mut out: Vec<App> = read!(self, app_list, request)?
            .apps
            .into_iter()
            .map(|a| App {
                state: AppState::from_wire(a.state),
                name: [a.name, a.description]
                    .into_iter()
                    .find(|n| !n.is_empty())
                    .unwrap_or_else(|| a.app_id.clone()),
                id: a.app_id,
                containers: a.n_running_tasks,
                created_at: a.created_at,
                stopped_at: a.stopped_at,
            })
            .collect();
        out.sort_by(|a, b| {
            (b.state.is_live(), b.containers)
                .cmp(&(a.state.is_live(), a.containers))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(out)
    }

    /// Running containers, newest first, of an environment or one app.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if the request fails
    pub async fn containers(
        &self,
        environment: &str,
        app_id: Option<&str>,
    ) -> Result<Vec<Container>> {
        let request = api::TaskListRequest {
            environment_name: environment.to_owned(),
            app_id: app_id.unwrap_or_default().to_owned(),
        };
        let mut out: Vec<Container> = read!(self, task_list, request)?
            .tasks
            .into_iter()
            .map(|t| Container {
                id: t.task_id,
                app_id: t.app_id,
                app: t.app_description,
                enqueued_at: t.enqueued_at,
                started_at: t.started_at,
            })
            .collect();
        out.sort_by(|a, b| b.enqueued_at.total_cmp(&a.enqueued_at));
        Ok(out)
    }

    /// An app's deployments, newest first.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if the request fails
    pub async fn deployments(&self, app_id: &str) -> Result<Vec<Deployment>> {
        let request = api::AppDeploymentHistoryRequest {
            app_id: app_id.to_owned(),
        };
        let mut out: Vec<Deployment> = read!(self, app_deployment_history, request)?
            .app_deployment_histories
            .into_iter()
            .map(|d| Deployment {
                version: d.version,
                deployed_at: d.deployed_at,
                deployed_by: d.deployed_by,
                rolled_back_to: (d.rollback_version > 0).then_some(d.rollback_version),
                can_roll_back: d.rollback_allowed,
                dirty: d.commit_info.as_ref().is_some_and(|c| c.dirty),
                commit: d.commit_info.map(|c| c.commit_hash),
            })
            .collect();
        out.sort_by_key(|d| std::cmp::Reverse(d.version));
        Ok(out)
    }

    /// One app's functions with their stats over `window` (at most
    /// [`MAX_STATS_WINDOW`]), worst first. Includes functions with no calls.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if the request fails
    pub async fn function_stats(
        &self,
        app_id: &str,
        app: &str,
        window: Window,
    ) -> Result<Vec<FunctionStats>> {
        let stats_request = api::AppGetTimeRangeStatsRequest {
            app_id: app_id.to_owned(),
            since: Some(window.since.into()),
            until: Some(window.until.into()),
        };
        self.stats_rate.wait().await;
        let stats = read!(self, app_get_time_range_stats, stats_request)?;
        let mut out: Vec<FunctionStats> = stats
            .functions
            .unwrap_or_default()
            .by_name
            .into_iter()
            .map(|(name, s)| {
                let counts = s.counts.unwrap_or_default();
                let calls = counts.calls.unwrap_or_default();
                let containers = counts.containers.unwrap_or_default();
                FunctionStats {
                    app_id: app_id.to_owned(),
                    app: app.to_owned(),
                    function_id: s.object_id,
                    function: name,
                    calls: calls.total,
                    failed: calls.failed,
                    containers: containers.container_active_count,
                    container_errors: containers.container_errors,
                }
            })
            .collect();
        sort_worst_first(&mut out);
        Ok(out)
    }

    /// Stats for each live app in `apps`, as they arrive. Modal limits how
    /// fast these can be asked for, so many apps take a while: about a second
    /// for every five.
    pub fn stats(
        &self,
        apps: &[App],
        window: Window,
    ) -> impl Stream<Item = AppStats> + Send + 'static {
        let live: Vec<App> = apps.iter().filter(|a| a.state.is_live()).cloned().collect();
        let client = self.clone();
        // Few enough in flight that another request for stats (an app someone
        // just opened) is not stuck behind this.
        stream::iter(live)
            .map(move |app| {
                let client = client.clone();
                async move {
                    let functions = client.function_stats(&app.id, &app.name, window).await;
                    AppStats {
                        app: app.name,
                        functions,
                    }
                }
            })
            .buffer_unordered(4)
    }

    /// One call.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if the request fails or there is no such call
    pub async fn call(&self, function_id: &str, call_id: &str) -> Result<Call> {
        let request = api::FunctionCallGetInfoRequest {
            function_id: function_id.to_owned(),
            function_call_id: call_id.to_owned(),
        };
        read!(self, function_call_get_info, request)?
            .info
            .map(Call::from_wire)
            .ok_or_else(|| ClientError::NotFound(format!("no call {call_id}")))
    }

    /// The newest failed calls of a function in `window`, with their
    /// exceptions.
    ///
    /// Modal's API cannot list calls, so this searches the function's log for
    /// tracebacks and asks Modal about each call that logged one. Calls that
    /// failed without a traceback (killed, timed out) are not found this way;
    /// compare with [`FunctionStats::failed`].
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if a request fails
    pub async fn failures(
        &self,
        app_id: &str,
        function_id: &str,
        window: Window,
        limit: usize,
    ) -> Result<FailureReport> {
        const SEARCH_LIMIT: u32 = 1000;
        let scope = LogScope {
            function_id: Some(function_id.to_owned()),
            search: Some(TRACEBACK.to_owned()),
            ..LogScope::app(app_id)
        };
        let hits = self.entries(&scope, window, SEARCH_LIMIT).await?;
        let searched_all = hits.len() < SEARCH_LIMIT as usize;
        let mut seen = BTreeSet::new();
        let mut ids: Vec<String> = hits
            .into_iter()
            .rev()
            .map(|e| e.call_id)
            .filter(|id| !id.is_empty() && seen.insert(id.clone()))
            .collect();
        let truncated = !searched_all || ids.len() > limit;
        ids.truncate(limit);
        let results: Vec<Result<Option<Failure>>> = stream::iter(ids)
            .map(|id| self.failure(app_id, function_id, id, window))
            .buffered(CONCURRENCY)
            .collect()
            .await;
        let failures = results
            .into_iter()
            .filter_map(Result::transpose)
            .collect::<Result<Vec<_>>>()?;
        Ok(FailureReport {
            failures,
            truncated,
        })
    }

    /// `call_id` with its exception, or `None` if it did not fail (a caught
    /// exception that was only logged).
    async fn failure(
        &self,
        app_id: &str,
        function_id: &str,
        call_id: String,
        window: Window,
    ) -> Result<Option<Failure>> {
        let call = self.call(function_id, &call_id).await?;
        if !call.is_failure() {
            return Ok(None);
        }
        let scope = LogScope {
            call_id: Some(call_id),
            ..LogScope::app(app_id)
        };
        let lines = self.logs(&scope, window, 2000).await?.lines;
        // Without interleaved stdout; fall back to it for programs that
        // print their own tracebacks there.
        let stderr: Vec<LogLine> = lines
            .iter()
            .filter(|l| l.source == LogSource::Stderr)
            .cloned()
            .collect();
        let (error, traceback) = logs::last_exception(&stderr)
            .or_else(|| logs::last_exception(&lines))
            .unwrap_or_default();
        Ok(Some(Failure {
            call,
            error,
            traceback,
        }))
    }

    /// The newest `limit` entries of a log in `window`, as lines, oldest
    /// first.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if a request fails
    pub async fn logs(&self, scope: &LogScope, window: Window, limit: u32) -> Result<LogPage> {
        Ok(assemble(&self.entries(scope, window, limit).await?))
    }

    /// The newest `limit` entries as lines, looking further and further back
    /// until there are that many (recent logs are much quicker to search).
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if a request fails
    pub async fn tail(&self, scope: &LogScope, limit: u32) -> Result<LogPage> {
        if let Some(started) = self.started(scope).await? {
            let mut window = Window::last(MAX_LOG_WINDOW);
            window.since = window.since.max(started);
            return self.logs(scope, window, limit).await;
        }
        let mut entries = Vec::new();
        for hours in [1, 24, 24 * 7, 24 * 30] {
            let window = Window::last(Duration::from_hours(hours));
            entries = self.entries(scope, window, limit).await?;
            if entries.len() >= limit as usize {
                break;
            }
        }
        Ok(assemble(&entries))
    }

    /// The newest `limit` entries in `window`, oldest first, paging back
    /// from the end.
    async fn entries(&self, scope: &LogScope, window: Window, limit: u32) -> Result<Vec<LogEntry>> {
        // Keyed by entry, since pages overlap at their edges.
        let mut found: BTreeMap<(u64, String, usize), LogEntry> = BTreeMap::new();
        let mut until = window.until;
        loop {
            let want = limit
                .saturating_sub(u32::try_from(found.len()).unwrap_or(u32::MAX))
                .min(FETCH_LIMIT);
            if want == 0 || until <= window.since {
                break;
            }
            let request = fetch_request(scope, window.since, until, want);
            let batches = read!(self, app_fetch_logs, request)?.batches;
            let received: usize = batches.iter().map(|b| b.items.len()).sum();
            let before = found.len();
            for batch in batches {
                for (i, entry) in logs::entries(batch).enumerate() {
                    found
                        .entry((micros(entry.time), entry.id.clone(), i))
                        .or_insert(entry);
                }
            }
            // A short page is the last one; one with nothing new cannot
            // make progress.
            if received < want as usize || found.len() == before {
                break;
            }
            let Some(((oldest, ..), _)) = found.first_key_value() else {
                break;
            };
            until = SystemTime::UNIX_EPOCH + Duration::from_micros(oldest + 1);
        }
        let skip = found.len().saturating_sub(limit as usize);
        Ok(found.into_values().skip(skip).collect())
    }

    /// Lines as they are logged after `after` ([`LogPage::newest`]), until
    /// the app, call or container finishes. Reconnects by itself.
    pub fn follow(
        &self,
        scope: LogScope,
        after: Timestamp,
    ) -> impl Stream<Item = Result<LogLine>> + Send + 'static {
        let state = Follow {
            client: self.clone(),
            scope,
            open: None,
            last_entry: String::new(),
            after,
            assembler: Assembler::default(),
            ready: Vec::new().into_iter(),
            failures: 0,
            last: false,
            done: false,
        };
        stream::unfold(state, |mut state| async move {
            let item = state.next().await?;
            Some((item, state))
        })
    }

    /// When the call or container `scope` names was asked for; nothing it
    /// logged is older.
    async fn started(&self, scope: &LogScope) -> Result<Option<SystemTime>> {
        let time = if let Some(id) = &scope.container_id {
            let request = api::TaskGetInfoRequest {
                task_id: id.clone(),
            };
            let info = read!(self, task_get_info, request)?.info;
            info.map_or(0.0, |i| i.enqueued_at)
        } else if let (Some(function), Some(call)) = (&scope.function_id, &scope.call_id) {
            self.call(function, call).await?.created_at
        } else {
            0.0
        };
        // A minute of slack for clocks that disagree.
        Ok((time > 0.0)
            .then(|| SystemTime::UNIX_EPOCH + Duration::from_secs_f64((time - 60.0).max(0.0))))
    }

    /// Whether what `scope` names has finished, so no more logs will come.
    async fn finished(&self, scope: &LogScope) -> Result<bool> {
        if let Some(id) = &scope.container_id {
            let request = api::TaskGetInfoRequest {
                task_id: id.clone(),
            };
            let info = read!(self, task_get_info, request)?.info;
            return Ok(info.is_some_and(|i| i.finished_at > 0.0));
        }
        if let (Some(function), Some(call)) = (&scope.function_id, &scope.call_id) {
            let call = self.call(function, call).await?;
            return Ok(call.outcome != models::CallOutcome::Running);
        }
        Ok(false)
    }

    /// Stop an app: its containers are terminated and a deployment is gone
    /// for good.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if the request fails
    pub async fn stop_app(&self, app_id: &str) -> Result<()> {
        let request = api::AppStopRequest {
            app_id: app_id.to_owned(),
            source: api::AppStopSource::Cli as i32,
        };
        self.stub.clone().app_stop(request).await?;
        Ok(())
    }

    /// Stop a container; Modal reassigns the inputs it was running.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if the request fails
    pub async fn stop_container(&self, container_id: &str) -> Result<()> {
        let request = api::ContainerStopRequest {
            task_id: container_id.to_owned(),
            ..Default::default()
        };
        self.stub.clone().container_stop(request).await?;
        Ok(())
    }

    /// Redeploy an earlier version of an app.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if the request fails
    pub async fn roll_back(&self, app_id: &str, version: u32) -> Result<()> {
        let request = api::AppRollbackRequest {
            app_id: app_id.to_owned(),
            version: i32::try_from(version)
                .map_err(|_| ClientError::NotFound(format!("no version {version}")))?,
        };
        self.stub.clone().app_rollback(request).await?;
        Ok(())
    }
}

/// An open log stream and where it is.
struct Follow {
    client: Client,
    scope: LogScope,
    open: Option<tonic::Streaming<api::TaskLogsBatch>>,
    last_entry: String,
    after: Timestamp,
    assembler: Assembler,
    ready: std::vec::IntoIter<LogLine>,
    failures: u32,
    /// Whether the open stream is the last one.
    last: bool,
    done: bool,
}

impl Follow {
    async fn next(&mut self) -> Option<Result<LogLine>> {
        loop {
            if let Some(line) = self.ready.next() {
                return Some(Ok(line));
            }
            if self.done {
                return None;
            }
            if let Err(e) = self.step().await {
                self.open = None;
                self.failures += 1;
                if self.failures > 5 || !matches!(e, ClientError::Unreachable(_)) {
                    self.done = true;
                    return Some(Err(e));
                }
                tokio::time::sleep(Duration::from_millis(500 * u64::from(self.failures))).await;
            }
        }
    }

    /// Receive one batch, or (re)open the stream.
    async fn step(&mut self) -> Result<()> {
        let Some(open) = &mut self.open else {
            self.last = self.client.finished(&self.scope).await?;
            let bounded = self.scope.call_id.is_some() || self.scope.container_id.is_some();
            let seconds = match (self.last, bounded) {
                (true, _) => STREAM_SECS.2,
                (_, true) => STREAM_SECS.1,
                _ => STREAM_SECS.0,
            };
            let request = stream_request(&self.scope, &self.last_entry, seconds);
            let response = self.client.stub.clone().app_get_logs(request).await?;
            self.open = Some(response.into_inner());
            return Ok(());
        };
        let mut lines = Vec::new();
        if let Some(batch) = open.message().await? {
            self.failures = 0;
            if !batch.entry_id.is_empty() {
                self.last_entry.clone_from(&batch.entry_id);
            }
            self.done = batch.app_done;
            // A new stream replays recent entries. Its ids are not those of
            // fetched pages, so compare times.
            for entry in logs::entries(batch).filter(|e| e.time > self.after) {
                self.assembler.push(&entry, &mut lines);
            }
        } else {
            // The server closes the stream every so often.
            self.open = None;
            self.done = self.last;
        }
        if self.done || self.open.is_none() {
            self.assembler.flush(&mut lines);
        }
        self.ready = lines.into_iter();
        Ok(())
    }
}

fn assemble(entries: &[LogEntry]) -> LogPage {
    let (mut assembler, mut lines) = (Assembler::default(), Vec::new());
    for entry in entries {
        assembler.push(entry, &mut lines);
    }
    assembler.flush(&mut lines);
    LogPage {
        lines,
        newest: entries.iter().map(|e| e.time).fold(0.0, f64::max),
    }
}

/// Order functions by failures, then container errors, then calls.
pub fn sort_worst_first(functions: &mut [FunctionStats]) {
    functions.sort_by(|a, b| {
        (b.failed, b.container_errors, b.calls)
            .cmp(&(a.failed, a.container_errors, a.calls))
            .then_with(|| (&a.app, &a.function).cmp(&(&b.app, &b.function)))
    });
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // a time after 1970
fn micros(time: f64) -> u64 {
    (time * 1e6).round() as u64
}

fn fetch_request(
    scope: &LogScope,
    since: SystemTime,
    until: SystemTime,
    limit: u32,
) -> api::AppFetchLogsRequest {
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    api::AppFetchLogsRequest {
        app_id: scope.app_id.clone(),
        since: Some(since.into()),
        until: Some(until.into()),
        limit,
        source: scope.source.map_or(0, LogSource::to_wire),
        function_id: text(&scope.function_id),
        function_call_id: text(&scope.call_id),
        task_id: text(&scope.container_id),
        search_text: text(&scope.search),
        ..Default::default()
    }
}

fn stream_request(scope: &LogScope, last_entry: &str, seconds: f32) -> api::AppGetLogsRequest {
    let text = |value: &Option<String>| value.clone().unwrap_or_default();
    api::AppGetLogsRequest {
        app_id: scope.app_id.clone(),
        timeout: seconds,
        last_entry_id: last_entry.to_owned(),
        function_id: text(&scope.function_id),
        function_call_id: text(&scope.call_id),
        task_id: text(&scope.container_id),
        file_descriptor: scope.source.map_or(0, LogSource::to_wire),
        search_text: text(&scope.search),
        ..Default::default()
    }
}

/// The dashboard page for an app.
#[must_use]
pub fn app_url(app_id: &str) -> String {
    format!("https://modal.com/apps/{app_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worst_functions_come_first() {
        let f = |name: &str, calls, failed, container_errors| FunctionStats {
            app_id: String::new(),
            app: "app".to_owned(),
            function_id: String::new(),
            function: name.to_owned(),
            calls,
            failed,
            containers: 0,
            container_errors,
        };
        let mut list = vec![
            f("idle", 0, 0, 0),
            f("busy", 900, 0, 0),
            f("crashy", 1, 0, 3),
            f("bad", 5, 2, 0),
        ];
        sort_worst_first(&mut list);
        let names: Vec<_> = list.iter().map(|s| s.function.as_str()).collect();
        assert_eq!(names, ["bad", "crashy", "busy", "idle"]);
    }

    #[test]
    fn a_page_is_followed_from_its_newest_entry() {
        let entry = |time, container: &str, data: &str| LogEntry {
            id: String::new(),
            time,
            source: LogSource::Stdout,
            container_id: container.to_owned(),
            call_id: String::new(),
            data: data.to_owned(),
        };
        let page = assemble(&[
            entry(1.0, "ta-1", "unfinished"),
            entry(2.0, "ta-2", "whole\n"),
            entry(3.0, "ta-1", " line"),
        ]);
        // The last line began before the one above it.
        let texts: Vec<_> = page.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["whole", "unfinished line"]);
        assert!((page.newest - 3.0).abs() < f64::EPSILON);
    }

    #[test]
    fn status_text_cannot_drive_the_terminal() {
        let error = ClientError::from(tonic::Status::not_found("no \u{1b}[31mapp"));
        assert_eq!(error.to_string(), "no app");
    }
}
