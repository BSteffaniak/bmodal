//! Background work.
//!
//! The UI never awaits the network: each request is a [`Command`] whose
//! future answers with a [`Msg`]. A command replaces an earlier one with the
//! same key, so details of a row already scrolled past are not waited for.

use std::future::Future;
use std::time::Duration;

use bmodal_assistant_models::{AssistantEvent, Place};
use bmodal_client::feeds::{Attention, Feed};
use bmodal_client::logs::LogScope;
use bmodal_client::{Client, ClientError, Window};
use bmodal_config::{AssistantConfig, LoadOptions};
use bmux_tui_runtime::{Command, CommandKey, Subscription, SubscriptionKey};
use futures_util::StreamExt as _;

use crate::assistant::{self, Answer, Backend, Request};
use crate::msg::Msg;
use crate::state::Write;

/// How long a selection rests before its details are asked for.
const SETTLE: Duration = Duration::from_millis(150);
/// How often configuration files are checked for changes.
const CONFIG_POLL: Duration = Duration::from_secs(2);

fn command<F>(key: &str, future: F) -> Command<Msg>
where
    F: Future<Output = Msg> + Send + 'static,
{
    Command::replace(CommandKey::new(key), async move { Some(future.await) })
}

fn text<T>(result: Result<T, ClientError>) -> Result<T, String> {
    result.map_err(|e| e.to_string())
}

pub fn workspace(client: Client, epoch: u64) -> Command<Msg> {
    command("workspace", async move {
        Msg::Workspace(epoch, text(client.workspace().await))
    })
}

pub fn environments(client: Client, epoch: u64) -> Command<Msg> {
    command("environments", async move {
        Msg::Environments(epoch, text(client.environments().await))
    })
}

/// Pass a feed on until it ends, as messages.
fn feed<T: Send + 'static>(
    key: &'static str,
    mut feed: Feed<T>,
    msg: impl Fn(T) -> Msg + Send + 'static,
) -> Subscription<Msg> {
    Subscription::new(SubscriptionKey::new(key), move |tx| async move {
        while let Some(item) = feed.next().await {
            if tx.send(msg(item)).await.is_err() {
                return;
            }
        }
    })
}

pub fn apps(client: &Client, epoch: u64, env: String, attention: &Attention) -> Subscription<Msg> {
    feed("apps", client.apps_feed(env, attention), move |apps| {
        Msg::Apps(epoch, text(apps))
    })
}

pub fn containers(
    client: &Client,
    epoch: u64,
    env: String,
    attention: &Attention,
) -> Subscription<Msg> {
    let containers = client.containers_feed(env, attention);
    feed("containers", containers, move |containers| {
        Msg::Containers(epoch, text(containers))
    })
}

/// Failure counts of every app; `id` tells this feed's messages from those
/// of one for another window or environment.
pub fn failing(
    client: &Client,
    id: u64,
    env: String,
    span: Duration,
    attention: &Attention,
) -> Subscription<Msg> {
    let failures = client.failures_feed(env, span, attention);
    feed("failing", failures, move |event| Msg::Failing(id, event))
}

/// Send `msg` after `delay`, unless one is already on its way.
pub fn later(key: &'static str, delay: Duration, msg: fn() -> Msg) -> Command<Msg> {
    Command::start_if_idle(CommandKey::new(key), async move {
        tokio::time::sleep(delay).await;
        Some(msg())
    })
}

/// An app's functions with their stats.
pub fn functions(client: Client, app_id: String, name: String, span: Duration) -> Command<Msg> {
    command("functions", async move {
        tokio::time::sleep(SETTLE).await;
        let result = client
            .function_stats(&app_id, &name, Window::last(span))
            .await;
        Msg::Functions(app_id, text(result))
    })
}

pub fn deployments(client: Client, app_id: String) -> Command<Msg> {
    command("deployments", async move {
        tokio::time::sleep(SETTLE).await;
        let result = client.deployments(&app_id).await;
        Msg::Deployments(app_id, text(result))
    })
}

