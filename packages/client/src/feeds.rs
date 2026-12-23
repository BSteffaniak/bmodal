//! Feeds: things that change, as streams of their changes.
//!
//! A consumer subscribes to what it shows and hears about it when it
//! changes. How a feed finds out is this module's business alone: Modal
//! pushes logs ([`Client::follow`]) and nothing else bmodal shows, so the
//! feeds here ask again now and then. When Modal offers a push for one of
//! them, only its method below changes.
//!
//! A consumer does have a say in how much a feed matters to it, through an
//! [`Attention`]: whether anyone is looking, how fresh is fresh enough, and
//! "check now".

use std::time::Duration;

pub use bmux_feeds::{Attention, Feed};
use bmux_feeds::{Wakes, snapshots};
use futures_util::{StreamExt as _, stream};

use crate::models::{App, Container};
use crate::{AppStats, Client, Result, Window};

/// Failure counts as they are gathered, app by app.
#[derive(Debug)]
pub enum FailuresEvent {
    /// Counting starts over, for this many apps.
    Started(usize),
    /// One more app.
    App(AppStats),
    /// That was all of them.
    Complete,
    /// Not even the apps could be listed.
    Failed(crate::ClientError),
}

impl Client {
    /// An environment's apps.
    pub fn apps_feed(&self, environment: String, attention: &Attention) -> Feed<Result<Vec<App>>> {
        let client = self.clone();
        snapshots(attention, None, move || {
            let (client, environment) = (client.clone(), environment.clone());
            async move { client.apps(&environment).await }
        })
    }

    /// An environment's running containers.
    pub fn containers_feed(
        &self,
        environment: String,
        attention: &Attention,
    ) -> Feed<Result<Vec<Container>>> {
        let client = self.clone();
        snapshots(attention, None, move || {
            let (client, environment) = (client.clone(), environment.clone());
            async move { client.containers(&environment, None).await }
        })
    }

    /// The stats of every live app in an environment over the last `span`.
    pub fn failures_feed(
        &self,
        environment: String,
        span: Duration,
        attention: &Attention,
    ) -> Feed<FailuresEvent> {
        let client = self.clone();
        let rounds = Wakes::new(attention, None).into_stream().then(move |_| {
            let (client, environment) = (client.clone(), environment.clone());
            async move {
                let apps = client.apps(&environment).await;
                (client, apps)
            }
        });
        // One round at a time: the next wake is not waited for until every
        // app of this one has been read.
        Box::pin(
            rounds.flat_map(move |(client, apps)| -> Feed<FailuresEvent> {
                let apps = match apps {
                    Ok(apps) => apps,
                    Err(e) => return Box::pin(stream::iter([FailuresEvent::Failed(e)])),
                };
                let live = apps.iter().filter(|a| a.state.is_live()).count();
                let stats = client.stats(&apps, Window::last(span));
                Box::pin(
                    stream::iter([FailuresEvent::Started(live)])
                        .chain(stats.map(FailuresEvent::App))
                        .chain(stream::iter([FailuresEvent::Complete])),
                )
            }),
        )
    }
}
