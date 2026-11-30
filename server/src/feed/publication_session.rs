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
    use std::{collections::BTreeMap, sync::Arc, time::Duration};

    use super::*;
    use crate::{
        feed::test_support::{
            FailingWebSubClient, TerminalWebSubClient, UnexpectedWebSubClient, assert_context_once,
            cache_row, trace_capture, trace_text,
        },
        websub::NoopWebSubClient,
    };
    use application::{
        Command,
        feed_publication::{CommitCache, Phase, Row},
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
    use tokio::{sync::Notify, time};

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

    #[apply(backends)]
    #[tokio::test]
    async fn a_hub_change_waits_for_an_open_ping(#[case] backend: Backend) {
        let env = backend.setup().await;
        let publisher = publisher(&env);
        publisher.mutate_hub(Some(&hub())).await.expect("set hub");
        let path = fp("/feed.rss");
        let (events, queued) = (env.feed_events(), path.clone());
        let id = run_confirmed(&env.write_scope(), "enqueue", move |tx| {
            Box::pin(async move { events.enqueue(tx, &queued).await })
        })
        .await;
        let websub = Arc::new(HeldWebSubClient::default());
        let posts = env.posts();
        let feed_cache = env.feed_cache();
        let statuses = FeedStatusWriter::new(env.feed_events(), Arc::new(env.write_scope()));
        let session = PublicationSession::new(
            path.clone(),
            posts.as_ref(),
            feed_cache.as_ref(),
            &publisher,
            websub.as_ref(),
            &statuses,
        );

        let during_ping = async {
            websub.started.notified().await;
            assert!(
                env.feed_cache().get(&path).await.expect("read").is_some(),
                "the cache is committed before the ping"
            );
            let changer = Arc::clone(&publisher);
            let mut change = tokio::spawn(async move { changer.mutate_hub(None).await });
            assert!(
                time::timeout(Duration::from_millis(200), &mut change)
                    .await
                    .is_err(),
                "the hub change waits while the ping is open"
            );
            websub.release.notify_one();
            change
                .await
                .expect("join")
                .expect("the hub change succeeds after the ping");
        };
        tokio::join!(session.run(group_of(id, Phase::Regeneration)), during_ping);
        let snapshot = publisher.snapshot().await.expect("snapshot");
        assert!(snapshot.feeds.websub_hub_url.is_none());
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

    // guard:no-backend — mock publisher supplies a stale generation.
    #[tokio::test]
    async fn a_stale_group_restarts_without_a_ping() {
        let env = Backend::Sqlite.setup().await;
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

        fn update(&self, _event: Event, _model: &mut ()) -> Command<Effect, Event> {
            (self.0)()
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
                || {
                    Command::new(|context| async move {
                        let _ = context.request_from_shell(CommitCache).await;
                    })
                },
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

    /// Counts by instrument and attribute value.
    fn counts(exporter: &InMemoryMetricExporter) -> BTreeMap<(String, String), u64> {
        let finished = exporter.get_finished_metrics().expect("metrics");
        let mut counts = BTreeMap::new();
        for metric in finished
            .iter()
            .flat_map(opentelemetry_sdk::metrics::data::ResourceMetrics::scope_metrics)
            .flat_map(opentelemetry_sdk::metrics::data::ScopeMetrics::metrics)
        {
            if let AggregatedMetrics::U64(MetricData::Sum(sum)) = metric.data() {
                for point in sum.data_points() {
                    for attribute in point.attributes() {
                        let key = (metric.name().to_owned(), attribute.value.to_string());
                        counts.insert(key, point.value());
                    }
                }
            }
        }
        counts
    }

    // guard:no-backend — the one test in this binary that installs a meter provider here.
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
