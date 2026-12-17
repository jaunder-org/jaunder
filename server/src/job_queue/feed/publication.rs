//! Announces a cached feed to the site's `WebSub` hub.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use common::{
    tagged_url::{self, FeedUrl},
    time::UtcInstant,
};
use host::{
    feed::FeedPath,
    metrics::{self, PingOutcome},
};
use storage::{
    FeedCacheStorage, WriteScope,
    feed_jobs::{FeedPublication, FeedRegeneration},
    job_queue::{Failure, FailureClass, JobAttempts, JobQueue},
};

use super::steps::{enqueue, failure, gate_failure, snapshot_failure, write_failure};
use crate::{
    job_queue::{Backoffs, Handler, write},
    publisher::PublisherService,
    websub::{WebSubClient, WebSubError},
};

/// Handles [`FeedPublication`].
pub struct PublicationHandler {
    publisher: Arc<PublisherService>,
    feed_cache: Arc<dyn FeedCacheStorage>,
    websub: Arc<dyn WebSubClient>,
    jobs: Arc<dyn JobQueue>,
    write_scope: WriteScope,
    clock: fn() -> UtcInstant,
}

impl PublicationHandler {
    #[must_use]
    pub fn new(
        publisher: Arc<PublisherService>,
        feed_cache: Arc<dyn FeedCacheStorage>,
        websub: Arc<dyn WebSubClient>,
        jobs: Arc<dyn JobQueue>,
        write_scope: WriteScope,
        clock: fn() -> UtcInstant,
    ) -> Self {
        Self {
            publisher,
            feed_cache,
            websub,
            jobs,
            write_scope,
            clock,
        }
    }

    /// Has the feed rendered again in place of this announcement. A regeneration
    /// that commits enqueues the feed's publication again.
    async fn regenerate_instead(&self, path: &FeedPath) -> Result<(), Failure> {
        let jobs = Arc::clone(&self.jobs);
        let regeneration = FeedRegeneration { path: path.clone() }.new_job();
        let now = (self.clock)();
        write(&self.write_scope, write_failure, move |transaction| {
            Box::pin(async move { enqueue(jobs.as_ref(), transaction, regeneration, now).await })
        })
        .await
    }
}

#[async_trait]
impl Handler for PublicationHandler {
    type Job = FeedPublication;

    /// Ten attempts over about three days, so that announcements outlast a hub's
    /// long outage.
    const SCHEDULE: Backoffs = Backoffs {
        first: Duration::from_mins(1),
        rest: &[
            Duration::from_mins(5),
            Duration::from_mins(30),
            Duration::from_hours(2),
            Duration::from_hours(4),
            Duration::from_hours(8),
            Duration::from_hours(12),
            Duration::from_hours(24),
            Duration::from_hours(24),
        ],
    };

