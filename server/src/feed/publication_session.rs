//! One claimed feed group's effects, performed for the application core.
//!
//! The session keeps what cannot be plain data: the publisher snapshot, the
//! rendered row and the publisher gate's guard. Dropping it releases the gate,
//! so the gate is held from the cache commit through the ping (ADR-0173).

use std::{collections::VecDeque, time::Instant};

use application::{
    App, Application, Core, Effect, Event, Progress, Resolvable,
    feed_publication::{CachedFeed, Failed, Fence, Group, Metric, PingError, Publisher},
};
use common::tagged_url::{self, FeedUrl};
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

/// The core asked for something that cannot be done, or stopped asking. Either
/// is a defect in the core, never an outcome.
#[derive(Debug, thiserror::Error)]
enum Fault {
    #[error("feed publication stopped before it finished")]
    StoppedEarly,
    #[error("feed publication used a {0} the session does not hold")]
    NotHeld(&'static str),
}

pub(super) struct PublicationSession<'worker> {
    path: FeedPath,
    posts: &'worker dyn PostStorage,
    feed_cache: &'worker dyn FeedCacheStorage,
    publisher: &'worker PublisherService,
    websub: &'worker dyn WebSubClient,
    statuses: &'worker FeedStatusWriter,
    snapshot: Option<PublisherSnapshot>,
    row: Option<FeedCacheRow>,
    guard: Option<PublisherFinalizationGuard>,
}

