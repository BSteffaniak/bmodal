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

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use futures_util::{Stream, StreamExt, stream};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::models::{App, Container};
use crate::{AppStats, Client, Result, Window};

/// A feed. It ends when its [`Attention`] is dropped.
pub type Feed<T> = Pin<Box<dyn Stream<Item = T> + Send>>;

#[derive(Debug, Clone, Copy)]
struct Wanted {
    looking: bool,
    within: Duration,
    checks: u64,
}

/// How much a consumer cares about a feed right now.
#[derive(Debug)]
pub struct Attention(watch::Sender<Wanted>);

impl Attention {
    /// Someone is looking, and wants to know of changes `within` this long.
    #[must_use]
    pub fn new(within: Duration) -> Self {
        let wanted = Wanted {
            looking: true,
            within,
            checks: 0,
        };
        Self(watch::Sender::new(wanted))
    }

    /// Whether anyone is looking. While nobody is, a feed may stay quiet; it
    /// catches up when someone looks again.
    pub fn set_looking(&self, looking: bool) {
        self.0
            .send_if_modified(|w| std::mem::replace(&mut w.looking, looking) != looking);
    }

    /// How soon changes should be known.
    pub fn set_within(&self, within: Duration) {
        self.0
            .send_if_modified(|w| std::mem::replace(&mut w.within, within) != within);
    }

    /// Check now. The feed answers even if nothing changed.
    pub fn check(&self) {
        self.0.send_modify(|w| w.checks += 1);
    }
}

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
        snapshots(attention, move || {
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
        snapshots(attention, move || {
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
        let rounds = wakes(attention).then(move |_| {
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

/// Why a feed looks for changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wake {
    /// It was asked to, or has never looked: it owes an answer.
    Asked,
    /// It is time.
    Due,
}

/// When to look: at once, whenever asked, and as often as the consumer wants
/// while it is looking. The time runs from the end of the last look.
fn wakes(attention: &Attention) -> impl Stream<Item = Wake> + Send + use<> {
    let mut wanted = attention.0.subscribe();
    let checks = wanted.borrow_and_update().checks;
    stream::unfold(
        (wanted, checks, true),
        |(mut wanted, mut seen, first)| async move {
            if first {
                return Some((Wake::Asked, (wanted, seen, false)));
            }
            let start = Instant::now();
            loop {
                let now = *wanted.borrow_and_update();
                if now.checks != seen {
                    seen = now.checks;
                    return Some((Wake::Asked, (wanted, seen, false)));
                }
                tokio::select! {
                    changed = wanted.changed() => changed.ok()?,
                    () = tokio::time::sleep_until(start + now.within), if now.looking => {
                        return Some((Wake::Due, (wanted, seen, false)));
                    }
                }
            }
        },
    )
}

/// A feed of something that can only be fetched whole: what it is now, then
/// what it becomes. An error is reported once until it changes.
fn snapshots<T, F>(
    attention: &Attention,
    mut fetch: impl FnMut() -> F + Send + 'static,
) -> Feed<Result<T>>
where
    T: Clone + PartialEq + Send + 'static,
    F: Future<Output = Result<T>> + Send + 'static,
{
    let mut last: Option<std::result::Result<T, String>> = None;
    let looks = wakes(attention).then(move |wake| {
        let fetched = fetch();
        async move { (wake, fetched.await) }
    });
    Box::pin(looks.filter_map(move |(wake, found)| {
        let new = found.as_ref().map(T::clone).map_err(ToString::to_string);
        let news = wake == Wake::Asked || last.as_ref() != Some(&new);
        last = Some(new);
        std::future::ready(news.then_some(found))
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::ClientError;

    const MINUTE: Duration = Duration::from_mins(1);

    type Script = Arc<Mutex<(VecDeque<std::result::Result<u32, &'static str>>, usize)>>;

    /// A feed whose fetches give `answers` in turn, the last one for good,
    /// and how many there were.
    fn scripted(
        attention: &Attention,
        answers: &[std::result::Result<u32, &'static str>],
    ) -> (Feed<Result<u32>>, Script) {
        let script: Script = Arc::new(Mutex::new((answers.iter().copied().collect(), 0)));
        let shared = Arc::clone(&script);
        let feed = snapshots(attention, move || {
            let mut script = shared.lock().unwrap();
            script.1 += 1;
            let answer = if script.0.len() > 1 {
                script.0.pop_front()
            } else {
                script.0.front().copied()
            };
            drop(script);
            async move {
                let answer = answer.unwrap();
                answer.map_err(|e| ClientError::Api(e.to_owned()))
            }
        });
        (feed, script)
    }

    /// What the feed says within `time`, if anything.
    async fn within(feed: &mut Feed<Result<u32>>, time: Duration) -> Option<Result<u32>> {
        tokio::time::timeout(time, feed.next()).await.ok().flatten()
    }

    #[tokio::test(start_paused = true)]
    async fn a_feed_speaks_only_of_changes() {
        let attention = Attention::new(MINUTE);
        let (mut feed, script) = scripted(&attention, &[Ok(1), Ok(1), Ok(1), Ok(2)]);
        assert_eq!(within(&mut feed, MINUTE / 2).await.unwrap().unwrap(), 1);
        // Two looks find nothing new; the third does.
        assert!(within(&mut feed, MINUTE * 5 / 2).await.is_none());
        assert_eq!(within(&mut feed, MINUTE).await.unwrap().unwrap(), 2);
        assert_eq!(script.lock().unwrap().1, 4);
    }

    #[tokio::test(start_paused = true)]
    async fn asking_always_gets_an_answer_at_once() {
        let attention = Attention::new(MINUTE);
        let (mut feed, _) = scripted(&attention, &[Ok(1)]);
        within(&mut feed, MINUTE).await.unwrap().unwrap();
        attention.check();
        let answer = within(&mut feed, Duration::from_millis(1)).await;
        assert_eq!(answer.unwrap().unwrap(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_looking_means_no_requests_until_someone_does() {
        let attention = Attention::new(MINUTE);
        let (mut feed, script) = scripted(&attention, &[Ok(1), Ok(2)]);
        within(&mut feed, MINUTE).await.unwrap().unwrap();
        attention.set_looking(false);
        assert!(within(&mut feed, MINUTE * 60).await.is_none());
        assert_eq!(script.lock().unwrap().1, 1);
        attention.set_looking(true);
        let caught_up = within(&mut feed, MINUTE).await;
        assert_eq!(caught_up.unwrap().unwrap(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn an_error_is_told_once_and_so_is_recovery() {
        let attention = Attention::new(MINUTE);
        let (mut feed, _) = scripted(&attention, &[Ok(1), Err("down"), Err("down"), Ok(1)]);
        assert!(within(&mut feed, MINUTE).await.unwrap().is_ok());
        assert!(within(&mut feed, MINUTE * 3 / 2).await.unwrap().is_err());
        assert!(within(&mut feed, MINUTE * 3 / 2).await.is_none());
        assert!(within(&mut feed, MINUTE).await.unwrap().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn wanting_it_sooner_applies_at_once_and_letting_go_ends_it() {
        let attention = Attention::new(MINUTE * 60);
        let (mut feed, _) = scripted(&attention, &[Ok(1), Ok(2)]);
        within(&mut feed, MINUTE).await.unwrap().unwrap();
        attention.set_within(MINUTE);
        assert_eq!(within(&mut feed, MINUTE * 2).await.unwrap().unwrap(), 2);
        drop(attention);
        let ended = tokio::time::timeout(MINUTE, feed.next()).await;
        assert!(matches!(ended, Ok(None)));
    }
}