    async fn perform(&self, job: &FeedPublication, attempt: JobAttempts) -> Result<(), Failure> {
        let snapshot = self.publisher.snapshot().await.map_err(snapshot_failure)?;
        let cached = self.feed_cache.get(&job.path).await.map_err(|error| {
            let context = "server.feed.publication_cache_read";
            let what = "publication cache read failed";
            failure(FailureClass::Storage, context, what, error)
        })?;
        if cached.is_none() {
            return self.regenerate_instead(&job.path).await;
        }
        // Held until the ping ends, so the hub cannot change under it.
        let gate = self
            .publisher
            .finalization_guard()
            .await
            .map_err(gate_failure)?;
        let current = gate
            .is_current(snapshot.generation)
            .await
            .map_err(|error| {
                let context = "server.feed.publication_generation_check";
                let what = "publisher generation check failed";
                failure(FailureClass::Storage, context, what, error)
            })?;
        if !current {
            // The cached feed was rendered under an older publisher.
            drop(gate);
            return self.regenerate_instead(&job.path).await;
        }
        let Some(hub) = snapshot.feeds.websub_hub_url.as_ref() else {
            // The hub was removed after the feed was regenerated.
            metrics::websub_ping(PingOutcome::NoHub);
            return Ok(());
        };
        let Some(base) = snapshot.identity.base_url.as_ref() else {
            return Err(FailureClass::MissingBaseUrl.diagnosed("site.base_url is unset"));
        };
        let feed: FeedUrl = tagged_url::compose(base, &job.path);
        match self.websub.send_publish(&gate, hub, &feed).await {
            Ok(()) => {
                metrics::websub_ping(PingOutcome::Success);
                Ok(())
            }
            Err(WebSubError::Terminal { reason }) => {
                metrics::websub_ping(PingOutcome::Terminal);
                Err(FailureClass::Rejected.diagnosed(reason))
            }
            Err(WebSubError::Retryable {
                reason,
                retry_after,
            }) => {
                let outcome = if Self::SCHEDULE.is_last(attempt) {
                    PingOutcome::Exhausted
                } else {
                    PingOutcome::Failed
                };
                metrics::websub_ping(outcome);
                // The client has already bounded the hub's requested delay.
                let failure = FailureClass::Transient.diagnosed(reason);
                Err(match retry_after {
                    Some(delay) => failure.after(delay),
                    None => failure,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use host::test_support::metrics::CountedMetrics;
    use rstest::*;
    use rstest_reuse::*;
    use storage::{
        MockPublisherStorage,
        test_support::{Backend, JobWrite, backends, fail_job_writes},
    };

    use super::*;
    use crate::{
        job_queue::feed::fixture::{Answer, Feeds, HUB, SITE, ScriptedHub, diagnosed},
        websub::{RetryableWebSubError, TerminalWebSubError},
    };

    const PINGS: &str = "jaunder.feed.websub_pings";

    /// Feeds whose site feed is cached and whose hub answers as scripted.
    async fn hubbed(backend: Backend, hub: Arc<ScriptedHub>) -> Feeds {
        let feeds = Feeds::over(backend.setup().await, hub);
        feeds.set_hub(Some(HUB)).await;
        feeds.cache().await;
        feeds
    }

    #[test]
    fn publication_is_tried_ten_times_over_about_three_days() {
        let schedule = PublicationHandler::SCHEDULE;
        assert_eq!(schedule.first, Duration::from_mins(1));
        let rest: Vec<_> = schedule.rest.iter().map(Duration::as_secs).collect();
        assert_eq!(
            rest,
            [300, 1800, 7200, 14_400, 28_800, 43_200, 86_400, 86_400]
        );
        assert_eq!(schedule.attempt_budget(), JobAttempts::saturating(10));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_cached_feed_is_announced_at_its_public_url(#[case] backend: Backend) {
        let counted = CountedMetrics::install();
        let feeds = hubbed(backend, ScriptedHub::answering([])).await;
        feeds.publish(1).await.expect("announced");

        let identity = feeds.env.site_config().get_identity().await;
        let base = identity.expect("identity").base_url.expect("base URL");
        let url: FeedUrl = tagged_url::compose(&base, SITE);
        assert_eq!(feeds.hub.pings(), [(HUB.to_owned(), url.to_string())]);
        assert!(feeds.regenerations().await.is_empty());
        counted.assert(PINGS, &[("outcome", "success")], 1);
        assert!(!feeds.publisher.gate_is_held());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_hub_removed_since_the_regeneration_leaves_nothing_to_announce(
        #[case] backend: Backend,
    ) {
        let counted = CountedMetrics::install();
        let feeds = Feeds::new(backend).await;
        feeds.cache().await;
        feeds.publish(1).await.expect("nothing to announce");

        assert!(feeds.hub.pings().is_empty());
        counted.assert(PINGS, &[("outcome", "no_hub")], 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_missing_feed_is_regenerated_instead(#[case] backend: Backend) {
        let feeds = Feeds::new(backend).await;
        feeds.set_hub(Some(HUB)).await;
        feeds.publish(1).await.expect("regenerated instead");

        assert!(feeds.hub.pings().is_empty());
        assert_eq!(feeds.regenerations().await, [SITE]);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_publisher_changed_since_the_snapshot_regenerates_instead(#[case] backend: Backend) {
        let feeds = hubbed(backend, ScriptedHub::answering([])).await;
        let snapshot = feeds.env.publisher().snapshot().await.expect("snapshot");
        let mut publisher = MockPublisherStorage::new();
        publisher
            .expect_snapshot()
            .returning(move || Ok(snapshot.clone()));
        let mut current = [Ok(false), Err(sqlx::Error::PoolClosed)].into_iter();
        publisher
            .expect_is_current_generation()
            .returning(move |_| current.next().expect("checked twice").map_err(Into::into));
        let publisher = Arc::new(PublisherService::new(
            feeds.env.base.path().to_owned(),
            Arc::new(publisher),
            feeds.env.write_scope(),
        ));
        let stale = Feeds { publisher, ..feeds };
        stale.publish(1).await.expect("regenerated instead");
        assert!(stale.hub.pings().is_empty());
        assert_eq!(stale.regenerations().await, [SITE]);

        let failure = stale.publish(1).await.expect_err("unchecked");
        let (class, diagnostic) = diagnosed(&failure);
        assert_eq!(class, FailureClass::Storage);
        assert!(
            diagnostic.starts_with("publisher generation check failed: "),
            "{diagnostic}"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_hub_that_refuses_for_good_buries_the_announcement(#[case] backend: Backend) {
        let counted = CountedMetrics::install();
        let gone: Answer = || {
            Err(WebSubError::Terminal {
                reason: TerminalWebSubError::Http { status: 410 },
            })
        };
        let feeds = hubbed(backend, ScriptedHub::answering([gone])).await;
        let failure = feeds.publish(1).await.expect_err("refused");

        assert_eq!(
            diagnosed(&failure),
            (FailureClass::Rejected, "hub returned terminal HTTP 410")
        );
        assert!(failure.is_terminal());
        counted.assert(PINGS, &[("outcome", "terminal")], 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_busy_hub_is_tried_again_when_it_asks_and_a_spent_schedule_counted(
        #[case] backend: Backend,
    ) {
        let counted = CountedMetrics::install();
        let busy: Answer = || {
            Err(WebSubError::Retryable {
                reason: RetryableWebSubError::Http { status: 503 },
                retry_after: Some(Duration::from_secs(3)),
            })
        };
        let down: Answer = || {
            Err(WebSubError::Retryable {
                reason: RetryableWebSubError::Http { status: 502 },
                retry_after: None,
            })
        };
        let feeds = hubbed(backend, ScriptedHub::answering([busy, down, down])).await;
        let failure = feeds.publish(1).await.expect_err("busy");
        assert_eq!(
            diagnosed(&failure),
            (FailureClass::Transient, "hub returned retryable HTTP 503")
        );
        assert_eq!(failure.retry_after, Some(Duration::from_secs(3)));
        assert!(!failure.is_terminal());

        let failure = feeds.publish(9).await.expect_err("down");
        assert_eq!(
            diagnosed(&failure),
            (FailureClass::Transient, "hub returned retryable HTTP 502")
        );
        assert_eq!(failure.retry_after, None);
        feeds.publish(10).await.expect_err("down for good");
        counted.assert(PINGS, &[("outcome", "failed")], 2);
        counted.assert(PINGS, &[("outcome", "exhausted")], 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_feed_with_no_public_url_to_announce_is_retried(#[case] backend: Backend) {
        let env = backend.setup().base_url(None).await;
        let feeds = Feeds::over(env, ScriptedHub::answering([]));
        feeds.set_hub(Some(HUB)).await;
        feeds.cache().await;
        let failure = feeds.publish(1).await.expect_err("no base URL");

        assert_eq!(
            diagnosed(&failure),
            (FailureClass::MissingBaseUrl, "site.base_url is unset")
        );
        assert!(feeds.hub.pings().is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn an_unavailable_gate_cache_database_or_queue_is_retried(#[case] backend: Backend) {
        let file = tempfile::NamedTempFile::new().expect("a file where the gate would go");
        let gateless = Feeds::new(backend).await.gateless(&file);
        gateless.cache().await;
        let failure = gateless.publish(1).await.expect_err("no gate");
        let (class, diagnostic) = diagnosed(&failure);
        assert_eq!(class, FailureClass::Internal);
        assert!(
            diagnostic.starts_with("publisher finalization unavailable: "),
            "{diagnostic}"
        );

        let feeds = Feeds::new(backend).await;
        fail_job_writes(&feeds.env, JobWrite::Insert).await;
        let failure = feeds.publish(1).await.expect_err("no enqueue");
        let (class, diagnostic) = diagnosed(&failure);
        assert_eq!(class, FailureClass::Storage);
        assert!(
            diagnostic.starts_with("feed job enqueue failed: "),
            "{diagnostic}"
        );

        feeds.env.execute_raw_sql("DROP TABLE feed_cache").await;
        let failure = feeds.publish(1).await.expect_err("no cache");
        let (class, diagnostic) = diagnosed(&failure);
        assert_eq!(class, FailureClass::Storage);
        assert!(
            diagnostic.starts_with("publication cache read failed: "),
            "{diagnostic}"
        );

        feeds.env.base.close_pool().await;
        let failure = feeds.publish(1).await.expect_err("no database");
        let (class, diagnostic) = diagnosed(&failure);
        assert_eq!(class, FailureClass::Storage);
        assert!(
            diagnostic.starts_with("publisher snapshot read failed: "),
            "{diagnostic}"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_hub_change_waits_for_an_open_ping(#[case] backend: Backend) {
        let feeds = hubbed(backend, ScriptedHub::held()).await;
        let stored_hub = async || {
            let snapshot = feeds.env.publisher().snapshot().await.expect("snapshot");
            snapshot.feeds.websub_hub_url.map(|hub| hub.to_string())
        };
        let during_ping = async {
            feeds.hub.started().await;
            let changer = Arc::clone(&feeds.publisher);
            let mut change = tokio::spawn(async move { changer.mutate_hub(None).await });
            // Either the change is held at the gate, or it has finished, which
            // a change that skipped the gate would have done.
            tokio::select! {
                () = feeds.publisher.until_gate_contended() => {}
                _ = &mut change => panic!("the hub changed while the ping held the gate"),
            }
            assert_eq!(stored_hub().await.as_deref(), Some(HUB));
            feeds.hub.release();
            change.await.expect("join").expect("hub removed");
        };
        let (published, ()) = tokio::join!(feeds.publish(1), during_ping);
        published.expect("announced");

        assert_eq!(feeds.hub.pings()[0].0, HUB);
        assert_eq!(stored_hub().await, None);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn another_connection_writes_during_a_ping(#[case] backend: Backend) {
        let feeds = hubbed(backend, ScriptedHub::held()).await;
        let during_ping = async {
            feeds.hub.started().await;
            Feeds::assert_writable(&feeds.env).await;
            feeds.hub.release();
        };
        let (published, ()) = tokio::join!(feeds.publish(1), during_ping);
        published.expect("announced");
        assert!(!feeds.publisher.gate_is_held());
    }
}