impl<'worker> PublicationSession<'worker> {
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
            snapshot: None,
            row: None,
            guard: None,
        }
    }

    /// Publishes one claimed group. Rows left unfinished by a fault stay claimed
    /// until their lease expires.
    pub(super) async fn run(self, group: Group) {
        self.drive(&Core::<Application>::new(), group).await;
    }

    async fn drive<A>(mut self, core: &Core<A>, group: Group)
    where
        A: App<Event = Event, Effect = Effect, ViewModel = Progress>,
    {
        if let Err(fault) = self.perform_all(core, group).await {
            report_continuation(
                ErrorKind::Internal,
                ErrorClass::Bug,
                "server.feed.publication_core",
                &fault,
            );
        }
    }

    async fn perform_all<A>(&mut self, core: &Core<A>, group: Group) -> Result<(), Fault>
    where
        A: App<Event = Event, Effect = Effect, ViewModel = Progress>,
    {
        let mut effects = VecDeque::from(core.process_event(Event::PublishFeedGroup(group)));
        while let Some(effect) = effects.pop_front() {
            effects.extend(self.perform(core, effect).await?);
        }
        match core.view() {
            Progress::Finished => Ok(()),
            Progress::Running => Err(Fault::StoppedEarly),
        }
    }

    async fn perform<A>(&mut self, core: &Core<A>, effect: Effect) -> Result<Vec<Effect>, Fault>
    where
        A: App<Event = Event, Effect = Effect, ViewModel = Progress>,
    {
        Ok(match effect {
            Effect::ReadPublisher(request) => {
                let publisher = self.read_publisher().await;
                answer(core, request, publisher)
            }
            Effect::ReadCachedFeed(request) => {
                let cached = self.read_cached_feed().await;
                answer(core, request, cached)
            }
            Effect::RenderFeed(request) => {
                let rendered = self.render_feed().await?;
                answer(core, request, rendered)
            }
            Effect::AcquireGate(request) => {
                let acquired = self.acquire_gate().await;
                answer(core, request, acquired)
            }
            Effect::CommitCache(request) => {
                let fence = self.commit_cache().await?;
                answer(core, request, fence)
            }
            Effect::CheckGeneration(request) => {
                let fence = self.check_generation().await?;
                answer(core, request, fence)
            }
            Effect::Ping(request) => {
                let pinged = self.ping().await?;
                answer(core, request, pinged)
            }
            Effect::WriteStatus(request) => {
                let (operation, handle) = request.split();
                let written = self.statuses.write(operation.0).await;
                answer(core, handle, written)
            }
            Effect::Record(request) => {
                record(request.operation.0);
                Vec::new()
            }
        })
    }

    async fn read_publisher(&mut self) -> Result<Publisher, Failed> {
        let snapshot = self.publisher.snapshot().await.map_err(|error| {
            report_storage("server.feed.publisher_snapshot", error.as_ref());
            Failed
        })?;
        let publisher = Publisher {
            has_hub: snapshot.feeds.websub_hub_url.is_some(),
            has_base_url: snapshot.identity.base_url.is_some(),
        };
        self.snapshot = Some(snapshot);
        Ok(publisher)
    }

    async fn read_cached_feed(&self) -> Result<CachedFeed, Failed> {
        match self.feed_cache.get(&self.path).await {
            Ok(Some(_)) => Ok(CachedFeed::Present),
            Ok(None) => Ok(CachedFeed::Missing),
            Err(error) => {
                report_storage("server.feed.publication_cache_read", &error);
                Err(Failed)
            }
        }
    }

    async fn render_feed(&mut self) -> Result<Result<(), String>, Fault> {
        let started = Instant::now();
        match regenerate::render(self.snapshot()?, self.posts, self.path.clone()).await {
            Ok(row) => {
                metrics::feed_regeneration(metrics::RegenResult::Ok);
                metrics::feed_regen_duration_ms(
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                );
                self.row = Some(row);
                Ok(Ok(()))
            }
            Err(error) => {
                report_continuation(
                    ErrorKind::Internal,
                    ErrorClass::Bug,
                    "server.feed.regenerate",
                    &error,
                );
                Ok(Err(error.to_string()))
            }
        }
    }

    async fn acquire_gate(&mut self) -> Result<(), Failed> {
        let guard = self.publisher.finalization_guard().await.map_err(|error| {
            report_storage("server.feed.finalization_guard", error.as_ref());
            Failed
        })?;
        self.guard = Some(guard);
        Ok(())
    }

    async fn commit_cache(&mut self) -> Result<Result<Fence, Failed>, Fault> {
        let row = self.row.take().ok_or(Fault::NotHeld("rendered feed"))?;
        let generation = self.snapshot()?.generation;
        Ok(match self.guard()?.commit_cache(generation, row).await {
            Ok(CacheCommitOutcome::Committed(_)) => Ok(Fence::Current),
            Ok(CacheCommitOutcome::StaleGeneration) => Ok(Fence::Stale),
            Err(error) => {
                report_storage("server.feed.cache_commit", &error);
                Err(Failed)
            }
        })
    }

    async fn check_generation(&self) -> Result<Result<Fence, Failed>, Fault> {
        let generation = self.snapshot()?.generation;
        Ok(match self.guard()?.is_current(generation).await {
            Ok(true) => Ok(Fence::Current),
            Ok(false) => Ok(Fence::Stale),
            Err(error) => {
                report_storage("server.feed.publication_generation_check", &error);
                Err(Failed)
            }
        })
    }

    async fn ping(&self) -> Result<Result<(), PingError>, Fault> {
        // A ping without the gate could reach a hub that has just been replaced.
        self.guard()?;
        let snapshot = self.snapshot()?;
        let hub = snapshot.feeds.websub_hub_url.as_ref();
        let hub = hub.ok_or(Fault::NotHeld("hub"))?;
        let base = snapshot.identity.base_url.as_ref();
        let base = base.ok_or(Fault::NotHeld("base URL"))?;
        let feed: FeedUrl = tagged_url::compose(base, &self.path);
        Ok(self
            .websub
            .send_publish(hub, &feed)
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
            }))
    }

    fn snapshot(&self) -> Result<&PublisherSnapshot, Fault> {
        self.snapshot.as_ref().ok_or(Fault::NotHeld("snapshot"))
    }

    fn guard(&self) -> Result<&PublisherFinalizationGuard, Fault> {
        self.guard.as_ref().ok_or(Fault::NotHeld("publisher gate"))
    }
}

