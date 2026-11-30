//! Performs what feed publication's decisions ask for.

use std::time::Instant;

use application::feed_publication::{self, Announcement, CachedFeed, Fence, Operations, PingError};
use common::tagged_url::{self, FeedUrl, HubUrl};
use host::{
    error::{ErrorClass, ErrorKind},
    feed::FeedPath,
    metrics,
};
use storage::{CacheCommitOutcome, FeedCacheRow, FeedCacheStorage, PostStorage, PublisherSnapshot};

use super::{
    continuation::{report_continuation, report_storage},
    regenerate,
    status::FeedStatusWriter,
};
use crate::{
    publisher::{PublisherFinalizationGuard, PublisherService},
    websub::{WebSubClient, WebSubError},
};

/// Performs one claimed group's operations. It holds no state of the group's.
pub(super) struct PublicationOperations<'worker> {
    path: FeedPath,
    posts: &'worker dyn PostStorage,
    feed_cache: &'worker dyn FeedCacheStorage,
    publisher: &'worker PublisherService,
    websub: &'worker dyn WebSubClient,
    statuses: &'worker FeedStatusWriter,
}

pub(super) struct PingTarget {
    hub: HubUrl,
    feed: FeedUrl,
}

impl<'worker> PublicationOperations<'worker> {
    pub(super) fn new(
        path: FeedPath,
        posts: &'worker dyn PostStorage,
        feed_cache: &'worker dyn FeedCacheStorage,
        publisher: &'worker PublisherService,
        websub: &'worker dyn WebSubClient,
        statuses: &'worker FeedStatusWriter,
    ) -> Self {
        Self {
            path,
            posts,
            feed_cache,
            publisher,
            websub,
            statuses,
        }
    }
}

