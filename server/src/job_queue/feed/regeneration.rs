//! Renders a feed and caches it, then enqueues its publication.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use common::time::UtcInstant;
use host::metrics::{self, RegenResult};
use storage::{
    CacheCommitOutcome, PostStorage, PublisherSnapshot, WriteScope,
    feed_jobs::{FeedPublication, FeedRegeneration},
    job_queue::{Failure, FailureClass, JobAttempts, JobQueue},
};

use super::{enqueue, failure, write};
use crate::{
    feed::regenerate::{self, RegenerationFailed},
    job_queue::{Backoffs, Handler},
    publisher::{PublisherFinalizationGuard, PublisherService},
};

/// Handles [`FeedRegeneration`].
pub struct RegenerationHandler {
    posts: Arc<dyn PostStorage>,
    publisher: Arc<PublisherService>,
    jobs: Arc<dyn JobQueue>,
    write_scope: WriteScope,
    clock: fn() -> UtcInstant,
}

impl RegenerationHandler {
    #[must_use]
    pub fn new(
        posts: Arc<dyn PostStorage>,
        publisher: Arc<PublisherService>,
        jobs: Arc<dyn JobQueue>,
        write_scope: WriteScope,
        clock: fn() -> UtcInstant,
    ) -> Self {
        Self {
            posts,
            publisher,
            jobs,
            write_scope,
            clock,
        }
    }
}

/// The failure a step of the regeneration ends in.
fn failure_of(failed: RegenerationFailed<Failure>) -> Failure {
    match failed {
        RegenerationFailed::Snapshot(error) => failure(
            FailureClass::Storage,
            "server.feed.publisher_snapshot",
            "publisher snapshot read failed",
            error,
        ),
        RegenerationFailed::Render(error) => failure(
            FailureClass::Internal,
            "server.feed.regenerate",
            "feed render failed",
            error,
        ),
        RegenerationFailed::Gate(error) => failure(
            FailureClass::Internal,
            "server.feed.finalization_guard",
            "publisher finalization unavailable",
            error,
        ),
        RegenerationFailed::Commit(failure) => failure,
    }
}

#[async_trait]
impl Handler for RegenerationHandler {
    type Job = FeedRegeneration;

    /// Seven attempts over about six and a half hours.
    const SCHEDULE: Backoffs = Backoffs {
        first: Duration::from_mins(1),
        rest: &[
            Duration::from_mins(5),
            Duration::from_mins(30),
            Duration::from_hours(2),
            Duration::from_hours(2),
            Duration::from_hours(2),
        ],
    };