/// Gives the core a result and returns what it asks for next.
fn answer<A, Output>(
    core: &Core<A>,
    mut request: impl Resolvable<Output>,
    output: Output,
) -> Vec<Effect>
where
    A: App<Event = Event, Effect = Effect, ViewModel = Progress>,
{
    // Crux refuses only an answer it did not ask for. The core then asks for
    // nothing more, which surfaces as a group that stopped early.
    core.resolve(&mut request, output).unwrap_or_default()
}

fn record(metric: Metric) {
    use metrics::{PingOutcome, RegenResult};
    match metric {
        Metric::RegenerationRetried => metrics::feed_regeneration(RegenResult::Error),
        Metric::RegenerationExhausted => metrics::feed_regeneration(RegenResult::Exhausted),
        Metric::NoHub => metrics::websub_ping(PingOutcome::NoHub),
        Metric::PingSucceeded => metrics::websub_ping(PingOutcome::Success),
        Metric::PingTerminal => metrics::websub_ping(PingOutcome::Terminal),
        Metric::PingRetried => metrics::websub_ping(PingOutcome::Failed),
        Metric::PingExhausted => metrics::websub_ping(PingOutcome::Exhausted),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        pin::pin,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use super::*;
    use crate::{
        feed::test_support::{assert_context_once, cache_row, trace_capture, trace_text},
        feed::worker::FeedWorker,
        websub::NoopWebSubClient,
    };
    use application::{
        Command,
        feed_publication::{CommitCache, Phase, Row, Status, WriteStatus},
    };
    use common::{ids::FeedEventId, tagged_url::HubUrl};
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

    /// What a session borrows, with every dependency replaceable.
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

        fn session(&self) -> PublicationSession<'_> {
            PublicationSession::new(
                fp("/feed.rss"),
                &self.posts,
                &self.feed_cache,
                &self.publisher,
                self.websub.as_ref(),
                &self.statuses,
            )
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

    fn group(phase: Phase) -> Group {
        group_of(FeedEventId::from(1), phase)
    }

    fn group_of(id: FeedEventId, phase: Phase) -> Group {
        Group {
            rows: vec![Row {
                id,
                phase,
                regeneration_attempts: 0,
                publication_attempts: 0,
            }],
        }
    }

    struct FailingWebSubClient;

    #[async_trait::async_trait]
    impl WebSubClient for FailingWebSubClient {
        async fn send_publish(
            &self,
            _hub_url: &HubUrl,
            _feed_url: &FeedUrl,
        ) -> Result<(), WebSubError> {
            Err(WebSubError::Retryable {
                reason: crate::websub::RetryableWebSubError::Transport(Box::new(
                    std::io::Error::other("worker WebSub transport failure"),
                )),
                retry_after: None,
            })
        }
    }

    struct TerminalWebSubClient;

    #[async_trait::async_trait]
    impl WebSubClient for TerminalWebSubClient {
        async fn send_publish(
            &self,
            _hub_url: &HubUrl,
            _feed_url: &FeedUrl,
        ) -> Result<(), WebSubError> {
            Err(WebSubError::Terminal {
                reason: crate::websub::TerminalWebSubError::Http { status: 410 },
            })
        }
    }

    struct UnexpectedWebSubClient;

    #[async_trait::async_trait]
    impl WebSubClient for UnexpectedWebSubClient {
        async fn send_publish(
            &self,
            _hub_url: &HubUrl,
            _feed_url: &FeedUrl,
        ) -> Result<(), WebSubError> {
            unreachable!("stale finalization must stop before WebSub publication");
        }
    }

    // guard:no-backend — fixture only.
    #[tokio::test]
    #[should_panic(expected = "stale finalization must stop before WebSub publication")]
    async fn unexpected_websub_client_panics_when_called() {
        UnexpectedWebSubClient
            .send_publish(
                &"https://hub.example.test/".parse().expect("valid hub URL"),
                &"https://example.test/feed.rss"
                    .parse()
                    .expect("valid feed URL"),
            )
            .await
            .expect("unexpected client must panic before returning");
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
            Self {
                posts: env.posts(),
                feed_cache: env.feed_cache(),
                statuses: FeedStatusWriter::new(env.feed_events(), Arc::new(env.write_scope())),
                websub: Arc::new(UnexpectedWebSubClient),
                publisher,
                env,
                id,
            }
        }

        fn session(&self) -> PublicationSession<'_> {
            PublicationSession::new(
                fp("/feed.rss"),
                self.posts.as_ref(),
                self.feed_cache.as_ref(),
                &self.publisher,
                self.websub.as_ref(),
                &self.statuses,
            )
        }

        /// Runs the group until `stop` matches the next effect, unperformed.
        async fn until(
            &self,
            core: &Core<Application>,
            session: &mut PublicationSession<'_>,
            stop: fn(&Effect) -> bool,
        ) -> Effect {
            let group = group_of(self.id, Phase::Regeneration);
            let mut effects = VecDeque::from(core.process_event(Event::PublishFeedGroup(group)));
            loop {
                let effect = effects.pop_front().expect("the group reaches this effect");
                if stop(&effect) {
                    return effect;
                }
                effects.extend(session.perform(core, effect).await.expect("no fault"));
            }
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
        tokio::join!(
            claimed
                .session()
                .run(group_of(claimed.id, Phase::Regeneration)),
            during_ping
        );
        let snapshot = claimed.publisher.snapshot().await.expect("snapshot");
        assert!(snapshot.feeds.websub_hub_url.is_none());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_hub_change_before_the_commit_makes_the_group_stale(#[case] backend: Backend) {
        let claimed = Claimed::new(backend).await;
        let core = Core::new();
        let mut session = claimed.session();
        let acquire = claimed
            .until(&core, &mut session, |effect| {
                matches!(effect, Effect::AcquireGate(_))
            })
            .await;
        claimed
            .publisher
            .mutate_hub(None)
            .await
            .expect("remove hub");
        let mut effects = VecDeque::from([acquire]);
        while let Some(effect) = effects.pop_front() {
            effects.extend(session.perform(&core, effect).await.expect("no fault"));
        }
        assert_eq!(core.view(), Progress::Finished);
        drop(session);

        claimed.assert_gate_free().await;
        let cached = claimed.feed_cache.get(&fp("/feed.rss")).await;
        assert!(cached.expect("read").is_none(), "nothing was committed");
        let claimable = claimed
            .env
            .feed_events()
            .claimable_count(Duration::from_mins(5))
            .await;
        assert_eq!(claimable.expect("count"), 1, "the row is pending again");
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
        let core = Core::new();
        let mut session = claimed.session();
        claimed
            .until(&core, &mut session, |effect| {
                matches!(effect, Effect::AcquireGate(_))
            })
            .await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn another_connection_writes_during_a_gate_wait(#[case] backend: Backend) {
        let claimed = Claimed::new(backend).await;
        let holder = claimed.publisher.finalization_guard().await.expect("gate");
        let core = Core::new();
        let mut session = claimed.session();
        let acquire = claimed
            .until(&core, &mut session, |effect| {
                matches!(effect, Effect::AcquireGate(_))
            })
            .await;
        {
            let mut waiting = pin!(session.perform(&core, acquire));
            let waited = time::timeout(Duration::from_millis(100), &mut waiting).await;
            assert!(waited.is_err(), "the group waits for the gate");
            Claimed::assert_writable(&claimed.env).await;
            drop(holder);
            let effects = waiting.await.expect("no fault");
            assert!(matches!(effects[..], [Effect::CommitCache(_)]));
        }
        drop(session);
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
        tokio::join!(
            claimed
                .session()
                .run(group_of(claimed.id, Phase::Regeneration)),
            during_ping
        );
        claimed.assert_gate_free().await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_group_abandoned_before_it_is_marked_regenerated_is_reclaimed(
        #[case] backend: Backend,
    ) {
        let claimed = Claimed::new(backend).await;
        let core = Core::new();
        let mut session = claimed.session();
        claimed
            .until(&core, &mut session, |effect| {
                matches!(
                    effect,
                    Effect::WriteStatus(request)
                        if matches!(request.operation.0, Status::Regenerated(_))
                )
            })
            .await;
        drop((session, core));
        claimed.assert_gate_free().await;
        claimed
            .assert_reclaimed_and_pinged_after_the_lease(claimed.env.posts())
            .await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_group_abandoned_before_its_ping_is_reclaimed(#[case] backend: Backend) {
        let claimed = Claimed::new(backend).await;
        let core = Core::new();
        let mut session = claimed.session();
        claimed
            .until(&core, &mut session, |effect| {
                matches!(effect, Effect::Ping(_))
            })
            .await;
        drop((session, core));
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
            () = claimed
                .session()
                .run(group_of(claimed.id, Phase::Regeneration)) => {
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
        let mut session = fixture.session();
        session.read_publisher().await.expect("snapshot");
        fixture
            .publisher
            .mutate_hub(Some(&hub()))
            .await
            .expect("advance generation");
        session.acquire_gate().await.expect("gate");
        assert!(matches!(
            session.check_generation().await,
            Ok(Ok(Fence::Stale))
        ));
        session.row = Some(cache_row());
        assert!(matches!(session.commit_cache().await, Ok(Ok(Fence::Stale))));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_stale_group_restarts_without_a_ping(#[case] backend: Backend) {
        let env = backend.setup().await;
        let snapshot = publisher(&env).snapshot().await.expect("snapshot");
        let mut publisher_storage = MockPublisherStorage::new();
        publisher_storage
            .expect_snapshot()
            .times(1)
            .returning(move || Ok(snapshot.clone()));
        publisher_storage
            .expect_is_current_generation()
            .times(1)
            .returning(|_| Ok(false));
        let directory = tempfile::tempdir().expect("publisher gate directory");
        let mut fixture = Fixture::new(Arc::new(PublisherService::new(
            directory.path().to_owned(),
            Arc::new(publisher_storage),
            mock_write_scope(),
        )));
        fixture
            .feed_cache
            .expect_get()
            .times(1)
            .returning(|_| Ok(Some(cache_row())));
        let mut events = MockFeedEventStorage::new();
        events
            .expect_restart_regeneration()
            .times(1)
            .returning(|_, ids, _| {
                assert_eq!(ids, &[FeedEventId::from(1)]);
                Ok(())
            });
        fixture.statuses = statuses(events);
        fixture.websub = Arc::new(UnexpectedWebSubClient);
        fixture.session().run(group(Phase::Publication)).await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_hub_without_a_base_url_retries_regeneration(#[case] backend: Backend) {
        let env = backend.setup().base_url(None).await;
        let mut fixture = Fixture::new(publisher(&env));
        fixture
            .publisher
            .mutate_hub(Some(&hub()))
            .await
            .expect("set hub");
        fixture
            .feed_cache
            .expect_get()
            .times(1)
            .returning(|_| Ok(Some(cache_row())));
        let mut events = MockFeedEventStorage::new();
        events
            .expect_retry_regeneration()
            .times(1)
            .returning(|_, ids, message, _| {
                assert_eq!(ids, &[FeedEventId::from(1)]);
                assert_eq!(message, "site.base_url is unset");
                Ok(())
            });
        fixture.statuses = statuses(events);
        fixture.session().run(group(Phase::Publication)).await;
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
        let mut session = fixture.session();
        session.read_publisher().await.expect("snapshot");
        session.acquire_gate().await.expect("gate");
        env.base.close_pool().await;

        let (guard, output) = trace_capture();
        assert!(matches!(session.read_cached_feed().await, Err(Failed)));
        assert!(matches!(session.check_generation().await, Ok(Err(Failed))));
        session.row = Some(cache_row());
        assert!(matches!(session.commit_cache().await, Ok(Err(Failed))));
        assert!(matches!(session.read_publisher().await, Err(Failed)));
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
        assert_eq!(fixture.session().acquire_gate().await, Err(Failed));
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
        let mut session = fixture.session();
        session.read_publisher().await.expect("snapshot");
        session.acquire_gate().await.expect("gate");
        session.row = Some(cache_row());
        let (guard, output) = trace_capture();
        assert!(matches!(session.commit_cache().await, Ok(Err(Failed))));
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
        let mut session = fixture.session();
        session.read_publisher().await.expect("snapshot");
        let (guard, output) = trace_capture();
        let diagnostic = session
            .render_feed()
            .await
            .expect("snapshot is held")
            .expect_err("render fails");
        drop(guard);
        assert!(diagnostic.starts_with("storage error: "), "{diagnostic}");
        assert_context_once(&trace_text(&output), "server.feed.regenerate");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn ping_failures_carry_the_reason_and_the_hub_delay(#[case] backend: Backend) {
        struct Busy;
        #[async_trait::async_trait]
        impl WebSubClient for Busy {
            async fn send_publish(&self, _: &HubUrl, _: &FeedUrl) -> Result<(), WebSubError> {
                Err(WebSubError::Retryable {
                    reason: crate::websub::RetryableWebSubError::Http { status: 503 },
                    retry_after: Some(Duration::from_secs(3)),
                })
            }
        }
        let env = backend.setup().await;
        let publisher = publisher(&env);
        publisher.mutate_hub(Some(&hub())).await.expect("set hub");
        let clients: [(Arc<dyn WebSubClient>, &str, Option<Duration>); 2] = [
            (
                Arc::new(FailingWebSubClient),
                "WebSub transport failed",
                None,
            ),
            (
                Arc::new(Busy),
                "hub returned retryable HTTP 503",
                Some(Duration::from_secs(3)),
            ),
        ];
        for (client, expected, delay) in clients {
            let mut fixture = Fixture::new(Arc::clone(&publisher));
            fixture.websub = client;
            let mut session = fixture.session();
            session.read_publisher().await.expect("snapshot");
            session.acquire_gate().await.expect("gate");
            let Ok(Err(PingError::Retryable {
                reason,
                retry_after,
            })) = session.ping().await
            else {
                panic!("expected a retryable ping failure");
            };
            assert_eq!(reason, expected);
            assert_eq!(retry_after, delay);
        }

        let mut fixture = Fixture::new(publisher);
        fixture.websub = Arc::new(TerminalWebSubClient);
        let mut session = fixture.session();
        session.read_publisher().await.expect("snapshot");
        session.acquire_gate().await.expect("gate");
        let Ok(Err(PingError::Terminal { reason })) = session.ping().await else {
            panic!("expected a terminal ping failure");
        };
        assert_eq!(reason, "hub returned terminal HTTP 410");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_step_without_its_resource_is_a_fault(#[case] backend: Backend) {
        let env = backend.setup().base_url(None).await;
        let mut fixture = Fixture::new(publisher(&env));
        fixture.websub = Arc::new(UnexpectedWebSubClient);
        let mut session = fixture.session();
        let held = |fault: Fault| fault.to_string();
        let missing =
            |name: &str| format!("feed publication used a {name} the session does not hold");
        assert_eq!(
            held(session.render_feed().await.unwrap_err()),
            missing("snapshot")
        );
        assert_eq!(
            held(session.commit_cache().await.unwrap_err()),
            missing("rendered feed")
        );
        session.read_publisher().await.expect("snapshot");
        assert_eq!(
            held(session.check_generation().await.unwrap_err()),
            missing("publisher gate")
        );
        assert_eq!(
            held(session.ping().await.unwrap_err()),
            missing("publisher gate")
        );
        session.acquire_gate().await.expect("gate");
        assert_eq!(held(session.ping().await.unwrap_err()), missing("hub"));
        drop(session);

        fixture
            .publisher
            .mutate_hub(Some(&hub()))
            .await
            .expect("set hub");
        let mut session = fixture.session();
        session.read_publisher().await.expect("snapshot");
        session.acquire_gate().await.expect("gate");
        assert_eq!(held(session.ping().await.unwrap_err()), missing("base URL"));
    }

    /// A core that asks for what it is told to and never finishes.
    struct Misbehaving(Ask);

    type Ask = fn() -> Command<Effect, Event>;

    impl App for Misbehaving {
        type Event = Event;
        type Model = ();
        type ViewModel = Progress;
        type Effect = Effect;

        fn update(&self, event: Event, _model: &mut ()) -> Command<Effect, Event> {
            match event {
                Event::PublishFeedGroup(_) => (self.0)(),
                Event::Finished => Command::done(),
            }
        }

        fn view(&self, _model: &()) -> Progress {
            Progress::Running
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_misbehaving_core_is_reported_and_releases_the_gate(#[case] backend: Backend) {
        let env = backend.setup().await;
        let fixture = Fixture::new(publisher(&env));
        let cores: [(Ask, &str); 2] = [
            (Command::done, "stopped before it finished"),
            (
                || Command::request_from_shell(CommitCache).then_send(|_| Event::Finished),
                "rendered feed",
            ),
        ];
        for (ask, expected) in cores {
            let core = Core::new_with(Misbehaving(ask), ());
            let mut session = fixture.session();
            session.acquire_gate().await.expect("gate");
            let (guard, output) = trace_capture();
            session.drive(&core, group(Phase::Regeneration)).await;
            drop(guard);
            let trace = trace_text(&output);
            assert_context_once(&trace, "server.feed.publication_core");
            assert!(trace.contains(expected), "{trace}");
            time::timeout(
                Duration::from_secs(5),
                fixture.publisher.finalization_guard(),
            )
            .await
            .expect("the gate is free after a fault")
            .expect("gate");
        }
    }

    // guard:no-backend — mock storage.
    #[tokio::test]
    async fn effects_are_performed_in_the_order_they_were_emitted() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut events = MockFeedEventStorage::new();
        let log = Arc::clone(&written);
        events
            .expect_mark_regenerated()
            .times(1)
            .returning(move |_, _| {
                log.lock().expect("log").push("regenerated");
                Ok(())
            });
        let log = Arc::clone(&written);
        events
            .expect_mark_pinged()
            .times(1)
            .returning(move |_, _, _| {
                log.lock().expect("log").push("pinged");
                Ok(())
            });
        let directory = tempfile::tempdir().expect("publisher gate directory");
        let mut fixture = Fixture::new(Arc::new(PublisherService::new(
            directory.path().to_owned(),
            Arc::new(MockPublisherStorage::new()),
            mock_write_scope(),
        )));
        fixture.statuses = statuses(events);
        let core = Core::new_with(
            Misbehaving(|| {
                let write = |status| {
                    Command::request_from_shell(WriteStatus(status)).then_send(|_| Event::Finished)
                };
                write(Status::Regenerated(vec![])).and(write(Status::Pinged(vec![])))
            }),
            (),
        );
        fixture
            .session()
            .drive(&core, group(Phase::Regeneration))
            .await;
        assert_eq!(*written.lock().expect("log"), ["regenerated", "pinged"]);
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
        let exporter = InMemoryMetricExporter::default();
        let reader = PeriodicReader::builder(exporter.clone()).build();
        let provider = SdkMeterProvider::builder().with_reader(reader).build();
        opentelemetry::global::set_meter_provider(provider.clone());
        for metric in [
            Metric::RegenerationRetried,
            Metric::RegenerationExhausted,
            Metric::NoHub,
            Metric::PingSucceeded,
            Metric::PingTerminal,
            Metric::PingRetried,
            Metric::PingExhausted,
        ] {
            record(metric);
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