/// A function's failed calls.
pub fn failures(
    client: Client,
    app_id: String,
    function_id: String,
    span: Duration,
    limit: usize,
) -> Command<Msg> {
    command("failures", async move {
        tokio::time::sleep(SETTLE).await;
        let result = client
            .failures(&app_id, &function_id, Window::last(span), limit)
            .await;
        Msg::Failures(function_id, text(result))
    })
}

/// The log subscription's key.
pub const LOG: &str = "log";

/// Load a log's newest entries, then follow it.
pub fn log(client: Client, id: u64, scope: LogScope, tail: u32) -> Subscription<Msg> {
    Subscription::new(SubscriptionKey::new(LOG), move |tx| async move {
        let page = client.tail(&scope, tail).await;
        let after = page.as_ref().map_or(0.0, |page| page.newest);
        let failed = page.is_err();
        if tx
            .send(Msg::LogLoaded(id, text(page).map(|p| p.lines)))
            .await
            .is_err()
            || failed
        {
            return;
        }
        // In batches: a busy app logs far more often than the screen draws.
        let mut lines = std::pin::pin!(client.follow(scope, after).ready_chunks(500));
        let mut problem = None;
        while let Some(chunk) = lines.next().await {
            let mut batch = Vec::with_capacity(chunk.len());
            for line in chunk {
                match line {
                    Ok(line) => batch.push(line),
                    Err(e) => problem = Some(e.to_string()),
                }
            }
            if !batch.is_empty() && tx.send(Msg::LogLines(id, batch)).await.is_err() {
                return;
            }
        }
        let _ = tx.send(Msg::LogEnded(id, problem)).await;
    })
}

/// Do a confirmed write. Never replaced or canceled: once asked for, its
/// outcome matters.
pub fn write(client: Client, write: Write, answer: Option<Answer>) -> Command<Msg> {
    Command::concurrent(async move {
        let result = match &write {
            Write::StopApp { app_id, name } => client
                .stop_app(app_id)
                .await
                .map(|()| format!("stopped {name}")),
            Write::StopContainer { id, .. } => client
                .stop_container(id)
                .await
                .map(|()| format!("stopped {id}")),
            Write::RollBack {
                app_id,
                name,
                version,
            } => client
                .roll_back(app_id, *version)
                .await
                .map(|()| format!("rolled {name} back to v{version}")),
        };
        let result = text(result);
        if let Some(answer) = answer {
            answer.send(result.clone().map(Into::into));
        }
        Some(Msg::Written(result))
    })
}

/// The assistant subscription's key.
pub const ASSISTANT: &str = "assistant";

/// Connect the assistant, then pass on what it reports.
pub fn assistant(place: Place, config: AssistantConfig) -> Subscription<Msg> {
    Subscription::new(SubscriptionKey::new(ASSISTANT), move |tx| async move {
        let mut events = match assistant::attach(place, &config).await {
            Ok((backend, events)) => {
                if tx.send(Msg::AssistantAttached(Ok(backend))).await.is_err() {
                    return;
                }
                events
            }
            Err(e) => {
                let _ = tx.send(Msg::AssistantAttached(Err(e))).await;
                return;
            }
        };
        while let Some(event) = events.recv().await {
            if tx.send(Msg::Assistant(event)).await.is_err() {
                return;
            }
        }
    })
}

/// Ask something of the assistant. What comes of it is reported as an event.
pub fn ask(backend: Backend, request: Request) -> Command<Msg> {
    Command::concurrent(async move {
        let result = assistant::ask(backend, request).await;
        result
            .err()
            .map(|e| Msg::Assistant(AssistantEvent::Error(e)))
    })
}

/// Load the configuration again whenever one of its files changes.
pub fn watch_config(options: LoadOptions) -> Subscription<Msg> {
    Subscription::new(SubscriptionKey::new("config"), move |tx| async move {
        let mut last = options.fingerprint();
        loop {
            tokio::time::sleep(CONFIG_POLL).await;
            let now = options.fingerprint();
            if now == last {
                continue;
            }
            last = now;
            let loaded = bmodal_config::load_with(&options).map_err(|e| e.to_string());
            if tx.send(Msg::Config(Box::new(loaded))).await.is_err() {
                return;
            }
        }
    })
}
