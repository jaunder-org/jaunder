use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use crate::publisher::PublisherService;
use crate::scheduled_worker::{ScheduledWorkerGuard, WorkTracker};
use crate::websub::WebSubClient;
use application::feed_publication::{Group, Phase, Row};
use common::time::UtcInstant;
use host::feed::{self, FeedEventPhase, FeedPath};
use storage::{FeedCacheStorage, FeedEventRecord, FeedEventStorage, PostStorage, WriteScope};
use tokio::{
    sync::Mutex,
    time::{self, MissedTickBehavior},
};

use super::{
    continuation::{report_storage, require_confirmed_mutation},
    publication_session::PublicationSession,
    status::FeedStatusWriter,
};

const BATCH_LIMIT: usize = 200;
const LEASE_TIMEOUT: Duration = Duration::from_mins(5);
/// Max URLs per `enqueue_many` transaction: bounds the write-lock hold of a
/// go-live fan-out (a post-outage catch-up can be arbitrarily large) so
/// batching #766's churn away can't reintroduce the long-hold failure mode.
const ENQUEUE_CHUNK: usize = 256;

/// The background feed worker: the dependencies it needs to regenerate feeds
/// and ping the `WebSub` hub, declared explicitly as constructor parameters
/// rather than reached through a shared bundle (see [ADR-0016]).
///
/// [ADR-0016]: ../../../docs/adr/0016-dependency-injection-and-appstate.md
pub struct FeedWorker {
    posts: Arc<dyn PostStorage>,
    feed_cache: Arc<dyn FeedCacheStorage>,
    write_scope: Arc<WriteScope>,
    publisher: Arc<PublisherService>,
    feed_events: Arc<dyn FeedEventStorage>,
    websub: Arc<dyn WebSubClient>,
    statuses: FeedStatusWriter,
    /// The instant of the previous [`go_live_pass`](Self::go_live_pass), or
    /// `None` before the first pass. `None` triggers the feed-relative startup
    /// catch-up; a `Some(last)` runs the steady-state `(last, now]` window.
    last_tick: Mutex<Option<UtcInstant>>,
}