    async fn perform(&self, job: &FeedRegeneration, attempt: JobAttempts) -> Result<(), Failure> {
        let (jobs, write_scope, path) = (&self.jobs, &self.write_scope, &job.path);
        let commit = |guard: Arc<PublisherFinalizationGuard>, snapshot: PublisherSnapshot, row| {
            let jobs = Arc::clone(jobs);
            let publication = FeedPublication { path: path.clone() };
            let now = (self.clock)();
            async move {
                // The closure's clone ends with its operation, before COMMIT;
                // `guard`, which this future owns, holds the gate until after it.
                let held = Arc::clone(&guard);
                write(write_scope, move |transaction| {
                    Box::pin(async move {
                        let committed = held
                            .commit_cache_in(transaction, snapshot.generation, row)
                            .await
                            .map_err(|error| {
                                failure(
                                    FailureClass::Storage,
                                    "server.feed.cache_commit",
                                    "cache commit failed",
                                    error,
                                )
                            })?;
                        // A generation that committed was current, so its hub is
                        // the one to announce to. Without one there is nothing to
                        // announce (ADR-0137).
                        let announce = snapshot.feeds.websub_hub_url.is_some();
                        if announce && matches!(committed, CacheCommitOutcome::Committed(_)) {
                            enqueue(jobs.as_ref(), transaction, publication.new_job(), now).await?;
                        }
                        Ok(committed)
                    })
                })
                .await
            }
        };
        let regenerated =
            regenerate::regenerate_current(&self.publisher, self.posts.as_ref(), path, commit)
                .await;
        match regenerated {
            Ok(regenerated) => {
                metrics::feed_regeneration(RegenResult::Ok);
                metrics::feed_regen_duration_ms(
                    u64::try_from(regenerated.render_time.as_millis()).unwrap_or(u64::MAX),
                );
                Ok(())
            }
            Err(failed) => {
                let result = if Self::SCHEDULE.is_last(attempt) {
                    RegenResult::Exhausted
                } else {
                    RegenResult::Error
                };
                metrics::feed_regeneration(result);
                Err(failure_of(failed))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use host::test_support::metrics::CountedMetrics;
    use rstest::*;
    use rstest_reuse::*;
    use sqlx::Error as SqlxError;
    use storage::{
        MockPostStorage,
        test_support::{
            Backend, JobWrite, backends, fail_job_writes,
            write_scope_with_commit_acknowledgement_loss,
        },
    };
    use tokio::{runtime::Handle, sync::Notify, task};

    use super::*;
    use crate::job_queue::feed::fixture::{Feeds, HUB, SITE, diagnosed};

    const REGENERATIONS: &str = "jaunder.feed.regenerations";

    /// Posts whose listing does `during` before it lists none.
    fn listing(during: impl Fn() + Send + 'static) -> Arc<dyn PostStorage> {
        let mut posts = MockPostStorage::new();
        posts
            .expect_list_published_in_window()
            .returning(move |_, _, _, _| {
                during();
                Ok(Vec::new())
            });
        Arc::new(posts)
    }

    #[test]
    fn regeneration_is_tried_seven_times_over_about_six_and_a_half_hours() {
        let schedule = RegenerationHandler::SCHEDULE;
        assert_eq!(schedule.first, Duration::from_mins(1));
        let rest: Vec<_> = schedule.rest.iter().map(Duration::as_secs).collect();
        assert_eq!(rest, [300, 1800, 7200, 7200, 7200]);
        assert_eq!(schedule.attempt_budget(), JobAttempts::saturating(7));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_regenerated_feed_is_cached_and_announced_only_when_there_is_a_hub(
        #[case] backend: Backend,
    ) {
        let counted = CountedMetrics::install();
        let feeds = Feeds::new(backend).await;
        feeds.regenerate(1).await.expect("regenerated");
        assert!(feeds.cached().await);
        assert!(feeds.publications().await.is_empty());

        feeds.set_hub(Some(HUB)).await;
        feeds.regenerate(1).await.expect("regenerated");
        assert!(feeds.cached().await);
        assert_eq!(feeds.publications().await, [SITE]);
        counted.assert(REGENERATIONS, &[("result", "ok")], 2);
        counted.assert("jaunder.feed.regeneration_duration", &[], 2);
    }

    #[apply(backends)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_render_made_stale_is_rendered_again_in_the_same_attempt(#[case] backend: Backend) {
        let counted = CountedMetrics::install();
        let feeds = Feeds::new(backend).await;
        feeds.set_hub(Some(HUB)).await;
        let (env, renders) = (Arc::clone(&feeds.env), Arc::new(AtomicUsize::new(0)));
        let rendered = Arc::clone(&renders);
        // The first render outlives its generation, as when another server
        // changes the publisher meanwhile.
        let posts = listing(move || {
            if rendered.fetch_add(1, Ordering::SeqCst) == 0 {
                let advance = "UPDATE publisher_state SET generation = generation + 1";
                task::block_in_place(|| Handle::current().block_on(env.execute_raw_sql(advance)));
            }
        });
        let feeds = Feeds { posts, ..feeds };
        feeds.regenerate(1).await.expect("regenerated");

        assert_eq!(renders.load(Ordering::SeqCst), 2);
        assert!(feeds.cached().await);
        assert_eq!(feeds.publications().await, [SITE]);
        counted.assert(REGENERATIONS, &[("result", "ok")], 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_failed_render_is_retried_and_a_spent_schedule_counted(#[case] backend: Backend) {
        let counted = CountedMetrics::install();
        let feeds = Feeds::new(backend).await;
        let mut posts = MockPostStorage::new();
        posts
            .expect_list_published_in_window()
            .returning(|_, _, _, _| Err(SqlxError::PoolClosed));
        let feeds = Feeds {
            posts: Arc::new(posts),
            ..feeds
        };
        for attempt in [1, 6, 7] {
            let failure = feeds.regenerate(attempt).await.expect_err("no posts");
            let (class, diagnostic) = diagnosed(&failure);
            assert_eq!(class, FailureClass::Internal);
            assert!(
                diagnostic.starts_with("feed render failed: storage error: "),
                "{diagnostic}"
            );
        }
        counted.assert(REGENERATIONS, &[("result", "error")], 2);
        counted.assert(REGENERATIONS, &[("result", "exhausted")], 1);
        counted.assert(REGENERATIONS, &[("result", "ok")], 0);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn an_unavailable_gate_or_unreadable_publisher_is_retried(#[case] backend: Backend) {
        let file = tempfile::NamedTempFile::new().expect("a file where the gate would go");
        let feeds = Feeds::new(backend).await.gateless(&file);
        let failure = feeds.regenerate(1).await.expect_err("no gate");
        let (class, diagnostic) = diagnosed(&failure);
        assert_eq!(class, FailureClass::Internal);
        assert!(
            diagnostic.starts_with("publisher finalization unavailable: "),
            "{diagnostic}"
        );

        feeds.env.base.close_pool().await;
        let failure = feeds.regenerate(1).await.expect_err("no database");
        let (class, diagnostic) = diagnosed(&failure);
        assert_eq!(class, FailureClass::Storage);
        assert!(
            diagnostic.starts_with("publisher snapshot read failed: "),
            "{diagnostic}"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_failed_commit_or_enqueue_rolls_back_and_is_retried(#[case] backend: Backend) {
        let feeds = Feeds::new(backend).await;
        feeds.set_hub(Some(HUB)).await;
        fail_job_writes(&feeds.env, JobWrite::Insert).await;
        let failure = feeds.regenerate(1).await.expect_err("no enqueue");
        let (class, diagnostic) = diagnosed(&failure);
        assert_eq!(class, FailureClass::Storage);
        assert!(
            diagnostic.starts_with("feed job enqueue failed: "),
            "{diagnostic}"
        );
        assert!(!feeds.cached().await, "the cache write is rolled back");

        feeds.env.execute_raw_sql("DROP TABLE feed_cache").await;
        let failure = feeds.regenerate(1).await.expect_err("no cache");
        let (class, diagnostic) = diagnosed(&failure);
        assert_eq!(class, FailureClass::Storage);
        assert!(
            diagnostic.starts_with("cache commit failed: "),
            "{diagnostic}"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_write_scope_that_cannot_begin_or_confirm_its_commit_is_retried(
        #[case] backend: Backend,
    ) {
        let feeds = Feeds::new(backend).await;
        let lossy = write_scope_with_commit_acknowledgement_loss(&feeds.env.write_scope());
        let lossy = Feeds {
            write_scope: lossy,
            ..feeds
        };
        let failure = lossy.regenerate(1).await.expect_err("unacknowledged");
        assert_eq!(
            diagnosed(&failure),
            (
                FailureClass::Storage,
                "feed write: commit acknowledgement was indeterminate"
            )
        );

        let closed = backend.setup().await;
        let write_scope = closed.write_scope();
        closed.base.close_pool().await;
        let unopened = Feeds {
            write_scope,
            ..lossy
        };
        let failure = unopened.regenerate(1).await.expect_err("no scope");
        let (class, diagnostic) = diagnosed(&failure);
        assert_eq!(class, FailureClass::Storage);
        assert!(diagnostic.starts_with("feed write: "), "{diagnostic}");
    }

    #[apply(backends)]
    #[tokio::test(flavor = "multi_thread")]
    async fn another_connection_writes_during_a_render(#[case] backend: Backend) {
        let feeds = Feeds::new(backend).await;
        let env = Arc::clone(&feeds.env);
        let posts = listing(move || {
            task::block_in_place(|| Handle::current().block_on(Feeds::assert_writable(&env)));
        });
        let feeds = Feeds { posts, ..feeds };
        feeds.regenerate(1).await.expect("regenerated");
        assert!(feeds.cached().await);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn another_connection_writes_during_a_gate_wait(#[case] backend: Backend) {
        let feeds = Feeds::new(backend).await;
        let rendered = Arc::new(Notify::new());
        let notify = Arc::clone(&rendered);
        let feeds = Feeds {
            posts: listing(move || notify.notify_one()),
            ..feeds
        };
        let holder = feeds.publisher.finalization_guard().await.expect("gate");
        // The regeneration has rendered and cannot pass the gate this holds.
        let probe = async {
            rendered.notified().await;
            Feeds::assert_writable(&feeds.env).await;
            assert!(!feeds.cached().await, "nothing is committed past the gate");
            drop(holder);
        };
        let (regenerated, ()) = tokio::join!(feeds.regenerate(1), probe);
        regenerated.expect("regenerated");
        assert!(feeds.cached().await);
        assert!(!feeds.publisher.gate_is_held());
    }
}
