//! Background work.
//!
//! The UI never awaits the network: each request is a [`Command`] whose
//! future answers with a [`Msg`]. A command replaces an earlier one with the
//! same key, so details of a row already scrolled past are not waited for.

use std::future::Future;
use std::time::Duration;

use bmodal_client::logs::LogScope;
use bmodal_client::models::App;
use bmodal_client::{Client, ClientError, Window};
use bmodal_config::LoadOptions;
use bmux_tui_runtime::{Command, CommandKey, Subscription, SubscriptionKey};
use futures_util::StreamExt as _;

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

pub fn apps(client: Client, epoch: u64, environment: String) -> Command<Msg> {
    command("apps", async move {
        Msg::Apps(epoch, text(client.apps(&environment).await))
    })
}

pub fn containers(client: Client, epoch: u64, environment: String) -> Command<Msg> {
    command("containers", async move {
        Msg::Containers(epoch, text(client.containers(&environment, None).await))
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

/// The failure count subscription's key.
pub const SWEEP: &str = "sweep";

/// Failure counts of every app in `apps`.
pub fn sweep(client: &Client, id: u64, apps: &[App], span: Duration) -> Subscription<Msg> {
    let stats = client.stats(apps, Window::last(span));
    Subscription::new(SubscriptionKey::new(SWEEP), move |tx| async move {
        let mut stats = std::pin::pin!(stats);
        while let Some(app) = stats.next().await {
            if tx.send(Msg::Stats(id, app)).await.is_err() {
                return;
            }
        }
        let _ = tx.send(Msg::StatsDone(id)).await;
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
pub fn write(client: Client, write: Write) -> Command<Msg> {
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
        Some(Msg::Written(text(result)))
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
