//! What the lifecycle tests of jobs share: a database that the server composes
//! its job runner over, and a queue fixture over the same database.

use std::env::var_os;

use common::{ids::JobId, mailer::test_utils::CapturingMailSender};
use host::image_privacy::UploadPreparer;
use storage::{
    StorageFactory, open_existing_database,
    test_support::{Backend, job_queue::Fixture, recorded_postgres_url, sqlite_url},
};

use super::*;
use crate::{
    commands::job_queue as commands, media_ownership::LiveMediaReferenceOwnershipResolver,
    websub::NoopWebSubClient,
};

pub(super) struct World {
    pub(super) jobs: Fixture,
    pub(super) args: StorageArgs,
    pub(super) factory: StorageFactory,
}

impl World {
    pub(super) async fn new(backend: Backend) -> Self {
        let jobs = Fixture::new(backend).await;
        let base = &jobs.env.base;
        let args = StorageArgs {
            storage_path: base.path().to_path_buf(),
            db: match backend {
                Backend::Sqlite => sqlite_url(base),
                Backend::Postgres => recorded_postgres_url(base).parse().expect("PostgreSQL URL"),
            },
        };
        let factory = open_existing_database(&args.db, &StorageRuntimeConfig::default())
            .await
            .expect("open database");
        Self {
            jobs,
            args,
            factory,
        }
    }

    /// Starts the runner that the server composes, with `mailer` and `media`.
    pub(super) fn start_with(
        &self,
        mailer: Arc<dyn MailSender>,
        media: MediaManager,
        clock: fn() -> UtcInstant,
    ) -> JobRunnerGuard {
        let publisher = publisher_service(
            self.args.storage_path.clone(),
            self.factory.publisher(),
            self.factory.write_scope(),
        );
        let hubless = Arc::new(NoopWebSubClient);
        let dependencies = ServeStorage::from_factory(&self.factory);
        job_runner(&dependencies, &publisher, mailer, hubless, Arc::new(media), clock)
            .expect("job runner")
            .start(Duration::from_millis(1))
            .expect("start")
    }

    /// Starts the runner that the server composes, with `media`, for jobs that
    /// send no mail.
    pub(super) fn start_without_mail(
        &self,
        media: MediaManager,
        clock: fn() -> UtcInstant,
    ) -> JobRunnerGuard {
        self.start_with(Arc::new(CapturingMailSender::new()), media, clock)
    }

    /// A media manager over this database and storage path, as the server
    /// composes one.
    pub(super) fn media_manager(&self) -> MediaManager {
        let storage_path = Arc::new(self.args.storage_path.clone());
        let preparer = var_os("JAUNDER_TEST_EXECUTABLE")
            .expect("test launcher supplies the Jaunder executable");
        self.factory.media_manager(
            Arc::new(MediaContentLocks::new(storage_path)),
            self.jobs.env.base.instance_id().clone(),
            Arc::new(LiveMediaReferenceOwnershipResolver::new()),
            UploadPreparer::new(preparer.into()),
        )
    }

    /// What `jaunder job-queue dead-letters redrive` does with `ids`.
    pub(super) async fn redrive(&self, ids: &[JobId]) -> anyhow::Result<()> {
        let scope = self.factory.write_scope();
        commands::cmd_dead_letters_redrive(self.factory.dead_letter_queue(), &scope, ids).await
    }
}
