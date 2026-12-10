use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use crate::scheduled_worker::{self, ScheduledWorkerGuard};
use common::time::UtcInstant;
use host::feed::{self, FeedPath};
use storage::{PostStorage, WriteScope, feed_jobs::enqueue_regenerations, job_queue::JobQueue};
use tokio::{sync::Mutex, time};

use super::continuation::{report_storage, require_confirmed_mutation};

/// Max paths per enqueue transaction: bounds the write-lock hold of a go-live
/// fan-out (a post-outage catch-up can be arbitrarily large) so batching #766's
/// churn away can't reintroduce the long-hold failure mode.
const ENQUEUE_CHUNK: usize = 256;

/// The background feed worker: enqueues the regeneration of the feeds that a
/// post reaches by going live, which no write announces. The job runner does
/// the rest. Its dependencies are constructor parameters rather than a shared
/// bundle (see [ADR-0016]).
///
/// [ADR-0016]: ../../../docs/adr/0016-dependency-injection-and-appstate.md
pub struct FeedWorker {
    posts: Arc<dyn PostStorage>,
    jobs: Arc<dyn JobQueue>,
    write_scope: WriteScope,
    /// The instant of the previous [`go_live_pass`](Self::go_live_pass), or
    /// `None` before the first pass. `None` triggers the feed-relative startup
    /// catch-up; a `Some(last)` runs the steady-state `(last, now]` window.
    last_tick: Mutex<Option<UtcInstant>>,
}

impl FeedWorker {
    #[must_use]
    pub fn new(
        posts: Arc<dyn PostStorage>,
        jobs: Arc<dyn JobQueue>,
        write_scope: WriteScope,
    ) -> Self {
        Self {
            posts,
            jobs,
            write_scope,
            last_tick: Mutex::new(None),
        }
    }

    /// Enqueues feed regeneration for posts that crossed into "live" since the
    /// last pass — the durability mechanism for future-dated posts, which reach
    /// cached feeds with no accompanying write (immediate/backdated publishes
    /// self-enqueue on the write path and are never reasoned about here).
    ///
    /// The first call (`last_tick == None`) runs the feed-relative startup
    /// catch-up: any cached feed whose surface has a live post newer than its
    /// `generated_at` is re-enqueued, healing a restart that straddled a
    /// go-live. Every later call runs the steady-state `(last_tick, now]` window
    /// pass, fanning each newly-live post out to its affected feed surfaces.
    /// Both branches seed `last_tick = now`, and both enqueue their fan-out in
    /// deduped, `ENQUEUE_CHUNK`-bounded batches — per-row autocommit enqueue
    /// loops are the `SQLite` write-lock churn that starved live requests in
    /// #766, and one unbounded transaction would be the equally-banned long hold.
    ///
    /// # Errors
    ///
    /// Returns an error if a storage read, transaction acquisition, job enqueue,
    /// or commit acknowledgement fails.
    pub async fn go_live_pass(&self, now: UtcInstant) -> anyhow::Result<()> {
        let mut last_tick = self.last_tick.lock().await;
        let urls = match *last_tick {
            None => self.posts.feed_urls_needing_catchup(now).await?,
            Some(last) => {
                let mut urls = Vec::new();
                for post in self.posts.list_posts_gone_live_between(last, now).await? {
                    urls.extend(feed::affected_feed_urls(&post.username, &post.tag_slugs));
                }
                urls
            }
        };
        // Every post's fan-out contains the site-wide surfaces, so two untagged
        // posts share 3 of their 12 URLs; deduping trims the batch, and the
        // queue's keys would collapse the rest anyway.
        let mut seen = HashSet::new();
        let urls: Vec<FeedPath> = urls
            .into_iter()
            .filter(|url| seen.insert(url.clone()))
            .collect();
        // An idle pass yields zero chunks (no storage call at all), a normal
        // tick one, and a post-outage catch-up as many bounded holds as it needs.
        for chunk in urls.chunks(ENQUEUE_CHUNK) {
            let jobs = Arc::clone(&self.jobs);
            let paths = chunk.to_vec();
            let outcome = self
                .write_scope
                .run(move |transaction| {
                    Box::pin(async move {
                        enqueue_regenerations(jobs.as_ref(), transaction, &paths, now).await
                    })
                })
                .await?;
            require_confirmed_mutation(outcome, "feed job enqueue")?;
        }
        *last_tick = Some(now);
        Ok(())
    }

    /// Runs one go-live pass, reporting a failure, which the next pass retries.
    pub async fn tick(&self) {
        if let Err(error) = self.go_live_pass(UtcInstant::now()).await {
            report_storage("server.feed.go_live_pass", error.as_ref());
        }
    }