impl Operations for PublicationOperations<'_> {
    type Snapshot = PublisherSnapshot;
    type Feed = FeedCacheRow;
    type Gate = PublisherFinalizationGuard;
    type Target = PingTarget;

    async fn read_publisher(&self) -> Result<PublisherSnapshot, feed_publication::Failed> {
        self.publisher.snapshot().await.map_err(|error| {
            report_storage("server.feed.publisher_snapshot", error.as_ref());
            feed_publication::Failed
        })
    }

    async fn read_cached_feed(&self) -> Result<CachedFeed, feed_publication::Failed> {
        match self.feed_cache.get(&self.path).await {
            Ok(Some(_)) => Ok(CachedFeed::Present),
            Ok(None) => Ok(CachedFeed::Missing),
            Err(error) => {
                report_storage("server.feed.publication_cache_read", &error);
                Err(feed_publication::Failed)
            }
        }
    }

    async fn render(&self, snapshot: &PublisherSnapshot) -> Result<FeedCacheRow, String> {
        let started = Instant::now();
        match regenerate::render(snapshot, self.posts, self.path.clone()).await {
            Ok(row) => {
                metrics::feed_regeneration(metrics::RegenResult::Ok);
                metrics::feed_regen_duration_ms(
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                );
                Ok(row)
            }
            Err(error) => {
                report_continuation(
                    ErrorKind::Internal,
                    ErrorClass::Bug,
                    "server.feed.regenerate",
                    &error,
                );
                Err(error.to_string())
            }
        }
    }

    async fn acquire_gate(&self) -> Result<PublisherFinalizationGuard, feed_publication::Failed> {
        self.publisher.finalization_guard().await.map_err(|error| {
            report_storage("server.feed.finalization_guard", error.as_ref());
            feed_publication::Failed
        })
    }

    async fn commit_cache(
        &self,
        gate: &PublisherFinalizationGuard,
        snapshot: &PublisherSnapshot,
        feed: FeedCacheRow,
    ) -> Result<Fence, feed_publication::Failed> {
        match gate.commit_cache(snapshot.generation, feed).await {
            Ok(CacheCommitOutcome::Committed(_)) => Ok(Fence::Current),
            Ok(CacheCommitOutcome::StaleGeneration) => Ok(Fence::Stale),
            Err(error) => {
                report_storage("server.feed.cache_commit", &error);
                Err(feed_publication::Failed)
            }
        }
    }

    async fn check_generation(
        &self,
        gate: &PublisherFinalizationGuard,
        snapshot: &PublisherSnapshot,
    ) -> Result<Fence, feed_publication::Failed> {
        match gate.is_current(snapshot.generation).await {
            Ok(true) => Ok(Fence::Current),
            Ok(false) => Ok(Fence::Stale),
            Err(error) => {
                report_storage("server.feed.publication_generation_check", &error);
                Err(feed_publication::Failed)
            }
        }
    }

    fn announcement(&self, snapshot: &PublisherSnapshot) -> Announcement<PingTarget> {
        let Some(hub) = snapshot.feeds.websub_hub_url.clone() else {
            return Announcement::NoHub;
        };
        let Some(base) = snapshot.identity.base_url.as_ref() else {
            return Announcement::NoBaseUrl;
        };
        Announcement::To(PingTarget {
            hub,
            feed: tagged_url::compose(base, &self.path),
        })
    }

    async fn ping(
        &self,
        _gate: &PublisherFinalizationGuard,
        target: &PingTarget,
    ) -> Result<(), PingError> {
        self.websub
            .send_publish(&target.hub, &target.feed)
            .await
            .map_err(|error| match error {
                WebSubError::Terminal { reason } => PingError::Terminal {
                    reason: reason.to_string(),
                },
                WebSubError::Retryable {
                    reason,
                    retry_after,
                } => PingError::Retryable {
                    reason: reason.to_string(),
                    retry_after,
                },
            })
    }

    async fn write(
        &self,
        transition: feed_publication::Transition,
    ) -> Result<(), feed_publication::Failed> {
        self.statuses.write(transition).await
    }

    fn record(&self, metric: feed_publication::Metric) {
        use metrics::{PingOutcome, RegenResult};
        match metric {
            feed_publication::Metric::RegenerationRetried => {
                metrics::feed_regeneration(RegenResult::Error);
            }
            feed_publication::Metric::RegenerationExhausted => {
                metrics::feed_regeneration(RegenResult::Exhausted);
            }
            feed_publication::Metric::NoHub => metrics::websub_ping(PingOutcome::NoHub),
            feed_publication::Metric::PingSucceeded => metrics::websub_ping(PingOutcome::Success),
            feed_publication::Metric::PingTerminal => metrics::websub_ping(PingOutcome::Terminal),
            feed_publication::Metric::PingRetried => metrics::websub_ping(PingOutcome::Failed),
            feed_publication::Metric::PingExhausted => metrics::websub_ping(PingOutcome::Exhausted),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        io,
        pin::pin,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use super::*;
    use crate::{
        feed::test_support::{assert_context_once, cache_row},
        feed::worker::FeedWorker,
        test_support::{trace_capture, trace_text},
        websub::{NoopWebSubClient, RetryableWebSubError, TerminalWebSubError},
    };
    use application::feed_publication::{Phase, Row};
    use common::ids::FeedEventId;
    use opentelemetry_sdk::metrics::{
        InMemoryMetricExporter, PeriodicReader, SdkMeterProvider,
        data::{AggregatedMetrics, MetricData},
    };
    use rstest::*;
    use rstest_reuse::*;
    use sqlx::Error as SqlxError;
    use storage::{
        MockFeedCacheStorage, MockFeedEventStorage, MockPostStorage, MockPublisherStorage,
        test_support::{
            Backend, TestEnv, backends, fp, mock_write_scope, run_confirmed,
            write_scope_with_commit_acknowledgement_loss,
        },
    };
    use tokio::{runtime::Handle, sync::Notify, task, time};

    /// What the operations borrow, with every dependency replaceable.
    struct Fixture {
        posts: MockPostStorage,
        feed_cache: MockFeedCacheStorage,
        publisher: Arc<PublisherService>,
        websub: Arc<dyn WebSubClient>,
        statuses: FeedStatusWriter,
    }

    impl Fixture {
        fn new(publisher: Arc<PublisherService>) -> Self {
            Self {
                posts: MockPostStorage::new(),
                feed_cache: MockFeedCacheStorage::new(),
                publisher,
                websub: Arc::new(NoopWebSubClient),
                statuses: statuses(MockFeedEventStorage::new()),
            }
        }

        fn operations(&self) -> PublicationOperations<'_> {
            PublicationOperations::new(
                fp("/feed.rss"),
                &self.posts,
                &self.feed_cache,
                &self.publisher,
                self.websub.as_ref(),
                &self.statuses,
            )
        }

        /// Pings the hub the publisher has configured.
        async fn ping(&self) -> Result<(), PingError> {
            let operations = self.operations();
            let snapshot = operations.read_publisher().await.expect("snapshot");
            let gate = operations.acquire_gate().await.expect("gate");
            let Announcement::To(target) = operations.announcement(&snapshot) else {
                unreachable!("a hub and base URL are configured");
            };
            operations.ping(&gate, &target).await
        }
    }

    fn statuses(events: MockFeedEventStorage) -> FeedStatusWriter {
        FeedStatusWriter::new(Arc::new(events), Arc::new(mock_write_scope()))
    }

    fn publisher(env: &TestEnv) -> Arc<PublisherService> {
        Arc::new(PublisherService::new(
            env.base.path().to_path_buf(),
            env.publisher(),
            env.write_scope(),
        ))
    }

    fn hub() -> HubUrl {
        "https://hub.example.test/".parse().expect("valid hub URL")
    }

    fn row(id: impl Into<FeedEventId>, phase: Phase) -> Row {
        Row {
            id: id.into(),
            phase,
            regeneration_attempts: 0,
            publication_attempts: 0,
        }
    }

    /// Refuses every ping with the error it makes.
    struct Refusing(fn() -> WebSubError);

    #[async_trait::async_trait]
    impl WebSubClient for Refusing {
        async fn send_publish(&self, _: &HubUrl, _: &FeedUrl) -> Result<(), WebSubError> {
            Err((self.0)())
        }
    }

    /// Holds each ping open until released.
    #[derive(Default)]
    struct HeldWebSubClient {
        started: Notify,
        release: Notify,
    }

    #[async_trait::async_trait]
    impl WebSubClient for HeldWebSubClient {
        async fn send_publish(&self, _hub: &HubUrl, _feed: &FeedUrl) -> Result<(), WebSubError> {
            self.started.notify_one();
            self.release.notified().await;
            Ok(())
        }
    }

    /// A real worker's dependencies around one claimed feed event.
    struct Claimed {
        env: Arc<TestEnv>,
        publisher: Arc<PublisherService>,
        posts: Arc<dyn PostStorage>,
        feed_cache: Arc<dyn FeedCacheStorage>,
        websub: Arc<dyn WebSubClient>,
        pings: Arc<CountingWebSubClient>,
        statuses: FeedStatusWriter,
        id: FeedEventId,
    }

    impl Claimed {
        async fn new(backend: Backend) -> Self {
            let env = Arc::new(backend.setup().await);
            let publisher = publisher(&env);
            publisher.mutate_hub(Some(&hub())).await.expect("set hub");
            let events = env.feed_events();
            let id = run_confirmed(&env.write_scope(), "claim", move |tx| {
                Box::pin(async move {
                    events.enqueue(tx, &fp("/feed.rss")).await?;
                    let claimed = events
                        .claim_pending_batch(tx, 1, Duration::from_mins(5))
                        .await?;
                    Ok::<_, storage::FeedEventError>(claimed[0].id)
                })
            })
            .await;
            let pings = Arc::new(CountingWebSubClient::default());
            Self {
                posts: env.posts(),
                feed_cache: env.feed_cache(),
                statuses: FeedStatusWriter::new(env.feed_events(), Arc::new(env.write_scope())),
                websub: pings.clone(),
                pings,
                publisher,
                env,
                id,
            }
        }

        fn operations(&self) -> PublicationOperations<'_> {
            PublicationOperations::new(
                fp("/feed.rss"),
                self.posts.as_ref(),
                self.feed_cache.as_ref(),
                &self.publisher,
                self.websub.as_ref(),
                &self.statuses,
            )
        }

        fn rows(&self) -> [Row; 1] {
            [row(self.id, Phase::Regeneration)]
        }

        async fn publish(&self) {
            feed_publication::run(&self.operations(), &self.rows()).await;
        }

        /// Runs the group until it reaches `step`, then abandons it. Past
        /// [`Step::AcquireGate`] the group is holding the gate.
        async fn abandon_before(&self, step: Step) {
            let paused = Paused::new(self.operations(), step);
            let rows = self.rows();
            let reached = async {
                paused.reached.notified().await;
                if step != Step::AcquireGate {
                    let gate = self.publisher.finalization_guard();
                    let waited = time::timeout(Duration::from_millis(50), gate).await;
                    assert!(waited.is_err(), "the group holds the gate");
                }
            };
            tokio::select! {
                () = feed_publication::run(&paused, &rows) => unreachable!("the step is never resumed"),
                () = reached => {}
            }
        }

        async fn assert_cached(&self, cached: bool) {
            let row = self.feed_cache.get(&fp("/feed.rss")).await.expect("read");
            assert_eq!(row.is_some(), cached);
        }

        /// The group's row went back to pending, and no hub was pinged.
        async fn assert_restarted(&self) {
            assert_eq!(self.pings.0.load(Ordering::SeqCst), 0);
            let events = self.env.feed_events();
            let claimable = events.claimable_count(Duration::from_mins(5)).await;
            assert_eq!(claimable.expect("count"), 1, "the row is pending again");
        }

        /// Touches a row each of a group's transactions locks, so an open one blocks.
        async fn assert_writable(env: &TestEnv) {
            time::timeout(Duration::from_secs(10), async {
                env.execute_raw_sql("UPDATE feed_events SET next_attempt_at = next_attempt_at")
                    .await;
                env.execute_raw_sql("UPDATE publisher_state SET generation = generation")
                    .await;
            })
            .await
            .expect("another connection can write");
        }

        async fn assert_gate_free(&self) {
            time::timeout(Duration::from_secs(5), self.publisher.finalization_guard())
                .await
                .expect("the gate is free")
                .expect("gate");
        }

        /// A worker leaves the row alone until its lease has passed, then pings
        /// once and finishes with it.
        async fn assert_reclaimed_and_pinged_after_the_lease(&self, posts: Arc<dyn PostStorage>) {
            let websub = Arc::new(CountingWebSubClient::default());
            let worker = FeedWorker::new(
                posts,
                self.env.feed_cache(),
                Arc::new(self.env.write_scope()),
                Arc::clone(&self.publisher),
                self.env.feed_events(),
                Arc::clone(&websub) as Arc<dyn WebSubClient>,
            );
            worker.tick().await;
            assert_eq!(websub.0.load(Ordering::SeqCst), 0, "the lease still runs");
            for _ in 0..2 {
                self.env
                    .execute_raw_sql(
                        "UPDATE feed_events SET claimed_at = '2000-01-01T00:00:00.000000000Z'",
                    )
                    .await;
                worker.tick().await;
                assert_eq!(websub.0.load(Ordering::SeqCst), 1, "pinged once");
            }
        }
    }

    #[derive(Default)]
    struct CountingWebSubClient(AtomicUsize);

    #[async_trait::async_trait]
    impl WebSubClient for CountingWebSubClient {
        async fn send_publish(&self, _hub: &HubUrl, _feed: &FeedUrl) -> Result<(), WebSubError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Step {
        AcquireGate,
        MarkRegenerated,
        Ping,
    }

    /// Real operations that stop before one step until resumed.
    struct Paused<'worker> {
        operations: PublicationOperations<'worker>,
        step: Step,
        reached: Notify,
        resumed: Notify,
    }

    impl<'worker> Paused<'worker> {
        fn new(operations: PublicationOperations<'worker>, step: Step) -> Self {
            Self {
                operations,
                step,
                reached: Notify::new(),
                resumed: Notify::new(),
            }
        }

        async fn before(&self, step: Step) {
            if step == self.step {
                self.reached.notify_one();
                self.resumed.notified().await;
            }
        }
    }

    impl Operations for Paused<'_> {
        type Snapshot = PublisherSnapshot;
        type Feed = FeedCacheRow;
        type Gate = PublisherFinalizationGuard;
        type Target = PingTarget;

        async fn read_publisher(&self) -> Result<PublisherSnapshot, feed_publication::Failed> {
            self.operations.read_publisher().await
        }

        async fn read_cached_feed(&self) -> Result<CachedFeed, feed_publication::Failed> {
            self.operations.read_cached_feed().await
        }

        async fn render(&self, snapshot: &PublisherSnapshot) -> Result<FeedCacheRow, String> {
            self.operations.render(snapshot).await
        }

        async fn acquire_gate(
            &self,
        ) -> Result<PublisherFinalizationGuard, feed_publication::Failed> {
            self.before(Step::AcquireGate).await;
            self.operations.acquire_gate().await
        }

        async fn commit_cache(
            &self,
            gate: &PublisherFinalizationGuard,
            snapshot: &PublisherSnapshot,
            feed: FeedCacheRow,
        ) -> Result<Fence, feed_publication::Failed> {
            self.operations.commit_cache(gate, snapshot, feed).await
        }

        async fn check_generation(
            &self,
            gate: &PublisherFinalizationGuard,
            snapshot: &PublisherSnapshot,
        ) -> Result<Fence, feed_publication::Failed> {
            self.operations.check_generation(gate, snapshot).await
        }

        fn announcement(&self, snapshot: &PublisherSnapshot) -> Announcement<PingTarget> {
            self.operations.announcement(snapshot)
        }

        async fn ping(
            &self,
            gate: &PublisherFinalizationGuard,
            target: &PingTarget,
        ) -> Result<(), PingError> {
            self.before(Step::Ping).await;
            self.operations.ping(gate, target).await
        }

        async fn write(
            &self,
            transition: feed_publication::Transition,
        ) -> Result<(), feed_publication::Failed> {
            if matches!(transition, feed_publication::Transition::Regenerated(_)) {
                self.before(Step::MarkRegenerated).await;
            }
            self.operations.write(transition).await
        }

        fn record(&self, metric: feed_publication::Metric) {
            self.operations.record(metric);
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_hub_change_waits_for_an_open_ping(#[case] backend: Backend) {
        let mut claimed = Claimed::new(backend).await;
        let held = Arc::new(HeldWebSubClient::default());
        claimed.websub = held.clone();
        let during_ping = async {
            held.started.notified().await;
            let cached = claimed.feed_cache.get(&fp("/feed.rss")).await;
            assert!(
                cached.expect("read").is_some(),
                "the cache is committed before the ping"
            );
            let changer = Arc::clone(&claimed.publisher);
            let mut change = tokio::spawn(async move { changer.mutate_hub(None).await });
            assert!(
                time::timeout(Duration::from_millis(200), &mut change)
                    .await
                    .is_err(),
                "the hub change waits while the ping is open"
            );
            held.release.notify_one();
            change
                .await
                .expect("join")
                .expect("the hub change succeeds after the ping");
        };
        tokio::join!(claimed.publish(), during_ping);
        let snapshot = claimed.publisher.snapshot().await.expect("snapshot");
        assert!(snapshot.feeds.websub_hub_url.is_none());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_hub_change_before_the_commit_makes_the_group_stale(#[case] backend: Backend) {
        let claimed = Claimed::new(backend).await;
        let paused = Paused::new(claimed.operations(), Step::AcquireGate);
        let change = async {
            paused.reached.notified().await;
            claimed
                .publisher
                .mutate_hub(None)
                .await
                .expect("remove hub");
            paused.resumed.notify_one();
        };
        let rows = claimed.rows();
        tokio::join!(feed_publication::run(&paused, &rows), change);

        claimed.assert_gate_free().await;
        claimed.assert_cached(false).await;
        claimed.assert_restarted().await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_hub_change_before_the_generation_check_makes_the_group_stale(
        #[case] backend: Backend,
    ) {
        let claimed = Claimed::new(backend).await;
        claimed.abandon_before(Step::Ping).await;
        claimed.assert_cached(true).await;
        let paused = Paused::new(claimed.operations(), Step::AcquireGate);
        let change = async {
            paused.reached.notified().await;
            claimed
                .publisher
                .mutate_hub(None)
                .await
                .expect("remove hub");
            paused.resumed.notify_one();
        };
        let rows = [row(claimed.id, Phase::Publication)];
        tokio::join!(feed_publication::run(&paused, &rows), change);

        claimed.assert_gate_free().await;
        claimed.assert_restarted().await;
    }

    #[apply(backends)]
    #[tokio::test(flavor = "multi_thread")]
    async fn another_connection_writes_during_a_render(#[case] backend: Backend) {
        let mut claimed = Claimed::new(backend).await;
        let env = Arc::clone(&claimed.env);
        let mut posts = MockPostStorage::new();
        posts
            .expect_list_published_in_window()
            .times(1)
            .returning(move |_, _, _, _| {
                task::block_in_place(|| {
                    Handle::current().block_on(Claimed::assert_writable(&env));
                });
                Ok(vec![])
            });
        claimed.posts = Arc::new(posts);
        claimed.abandon_before(Step::AcquireGate).await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn another_connection_writes_during_a_gate_wait(#[case] backend: Backend) {
        let claimed = Claimed::new(backend).await;
        let holder = claimed.publisher.finalization_guard().await.expect("gate");
        let paused = Paused::new(claimed.operations(), Step::AcquireGate);
        let rows = claimed.rows();
        let mut publishing = pin!(feed_publication::run(&paused, &rows));
        tokio::select! {
            () = &mut publishing => unreachable!("the group pauses before the gate"),
            () = paused.reached.notified() => {}
        }
        paused.resumed.notify_one();
        let waited = time::timeout(Duration::from_millis(100), &mut publishing).await;
        assert!(waited.is_err(), "the group waits for the gate");
        Claimed::assert_writable(&claimed.env).await;
        drop(holder);
        publishing.await;
        claimed.assert_gate_free().await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn another_connection_writes_during_a_ping(#[case] backend: Backend) {
        let mut claimed = Claimed::new(backend).await;
        let held = Arc::new(HeldWebSubClient::default());
        claimed.websub = held.clone();
        let during_ping = async {
            held.started.notified().await;
            Claimed::assert_writable(&claimed.env).await;
            held.release.notify_one();
        };
        tokio::join!(claimed.publish(), during_ping);
        claimed.assert_gate_free().await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_group_abandoned_before_it_is_marked_regenerated_is_reclaimed(
        #[case] backend: Backend,
    ) {
        let claimed = Claimed::new(backend).await;
        claimed.abandon_before(Step::MarkRegenerated).await;
        claimed.assert_cached(true).await;
        claimed.assert_gate_free().await;
        claimed
            .assert_reclaimed_and_pinged_after_the_lease(claimed.env.posts())
            .await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_group_abandoned_before_its_ping_is_reclaimed(#[case] backend: Backend) {
        let claimed = Claimed::new(backend).await;
        claimed.abandon_before(Step::Ping).await;
        claimed.assert_gate_free().await;
        // Reading published posts would panic: the cached feed is not rendered again.
        let mut posts = MockPostStorage::new();
        posts
            .expect_feed_urls_needing_catchup()
            .returning(|_| Ok(vec![]));
        posts
            .expect_list_posts_gone_live_between()
            .returning(|_, _| Ok(vec![]));
        claimed
            .assert_reclaimed_and_pinged_after_the_lease(Arc::new(posts))
            .await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_group_cancelled_during_its_ping_frees_the_gate(#[case] backend: Backend) {
        let mut claimed = Claimed::new(backend).await;
        let held = Arc::new(HeldWebSubClient::default());
        claimed.websub = held.clone();
        tokio::select! {
            () = claimed.publish() => {
                unreachable!("the ping is never released")
            }
            () = held.started.notified() => {}
        }
        claimed.assert_gate_free().await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_generation_changed_after_the_snapshot_is_stale(#[case] backend: Backend) {
        let env = backend.setup().await;
        let fixture = Fixture::new(publisher(&env));
        let operations = fixture.operations();
        let snapshot = operations.read_publisher().await.expect("snapshot");
        fixture
            .publisher
            .mutate_hub(Some(&hub()))
            .await
            .expect("advance generation");
        let gate = operations.acquire_gate().await.expect("gate");
        let checked = operations.check_generation(&gate, &snapshot).await;
        assert_eq!(checked, Ok(Fence::Stale));
        let committed = operations.commit_cache(&gate, &snapshot, cache_row()).await;
        assert_eq!(committed, Ok(Fence::Stale));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_feed_is_announced_only_to_a_hub_and_at_a_public_url(#[case] backend: Backend) {
        let env = backend.setup().await;
        let fixture = Fixture::new(publisher(&env));
        let operations = fixture.operations();
        let mut snapshot = operations.read_publisher().await.expect("snapshot");
        assert!(matches!(
            operations.announcement(&snapshot),
            Announcement::NoHub
        ));
        snapshot.feeds.websub_hub_url = Some(hub());
        let base = snapshot.identity.base_url.take().expect("base URL");
        assert!(matches!(
            operations.announcement(&snapshot),
            Announcement::NoBaseUrl
        ));
        snapshot.identity.base_url = Some(base.clone());
        let Announcement::To(target) = operations.announcement(&snapshot) else {
            unreachable!("a hub and base URL are configured");
        };
        assert_eq!(target.hub, hub());
        assert_eq!(target.feed, tagged_url::compose(&base, &fp("/feed.rss")));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn each_failed_storage_step_is_reported_once(#[case] backend: Backend) {
        let env = backend.setup().await;
        let mut fixture = Fixture::new(publisher(&env));
        fixture
            .feed_cache
            .expect_get()
            .times(1)
            .returning(|_| Err(storage::FeedCacheError::Db(SqlxError::PoolClosed)));
        let operations = fixture.operations();
        let snapshot = operations.read_publisher().await.expect("snapshot");
        let gate = operations.acquire_gate().await.expect("gate");
        env.base.close_pool().await;

        let (guard, output) = trace_capture();
        assert_eq!(
            operations.read_cached_feed().await,
            Err(feed_publication::Failed)
        );
        let checked = operations.check_generation(&gate, &snapshot).await;
        assert_eq!(checked, Err(feed_publication::Failed));
        let committed = operations.commit_cache(&gate, &snapshot, cache_row()).await;
        assert_eq!(committed, Err(feed_publication::Failed));
        assert!(matches!(
            operations.read_publisher().await,
            Err(feed_publication::Failed)
        ));
        drop(guard);
        let trace = trace_text(&output);
        assert_context_once(&trace, "server.feed.publication_cache_read");
        assert_context_once(&trace, "server.feed.publication_generation_check");
        assert_context_once(&trace, "server.feed.cache_commit");
        assert_context_once(&trace, "server.feed.publisher_snapshot");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn an_unavailable_gate_is_reported_once(#[case] backend: Backend) {
        let env = backend.setup().await;
        let file = tempfile::NamedTempFile::new().expect("temporary file");
        let fixture = Fixture::new(Arc::new(PublisherService::new(
            file.path().to_owned(),
            env.publisher(),
            env.write_scope(),
        )));
        let (guard, output) = trace_capture();
        assert!(matches!(
            fixture.operations().acquire_gate().await,
            Err(feed_publication::Failed)
        ));
        drop(guard);
        assert_context_once(&trace_text(&output), "server.feed.finalization_guard");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn an_indeterminate_cache_commit_fails_the_step(#[case] backend: Backend) {
        let env = backend.setup().await;
        let fixture = Fixture::new(Arc::new(PublisherService::new(
            env.base.path().to_path_buf(),
            env.publisher(),
            write_scope_with_commit_acknowledgement_loss(&env.write_scope()),
        )));
        let operations = fixture.operations();
        let snapshot = operations.read_publisher().await.expect("snapshot");
        let gate = operations.acquire_gate().await.expect("gate");
        let (guard, output) = trace_capture();
        let committed = operations.commit_cache(&gate, &snapshot, cache_row()).await;
        assert_eq!(committed, Err(feed_publication::Failed));
        drop(guard);
        assert_context_once(&trace_text(&output), "server.feed.cache_commit");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_failed_render_is_reported_once_and_carries_its_diagnostic(#[case] backend: Backend) {
        let env = backend.setup().await;
        let mut fixture = Fixture::new(publisher(&env));
        fixture
            .posts
            .expect_list_published_in_window()
            .times(1)
            .returning(|_, _, _, _| Err(SqlxError::PoolClosed));
        let operations = fixture.operations();
        let snapshot = operations.read_publisher().await.expect("snapshot");
        let (guard, output) = trace_capture();
        let diagnostic = operations
            .render(&snapshot)
            .await
            .expect_err("render fails");
        drop(guard);
        assert!(diagnostic.starts_with("storage error: "), "{diagnostic}");
        assert_context_once(&trace_text(&output), "server.feed.regenerate");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn ping_failures_carry_the_reason_and_the_hub_delay(#[case] backend: Backend) {
        let env = backend.setup().await;
        let publisher = publisher(&env);
        publisher.mutate_hub(Some(&hub())).await.expect("set hub");
        let refusals: [(fn() -> WebSubError, PingError); 3] = [
            (
                || WebSubError::Retryable {
                    reason: RetryableWebSubError::Transport(Box::new(io::Error::other("reset"))),
                    retry_after: None,
                },
                PingError::Retryable {
                    reason: "WebSub transport failed".to_owned(),
                    retry_after: None,
                },
            ),
            (
                || WebSubError::Retryable {
                    reason: RetryableWebSubError::Http { status: 503 },
                    retry_after: Some(Duration::from_secs(3)),
                },
                PingError::Retryable {
                    reason: "hub returned retryable HTTP 503".to_owned(),
                    retry_after: Some(Duration::from_secs(3)),
                },
            ),
            (
                || WebSubError::Terminal {
                    reason: TerminalWebSubError::Http { status: 410 },
                },
                PingError::Terminal {
                    reason: "hub returned terminal HTTP 410".to_owned(),
                },
            ),
        ];
        for (refusal, expected) in refusals {
            let mut fixture = Fixture::new(Arc::clone(&publisher));
            fixture.websub = Arc::new(Refusing(refusal));
            assert_eq!(fixture.ping().await, Err(expected));
        }
    }

    /// Counts by instrument and attribute value.
    fn counts(exporter: &InMemoryMetricExporter) -> BTreeMap<(String, String), u64> {
        let finished = exporter.get_finished_metrics().expect("metrics");
        let mut counts = BTreeMap::new();
        for metric in finished
            .iter()
            .flat_map(opentelemetry_sdk::metrics::data::ResourceMetrics::scope_metrics)
            .flat_map(opentelemetry_sdk::metrics::data::ScopeMetrics::metrics)
        {
            let AggregatedMetrics::U64(MetricData::Sum(sum)) = metric.data() else {
                unreachable!("every decision is a counter");
            };
            for point in sum.data_points() {
                for attribute in point.attributes() {
                    let key = (metric.name().to_owned(), attribute.value.to_string());
                    counts.insert(key, point.value());
                }
            }
        }
        counts
    }

    // guard:no-backend — no storage. Nextest gives each test its own process, so
    // the global meter provider is this test's alone.
    #[tokio::test]
    async fn each_decision_is_counted_under_its_instrument_and_outcome() {
        let directory = tempfile::tempdir().expect("publisher gate directory");
        let fixture = Fixture::new(Arc::new(PublisherService::new(
            directory.path().to_owned(),
            Arc::new(MockPublisherStorage::new()),
            mock_write_scope(),
        )));
        let operations = fixture.operations();
        let exporter = InMemoryMetricExporter::default();
        let reader = PeriodicReader::builder(exporter.clone()).build();
        let provider = SdkMeterProvider::builder().with_reader(reader).build();
        opentelemetry::global::set_meter_provider(provider.clone());
        for metric in [
            feed_publication::Metric::RegenerationRetried,
            feed_publication::Metric::RegenerationExhausted,
            feed_publication::Metric::NoHub,
            feed_publication::Metric::PingSucceeded,
            feed_publication::Metric::PingTerminal,
            feed_publication::Metric::PingRetried,
            feed_publication::Metric::PingExhausted,
        ] {
            operations.record(metric);
        }
        provider.force_flush().expect("flush");
        let regenerations = "jaunder.feed.regenerations";
        let pings = "jaunder.feed.websub_pings";
        let expected = [
            (regenerations, "error"),
            (regenerations, "exhausted"),
            (pings, "no_hub"),
            (pings, "success"),
            (pings, "terminal"),
            (pings, "failed"),
            (pings, "exhausted"),
        ]
        .map(|(instrument, outcome)| ((instrument.to_owned(), outcome.to_owned()), 1));
        assert_eq!(counts(&exporter), BTreeMap::from(expected));
    }
}