impl FeedWorker {
    /// Builds a feed worker from explicit rendering, publication, event, and
    /// `WebSub` seams. [`PublisherService`] owns coherent snapshots and finalization.
    #[must_use]
    pub fn new(
        posts: Arc<dyn PostStorage>,
        feed_cache: Arc<dyn FeedCacheStorage>,
        write_scope: Arc<WriteScope>,
        publisher: Arc<PublisherService>,
        feed_events: Arc<dyn FeedEventStorage>,
        websub: Arc<dyn WebSubClient>,
    ) -> Self {
        let statuses = FeedStatusWriter::new(Arc::clone(&feed_events), Arc::clone(&write_scope));
        Self {
            posts,
            feed_cache,
            write_scope,
            publisher,
            feed_events,
            websub,
            statuses,
            last_tick: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn posts(&self) -> &dyn PostStorage {
        self.posts.as_ref()
    }

    async fn claim_pending_batch(&self) -> anyhow::Result<Vec<FeedEventRecord>> {
        let feed_events = Arc::clone(&self.feed_events);
        require_confirmed_mutation(
            self.write_scope
                .run(move |transaction| {
                    Box::pin(async move {
                        feed_events
                            .claim_pending_batch(transaction, BATCH_LIMIT, LEASE_TIMEOUT)
                            .await
                    })
                })
                .await?,
            "feed-event claim",
        )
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
    /// Both branches seed `last_tick = now`, and both enqueue their fan-out as
    /// deduped, `ENQUEUE_CHUNK`-bounded `enqueue_many` batches — per-row
    /// autocommit enqueue loops are the `SQLite` write-lock churn that starved
    /// live requests in #766, and one unbounded transaction would be the
    /// equally-banned long hold.
    ///
    /// # Errors
    ///
    /// Returns an error if a storage read, transaction acquisition, feed-event
    /// enqueue, or commit acknowledgement fails.
    pub async fn go_live_pass(&self, now: UtcInstant) -> anyhow::Result<()> {
        let mut last_tick = self.last_tick.lock().await;
        let urls = match *last_tick {
            None => self.posts().feed_urls_needing_catchup(now).await?,
            Some(last) => {
                let mut urls = Vec::new();
                for post in self.posts().list_posts_gone_live_between(last, now).await? {
                    urls.extend(feed::affected_feed_urls(&post.username, &post.tag_slugs));
                }
                urls
            }
        };
        // Dedupe across posts: every post's fan-out contains the site-wide
        // surfaces, so two untagged posts share 3 of their 12 URLs — fewer
        // rows is the point of batching. (The drain also groups by feed_path,
        // so this only trims volume, never changes which feeds regenerate.)
        let mut seen = HashSet::new();
        let urls: Vec<FeedPath> = urls
            .into_iter()
            .filter(|url| seen.insert(url.clone()))
            .collect();
        // Bounded chunks per transaction: an idle pass yields zero chunks (no
        // storage call at all), a normal tick one, and a post-outage catch-up
        // as many bounded holds as it needs — never one unbounded hold.
        for chunk in urls.chunks(ENQUEUE_CHUNK) {
            let feed_events = Arc::clone(&self.feed_events);
            let paths = chunk.to_vec();
            let outcome = self
                .write_scope
                .run(move |transaction| {
                    Box::pin(async move { feed_events.enqueue_many(transaction, &paths).await })
                })
                .await?;
            require_confirmed_mutation(outcome, "feed-event enqueue")?;
        }
        *last_tick = Some(now);
        Ok(())
    }

    /// Claims rows, then processes each feed surface from exactly one publisher
    /// snapshot. A snapshot failure is a regeneration failure, never `NoHub`.
    pub async fn tick(&self) {
        if let Err(error) = self.go_live_pass(UtcInstant::now()).await {
            report_storage("server.feed.go_live_pass", error.as_ref());
        }
        let claimed = match self.claim_pending_batch().await {
            Ok(rows) => rows,
            Err(error) => {
                report_storage("server.feed.claim_pending", error.as_ref());
                return;
            }
        };
        let mut groups: HashMap<FeedPath, Vec<FeedEventRecord>> = HashMap::new();
        for row in claimed {
            groups.entry(row.feed_path.clone()).or_default().push(row);
        }
        for (path, rows) in groups {
            self.process_feed_group(path, rows).await;
        }
    }

    /// Hands the group to the application core, which decides its every step.
    async fn process_feed_group(&self, feed_path: FeedPath, rows: Vec<FeedEventRecord>) {
        let group = Group {
            rows: rows.iter().map(core_row).collect(),
        };
        PublicationSession::new(
            feed_path,
            self.posts(),
            self.feed_cache.as_ref(),
            self.publisher.as_ref(),
            self.websub.as_ref(),
            &self.statuses,
        )
        .run(group)
        .await;
    }

    /// Starts the feed worker scheduler at the cadence selected by the
    /// composition root. Subsecond cadences use one scheduler activation to
    /// drive a `Tokio` interval because `tokio-cron-scheduler` stores repeated
    /// durations at whole-second precision. The returned guard owns scheduler
    /// admission and drains admitted work during shutdown.
    ///
    /// # Errors
    ///
    /// Returns an error if the interval is zero or the scheduler fails to start.
    pub(crate) async fn start(self, interval: Duration) -> anyhow::Result<ScheduledWorkerGuard> {
        anyhow::ensure!(!interval.is_zero(), "feed worker interval must be non-zero");

        let worker = Arc::new(self);
        let scheduler = tokio_cron_scheduler::JobScheduler::new().await?;
        let tracker = WorkTracker::default();
        let job = if interval < Duration::from_secs(1) {
            let job_tracker = tracker.clone();
            let stop_tracker = tracker.clone();
            tokio_cron_scheduler::Job::new_one_shot_async(Duration::ZERO, move |_uuid, _lock| {
                let worker = worker.clone();
                let tracker = job_tracker.clone();
                let stop = stop_tracker.clone();
                Box::pin(tracker.run(async move {
                    let mut ticker = time::interval(interval);
                    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    loop {
                        tokio::select! {
                            biased;
                            () = stop.stopped() => break,
                            _ = ticker.tick() => spawn_tick(worker.clone()).await,
                        }
                    }
                }))
            })?
        } else {
            let job_tracker = tracker.clone();
            tokio_cron_scheduler::Job::new_repeated_async(interval, move |_uuid, _lock| {
                let tracker = job_tracker.clone();
                Box::pin(tracker.run(spawn_tick(worker.clone())))
            })?
        };
        scheduler.add(job).await?;
        ScheduledWorkerGuard::start(scheduler, tracker).await
    }
}

/// What the application core sees of a claimed row.
fn core_row(record: &FeedEventRecord) -> Row {
    Row {
        id: record.id,
        phase: match record.phase {
            FeedEventPhase::Regeneration => Phase::Regeneration,
            FeedEventPhase::Publication => Phase::Publication,
        },
        regeneration_attempts: record.regeneration_attempts,
        publication_attempts: record.publication_attempts,
    }
}

/// Drives one [`FeedWorker::tick`] as an owned, boxed future — the body the cron
/// scheduler runs on every fire. Extracted from the scheduler closure so its
/// single meaningful statement sits on an ordinary, testable line rather than
/// inside a closure the scheduler only ever invokes at runtime.
fn spawn_tick(worker: Arc<FeedWorker>) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(async move {
        worker.tick().await;
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::{
        feed::test_support::{assert_context_once, cache_row, trace_capture, trace_text},
        websub::NoopWebSubClient,
    };
    use common::ids::FeedEventId;
    use host::feed::FeedEventStatus;
    use rstest::*;
    use rstest_reuse::*;
    use sqlx::Error as SqlxError;
    use storage::{
        FeedEventError, MockFeedCacheStorage, MockFeedEventStorage, MockPublisherStorage,
        test_support::{Backend, TestEnv, backends, mock_write_scope},
    };

    fn event(id: i64, feed_url: &str, attempts: i32) -> FeedEventRecord {
        let now = UtcInstant::now();
        FeedEventRecord {
            id: FeedEventId::from(id),
            feed_path: feed_url.parse().expect("valid feed path in test"),
            status: FeedEventStatus::Claimed,
            phase: host::feed::FeedEventPhase::Regeneration,
            regeneration_attempts: attempts,
            publication_attempts: 0,
            regeneration_diagnostic: None,
            publication_diagnostic: None,
            next_attempt_at: now,
            claimed_at: Some(now),
            terminal_at: None,
            created_at: now,
            regenerated_at: None,
            pinged_at: None,
        }
    }

    async fn storage_backed_worker(
        backend: Backend,
        feed_cache: MockFeedCacheStorage,
        feed_events: MockFeedEventStorage,
        websub: Arc<dyn WebSubClient>,
    ) -> (FeedWorker, TestEnv) {
        let env = backend.setup().await;
        let publisher_storage = env.publisher();
        let write_scope = env.write_scope();
        let publisher = Arc::new(PublisherService::new(
            env.base.path().to_path_buf(),
            publisher_storage,
            write_scope,
        ));
        let worker = FeedWorker::new(
            Arc::new(storage::MockPostStorage::new()),
            Arc::new(feed_cache),
            Arc::new(mock_write_scope()),
            publisher,
            Arc::new(feed_events),
            websub,
        );
        (worker, env)
    }

    fn test_publisher() -> Arc<PublisherService> {
        Arc::new(PublisherService::new(
            std::env::temp_dir(),
            Arc::new(MockPublisherStorage::new()),
            mock_write_scope(),
        ))
    }
    fn worker(
        posts: storage::MockPostStorage,
        feed_cache: MockFeedCacheStorage,
        feed_events: MockFeedEventStorage,
    ) -> FeedWorker {
        FeedWorker::new(
            Arc::new(posts),
            Arc::new(feed_cache),
            Arc::new(mock_write_scope()),
            test_publisher(),
            Arc::new(feed_events),
            Arc::new(NoopWebSubClient),
        )
    }

    #[tokio::test]
    async fn snapshot_failure_retries_regeneration_and_reports_once() {
        let mut publisher_storage = MockPublisherStorage::new();
        publisher_storage
            .expect_snapshot()
            .times(1)
            .returning(|| Err(storage::PublisherStorageError::Db(SqlxError::PoolClosed)));
        let publisher = Arc::new(PublisherService::new(
            std::env::temp_dir(),
            Arc::new(publisher_storage),
            mock_write_scope(),
        ));
        let mut posts = storage::MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .times(1)
            .returning(|_| Ok(vec![]));
        let mut events = MockFeedEventStorage::new();
        events
            .expect_claim_pending_batch()
            .times(1)
            .returning(|_, _, _| Ok(vec![event(1, "/feed.rss", 0)]));
        events
            .expect_retry_regeneration()
            .times(1)
            .returning(|_, ids, error, _| {
                assert_eq!(ids, &[FeedEventId::from(1)]);
                assert_eq!(error, "publisher snapshot read failed");
                Ok(())
            });
        let worker = FeedWorker::new(
            Arc::new(posts),
            Arc::new(MockFeedCacheStorage::new()),
            Arc::new(mock_write_scope()),
            publisher,
            Arc::new(events),
            Arc::new(NoopWebSubClient),
        );

        let (guard, output) = trace_capture();
        worker.tick().await;
        drop(guard);
        assert_context_once(&trace_text(&output), "server.feed.publisher_snapshot");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn publication_cache_read_outcomes_reset_or_retry_regeneration(#[case] backend: Backend) {
        let mut missing = event(1, "/feed.rss", 0);
        missing.phase = FeedEventPhase::Publication;
        let mut missing_cache = MockFeedCacheStorage::new();
        missing_cache.expect_get().times(1).returning(|_| Ok(None));
        let mut missing_events = MockFeedEventStorage::new();
        missing_events
            .expect_reset_regeneration()
            .times(1)
            .returning(|_, ids, _| {
                assert_eq!(ids, &[FeedEventId::from(1)]);
                Ok(())
            });
        let (missing_worker, _env) = storage_backed_worker(
            backend,
            missing_cache,
            missing_events,
            Arc::new(NoopWebSubClient),
        )
        .await;
        missing_worker
            .process_feed_group(missing.feed_path.clone(), vec![missing])
            .await;

        let mut failed = event(2, "/feed.rss", 0);
        failed.phase = FeedEventPhase::Publication;
        let mut failed_cache = MockFeedCacheStorage::new();
        failed_cache
            .expect_get()
            .times(1)
            .returning(|_| Err(storage::FeedCacheError::Db(SqlxError::PoolClosed)));
        let mut failed_events = MockFeedEventStorage::new();
        failed_events
            .expect_retry_regeneration()
            .times(1)
            .returning(|_, ids, message, _| {
                assert_eq!(ids, &[FeedEventId::from(2)]);
                assert_eq!(message, "publication cache read failed");
                Ok(())
            });
        let (failed_worker, _env) = storage_backed_worker(
            backend,
            failed_cache,
            failed_events,
            Arc::new(NoopWebSubClient),
        )
        .await;
        failed_worker
            .process_feed_group(failed.feed_path.clone(), vec![failed])
            .await;
    }

    #[tokio::test]
    async fn tick_reports_and_returns_when_claim_fails() {
        let mut posts = storage::MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .times(0..)
            .returning(|_| Ok(vec![]));
        let mut events = MockFeedEventStorage::new();
        events
            .expect_claim_pending_batch()
            .times(1)
            .returning(|_, _, _| Err(FeedEventError::Db(SqlxError::PoolClosed)));
        // No mark_* expectation is set: any call after the claim error would
        // panic as an unexpected call, proving the tick returned early.
        let w = worker(posts, storage::MockFeedCacheStorage::new(), events);
        let (guard, output) = trace_capture();
        w.tick().await;
        drop(guard);
        let trace = trace_text(&output);
        assert_eq!(
            trace
                .matches(r#""error.context":"server.feed.claim_pending""#)
                .count(),
            1,
            "trace: {trace}"
        );
    }

    // guard:no-backend — mock store
    #[tokio::test]
    async fn tick_returns_when_batch_is_empty() {
        let mut posts = storage::MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .times(0..)
            .returning(|_| Ok(vec![]));
        let mut events = MockFeedEventStorage::new();
        events
            .expect_claim_pending_batch()
            .times(1)
            .returning(|_, _, _| Ok(vec![]));
        let w = worker(posts, storage::MockFeedCacheStorage::new(), events);
        w.tick().await;
    }

    // guard:no-backend — mock store
    #[tokio::test]
    async fn tick_reports_when_go_live_pass_fails_but_still_drains() {
        let mut posts = storage::MockPostStorage::new();
        // Go-live pass fails and is reported, but the tick continues to the
        // independent empty queue drain.
        posts
            .expect_feed_urls_needing_catchup()
            .times(1)
            .returning(|_| Err(SqlxError::PoolClosed));
        let mut events = MockFeedEventStorage::new();
        events
            .expect_claim_pending_batch()
            .times(1)
            .returning(|_, _, _| Ok(vec![]));
        let w = worker(posts, storage::MockFeedCacheStorage::new(), events);
        let (guard, output) = trace_capture();
        w.tick().await;
        drop(guard);
        let trace = trace_text(&output);
        assert_eq!(
            trace
                .matches(r#""error.context":"server.feed.go_live_pass""#)
                .count(),
            1,
            "trace: {trace}"
        );
    }

    // guard:no-backend — mock store
    #[tokio::test]
    async fn go_live_catchup_enqueues_all_surfaces_in_one_batch() {
        let mut posts = storage::MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .times(1)
            .returning(|_| {
                Ok(vec![
                    "/feed.rss".parse().expect("valid feed path in test"),
                    "/~alice/feed.rss".parse().expect("valid feed path in test"),
                    "/tags/t/feed.rss".parse().expect("valid feed path in test"),
                ])
            });
        let mut events = MockFeedEventStorage::new();
        // The regression gate for #766: the whole catch-up fans out as ONE
        // batched write, and the per-row API is never used.
        events
            .expect_enqueue_many()
            .times(1)
            .withf(|_, paths| paths.len() == 3)
            .returning(|_, _| Ok(()));
        events.expect_enqueue().times(0);
        let w = worker(posts, storage::MockFeedCacheStorage::new(), events);
        w.go_live_pass(UtcInstant::now())
            .await
            .expect("catch-up pass");
    }
    // guard:no-backend — mock store
    #[tokio::test]
    async fn go_live_catchup_bounds_each_enqueue_batch() {
        let mut posts = storage::MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .times(1)
            .returning(|_| {
                Ok((0..=ENQUEUE_CHUNK)
                    .map(|index| {
                        format!("/tags/{index}/feed.rss")
                            .parse()
                            .expect("valid feed path in test")
                    })
                    .collect())
            });
        let mut events = MockFeedEventStorage::new();
        events
            .expect_enqueue_many()
            .times(2)
            .withf(|_, paths| paths.len() <= ENQUEUE_CHUNK)
            .returning(|_, _| Ok(()));
        events.expect_enqueue().times(0);
        let w = worker(posts, storage::MockFeedCacheStorage::new(), events);

        w.go_live_pass(UtcInstant::now())
            .await
            .expect("bounded catch-up pass");
    }

    // guard:no-backend — mock store
    #[tokio::test]
    async fn go_live_window_enqueues_all_surfaces_in_one_batch() {
        let mut posts = storage::MockPostStorage::new();
        // First pass primes last_tick (catch-up, nothing to do); no enqueue
        // call may result from it.
        posts
            .expect_feed_urls_needing_catchup()
            .times(1)
            .returning(|_| Ok(vec![]));
        // Second pass: two just-live untagged posts -> 2 surfaces x 3 formats
        // each = 12 URLs, minus the 3 site-wide surfaces both posts share
        // (deduped) = 9, all in ONE batched write.
        posts
            .expect_list_posts_gone_live_between()
            .times(1)
            .returning(|_, _| {
                Ok(vec![
                    storage::GoLivePost {
                        username: common::test_support::parse_username("alice"),
                        tag_slugs: vec![],
                    },
                    storage::GoLivePost {
                        username: common::test_support::parse_username("bob"),
                        tag_slugs: vec![],
                    },
                ])
            });
        let mut events = storage::MockFeedEventStorage::new();
        events
            .expect_enqueue_many()
            .times(1)
            .withf(|_, paths| paths.len() == 9)
            .returning(|_, _| Ok(()));
        events.expect_enqueue().times(0);
        let w = worker(posts, storage::MockFeedCacheStorage::new(), events);
        w.go_live_pass(UtcInstant::now())
            .await
            .expect("priming pass");
        w.go_live_pass(UtcInstant::now())
            .await
            .expect("windowed pass");
    }

    // guard:no-backend — mock store
    #[tokio::test]
    async fn spawn_tick_drives_one_tick() {
        // The scheduler-closure body: `spawn_tick` boxes a future that runs a
        // single tick. Awaiting it exercises the same code the cron job fires.
        let mut posts = storage::MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .times(0..)
            .returning(|_| Ok(vec![]));
        let mut events = storage::MockFeedEventStorage::new();
        events
            .expect_claim_pending_batch()
            .times(1)
            .returning(|_, _, _| Ok(vec![]));
        let w = worker(posts, storage::MockFeedCacheStorage::new(), events);
        spawn_tick(Arc::new(w)).await;
    }

    async fn wait_for_scheduled_tick(observed: &AtomicUsize) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while observed.load(Ordering::Relaxed) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("scheduled worker tick");
    }

    // guard:no-backend — mock storage proves the scheduler invokes the worker.
    #[tokio::test]
    async fn subsecond_worker_start_drives_interval_ticks_and_stops_cleanly() {
        let mut posts = storage::MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .times(0..)
            .returning(|_| Ok(vec![]));
        let observed = Arc::new(AtomicUsize::new(0));
        let expected = Arc::clone(&observed);
        let mut events = storage::MockFeedEventStorage::new();
        events
            .expect_claim_pending_batch()
            .times(1..)
            .returning(move |_, _, _| {
                expected.fetch_add(1, Ordering::Relaxed);
                Ok(vec![])
            });
        let mut guard = worker(posts, storage::MockFeedCacheStorage::new(), events)
            .start(Duration::from_millis(1))
            .await
            .expect("start subsecond feed worker");

        wait_for_scheduled_tick(&observed).await;
        guard.shutdown().await.expect("stop subsecond feed worker");
    }

    // guard:no-backend — mock storage proves the cron scheduler invokes the worker.
    #[tokio::test]
    async fn second_worker_start_drives_repeated_ticks_and_stops_cleanly() {
        let mut posts = storage::MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .times(0..)
            .returning(|_| Ok(vec![]));
        let observed = Arc::new(AtomicUsize::new(0));
        let expected = Arc::clone(&observed);
        let mut events = storage::MockFeedEventStorage::new();
        events
            .expect_claim_pending_batch()
            .times(1..)
            .returning(move |_, _, _| {
                expected.fetch_add(1, Ordering::Relaxed);
                Ok(vec![])
            });
        let mut guard = worker(posts, storage::MockFeedCacheStorage::new(), events)
            .start(Duration::from_secs(1))
            .await
            .expect("start repeated feed worker");

        wait_for_scheduled_tick(&observed).await;
        guard.shutdown().await.expect("stop repeated feed worker");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn unavailable_finalization_gate_retries_regeneration(#[case] backend: Backend) {
        let mut row = event(3, "/feed.rss", 0);
        row.phase = FeedEventPhase::Publication;
        let env = backend.setup().await;
        let publisher_storage = env.publisher();
        let write_scope = env.write_scope();
        let file = tempfile::NamedTempFile::new().expect("temporary file");
        let publisher = Arc::new(PublisherService::new(
            file.path().to_owned(),
            publisher_storage,
            write_scope,
        ));
        let mut cache = MockFeedCacheStorage::new();
        cache
            .expect_get()
            .times(1)
            .returning(|_| Ok(Some(cache_row())));
        let mut events = MockFeedEventStorage::new();
        events
            .expect_retry_regeneration()
            .times(1)
            .returning(|_, ids, message, _| {
                assert_eq!(ids, &[FeedEventId::from(3)]);
                assert_eq!(message, "publisher finalization unavailable");
                Ok(())
            });
        let worker = FeedWorker::new(
            Arc::new(storage::MockPostStorage::new()),
            Arc::new(cache),
            Arc::new(mock_write_scope()),
            publisher,
            Arc::new(events),
            Arc::new(NoopWebSubClient),
        );
        worker
            .process_feed_group(row.feed_path.clone(), vec![row])
            .await;
    }

    #[test]
    fn a_claimed_row_reaches_the_core_with_its_phase_and_both_attempt_counts() {
        let mut record = event(7, "/feed.rss", 3);
        record.publication_attempts = 5;
        let row = core_row(&record);
        assert_eq!(row.id, FeedEventId::from(7));
        assert_eq!(row.phase, Phase::Regeneration);
        assert_eq!(row.regeneration_attempts, 3);
        assert_eq!(row.publication_attempts, 5);

        record.phase = FeedEventPhase::Publication;
        assert_eq!(core_row(&record).phase, Phase::Publication);
    }
}