    /// Starts the feed worker at the cadence selected by the composition root.
    /// Its first tick comes one interval after start.
    ///
    /// # Errors
    ///
    /// Returns an error if the interval is zero.
    pub(crate) fn start(self, interval: Duration) -> anyhow::Result<ScheduledWorkerGuard> {
        anyhow::ensure!(!interval.is_zero(), "feed worker interval must be non-zero");

        let worker = Arc::new(self);
        Ok(ScheduledWorkerGuard::spawn(
            "server.feed.run",
            scheduled_worker::every(time::Instant::now() + interval, interval),
            move || {
                let worker = Arc::clone(&worker);
                async move { worker.tick().await }
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::test_support::{trace_capture, trace_text};
    use common::test_support::parse_username;
    use rstest::*;
    use rstest_reuse::*;
    use sqlx::Error as SqlxError;
    use storage::{
        GoLivePost, MockPostStorage,
        feed_jobs::FeedRegeneration,
        job_queue::MockJobQueue,
        test_support::{
            Backend, JobWrite, TestEnv, backends, fail_job_writes, mend_job_writes,
            mock_write_scope, pending_keys,
        },
    };

    fn path(value: &str) -> FeedPath {
        value.parse().expect("valid feed path in test")
    }

    fn worker(posts: MockPostStorage, env: &TestEnv) -> FeedWorker {
        FeedWorker::new(Arc::new(posts), env.jobs(), env.write_scope())
    }

    /// The feeds whose regeneration is pending.
    async fn pending(env: &TestEnv) -> Vec<String> {
        pending_keys::<FeedRegeneration>(env).await
    }

    #[apply(backends)]
    #[tokio::test]
    async fn the_startup_catch_up_then_each_window_enqueue_their_feeds_once(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let mut posts = MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .times(1)
            .returning(|_| {
                Ok(vec![
                    path("/feed.rss"),
                    path("/~alice/feed.rss"),
                    path("/feed.rss"),
                ])
            });
        // Two just-live untagged posts: 2 surfaces x 3 formats each = 12 URLs,
        // minus the 3 site-wide surfaces both share = 9.
        posts
            .expect_list_posts_gone_live_between()
            .times(1)
            .returning(|_, _| {
                Ok(["alice", "bob"]
                    .map(|username| GoLivePost {
                        username: parse_username(username),
                        tag_slugs: vec![],
                    })
                    .to_vec())
            });
        let worker = worker(posts, &env);
        worker
            .go_live_pass(UtcInstant::now())
            .await
            .expect("catch-up");
        assert_eq!(pending(&env).await, ["/feed.rss", "/~alice/feed.rss"]);

        worker
            .go_live_pass(UtcInstant::now())
            .await
            .expect("window");
        assert_eq!(pending(&env).await.len(), 9);
    }

    // guard:no-backend — a mock queue counts the batches.
    #[tokio::test]
    async fn a_catch_up_is_enqueued_in_bounded_batches() {
        let mut posts = MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .times(1)
            .returning(|_| {
                Ok((0..=ENQUEUE_CHUNK)
                    .map(|index| path(&format!("/tags/{index}/feed.rss")))
                    .collect())
            });
        let mut jobs = MockJobQueue::new();
        jobs.expect_enqueue_many()
            .times(2)
            .withf(|_, jobs, _| jobs.len() <= ENQUEUE_CHUNK)
            .returning(|_, _, _| Ok(()));
        FeedWorker::new(Arc::new(posts), Arc::new(jobs), mock_write_scope())
            .go_live_pass(UtcInstant::now())
            .await
            .expect("bounded catch-up pass");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_failed_pass_is_reported_and_tried_again(#[case] backend: Backend) {
        let env = backend.setup().await;
        let mut posts = MockPostStorage::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        posts
            .expect_feed_urls_needing_catchup()
            .times(3)
            .returning(move |_| match counted.fetch_add(1, Ordering::SeqCst) {
                0 => Err(SqlxError::PoolClosed),
                _ => Ok(vec![path("/feed.rss")]),
            });
        let worker = worker(posts, &env);
        let (guard, output) = trace_capture();
        worker.tick().await;
        drop(guard);
        let reported = r#""error.context":"server.feed.go_live_pass""#;
        assert_eq!(trace_text(&output).matches(reported).count(), 1);

        fail_job_writes(&env, JobWrite::Insert).await;
        let failed = worker.go_live_pass(UtcInstant::now()).await;
        assert!(failed.is_err(), "the enqueue fails");
        mend_job_writes(&env).await;
        worker
            .go_live_pass(UtcInstant::now())
            .await
            .expect("retried");
        assert_eq!(pending(&env).await, ["/feed.rss"]);
    }

    // guard:no-backend — mock storage proves when the worker ticks.
    #[rstest]
    #[case::capture(Duration::from_millis(250))]
    #[case::production(Duration::from_secs(10))]
    #[tokio::test(start_paused = true)]
    async fn start_ticks_after_one_interval_and_then_at_every_interval(#[case] interval: Duration) {
        let ticks = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&ticks);
        let mut posts = MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .returning(move |_| {
                counted.fetch_add(1, Ordering::Relaxed);
                Ok(vec![])
            });
        let counted = Arc::clone(&ticks);
        posts
            .expect_list_posts_gone_live_between()
            .returning(move |_, _| {
                counted.fetch_add(1, Ordering::Relaxed);
                Ok(vec![])
            });
        let worker = FeedWorker::new(
            Arc::new(posts),
            Arc::new(MockJobQueue::new()),
            mock_write_scope(),
        );
        let guard = worker.start(interval).expect("start feed worker");

        time::sleep(interval / 2).await;
        assert_eq!(ticks.load(Ordering::Relaxed), 0);
        time::sleep(interval).await;
        assert_eq!(ticks.load(Ordering::Relaxed), 1);
        time::sleep(interval).await;
        assert_eq!(ticks.load(Ordering::Relaxed), 2);
        guard.shutdown().await;
    }
}
