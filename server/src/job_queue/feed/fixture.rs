//! What the feed handler tests share: a hub that answers as scripted, and both
//! handlers over one database.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use common::{
    tagged_url::{FeedUrl, HubUrl},
    time::UtcInstant,
};
use host::feed::FeedPath;
use storage::{
    PostStorage, WriteScope,
    feed_jobs::{FeedPublication, FeedRegeneration},
    job_queue::{Failure, FailureClass, Job, JobAttempts, JobDiagnostic, Selection},
    test_support::{Backend, SeedFeedCache, TestEnv, fp, job_selection, run_confirmed},
};
use tokio::sync::Semaphore;

use super::{PublicationHandler, RegenerationHandler};
use crate::{
    job_queue::Handler,
    publisher::{PublisherFinalizationGuard, PublisherService},
    websub::{WebSubClient, WebSubError},
};

/// The feed these tests regenerate and publish.
pub(super) const SITE: &str = "/feed.rss";

/// The hub these tests announce to.
pub(super) const HUB: &str = "https://hub.example.test/";

/// How a hub answers one ping.
pub(super) type Answer = fn() -> Result<(), WebSubError>;

/// Answers each ping as scripted, then accepts the rest, and keeps what each
/// announced. When held, it lets each ping end only once released.
pub(super) struct ScriptedHub {
    answers: Mutex<VecDeque<Answer>>,
    pings: Mutex<Vec<(String, String)>>,
    /// Gains a permit as each ping starts.
    started: Semaphore,
    held: Option<Semaphore>,
}

impl ScriptedHub {
    fn new(answers: impl IntoIterator<Item = Answer>, held: bool) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into_iter().collect()),
            pings: Mutex::default(),
            started: Semaphore::new(0),
            held: held.then(|| Semaphore::new(0)),
        })
    }

    pub(super) fn answering(answers: impl IntoIterator<Item = Answer>) -> Arc<Self> {
        Self::new(answers, false)
    }

    pub(super) fn held() -> Arc<Self> {
        Self::new([], true)
    }

    /// Lets one held ping end.
    pub(super) fn release(&self) {
        self.held.as_ref().expect("a held hub").add_permits(1);
    }

    /// Waits until a ping has started.
    pub(super) async fn started(&self) {
        self.started.acquire().await.expect("started").forget();
    }

    /// Each ping's hub and feed.
    pub(super) fn pings(&self) -> Vec<(String, String)> {
        self.pings.lock().expect("pings").clone()
    }
}

#[async_trait]
impl WebSubClient for ScriptedHub {
    async fn send_publish(
        &self,
        _guard: &PublisherFinalizationGuard,
        hub_url: &HubUrl,
        feed_url: &FeedUrl,
    ) -> Result<(), WebSubError> {
        let ping = (hub_url.to_string(), feed_url.to_string());
        self.pings.lock().expect("pings").push(ping);
        self.started.add_permits(1);
        if let Some(held) = &self.held {
            held.acquire().await.expect("release").forget();
        }
        let answer = self.answers.lock().expect("answers").pop_front();
        answer.map_or(Ok(()), |answer| answer())
    }
}

/// Both feed handlers over one test database, announcing to `hub`. Each
/// dependency can be replaced before a handler is made.
pub(super) struct Feeds {
    pub(super) env: Arc<TestEnv>,
    pub(super) publisher: Arc<PublisherService>,
    pub(super) posts: Arc<dyn PostStorage>,
    pub(super) write_scope: WriteScope,
    pub(super) hub: Arc<ScriptedHub>,
}

impl Feeds {
    pub(super) async fn new(backend: Backend) -> Self {
        Self::over(backend.setup().await, ScriptedHub::answering([]))
    }

    pub(super) fn over(env: TestEnv, hub: Arc<ScriptedHub>) -> Self {
        let publisher = Arc::new(PublisherService::new(
            env.base.path().to_path_buf(),
            env.publisher(),
            env.write_scope(),
        ));
        Self {
            posts: env.posts(),
            write_scope: env.write_scope(),
            env: Arc::new(env),
            publisher,
            hub,
        }
    }

    /// A publisher whose gate cannot be taken.
    pub(super) fn gateless(self, file: &tempfile::NamedTempFile) -> Self {
        let publisher = Arc::new(PublisherService::new(
            file.path().to_owned(),
            self.env.publisher(),
            self.env.write_scope(),
        ));
        Self { publisher, ..self }
    }

    pub(super) fn regeneration(&self) -> RegenerationHandler {
        RegenerationHandler::new(
            Arc::clone(&self.posts),
            Arc::clone(&self.publisher),
            self.env.job_queue(),
            self.write_scope.clone(),
            UtcInstant::now,
        )
    }

    pub(super) fn publication(&self) -> PublicationHandler {
        PublicationHandler::new(
            Arc::clone(&self.publisher),
            self.env.feed_cache(),
            Arc::clone(&self.hub) as Arc<dyn WebSubClient>,
            self.env.job_queue(),
            self.write_scope.clone(),
            UtcInstant::now,
        )
    }

    pub(super) async fn set_hub(&self, hub: Option<&str>) {
        let hub: Option<HubUrl> = hub.map(|hub| hub.parse().expect("hub URL"));
        self.publisher
            .mutate_hub(hub.as_ref())
            .await
            .expect("set hub");
    }

    /// Caches the site feed as it stands.
    pub(super) async fn cache(&self) {
        SeedFeedCache::new(fp(SITE))
            .seed(self.env.feed_cache(), self.env.write_scope())
            .await;
    }

    pub(super) async fn cached(&self) -> bool {
        let row = self.env.feed_cache().get(&fp(SITE)).await.expect("read");
        row.is_some()
    }

    /// Regenerates the site feed as attempt `attempt`.
    pub(super) async fn regenerate(&self, attempt: usize) -> Result<(), Failure> {
        let job = FeedRegeneration { path: fp(SITE) };
        let attempt = JobAttempts::saturating(attempt);
        self.regeneration().perform(&job, attempt).await
    }

    /// Publishes the site feed as attempt `attempt`.
    pub(super) async fn publish(&self, attempt: usize) -> Result<(), Failure> {
        let job = FeedPublication { path: fp(SITE) };
        let attempt = JobAttempts::saturating(attempt);
        self.publication().perform(&job, attempt).await
    }

    /// The paths of the pending jobs of kind `J`, which this claims.
    pub(super) async fn pending<J: Job>(&self, path_of: fn(J) -> FeedPath) -> Vec<String> {
        let queue = self.env.job_queue();
        let claimed = run_confirmed(&self.env.write_scope(), "claim", move |transaction| {
            Box::pin(async move {
                let selection = [Selection {
                    limit: 10,
                    ..job_selection::<J>()
                }];
                let lease = Duration::from_mins(5);
                queue
                    .claim(transaction, &selection, lease, UtcInstant::now())
                    .await
            })
        })
        .await;
        claimed
            .jobs
            .iter()
            .map(|job| path_of(job.decode().expect("payload")).to_string())
            .collect()
    }

    pub(super) async fn regenerations(&self) -> Vec<String> {
        self.pending(|job: FeedRegeneration| job.path).await
    }

    pub(super) async fn publications(&self) -> Vec<String> {
        self.pending(|job: FeedPublication| job.path).await
    }

    /// Writes rows that the handlers' transactions write, from another
    /// connection. An open handler transaction would hold it up.
    pub(super) async fn assert_writable(env: &TestEnv) {
        env.execute_raw_sql("UPDATE publisher_state SET generation = generation")
            .await;
        env.execute_raw_sql("UPDATE feed_cache SET feed_url = feed_url")
            .await;
        env.execute_raw_sql("UPDATE job_queue SET attempts = attempts")
            .await;
    }
}

/// A failure's class and diagnostic.
pub(super) fn diagnosed(failure: &Failure) -> (FailureClass, &str) {
    let diagnostic = failure.diagnostic.as_ref();
    (failure.class, diagnostic.map_or("", JobDiagnostic::as_str))
}
