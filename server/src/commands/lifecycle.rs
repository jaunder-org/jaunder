use std::{
    env::current_exe,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

use anyhow::{Context, bail};
use axum::Router;
use common::{
    MutationOutcome,
    mailer::{MailAvailability, MailSender},
    time::UtcInstant,
};
use host::{
    error,
    image_privacy::UploadPreparer,
    metrics::{SaturationObservableGuard, SaturationSnapshot},
    telemetry::TelemetryConfig,
    theme_operations::ThemeOperationCoordinator,
};
use jiff::Timestamp;
use tokio::{sync::oneshot::Receiver, task::JoinHandle};

use super::support;
use crate::backup::BackupRunner;
use crate::cli::StorageArgs;
use crate::context::with_media_extensions;
use crate::create_router_with_trusted_proxies;
use crate::feed::worker::FeedWorker;
use crate::job_queue::{
    self, JobRunner, JobRunnerGuard, Registration,
    feed::{PublicationHandler, RegenerationHandler},
    mail::{Courier, InvitationHandler, ResetRequestHandler, TokenMailHandler},
    media::MediaReclaimHandler,
};
use crate::listener::{self, BindAddress, ServeListener, SocketFile};
use crate::maintenance::{self, DatabaseMaintenance};
use crate::metrics::{self, SaturationSources};
use crate::publisher::PublisherService;
use crate::runtime_file::{self, RuntimeGuard, StartupCheck, StartupLockGuard};
use crate::scheduled_worker::ScheduledWorkerGuard;
use crate::websub::{WebSubClient, default_client};
#[cfg(test)]
use host::config_key::SiteConfigKey;
use storage::{
    AudienceStorage, DatabaseLockGuard, DbPoolObserver, EmailVerificationStorage, FeedCacheStorage,
    InstanceId, InviteStorage, MediaContentLocks, MediaManager, MediaStorage, PasswordResetStorage,
    PostMediaOwnership, PostStorage, PublisherStorage, SessionStorage, SiteConfigStorage,
    StorageRuntimeConfig, SubscriptionStorage, ThemeAssetManager, ThemeManager, ThemeStorage,
    UserConfigStorage, UserStorage, WriteScope,
    job_queue::{DeadLetterQueue, JobQueue, RunnerQueue},
    mail_jobs::{PasswordResetMail, VerificationMail},
};
use web::password_reset::PasswordResetAdmission;

/// Focused storage handles minted once by the serve composition root.
///
/// This root-only assembly is never injected into runtime subsystems; each
/// consumer receives only the handles and services it directly needs.
struct ServeStorage {
    site_config: Arc<dyn SiteConfigStorage>,
    users: Arc<dyn UserStorage>,
    sessions: Arc<dyn SessionStorage>,
    passkeys: Arc<dyn storage::PasskeyStorage>,
    invites: Arc<dyn InviteStorage>,
    email_verifications: Arc<dyn EmailVerificationStorage>,
    password_resets: Arc<dyn PasswordResetStorage>,
    posts: Arc<dyn PostStorage>,
    subscriptions: Arc<dyn SubscriptionStorage>,
    audiences: Arc<dyn AudienceStorage>,
    media: Arc<dyn MediaStorage>,
    user_config: Arc<dyn UserConfigStorage>,
    feed_cache: Arc<dyn FeedCacheStorage>,
    job_queue: Arc<dyn JobQueue>,
    runner_queue: Arc<dyn RunnerQueue>,
    dead_letter_queue: Arc<dyn DeadLetterQueue>,
    publisher: Arc<dyn PublisherStorage>,
    themes: Arc<dyn ThemeStorage>,
    write_scope: WriteScope,
}

impl ServeStorage {
    fn from_factory(factory: &storage::StorageFactory) -> Self {
        Self {
            site_config: factory.site_config(),
            users: factory.users(),
            sessions: factory.sessions(),
            passkeys: factory.passkeys(),
            invites: factory.invites(),
            email_verifications: factory.email_verifications(),
            password_resets: factory.password_resets(),
            posts: factory.posts(),
            subscriptions: factory.subscriptions(),
            audiences: factory.audiences(),
            media: factory.media(),
            user_config: factory.user_config(),
            feed_cache: factory.feed_cache(),
            job_queue: factory.job_queue(),
            runner_queue: factory.runner_queue(),
            dead_letter_queue: factory.dead_letter_queue(),
            publisher: factory.publisher(),
            themes: factory.themes(),
            write_scope: factory.write_scope(),
        }
    }
}
/// How often a polling worker looks for work while its output is captured for
/// tests to wait on.
const CAPTURE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const FEED_POLL_INTERVAL: Duration = Duration::from_secs(10);

fn poll_interval(capture_enabled: bool, production: Duration) -> Duration {
    if capture_enabled {
        CAPTURE_POLL_INTERVAL
    } else {
        production
    }
}

/// Capture leaf paths resolved by the serve composition root.
pub struct ServeCapturePaths {
    pub mail: PathBuf,
    pub websub: PathBuf,
}

#[async_trait::async_trait]
trait StartupDatabaseOperations: Sync {
    async fn open_existing(
        &self,
        options: &storage::DbConnectOptions,
        runtime: &StorageRuntimeConfig,
    ) -> sqlx::Result<StartupDatabase>;

    async fn init(
        &self,
        storage: &StorageArgs,
        runtime: &StorageRuntimeConfig,
    ) -> anyhow::Result<()>;

    fn metadata(&self, path: &Path) -> io::Result<fs::Metadata>;
}

struct RealStartupDatabaseOperations;

struct StartupDatabase {
    factory: storage::StorageFactory,
    instance_id: InstanceId,
    pool_observer: DbPoolObserver,
}

#[async_trait::async_trait]
impl StartupDatabaseOperations for RealStartupDatabaseOperations {
    async fn open_existing(
        &self,
        options: &storage::DbConnectOptions,
        runtime: &StorageRuntimeConfig,
    ) -> sqlx::Result<StartupDatabase> {
        let opened = storage::open_existing_database_with_observer_authorizing_drain(
            options,
            runtime,
            &|| Ok(()),
        )
        .await?;
        Ok(StartupDatabase {
            factory: opened.factory,
            instance_id: opened.instance_id,
            pool_observer: opened.pool_observer,
        })
    }

    async fn init(
        &self,
        storage: &StorageArgs,
        runtime: &StorageRuntimeConfig,
    ) -> anyhow::Result<()> {
        match storage::init_storage(&storage.storage_path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        storage::open_database_authorizing_drain(&storage.db, runtime, &|| Ok(())).await?;
        Ok(())
    }

    fn metadata(&self, path: &Path) -> io::Result<fs::Metadata> {
        fs::metadata(path)
    }
}

fn database_error_code(error: &sqlx::Error, expected: &str) -> bool {
    matches!(
        error,
        sqlx::Error::Database(database)
            if database.code().as_deref() == Some(expected)
    )
}

fn is_sqlite_cantopen(error: &sqlx::Error) -> bool {
    database_error_code(error, "14")
}

fn classify_development_auto_init(
    database: &storage::DbConnectOptions,
    open_error: &sqlx::Error,
    sqlite_filename_metadata: Option<io::Result<fs::Metadata>>,
) -> io::Result<bool> {
    if !matches!(database, storage::DbConnectOptions::Sqlite(_)) || !is_sqlite_cantopen(open_error)
    {
        return Ok(false);
    }

    match sqlite_filename_metadata {
        Some(Err(error)) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Some(Err(error)) => Err(error),
        Some(Ok(_)) | None => Ok(false),
    }
}

fn startup_database_error_context(
    database: &storage::DbConnectOptions,
    error: &sqlx::Error,
) -> &'static str {
    if matches!(database, storage::DbConnectOptions::Postgres { .. })
        && database_error_code(error, "3D000")
    {
        "PostgreSQL database does not exist; run `jaunder create-pg-db` first"
    } else {
        support::INIT_FIRST_CONTEXT
    }
}

async fn open_server_database_with(
    storage: &StorageArgs,
    runtime: &StorageRuntimeConfig,
    prod: bool,
    operations: &impl StartupDatabaseOperations,
) -> anyhow::Result<StartupDatabase> {
    let open_error = match operations.open_existing(&storage.db, runtime).await {
        Ok(database) => return Ok(database),
        Err(error) => error,
    };

    if prod {
        let context = startup_database_error_context(&storage.db, &open_error);
        return Err(open_error).context(context);
    }

    let metadata = match &storage.db {
        storage::DbConnectOptions::Sqlite(options) if is_sqlite_cantopen(&open_error) => {
            Some(operations.metadata(options.get_filename()))
        }
        storage::DbConnectOptions::Sqlite(_) | storage::DbConnectOptions::Postgres { .. } => None,
    };
    let initialize = classify_development_auto_init(&storage.db, &open_error, metadata)
        .context("failed to inspect SQLite database filename for development auto-init")?;
    if !initialize {
        let context = startup_database_error_context(&storage.db, &open_error);
        return Err(open_error).context(context);
    }

    let storage_path = storage.storage_path.display();
    tracing::warn!(
        storage_path = %storage_path,
        db = %storage.db,
        "Database not found — auto-initializing (dev mode): storage={} db={}",
        storage_path,
        storage.db,
    );
    operations.init(storage, runtime).await?;
    operations
        .open_existing(&storage.db, runtime)
        .await
        .context("auto-init failed while reopening database")
}

async fn open_server_database(
    storage: &StorageArgs,
    runtime: &StorageRuntimeConfig,
    prod: bool,
) -> anyhow::Result<StartupDatabase> {
    let _database_lock = DatabaseLockGuard::acquire(&storage.storage_path).await?;
    open_server_database_with(storage, runtime, prod, &RealStartupDatabaseOperations).await
}

/// A bound listener and router ready to serve, plus the live background workers
/// that must outlive the serve loop. Produced by [`prepare_server`].
pub struct PreparedServer {
    /// The bound listener.
    pub listener: ServeListener,
    /// The fully wired application router.
    pub router: Router,
    workers: BackgroundWorkers,
    upload_manager: Arc<MediaManager>,
    /// Removes a Unix socket file on drop, after admitted work drains and
    /// before the runtime identity is withdrawn.
    socket_file: Option<SocketFile>,
    /// Owns the OS-backed startup lock and removes the runtime-info file on drop.
    runtime_guard: RuntimeGuard,
    pub saturation_metrics: Option<PreparedSaturationMetrics>,
    /// Takes the final backup once everything else has drained.
    backup: BackupRunner,
}

struct BackgroundWorkerSetup {
    maintenance: DatabaseMaintenance,
    backup: BackupRunner,
    feed_worker: FeedWorker,
    feed_interval: Duration,
    job_runner: JobRunner,
    job_runner_interval: Duration,
}

/// The running workers. One that did not start, or is not configured, is absent.
struct BackgroundWorkers {
    maintenance: ScheduledWorkerGuard,
    backup: Option<ScheduledWorkerGuard>,
    feed: Option<ScheduledWorkerGuard>,
    job_runner: Option<JobRunnerGuard>,
}
struct SaturationMetricsSetup {
    observables: SaturationObservableGuard,
    sources: SaturationSources,
    snapshot: Arc<RwLock<SaturationSnapshot>>,
}

impl SaturationMetricsSetup {
    fn start(self) -> PreparedSaturationMetrics {
        PreparedSaturationMetrics {
            _observables: self.observables,
            sampler: metrics::spawn_saturation_sampler(self.sources, self.snapshot),
        }
    }
}

impl BackgroundWorkers {
    async fn start(setup: BackgroundWorkerSetup) -> anyhow::Result<Self> {
        let mut workers = Self {
            maintenance: setup
                .maintenance
                .start(maintenance::DATABASE_MAINTENANCE_INTERVAL)
                .await?,
            backup: None,
            feed: None,
            job_runner: None,
        };
        let rest = async {
            workers.backup = crate::backup::start_backup_worker(setup.backup).await?;
            workers.feed = Some(setup.feed_worker.start(setup.feed_interval)?);
            workers.job_runner = Some(setup.job_runner.start(setup.job_runner_interval)?);
            Ok(())
        };
        // A worker that fails to start takes down those already running.
        match rest.await {
            Ok(()) => Ok(workers),
            Err(error) => {
                workers.shutdown().await;
                Err(error)
            }
        }
    }

    fn stop(&self) {
        if let Some(job_runner) = &self.job_runner {
            job_runner.stop();
        }
        if let Some(feed) = &self.feed {
            feed.stop();
        }
        self.maintenance.stop();
        if let Some(backup) = &self.backup {
            backup.stop();
        }
    }

    async fn shutdown(self) {
        self.stop();
        if let Some(job_runner) = self.job_runner {
            job_runner.shutdown().await;
        }
        if let Some(feed) = self.feed {
            feed.shutdown().await;
        }
        self.maintenance.shutdown().await;
        if let Some(backup) = self.backup {
            backup.shutdown().await;
        }
    }
}

pub struct PreparedSaturationMetrics {
    _observables: SaturationObservableGuard,
    sampler: ScheduledWorkerGuard,
}

impl PreparedSaturationMetrics {
    async fn shutdown(self) {
        self.sampler.shutdown().await;
    }
}

async fn prepare_saturation_metrics(
    site_config: Arc<dyn SiteConfigStorage>,
    dead_letters: Arc<dyn DeadLetterQueue>,
    media: Arc<dyn MediaStorage>,
    pool_observer: DbPoolObserver,
    media_root: PathBuf,
    telemetry: &TelemetryConfig,
) -> anyhow::Result<Option<SaturationMetricsSetup>> {
    if !telemetry.otlp_endpoint_configured() {
        return Ok(None);
    }
    let backup_config = site_config
        .get_backup_config()
        .await
        .context("failed to load backup configuration for saturation metrics")?;
    let backup_destination_root = backup_config.destination_path.as_deref().map(PathBuf::from);
    let snapshot = Arc::new(RwLock::new(SaturationSnapshot::default()));
    let observables = host::metrics::register_saturation_observables(snapshot.clone());
    let sources = SaturationSources::real(
        dead_letters,
        media,
        media_root,
        backup_destination_root,
        pool_observer,
    );
    Ok(Some(SaturationMetricsSetup {
        observables,
        sources,
        snapshot,
    }))
}

fn merge_worker_shutdown(
    primary: &mut anyhow::Result<()>,
    shutdown: anyhow::Result<()>,
    context: &'static str,
) {
    let Err(error) = shutdown else {
        return;
    };
    let error = error.context(context);
    if primary.is_ok() {
        *primary = Err(error);
    } else {
        error::report_swallowed(
            error::ErrorKind::Internal,
            error::ErrorClass::Transient,
            context,
            error::SwallowedSource::Error(error.root_cause()),
        );
    }
}

fn combine_context_providers<A, P, M, T, O, U, S>(
    accounts: A,
    publication: P,
    media_configuration: M,
    themes: T,
    ownership: O,
    publisher: U,
    services: S,
) -> impl Fn() + Clone + Send + Sync + 'static
where
    A: Fn() + Clone + Send + Sync + 'static,
    P: Fn() + Clone + Send + Sync + 'static,
    M: Fn() + Clone + Send + Sync + 'static,
    T: Fn() + Clone + Send + Sync + 'static,
    O: Fn() + Clone + Send + Sync + 'static,
    U: Fn() + Clone + Send + Sync + 'static,
    S: Fn() + Clone + Send + Sync + 'static,
{
    move || {
        accounts();
        publication();
        media_configuration();
        themes();
        ownership();
        publisher();
        services();
    }
}

fn prepare_runtime_identity(
    storage_path: &Path,
    bind: &BindAddress,
) -> anyhow::Result<(RuntimeGuard, u64)> {
    // Establish our own start-time up front (before opening the DB): if the
    // platform process table is unusable we cannot preserve live runtime-file
    // detection, so refuse rather than serve with a silently-broken guard (#141).
    let start_time = runtime_file::current_process_start_time()?;
    let runtime_path = runtime_file::canonical_runtime_path(storage_path);
    let startup_lock = StartupLockGuard::acquire(storage_path)?;
    match runtime_file::check_startup_mutex(&runtime_path)? {
        StartupCheck::Refuse { pid } => anyhow::bail!(
            "another jaunder instance is already running on data dir {} (pid {pid}); \
             refusing to start",
            storage_path.display()
        ),
        StartupCheck::Stale | StartupCheck::Proceed => {}
    }
    Ok((startup_lock.reserve(bind, start_time)?, start_time))
}

fn publisher_service(
    storage_path: PathBuf,
    publisher: Arc<dyn PublisherStorage>,
    write_scope: WriteScope,
) -> Arc<PublisherService> {
    Arc::new(PublisherService::new(storage_path, publisher, write_scope))
}
/// The media services that the router and the job runner share. Like
/// `ServeStorage`, it never leaves the composition root (ADR-0016).
struct MediaServices {
    locks: Arc<MediaContentLocks>,
    ownership: PostMediaOwnership,
    manager: Arc<MediaManager>,
}

fn compose_media_services(
    factory: &storage::StorageFactory,
    storage_path: Arc<PathBuf>,
    instance_id: InstanceId,
) -> anyhow::Result<MediaServices> {
    let preparer = UploadPreparer::new(current_exe()?);
    let locks = Arc::new(MediaContentLocks::new(storage_path));
    let resolver = Arc::new(crate::media_ownership::LiveMediaReferenceOwnershipResolver::new());
    let ownership =
        PostMediaOwnership::new(resolver.clone(), instance_id.clone(), factory.site_config());
    let manager =
        Arc::new(factory.media_manager(Arc::clone(&locks), instance_id, resolver, preparer));
    Ok(MediaServices {
        locks,
        ownership,
        manager,
    })
}

fn database_maintenance(
    invites: Arc<dyn storage::InviteStorage>,
    email_verifications: Arc<dyn storage::EmailVerificationStorage>,
    password_resets: Arc<dyn storage::PasswordResetStorage>,
    passkeys: Arc<dyn storage::PasskeyStorage>,
    write_scope: WriteScope,
) -> DatabaseMaintenance {
    DatabaseMaintenance::new(invites, email_verifications, password_resets)
        .with_passkeys(passkeys, write_scope)
}

/// Registers every kind of job this server runs.
fn job_runner(
    dependencies: &ServeStorage,
    publisher: &Arc<PublisherService>,
    mailer: Arc<dyn MailSender>,
    websub: Arc<dyn WebSubClient>,
    media_manager: Arc<MediaManager>,
    clock: fn() -> UtcInstant,
) -> anyhow::Result<JobRunner> {
    let courier = Courier::new(Arc::clone(&dependencies.site_config), mailer);
    let reset_requests = ResetRequestHandler::new(
        Arc::clone(&dependencies.users),
        Arc::clone(&dependencies.job_queue),
        dependencies.write_scope.clone(),
        clock,
    );
    let password_resets = TokenMailHandler::<PasswordResetMail>::new(
        courier.clone(),
        Arc::clone(&dependencies.users),
        Arc::clone(&dependencies.password_resets),
        dependencies.write_scope.clone(),
        clock,
    );
    let verifications = TokenMailHandler::<VerificationMail>::new(
        courier.clone(),
        Arc::clone(&dependencies.users),
        Arc::clone(&dependencies.email_verifications),
        dependencies.write_scope.clone(),
        clock,
    );
    let invitations = InvitationHandler::new(courier, Arc::clone(&dependencies.invites));
    let regenerations = RegenerationHandler::new(
        Arc::clone(&dependencies.posts),
        Arc::clone(publisher),
        Arc::clone(&dependencies.job_queue),
        dependencies.write_scope.clone(),
        clock,
    );
    let publications = PublicationHandler::new(
        Arc::clone(publisher),
        Arc::clone(&dependencies.feed_cache),
        websub,
        Arc::clone(&dependencies.job_queue),
        dependencies.write_scope.clone(),
        clock,
    );
    JobRunner::new(
        Arc::clone(&dependencies.runner_queue),
        dependencies.write_scope.clone(),
        clock,
        vec![
            Registration::new(Arc::new(reset_requests)),
            Registration::new(Arc::new(password_resets)),
            Registration::new(Arc::new(verifications)),
            Registration::new(Arc::new(invitations)),
            Registration::new(Arc::new(regenerations)),
            Registration::new(Arc::new(publications)),
            Registration::new(Arc::new(MediaReclaimHandler::new(media_manager))),
        ],
    )
}

fn theme_asset_manager(
    themes: Arc<dyn storage::ThemeStorage>,
    write_scope: WriteScope,
    storage_path: Arc<PathBuf>,
) -> Arc<ThemeAssetManager> {
    Arc::new(ThemeAssetManager::new(themes, write_scope, storage_path))
}

impl ServeStorage {
    fn theme_manager(&self, content_locks: Arc<MediaContentLocks>) -> Arc<ThemeManager> {
        Arc::new(ThemeManager::new(
            Arc::clone(&self.themes),
            Arc::clone(&self.media),
            self.write_scope.clone(),
            content_locks,
        ))
    }
}

fn publisher_context(
    publisher: Arc<PublisherService>,
    dependencies: &ServeStorage,
) -> impl Fn() + Clone + Send + Sync + 'static {
    crate::context::publisher_context_provider(
        publisher,
        Arc::clone(&dependencies.site_config),
        Arc::clone(&dependencies.passkeys),
    )
}

fn public_projector(
    dependencies: &ServeStorage,
    system_inventory: &host::system_theme::SystemArtifactInventory,
) -> crate::projector::PublicProjector {
    crate::projector::PublicProjector::new(
        Arc::clone(&dependencies.posts),
        Arc::clone(&dependencies.users),
        Arc::clone(&dependencies.themes),
        Arc::clone(&dependencies.site_config),
        system_inventory
            .application()
            .content_digest()
            .content_url(),
        crate::projector::Shell(crate::site::shell_html()),
    )
}

/// HTTP policy data stays at the serve composition root; runtime consumers
/// receive the individual settings that govern their own boundary.
struct ServeHttpPolicy {
    prod: bool,
    trace_parent_enabled: bool,
    trusted_proxies: crate::trusted_proxy::TrustedProxyConfig,
}

/// Server-owned services the serve composition root hands to request context.
/// Like `ServeHttpPolicy`, it never leaves the composition root (ADR-0016).
struct ServeRequestServices {
    mail_availability: MailAvailability,
    backup: Arc<dyn web::backup::ManualBackupRunner>,
}

fn request_service_context(
    mail_availability: MailAvailability,
    backup: Arc<dyn web::backup::ManualBackupRunner>,
    content_locks: Arc<MediaContentLocks>,
    media_manager: Arc<MediaManager>,
    theme_asset_manager: Arc<ThemeAssetManager>,
    theme_manager: Arc<storage::ThemeManager>,
    secure_cookies: bool,
) -> impl Fn() + Clone + Send + Sync + 'static {
    let request_services = crate::context::service_context_provider(
        mail_availability,
        content_locks,
        media_manager,
        theme_asset_manager,
        Arc::new(ThemeOperationCoordinator::new()),
        theme_manager,
        secure_cookies,
    );
    crate::context::with_backup_context(request_services, backup)
}

fn compose_server_router(
    factory: &storage::StorageFactory,
    system_inventory: Arc<host::system_theme::SystemArtifactInventory>,
    storage_path: Arc<PathBuf>,
    instance_id: &InstanceId,
    services: ServeRequestServices,
    http_policy: ServeHttpPolicy,
    MediaServices {
        locks,
        ownership,
        manager,
    }: MediaServices,
) -> Router {
    let dependencies = &ServeStorage::from_factory(factory);
    let publisher = publisher_service(
        (*storage_path).clone(),
        Arc::clone(&dependencies.publisher),
        dependencies.write_scope.clone(),
    );
    let asset_manager = theme_asset_manager(
        Arc::clone(&dependencies.themes),
        dependencies.write_scope.clone(),
        Arc::clone(&storage_path),
    );
    let manager_themes = dependencies.theme_manager(Arc::clone(&locks));
    let projector = public_projector(dependencies, &system_inventory);
    let contexts = combine_context_providers(
        crate::context::account_context_provider(
            Arc::clone(&dependencies.users),
            Arc::clone(&dependencies.sessions),
            Arc::clone(&dependencies.invites),
            Arc::clone(&dependencies.email_verifications),
            Arc::clone(&dependencies.password_resets),
            Arc::clone(&dependencies.job_queue),
            Arc::new(PasswordResetAdmission::default()),
        ),
        crate::context::publication_context_provider(
            Arc::clone(&dependencies.posts),
            dependencies.write_scope.clone(),
            Arc::clone(&dependencies.subscriptions),
            Arc::clone(&dependencies.audiences),
            Arc::clone(&dependencies.dead_letter_queue),
        ),
        crate::context::media_configuration_context_provider(
            Arc::clone(&dependencies.media),
            Arc::clone(&dependencies.user_config),
            Arc::clone(&dependencies.site_config),
            Arc::clone(&dependencies.passkeys),
        ),
        crate::context::theme_context_provider(Arc::clone(&dependencies.themes), system_inventory),
        crate::context::post_media_ownership_context_provider(ownership.clone()),
        publisher_context(Arc::clone(&publisher), dependencies),
        request_service_context(
            services.mail_availability,
            services.backup,
            Arc::clone(&locks),
            Arc::clone(&manager),
            asset_manager,
            manager_themes,
            http_policy.prod,
        ),
    );
    let app = crate::application_routes(
        crate::client_telemetry_routes(
            Arc::clone(&dependencies.sessions),
            dependencies.write_scope.clone(),
        ),
        contexts,
        projector,
    );
    let app = with_media_extensions(app, ownership, manager, locks, storage_path);
    let app = crate::context::with_post_account_extensions(
        app,
        Arc::clone(&dependencies.posts),
        Arc::clone(&dependencies.audiences),
        Arc::clone(&dependencies.users),
        Arc::clone(&dependencies.user_config),
    );
    let app = crate::context::with_theme_media_extensions(
        app,
        Arc::clone(&dependencies.themes),
        Arc::clone(&dependencies.site_config),
        Arc::clone(&dependencies.media),
        Arc::clone(&dependencies.feed_cache),
    );
    let app = crate::context::with_publisher_extensions(
        app,
        publisher,
        Arc::clone(&dependencies.job_queue),
        Arc::clone(&dependencies.sessions),
        dependencies.write_scope.clone(),
    );
    create_router_with_trusted_proxies(
        app,
        instance_id,
        http_policy.prod,
        http_policy.trace_parent_enabled,
        http_policy.trusted_proxies,
    )
}

async fn install_and_reconcile_system_artifact_inventory(
    inventory: &host::system_theme::SystemArtifactInventory,
    themes: Arc<dyn storage::ThemeStorage>,
    write_scope: WriteScope,
    storage_path: Arc<PathBuf>,
) -> anyhow::Result<common::root_relative_url::RootRelativeUrl> {
    let manager = ThemeAssetManager::new(themes, write_scope, storage_path);
    match manager
        .install_system(inventory, Timestamp::now().as_second())
        .await
        .context("system artifact installation failed")?
    {
        MutationOutcome::Confirmed(()) => {}
        MutationOutcome::CommitIndeterminate(()) => {
            bail!("system artifact installation commit acknowledgement was lost")
        }
    }
    manager
        .reconcile_startup()
        .await
        .context("theme immutable-content reconciliation failed")?;
    Ok(inventory.application().content_digest().content_url())
}

async fn install_and_reconcile_system_artifacts(
    themes: Arc<dyn storage::ThemeStorage>,
    write_scope: WriteScope,
    storage_path: Arc<PathBuf>,
) -> anyhow::Result<Arc<host::system_theme::SystemArtifactInventory>> {
    let inventory = Arc::new(
        crate::system_artifacts::load()
            .context("embedded system-artifact inventory failed verification")?,
    );
    install_and_reconcile_system_artifact_inventory(&inventory, themes, write_scope, storage_path)
        .await?;
    Ok(inventory)
}

fn prepare_background_worker_setup_from_dependencies(
    dependencies: &ServeStorage,
    backup: BackupRunner,
    job_runner: JobRunner,
    capture: Option<&ServeCapturePaths>,
) -> BackgroundWorkerSetup {
    let maintenance = database_maintenance(
        Arc::clone(&dependencies.invites),
        Arc::clone(&dependencies.email_verifications),
        Arc::clone(&dependencies.password_resets),
        Arc::clone(&dependencies.passkeys),
        dependencies.write_scope.clone(),
    )
    .with_sessions(Arc::clone(&dependencies.sessions))
    .with_job_queue(
        Arc::clone(&dependencies.dead_letter_queue),
        dependencies.write_scope.clone(),
    );
    let feed_interval = poll_interval(capture.is_some(), FEED_POLL_INTERVAL);
    let feed_worker = FeedWorker::new(
        Arc::clone(&dependencies.posts),
        Arc::clone(&dependencies.job_queue),
        dependencies.write_scope.clone(),
    );
    BackgroundWorkerSetup {
        maintenance,
        backup,
        feed_worker,
        feed_interval,
        job_runner,
        job_runner_interval: poll_interval(capture.is_some(), job_queue::POLL_INTERVAL),
    }
}

/// Performs all of [`cmd_serve`]'s setup — open the database (auto-initializing
/// in dev), start the background workers, build the router, and bind the
/// listener — returning it ready to serve.
///
/// Split out from [`cmd_serve`] so the whole setup path is covered by a
/// deterministic test: the blocking `axum::serve` loop can only be exercised by
/// an abort-racing test, whose async-region coverage is nondeterministic
/// (jaunder-uox1).
///
/// # Errors
///
/// Returns an error if the runtime mutex refuses startup, the temporary upload
/// directory cannot be prepared, the database cannot be opened/initialized, a
/// worker fails to start, or the listener cannot bind.
pub async fn prepare_server(
    storage: &StorageArgs,
    bind: &BindAddress,
    prod: bool,
    telemetry: &TelemetryConfig,
    otel_tracing_enabled: bool,
    capture: Option<&ServeCapturePaths>,
) -> anyhow::Result<PreparedServer> {
    let trusted_proxies = crate::trusted_proxy::TrustedProxyConfig::default();
    prepare_server_with_trusted_proxies(
        storage,
        bind,
        prod,
        telemetry,
        otel_tracing_enabled,
        capture,
        trusted_proxies,
    )
    .await
}

async fn prepare_server_with_trusted_proxies(
    storage: &StorageArgs,
    bind: &BindAddress,
    prod: bool,
    telemetry: &TelemetryConfig,
    otel_tracing_enabled: bool,
    capture: Option<&ServeCapturePaths>,
    trusted_proxies: crate::trusted_proxy::TrustedProxyConfig,
) -> anyhow::Result<PreparedServer> {
    let (runtime_guard, start_time) = prepare_runtime_identity(&storage.storage_path, bind)?;
    // The exclusive OS lock and live reservation above prove no valid upload can
    // be active. Establish a clean transient area before any upload-capable
    // server state is prepared.
    MediaManager::prepare_temporary_upload_directory(&storage.storage_path)
        .await
        .context("failed to prepare media temporary upload directory")?;
    let runtime = support::storage_runtime_config(&storage.db)?;
    let StartupDatabase {
        factory,
        instance_id,
        pool_observer,
    } = open_server_database(storage, &runtime, prod).await?;
    // Presentations created by an older server must be refreshed before any
    // router or Syndication Feed worker can expose their cached HTML.
    factory
        .refresh_current_post_projections()
        .await
        .context("current Post projection refresh failed")?;
    let dependencies = ServeStorage::from_factory(&factory);
    let storage_path = Arc::new(storage.storage_path.clone());
    let system_inventory = install_and_reconcile_system_artifacts(
        Arc::clone(&dependencies.themes),
        dependencies.write_scope.clone(),
        Arc::clone(&storage_path),
    )
    .await?;
    let backup = BackupRunner::new(
        Arc::clone(&dependencies.site_config),
        storage.db.clone(),
        runtime,
        &storage.storage_path,
    );
    let mailer = crate::mailer::build_mailer(
        dependencies.site_config.as_ref(),
        capture.map(|paths| paths.mail.clone()),
    )
    .await?;
    let publisher = publisher_service(
        storage.storage_path.clone(),
        Arc::clone(&dependencies.publisher),
        dependencies.write_scope.clone(),
    );
    let websub = default_client(capture.map(|paths| paths.websub.clone()));
    let media = compose_media_services(&factory, Arc::clone(&storage_path), instance_id.clone())?;
    let (mail, reclaim) = (Arc::clone(&mailer), Arc::clone(&media.manager));
    let clock = UtcInstant::now;
    let job_runner = job_runner(&dependencies, &publisher, mail, websub, reclaim, clock)?;
    let worker_setup = prepare_background_worker_setup_from_dependencies(
        &dependencies,
        backup.clone(),
        job_runner,
        capture,
    );
    let saturation_metrics = prepare_saturation_metrics(
        Arc::clone(&dependencies.site_config),
        Arc::clone(&dependencies.dead_letter_queue),
        Arc::clone(&dependencies.media),
        pool_observer,
        storage.storage_path.join("media"),
        telemetry,
    )
    .await?;
    let upload_manager = Arc::clone(&media.manager);
    let router = compose_server_router(
        &factory,
        system_inventory,
        storage_path,
        &instance_id,
        ServeRequestServices {
            mail_availability: mailer.availability(),
            backup: Arc::new(backup.clone()),
        },
        ServeHttpPolicy {
            prod,
            trace_parent_enabled: otel_tracing_enabled,
            trusted_proxies,
        },
        media,
    );

    let bound = listener::bind(bind).await?;
    let workers = BackgroundWorkers::start(worker_setup).await?;
    let saturation_metrics = saturation_metrics.map(SaturationMetricsSetup::start);

    // Update the live identity after binding, while the OS lock is held.
    runtime_guard.update_address(&bound.address, start_time);

    Ok(PreparedServer {
        listener: bound.listener,
        router,
        workers,
        upload_manager,
        socket_file: bound.socket_file,
        runtime_guard,
        saturation_metrics,
        backup,
    })
}

/// Ends everything that outlives the HTTP server, then takes the final backup.
async fn drain(
    workers: BackgroundWorkers,
    upload_manager: &MediaManager,
    saturation_metrics: Option<PreparedSaturationMetrics>,
    backup: &BackupRunner,
    serve_result: &mut anyhow::Result<()>,
) {
    // Refuse every new background activation together. Admitted work and the
    // current saturation sample must finish while both the storage lock and the
    // SIGINT forced-exit supervisor remain live.
    workers.stop();
    merge_worker_shutdown(
        serve_result,
        upload_manager.shutdown_uploads().await,
        "server.media.shutdown",
    );
    if let Some(metrics) = saturation_metrics {
        metrics.shutdown().await;
    } // cov:ignore: LLVM leaves this covered completed shutdown branch's closing edge at zero.
    workers.shutdown().await;
    // The final backup runs after every other writer has stopped, while the
    // SIGINT forced-exit supervisor stays live (a second SIGINT still aborts a
    // long backup) and the storage lock stays held (no second server can start
    // on this storage meanwhile). Its failure is reported, never the stop's.
    backup
        .run_unattended(crate::backup::BackupTrigger::Shutdown)
        .await;
}

#[cfg(test)]
async fn abort_after_ready_timeout<T>(command: &mut JoinHandle<T>) -> ! {
    command.abort();
    let _ = command.await;
    panic!("cmd_serve must publish a ready runtime identity");
}

#[cfg(test)]
async fn wait_for_ready_or_abort<T>(
    timeout: Duration,
    ready: impl Future<Output = ()>,
    command: &mut JoinHandle<T>,
) {
    if tokio::time::timeout(timeout, ready).await.is_err() {
        abort_after_ready_timeout(command).await;
    }
}

/// Models the shutdown supervisor's signal policy without process-global handler
/// installation or process termination.
#[cfg(any(test, unix))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ShutdownSignal {
    Sigint,
    Sigterm,
}

#[cfg(any(test, unix))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ShutdownState {
    AwaitingSignal,
    Draining,
}

#[cfg(any(test, unix))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ShutdownTransition {
    BeginGracefulDrain,
    ContinueGracefulDrain,
    ForceExitAndRemoveRuntimeIdentity,
}

#[cfg(any(test, unix))]
fn shutdown_transition(state: ShutdownState, signal: ShutdownSignal) -> ShutdownTransition {
    match (state, signal) {
        (ShutdownState::AwaitingSignal, _) => ShutdownTransition::BeginGracefulDrain,
        (ShutdownState::Draining, ShutdownSignal::Sigterm) => {
            ShutdownTransition::ContinueGracefulDrain
        }
        (ShutdownState::Draining, ShutdownSignal::Sigint) => {
            ShutdownTransition::ForceExitAndRemoveRuntimeIdentity
        }
    }
}

/// Owns the shutdown supervisor for the complete lifetime of a serve command.
///
/// Dropping this guard aborts the supervisor, so no setup failure can detach its
/// task after the signal handlers have been installed.
#[cfg(unix)]
struct ShutdownSupervisor {
    task: Option<JoinHandle<()>>,
}

#[cfg(unix)]
impl ShutdownSupervisor {
    /// Installs the signal handlers synchronously, before returning the receiver
    /// that begins graceful shutdown on the first signal.
    fn log_continued_shutdown_signal() {
        tracing::info!("received SIGTERM while draining; continuing graceful shutdown");
    }

    fn log_forced_shutdown_signal() {
        tracing::warn!("received SIGINT while draining; forcing immediate exit");
    }

    fn remove_runtime_identity(runtime_path: &Path) {
        runtime_file::remove_runtime_file(runtime_path);
    }

    fn dispatch_shutdown_transition(
        transition: ShutdownTransition,
        signal_name: &str,
        graceful_shutdown: &mut Option<tokio::sync::oneshot::Sender<()>>,
        runtime_path: &Path,
    ) -> bool {
        match transition {
            ShutdownTransition::BeginGracefulDrain => {
                tracing::info!(
                    signal = signal_name,
                    "received shutdown signal; draining in-flight requests"
                );
                if let Some(tx) = graceful_shutdown.take() {
                    let _ = tx.send(());
                }
                false
            }
            ShutdownTransition::ContinueGracefulDrain => {
                Self::log_continued_shutdown_signal();
                false
            }
            ShutdownTransition::ForceExitAndRemoveRuntimeIdentity => {
                Self::log_forced_shutdown_signal();
                Self::remove_runtime_identity(runtime_path);
                true
            }
        }
    }

    fn install(runtime_path: PathBuf) -> io::Result<(Receiver<()>, Self)> {
        use tokio::signal::unix::{SignalKind, signal};

        let mut sigint = signal(SignalKind::interrupt())?;
        let mut sigterm = signal(SignalKind::terminate())?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let mut state = ShutdownState::AwaitingSignal;
            let mut graceful_shutdown = Some(tx);
            loop {
                let (signal, signal_name) = tokio::select! {
                    _ = sigint.recv() => (ShutdownSignal::Sigint, "SIGINT"),
                    _ = sigterm.recv() => (ShutdownSignal::Sigterm, "SIGTERM"),
                };
                if Self::dispatch_shutdown_transition(
                    shutdown_transition(state, signal),
                    signal_name,
                    &mut graceful_shutdown,
                    &runtime_path,
                ) {
                    std::process::exit(0); // cov:ignore: A forced second signal terminates the process, so this exact call cannot return in a survivable host test.
                }
                state = ShutdownState::Draining;
            }
        });
        Ok((rx, Self { task: Some(task) }))
    }

    async fn abort_and_join(mut self) {
        let Some(task) = self.task.take() else {
            unreachable!("shutdown supervisor owns one task until joined")
        };
        task.abort();
        match task.await {
            Err(error) if error.is_cancelled() => {}
            Ok(()) => {} // cov:ignore: Aborting this task cannot produce a successful join under Tokio's cancellation contract.
            // cov:ignore-start: After task abortion, a non-cancellation JoinError needs a runtime fault that the public signal seam cannot induce.
            Err(error) => error::report_swallowed(
                error::ErrorKind::Internal,
                error::ErrorClass::Transient,
                "server.shutdown_supervisor.join",
                error::SwallowedSource::Error(&error),
            ),
            // cov:ignore-stop
        }
    }
}

#[cfg(unix)]
impl Drop for ShutdownSupervisor {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// Starts the HTTP server and the background workers.
///
/// # Errors
///
/// Returns an error if setup fails (see [`prepare_server`]) or the server exits
/// with an error.
pub async fn cmd_serve(
    storage: &StorageArgs,
    bind: &BindAddress,
    prod: bool,
    telemetry: &TelemetryConfig,
    otel_tracing_enabled: bool,
    capture: Option<&ServeCapturePaths>,
) -> anyhow::Result<()> {
    let trusted_proxies = crate::trusted_proxy::TrustedProxyConfig::default();
    cmd_serve_with_trusted_proxies(
        storage,
        bind,
        prod,
        telemetry,
        otel_tracing_enabled,
        capture,
        trusted_proxies,
    )
    .await
}

pub(crate) async fn cmd_serve_with_trusted_proxies(
    storage: &StorageArgs,
    bind: &BindAddress,
    prod: bool,
    telemetry: &TelemetryConfig,
    otel_tracing_enabled: bool,
    capture: Option<&ServeCapturePaths>,
    trusted_proxies: crate::trusted_proxy::TrustedProxyConfig,
) -> anyhow::Result<()> {
    // Telemetry is owned by `run`, which holds the TelemetryGuard across this
    // call (see `server/src/main.rs`); `cmd_serve` does not init it, matching
    // every other `cmd_*`.
    // Install handlers before preparation can publish a nonzero runtime port.
    // The guard aborts its task if preparation returns early.
    #[cfg(unix)]
    let (shutdown_rx, shutdown_supervisor) =
        ShutdownSupervisor::install(runtime_file::canonical_runtime_path(&storage.storage_path))?;

    let PreparedServer {
        listener,
        router,
        workers,
        upload_manager,
        socket_file,
        runtime_guard,
        saturation_metrics,
        backup,
    } = prepare_server_with_trusted_proxies(
        storage,
        bind,
        prod,
        telemetry,
        otel_tracing_enabled,
        capture,
        trusted_proxies,
    )
    .await?;

    tracing::info!(bind = %bind, prod, "starting HTTP server");
    #[cfg(unix)]
    let stop_uploads = Arc::clone(&upload_manager);
    #[cfg(unix)]
    let mut serve_result = listener
        .serve(router, async move {
            let _ = shutdown_rx.await;
            stop_uploads.stop_uploads();
        })
        .await;
    #[cfg(not(unix))]
    let mut serve_result = {
        // No signal handling off unix (jaunder targets Linux/NixOS): serve until
        // the process is otherwise terminated.
        listener.serve(router, std::future::pending::<()>()).await
    };
    drain(
        workers,
        &upload_manager,
        saturation_metrics,
        &backup,
        &mut serve_result,
    )
    .await;
    #[cfg(unix)]
    shutdown_supervisor.abort_and_join().await;
    // The socket file goes first: discovery still names a live instance until
    // the runtime identity is withdrawn and the storage lock released.
    drop(socket_file);
    drop(runtime_guard);
    serve_result
}

#[cfg(test)]
mod mail_tests;

#[cfg(test)]
mod tests {
    use super::super::test_support::{assert_command_source, sqlite_storage_args};
    use super::*;
    use crate::media_ownership::LiveMediaReferenceOwnershipResolver;
    use crate::websub::NoopWebSubClient;
    use common::mailer::test_utils::CapturingMailSender;
    use rstest::*;
    use rstest_reuse::*;
    use storage::{
        DbConnectOptions, MediaTemporaryDirectoryError, ReclaimUnlinkGate,
        media_jobs::MediaReclaim,
        open_database,
        test_support::{
            Backend, backends, confirmed, media_ref_for, run_confirmed,
            write_scope_with_commit_acknowledgement_loss,
        },
    };
    use tempfile::TempDir;

    /// Serve's runner hands a `media.reclaim` Job to the media manager it is
    /// given: only the reclaim reaches that manager's unlink gate.
    ///
    /// `SQLite` only, deliberately: this checks serve's wiring, which no backend
    /// changes. The reclaim itself runs on both backends in
    /// `job_queue::media::tests`.
    #[tokio::test]
    async fn serve_runs_media_reclaim_jobs() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        let factory = open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("open db");
        let gate = Arc::new(ReclaimUnlinkGate::new());
        let locks = MediaContentLocks::new(Arc::new(storage.storage_path.clone()));
        let instance_id = "123e4567-e89b-12d3-a456-426614174000".parse().expect("id");
        let resolver = Arc::new(LiveMediaReferenceOwnershipResolver::new());
        let preparer = UploadPreparer::new(current_exe().expect("test executable"));
        let manager = factory.media_manager(Arc::new(locks), instance_id, resolver, preparer);
        let manager = manager.with_reclaim_unlink_gate_for_test(Arc::clone(&gate));
        let job = MediaReclaim::from(&media_ref_for("reclaimed.jpg")).new_job();
        let (queue, job) = (factory.job_queue(), job.expect("job"));
        run_confirmed(&factory.write_scope(), "enqueue", move |transaction| {
            Box::pin(async move {
                queue
                    .enqueue_many(transaction, vec![job], UtcInstant::now())
                    .await
            })
        })
        .await;

        let (mail, hubless) = (
            Arc::new(CapturingMailSender::new()),
            Arc::new(NoopWebSubClient),
        );
        let publisher = publisher_service(
            storage.storage_path.clone(),
            factory.publisher(),
            factory.write_scope(),
        );
        let dependencies = ServeStorage::from_factory(&factory);
        let reclaims = Arc::new(manager);
        let runner = job_runner(
            &dependencies,
            &publisher,
            mail,
            hubless,
            reclaims,
            UtcInstant::now,
        );
        let guard = runner.expect("runner").start(Duration::from_millis(1));
        let guard = guard.expect("start");
        gate.wait_until_unlink().await;
        gate.release();
        guard.shutdown().await;
    }

    pub(super) fn test_telemetry(otlp_endpoint: Option<&str>) -> host::telemetry::TelemetryConfig {
        host::telemetry::TelemetryConfig::from_raw(
            false,
            host::telemetry::TelemetryRawConfig {
                log_filter: Ok(None),
                rust_log: Ok(None),
                log_format: Ok(None),
                jaunder_otlp_endpoint: Ok(otlp_endpoint.map(str::to_owned)),
                otlp_endpoint: Ok(None),
                slow_op_ms: Ok(None),
                e2e_seed_process: Ok(None),
            },
        )
    }

    async fn assert_system_inventory_is_current_and_exact(
        themes: Arc<dyn storage::ThemeStorage>,
        storage_path: &Path,
        inventory: &host::system_theme::SystemArtifactInventory,
    ) {
        let application = inventory.application().content();
        let application_record = themes
            .system_application_content()
            .await
            .expect("read current application")
            .expect("current application exists");
        assert_eq!(
            application_record.digest,
            inventory.application().content_digest()
        );
        assert_eq!(application_record.mime, application.mime());
        let digest = application_record.digest.as_ref();
        let bytes = tokio::fs::read(
            storage_path
                .join("themes")
                .join(&digest[..2])
                .join(&digest[2..4])
                .join(digest),
        )
        .await
        .expect("installed application content");
        assert_eq!(bytes, application.bytes());
        let mut expected_digests = std::collections::BTreeSet::new();
        expected_digests.insert(inventory.application().content_digest());
        for package in inventory.themes() {
            let revision = themes
                .system_theme_revision(package.theme())
                .await
                .expect("read current package")
                .expect("current package exists");
            assert_eq!(revision.digest, package.revision_digest());
            assert_eq!(revision.source_digest, package.source_digest());
            assert_eq!(revision.stylesheet_digest, package.stylesheet_digest());
            for content in package.revision().contents() {
                let digest = common::theme::ThemeContentDigest::from_digest(content.digest());
                expected_digests.insert(digest.clone());
                let bytes = tokio::fs::read(
                    storage_path
                        .join("themes")
                        .join(&digest.as_ref()[..2])
                        .join(&digest.as_ref()[2..4])
                        .join(digest.as_ref()),
                )
                .await
                .expect("installed package content");
                assert_eq!(bytes, content.bytes());
                let eligibility = themes
                    .content_eligibility(&digest)
                    .await
                    .expect("read eligibility")
                    .expect("installed content is eligible");
                assert_eq!(eligibility.mime, content.mime());
            }
        }
        for digest in expected_digests {
            assert!(
                themes
                    .content_eligibility(&digest)
                    .await
                    .expect("read eligibility")
                    .is_some(),
                "current role content remains eligible"
            );
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn system_artifact_startup_installs_repeats_and_retains_upgrade_bytes(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let a = host::system_theme::compile_system_artifact_inventory().expect("compile A");
        let b_application = host::system_theme::test_variants::changed_application()
            .expect("compile B application");
        let b_theme = host::system_theme::test_variants::changed_studio().expect("compile B theme");
        let path = Arc::new(env.base.path().to_path_buf());
        install_and_reconcile_system_artifact_inventory(
            &a,
            env.themes(),
            env.write_scope(),
            Arc::clone(&path),
        )
        .await
        .expect("initial startup inventory admission");
        assert_system_inventory_is_current_and_exact(env.themes(), path.as_ref(), &a).await;
        let first_references = env
            .themes()
            .system_content_references()
            .await
            .expect("initial references");
        install_and_reconcile_system_artifact_inventory(
            &a,
            env.themes(),
            env.write_scope(),
            Arc::clone(&path),
        )
        .await
        .expect("repeated startup inventory admission");
        assert_eq!(
            env.themes()
                .system_content_references()
                .await
                .expect("repeated references"),
            first_references,
            "repeated startup is idempotent"
        );
        for inventory in [&b_application, &b_theme, &a] {
            install_and_reconcile_system_artifact_inventory(
                inventory,
                env.themes(),
                env.write_scope(),
                Arc::clone(&path),
            )
            .await
            .expect("upgrade or rollback startup inventory admission");
            assert_system_inventory_is_current_and_exact(env.themes(), path.as_ref(), inventory)
                .await;
        }
        for inventory in [&a, &b_application, &b_theme] {
            for content in std::iter::once(inventory.application().content()).chain(
                inventory
                    .themes()
                    .flat_map(|package| package.revision().contents()),
            ) {
                let digest = common::theme::ThemeContentDigest::from_digest(content.digest());
                let bytes = tokio::fs::read(
                    path.join("themes")
                        .join(&digest.as_ref()[..2])
                        .join(&digest.as_ref()[2..4])
                        .join(digest.as_ref()),
                )
                .await
                .expect("retained exact system content bytes");
                assert_eq!(bytes, content.bytes());
            }
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn system_artifact_startup_refuses_indeterminate_commit_with_recoverable_files(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let inventory =
            host::system_theme::test_variants::changed_studio().expect("compile inventory");
        let path = Arc::new(env.base.path().to_path_buf());
        let error = install_and_reconcile_system_artifact_inventory(
            &inventory,
            env.themes(),
            write_scope_with_commit_acknowledgement_loss(&env.write_scope()),
            Arc::clone(&path),
        )
        .await
        .expect_err("indeterminate acknowledgement refuses readiness");
        assert!(
            error
                .to_string()
                .contains("commit acknowledgement was lost")
        );
        assert_system_inventory_is_current_and_exact(env.themes(), path.as_ref(), &inventory).await;
        let before_retry_references = env
            .themes()
            .system_content_references()
            .await
            .expect("recoverable system references");
        install_and_reconcile_system_artifact_inventory(
            &inventory,
            env.themes(),
            env.write_scope(),
            Arc::clone(&path),
        )
        .await
        .expect("retry recovers from indeterminate acknowledgement");
        assert_eq!(
            env.themes()
                .system_content_references()
                .await
                .expect("retry references"),
            before_retry_references,
            "retry preserves recovered role references"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn system_artifact_startup_refuses_missing_retained_content_during_reconciliation(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let a = host::system_theme::compile_system_artifact_inventory().expect("compile A");
        let b_application = host::system_theme::test_variants::changed_application()
            .expect("compile B application");
        let path = Arc::new(env.base.path().to_path_buf());
        for inventory in [&b_application, &a] {
            install_and_reconcile_system_artifact_inventory(
                inventory,
                env.themes(),
                env.write_scope(),
                Arc::clone(&path),
            )
            .await
            .expect("admit release before retained-content failure");
        }
        let digest = b_application.application().content_digest();
        tokio::fs::remove_file(
            path.join("themes")
                .join(&digest.as_ref()[..2])
                .join(&digest.as_ref()[2..4])
                .join(digest.as_ref()),
        )
        .await
        .expect("remove retained system content");
        let error = install_and_reconcile_system_artifact_inventory(
            &a,
            env.themes(),
            env.write_scope(),
            Arc::clone(&path),
        )
        .await
        .expect_err("reconciliation prevents startup readiness");
        assert!(
            error
                .to_string()
                .contains("theme immutable-content reconciliation failed"),
            "the incoming A inventory does not repair absent retained B bytes"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn system_artifact_startup_refuses_installation_failure_before_readiness(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let inventory =
            host::system_theme::compile_system_artifact_inventory().expect("compile inventory");
        let blocked = tempfile::tempdir().expect("blocked storage root");
        std::fs::write(blocked.path().join("themes"), b"not a directory")
            .expect("block immutable content root");
        let error = install_and_reconcile_system_artifact_inventory(
            &inventory,
            env.themes(),
            env.write_scope(),
            Arc::new(blocked.path().to_path_buf()),
        )
        .await
        .expect_err("installation failure prevents readiness");
        assert!(
            error
                .to_string()
                .contains("system artifact installation failed")
        );
    }

    #[rstest]
    #[case::feed(FEED_POLL_INTERVAL, Duration::from_secs(10))]
    #[case::job_queue(job_queue::POLL_INTERVAL, Duration::from_secs(1))]
    fn polling_workers_share_an_interval_only_for_capture(
        #[case] production: Duration,
        #[case] expected: Duration,
    ) {
        assert_eq!(poll_interval(false, production), expected);
        assert_eq!(poll_interval(true, production), Duration::from_millis(250));
    }

    #[test]
    fn combined_context_provider_runs_each_provider_in_order() {
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let provider = |name| {
            let calls = Arc::clone(&calls);
            move || calls.lock().expect("record context provider").push(name)
        };
        let combined = combine_context_providers(
            provider("accounts"),
            provider("publication"),
            provider("media configuration"),
            provider("themes"),
            provider("ownership"),
            provider("publisher"),
            provider("services"),
        );

        combined();

        assert_eq!(
            *calls.lock().expect("read context provider order"),
            [
                "accounts",
                "publication",
                "media configuration",
                "themes",
                "ownership",
                "publisher",
                "services",
            ]
        );
    }

    async fn background_worker_setup(
        storage: &StorageArgs,
        backup_site_config: Arc<dyn SiteConfigStorage>,
        feed_interval: Duration,
        job_runner: JobRunner,
        job_runner_interval: Duration,
    ) -> BackgroundWorkerSetup {
        let factory =
            storage::open_existing_database(&storage.db, &StorageRuntimeConfig::default())
                .await
                .expect("open test database");
        let posts = factory.posts();
        let invites = factory.invites();
        let email_verifications = factory.email_verifications();
        let password_resets = factory.password_resets();
        let write_scope = factory.write_scope();
        BackgroundWorkerSetup {
            maintenance: DatabaseMaintenance::new(invites, email_verifications, password_resets),
            backup: BackupRunner::new(
                backup_site_config,
                storage.db.clone(),
                StorageRuntimeConfig::default(),
                &storage.storage_path,
            ),
            feed_worker: FeedWorker::new(posts, factory.job_queue(), write_scope),
            feed_interval,
            job_runner,
            job_runner_interval,
        }
    }

    /// A runner of no kinds.
    fn idle_job_runner(factory: &storage::StorageFactory) -> JobRunner {
        JobRunner::new(
            factory.runner_queue(),
            factory.write_scope(),
            UtcInstant::now,
            Vec::new(),
        )
        .expect("job runner")
    }

    async fn abort_and_join<T>(task: &mut JoinHandle<T>) -> Result<T, tokio::task::JoinError> {
        task.abort();
        task.await
    }

    pub(super) async fn shutdown_prepared_server(mut prepared: PreparedServer) {
        prepared
            .upload_manager
            .shutdown_uploads()
            .await
            .expect("media jobs drained");
        if let Some(metrics) = prepared.saturation_metrics.take() {
            metrics.shutdown().await;
        }
        prepared.workers.shutdown().await;
    }

    async fn missing_sqlite_open_error(database: &DbConnectOptions) -> sqlx::Error {
        storage::open_existing_database(database, &StorageRuntimeConfig::default())
            .await
            .err()
            .expect("missing SQLite filename must fail")
    }

    #[tokio::test]
    async fn auto_init_classification_is_sqlite_cantopen_and_not_found_only() {
        let temp = TempDir::new().expect("temp dir");
        let filename = temp.path().join("missing.db");
        let database: DbConnectOptions = format!("sqlite:{}", filename.display())
            .parse()
            .expect("SQLite options");
        let cantopen = missing_sqlite_open_error(&database).await;
        assert!(is_sqlite_cantopen(&cantopen), "fixture must be CANTOPEN");

        assert!(
            classify_development_auto_init(&database, &cantopen, Some(fs::metadata(&filename)),)
                .expect("NotFound is classified"),
            "CANTOPEN plus a missing filename requests auto-init"
        );

        fs::write(&filename, []).expect("create existing filename");
        assert!(
            !classify_development_auto_init(&database, &cantopen, Some(fs::metadata(&filename)),)
                .expect("existing metadata is classified"),
            "an existing SQLite filename must propagate CANTOPEN"
        );

        let metadata_error = classify_development_auto_init(
            &database,
            &cantopen,
            Some(Err(io::Error::from(io::ErrorKind::PermissionDenied))),
        )
        .expect_err("metadata failures must propagate");
        assert_eq!(metadata_error.kind(), io::ErrorKind::PermissionDenied);

        assert!(
            !classify_development_auto_init(&database, &sqlx::Error::PoolClosed, None)
                .expect("other SQLite errors are classified"),
            "non-CANTOPEN SQLite failures must propagate"
        );

        let malformed = sqlx::Error::Configuration(Box::new(io::Error::other("malformed URL")));
        assert!(
            !classify_development_auto_init(&database, &malformed, None)
                .expect("configuration errors are classified"),
            "malformed database URLs must propagate"
        );

        let migration =
            sqlx::Error::Migrate(Box::new(sqlx::migrate::MigrateError::VersionMissing(1)));
        assert!(
            !classify_development_auto_init(&database, &migration, None)
                .expect("migration errors are classified"),
            "migration failures must propagate"
        );

        let postgres: DbConnectOptions = "postgres://user@localhost/database"
            .parse()
            .expect("PostgreSQL options");
        assert!(
            !classify_development_auto_init(
                &postgres,
                &sqlx::Error::PoolTimedOut,
                Some(Err(io::Error::from(io::ErrorKind::NotFound))),
            )
            .expect("PostgreSQL errors are classified"),
            "PostgreSQL never auto-initializes"
        );
    }

    struct FailingStartupDatabaseOperations {
        errors: std::sync::Mutex<std::collections::VecDeque<sqlx::Error>>,
        metadata_error: Option<io::ErrorKind>,
        init_calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl StartupDatabaseOperations for FailingStartupDatabaseOperations {
        async fn open_existing(
            &self,
            _options: &DbConnectOptions,
            _runtime: &StorageRuntimeConfig,
        ) -> sqlx::Result<StartupDatabase> {
            Err(self
                .errors
                .lock()
                .expect("error queue lock")
                .pop_front()
                .expect("an injected open error"))
        }

        async fn init(
            &self,
            _storage: &StorageArgs,
            _runtime: &StorageRuntimeConfig,
        ) -> anyhow::Result<()> {
            self.init_calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }

        fn metadata(&self, path: &Path) -> io::Result<fs::Metadata> {
            match self.metadata_error {
                Some(kind) => Err(io::Error::from(kind)),
                None => fs::metadata(path),
            }
        }
    }

    #[tokio::test]
    async fn command_source_chain_prepare_server_reopen_after_auto_init() {
        let temp = TempDir::new().expect("temp dir");
        let filename = temp.path().join("missing.db");
        let database: DbConnectOptions = format!("sqlite:{}", filename.display())
            .parse()
            .expect("SQLite options");
        let cantopen = missing_sqlite_open_error(&database).await;
        let operations = FailingStartupDatabaseOperations {
            errors: std::sync::Mutex::new(
                [cantopen, sqlx::Error::PoolClosed].into_iter().collect(),
            ),
            metadata_error: None,
            init_calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let storage = StorageArgs {
            storage_path: temp.path().join("storage"),
            db: database,
        };

        let error = open_server_database_with(
            &storage,
            &StorageRuntimeConfig::default(),
            false,
            &operations,
        )
        .await
        .err()
        .expect("reopen failure must propagate");

        assert_command_source::<sqlx::Error>(&error, "auto-init failed while reopening database");
        assert_eq!(
            operations
                .init_calls
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }

    #[tokio::test]
    async fn command_source_chain_prepare_server_metadata_failure() {
        let temp = TempDir::new().expect("temp dir");
        let filename = temp.path().join("missing.db");
        let database: DbConnectOptions = format!("sqlite:{}", filename.display())
            .parse()
            .expect("SQLite options");
        let cantopen = missing_sqlite_open_error(&database).await;
        let operations = FailingStartupDatabaseOperations {
            errors: std::sync::Mutex::new([cantopen].into_iter().collect()),
            metadata_error: Some(io::ErrorKind::PermissionDenied),
            init_calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let storage = StorageArgs {
            storage_path: temp.path().join("storage"),
            db: database,
        };

        let error = open_server_database_with(
            &storage,
            &StorageRuntimeConfig::default(),
            false,
            &operations,
        )
        .await
        .err()
        .expect("metadata failure must propagate");

        assert_command_source::<io::Error>(
            &error,
            "failed to inspect SQLite database filename for development auto-init",
        );
        assert_eq!(
            operations
                .init_calls
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }

    #[tokio::test]
    async fn command_source_chain_prepare_server_postgres_connection_failure() {
        let temp = TempDir::new().expect("temp dir");
        let database: DbConnectOptions = "postgres://jaunder@localhost/jaunder"
            .parse()
            .expect("PostgreSQL options");
        let operations = FailingStartupDatabaseOperations {
            errors: std::sync::Mutex::new([sqlx::Error::PoolTimedOut].into_iter().collect()),
            metadata_error: None,
            init_calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let storage = StorageArgs {
            storage_path: temp.path().join("storage"),
            db: database,
        };

        let error = open_server_database_with(
            &storage,
            &StorageRuntimeConfig::default(),
            false,
            &operations,
        )
        .await
        .err()
        .expect("connection failure must propagate");

        assert_command_source::<sqlx::Error>(&error, support::INIT_FIRST_CONTEXT);
        assert!(
            error.chain().any(|source| matches!(
                source.downcast_ref::<sqlx::Error>(),
                Some(sqlx::Error::PoolTimedOut)
            )),
            "representative PostgreSQL connection failure must remain typed: {error:#}"
        );
        assert_eq!(
            operations
                .init_calls
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "PostgreSQL connection failures must not trigger auto-init"
        );
    }

    #[tokio::test]
    async fn open_server_database_drains_pending_work_and_carries_pool_observer() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("open db");
        let storage::DbConnectOptions::Sqlite(options) = &storage.db else {
            unreachable!("fixture uses SQLite")
        };
        let pool = sqlx::SqlitePool::connect_with(options.clone())
            .await
            .unwrap();
        sqlx::query("INSERT INTO pending_code_migrations (operation) VALUES ('backfill_post_media_references')")
            .execute(&pool)
            .await
            .unwrap();

        let database = open_server_database(&storage, &StorageRuntimeConfig::default(), false)
            .await
            .expect("open server database");
        let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_code_migrations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(pending, 0, "server drains pending work before serving");
        let snapshot = database.pool_observer.snapshot();

        assert!(snapshot.max >= 1);
        assert!(snapshot.used <= snapshot.max);
        assert!(snapshot.idle <= snapshot.max);
    }

    #[tokio::test]
    async fn background_workers_roll_back_maintenance_when_backup_config_load_fails() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        let factory = storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("open db");
        let mut site_config = storage::MockSiteConfigStorage::new();
        site_config.expect_get_backup_config().return_once(|| {
            Err(sqlx::Error::Io(io::Error::other(
                "injected backup configuration read failure",
            )))
        });

        let error = BackgroundWorkers::start(
            background_worker_setup(
                &storage,
                Arc::new(site_config),
                Duration::from_secs(1),
                idle_job_runner(&factory),
                Duration::from_secs(1),
            )
            .await,
        )
        .await
        .err()
        .expect("a backup configuration read failure must stop worker startup");

        assert!(
            error
                .to_string()
                .contains("injected backup configuration read failure"),
            "startup error must retain the backup configuration failure: {error:#}"
        );
        assert!(
            error
                .chain()
                .any(|source| source.downcast_ref::<sqlx::Error>().is_some()),
            "the backup configuration source remains downcastable: {error:#}"
        );
    }

    #[rstest]
    #[case::feed(
        Duration::ZERO,
        Duration::from_secs(1),
        "feed worker interval must be non-zero"
    )]
    #[case::job_queue(
        Duration::from_secs(1),
        Duration::ZERO,
        "job runner interval must be non-zero"
    )]
    #[tokio::test]
    async fn background_workers_roll_back_the_others_when_one_fails_to_start(
        #[case] feed_interval: Duration,
        #[case] job_runner_interval: Duration,
        #[case] message: &str,
    ) {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        let destination = temp.path().join("backups");
        initialize_with_backup_destination(&storage, &destination).await;
        let factory =
            storage::open_existing_database(&storage.db, &StorageRuntimeConfig::default())
                .await
                .expect("open db");

        let error = BackgroundWorkers::start(
            background_worker_setup(
                &storage,
                factory.site_config(),
                feed_interval,
                idle_job_runner(&factory),
                job_runner_interval,
            )
            .await,
        )
        .await
        .err()
        .expect("a zero interval must stop worker startup");

        assert_eq!(error.to_string(), message);
    }

    pub(super) async fn invitation_job(
        factory: &storage::StorageFactory,
    ) -> storage::job_queue::NewJob {
        let expires_at: UtcInstant = "2099-01-02T03:04:05Z".parse().expect("instant");
        let invites = factory.invites();
        let code = run_confirmed(&factory.write_scope(), "invite", move |transaction| {
            Box::pin(async move { invites.create_invite(transaction, expires_at).await })
        })
        .await;
        storage::mail_jobs::InvitationMail {
            code,
            recipient: "invitee@example.com".parse().expect("email"),
            ttl: common::invite::InviteTtlHours::default(),
        }
        .new_job_expiring(expires_at)
        .expect("job")
    }

    pub(super) async fn seed_verified_user(
        factory: &storage::StorageFactory,
        address: &str,
    ) -> storage::test_support::SeededUser {
        storage::test_support::SeedUser::new()
            .email(address, storage::EmailVerified::VERIFIED)
            .seed(factory.users(), factory.write_scope())
            .await
    }

    #[tokio::test]
    async fn background_workers_shutdown_all_configured_workers() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        let factory = storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("open db");
        let site_config = factory.site_config();
        let write_scope = factory.write_scope();
        let destination = temp.path().join("backups");
        let destination_for_config = destination.clone();
        let config_for_update = Arc::clone(&site_config);
        confirmed(
            write_scope
                .run(move |transaction| {
                    Box::pin(async move {
                        config_for_update
                            .set(
                                transaction,
                                SiteConfigKey::BackupDestinationPath,
                                destination_for_config.to_str().expect("utf-8 path"),
                            )
                            .await
                    })
                })
                .await
                .expect("configure backup destination"),
        );
        let telemetry = test_telemetry(None);
        let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind addr"));
        let prepared = prepare_server(&storage, &bind, false, &telemetry, false, None)
            .await
            .expect("prepare server");

        assert!(
            prepared.workers.backup.is_some(),
            "configured backup must start"
        );
        shutdown_prepared_server(prepared).await;
    }

    #[tokio::test]
    async fn invalid_refresh_checkpoint_prevents_server_startup() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("open db");
        let DbConnectOptions::Sqlite(options) = &storage.db else {
            unreachable!("SQLite test storage")
        };
        let pool = sqlx::SqlitePool::connect_with(options.clone())
            .await
            .expect("connect to seeded db");
        sqlx::query("UPDATE post_projection_refresh_progress SET version = 99 WHERE id = 1")
            .execute(&pool)
            .await
            .expect("invalid checkpoint fixture");
        let telemetry = test_telemetry(None);
        let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind addr"));
        let error = prepare_server(&storage, &bind, false, &telemetry, false, None)
            .await
            .err()
            .expect("unsupported refresh version must abort startup");
        assert!(
            error
                .to_string()
                .contains("current Post projection refresh failed"),
            "{error}"
        );
        let (version, cursor, complete): (i32, i64, bool) = sqlx::query_as(
            "SELECT version, cursor_post_id, completed FROM post_projection_refresh_progress WHERE id = 1",
        )
        .fetch_one(&pool)
        .await
        .expect("unchanged checkpoint");
        assert_eq!((version, cursor, complete), (99, 0, false));
    }

    #[tokio::test]
    async fn prepare_server_refreshes_existing_post_projection_before_serving() {
        use common::test_support::parse_post_body;
        use storage::test_support::{SeedRawPost, SeedUser};

        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        let factory = storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("open db");
        let owner = SeedUser::new()
            .seed(factory.users(), factory.write_scope())
            .await
            .user_id;
        let post = SeedRawPost::new(owner)
            .body(parse_post_body("```rust\nfn main() {}\n```"))
            .seed(factory.posts(), factory.write_scope())
            .await;
        let DbConnectOptions::Sqlite(options) = &storage.db else {
            unreachable!("SQLite test storage")
        };
        let pool = sqlx::SqlitePool::connect_with(options.clone())
            .await
            .expect("connect to seeded db");
        sqlx::query(
            "UPDATE posts SET rendered_html = '<p>old presentation</p>' WHERE post_id = $1",
        )
        .bind(i64::from(post.post_id))
        .execute(&pool)
        .await
        .expect("stale Post fixture");
        let telemetry = test_telemetry(None);
        let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind addr"));
        let prepared = prepare_server(&storage, &bind, false, &telemetry, false, None)
            .await
            .expect("startup refresh");
        let rendered: String =
            sqlx::query_scalar("SELECT rendered_html FROM posts WHERE post_id = $1")
                .bind(i64::from(post.post_id))
                .fetch_one(&pool)
                .await
                .expect("read refreshed Post");
        let completed: bool = sqlx::query_scalar(
            "SELECT completed FROM post_projection_refresh_progress WHERE id = 1",
        )
        .fetch_one(&pool)
        .await
        .expect("read checkpoint");
        assert!(rendered.contains("j-syn-"), "{rendered}");
        assert!(completed);
        shutdown_prepared_server(prepared).await;
    }

    #[tokio::test]
    async fn prepare_server_auto_initializes_in_dev_mode() {
        // A fresh storage dir with no database: `open_existing_database` fails,
        // and because `prod == false`, `prepare_server` takes the dev auto-init
        // branch (warn + `cmd_init` + reopen) instead of erroring. Binding to
        // port 0 avoids a fixed-port clash; we never enter the serve loop.
        let temp = TempDir::new().expect("temp dir");
        let db_path = temp.path().join("jaunder.db");
        let storage = sqlite_storage_args(&temp);
        assert!(
            !db_path.exists(),
            "database must not exist before prepare_server"
        );

        let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind addr"));
        let telemetry = test_telemetry(None);
        let prepared = prepare_server(&storage, &bind, false, &telemetry, false, None)
            .await
            .expect("dev-mode prepare_server must auto-initialize");

        assert!(db_path.exists(), "auto-init must have created the database");
        shutdown_prepared_server(prepared).await;
    }

    #[tokio::test]
    async fn prepare_server_registers_saturation_sampler_when_otel_endpoint_is_set() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("open db");
        let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind addr"));

        let telemetry = test_telemetry(Some("http://127.0.0.1:4318"));
        let prepared = prepare_server(&storage, &bind, false, &telemetry, false, None)
            .await
            .expect("prepare server");

        assert!(prepared.saturation_metrics.is_some());
        shutdown_prepared_server(prepared).await;
    }

    #[tokio::test]
    async fn prepare_server_does_not_start_saturation_sampler_without_otel_endpoint() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("open db");
        let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind addr"));

        let telemetry = test_telemetry(None);
        let prepared = prepare_server(&storage, &bind, false, &telemetry, false, None)
            .await
            .expect("prepare server");

        assert!(prepared.saturation_metrics.is_none());
        shutdown_prepared_server(prepared).await;
    }

    #[tokio::test]
    async fn prepare_server_cleans_temporary_uploads_before_returning_ready() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("open db");
        let tmp_dir = temp.path().join("media").join("tmp");
        fs::create_dir_all(tmp_dir.join("interrupted").join("upload"))
            .expect("create stale temporary directory");
        fs::write(
            tmp_dir.join("interrupted").join("upload").join("bytes"),
            b"stale",
        )
        .expect("write stale temporary upload");

        let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind addr"));
        let runtime_path = temp.path().join("runtime.json");
        let telemetry = test_telemetry(None);
        let prepared = prepare_server(&storage, &bind, false, &telemetry, false, None)
            .await
            .expect("prepare server after temporary cleanup");

        assert!(
            fs::read_dir(&tmp_dir)
                .expect("read cleaned temporary directory")
                .next()
                .is_none(),
            "uploads may be accepted only after stale temporary artifacts are removed"
        );
        let runtime: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&runtime_path).expect("runtime file"))
                .expect("valid runtime file");
        let ServeListener::Tcp(listener) = &prepared.listener else {
            unreachable!("a TCP bind yields a TCP listener")
        };
        let addr = listener.local_addr().expect("bound listener address");
        assert_eq!(runtime["pid"], std::process::id());
        assert!(runtime["start_time"].as_u64().is_some());
        assert_eq!(runtime["port"], addr.port());
        shutdown_prepared_server(prepared).await;
        assert!(
            !runtime_path.exists(),
            "dropping the server removes its canonical runtime file"
        );
    }

    #[tokio::test]
    async fn prepare_server_surfaces_temporary_cleanup_failure_as_fatal() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("open db");
        let tmp_dir = temp.path().join("media").join("tmp");
        fs::create_dir_all(tmp_dir.parent().expect("temporary parent"))
            .expect("create media directory");
        fs::write(&tmp_dir, b"not a directory").expect("block temporary cleanup");

        let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind addr"));
        let telemetry = test_telemetry(None);
        let error = prepare_server(&storage, &bind, false, &telemetry, false, None)
            .await
            .err()
            .expect("temporary cleanup failure must stop startup");

        assert_eq!(
            error.to_string(),
            "failed to prepare media temporary upload directory"
        );
        assert!(
            error.chain().any(|source| source
                .downcast_ref::<MediaTemporaryDirectoryError>()
                .is_some()),
            "fatal startup error must retain the typed cleanup source: {error:#}"
        );
    }

    #[tokio::test]
    async fn prepare_server_refuses_canonical_live_runtime_identity_before_cleanup() {
        let temp = TempDir::new().expect("temp dir");
        let db_path = temp.path().join("jaunder.db");
        let storage = sqlite_storage_args(&temp);
        let tmp_dir = temp.path().join("media").join("tmp");
        fs::create_dir_all(&tmp_dir).expect("create temporary directory");
        let stale_upload = tmp_dir.join("stale-upload");
        fs::write(&stale_upload, b"stale").expect("write stale upload");
        let runtime_path = temp.path().join("runtime.json");
        let start_time =
            runtime_file::current_process_start_time().expect("current process start time");
        let live_identity = serde_json::json!({
            "ip": "127.0.0.1",
            "port": 1,
            "pid": std::process::id(),
            "start_time": start_time,
        })
        .to_string();
        fs::write(&runtime_path, &live_identity).expect("write live canonical runtime file");

        let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind addr"));
        let telemetry = test_telemetry(None);
        let error = prepare_server(&storage, &bind, false, &telemetry, false, None)
            .await
            .err()
            .expect("a live canonical runtime identity must refuse startup");

        assert!(
            error
                .to_string()
                .contains("another jaunder instance is already running"),
            "refusal must identify the live canonical owner: {error:#}"
        );
        assert!(
            !db_path.exists(),
            "must refuse before creating the database"
        );
        assert!(
            stale_upload.exists(),
            "a canonical live-identity refusal must occur before temporary cleanup"
        );
        assert_eq!(
            fs::read_to_string(&runtime_path).expect("read live canonical runtime file"),
            live_identity,
            "the live canonical identity must not be overwritten"
        );
    }

    #[tokio::test]
    async fn prepare_server_propagates_reservation_failure_before_cleanup() {
        let temp = TempDir::new().expect("temp dir");
        let db_path = temp.path().join("jaunder.db");
        let storage = sqlite_storage_args(&temp);
        let tmp_dir = temp.path().join("media").join("tmp");
        fs::create_dir_all(&tmp_dir).expect("create temporary directory");
        let stale_upload = tmp_dir.join("stale-upload");
        fs::write(&stale_upload, b"stale").expect("write stale upload");
        let runtime_path = temp.path().join("runtime.json");
        fs::create_dir(&runtime_path).expect("block canonical runtime reservation");

        let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind addr"));
        let telemetry = test_telemetry(None);
        let error = prepare_server(&storage, &bind, false, &telemetry, false, None)
            .await
            .err()
            .expect("a canonical reservation failure must stop startup");

        assert!(
            error
                .to_string()
                .contains("cannot publish live runtime reservation"),
            "reservation failure must propagate with its publication context: {error:#}"
        );
        assert!(
            error
                .chain()
                .any(|source| source.downcast_ref::<std::io::Error>().is_some()),
            "reservation failure must retain its I/O source: {error:#}"
        );
        assert!(!db_path.exists(), "must fail before creating the database");
        assert!(
            stale_upload.exists(),
            "a reservation failure must occur before temporary cleanup"
        );
        assert!(
            runtime_path.is_dir(),
            "the blocking canonical runtime path must not be replaced"
        );
    }

    #[tokio::test]
    async fn prepare_server_refuses_on_live_lock_before_cleanup() {
        // Holding the OS-backed guard must refuse the contender before it can
        // delete temporary uploads or create the dev-mode database.
        let temp = TempDir::new().expect("temp dir");
        let db_path = temp.path().join("jaunder.db");
        let storage = sqlite_storage_args(&temp);
        let tmp_dir = temp.path().join("media").join("tmp");
        fs::create_dir_all(&tmp_dir).expect("create temporary directory");
        let stale_upload = tmp_dir.join("stale-upload");
        fs::write(&stale_upload, b"stale").expect("write stale upload");
        let _lock = StartupLockGuard::acquire(temp.path()).expect("hold startup lock");
        let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind addr"));
        let telemetry = test_telemetry(None);
        let err = prepare_server(&storage, &bind, false, &telemetry, false, None)
            .await
            .err();
        assert!(
            err.is_some_and(|e| e.to_string().contains("exclusive startup lock")),
            "prepare_server must refuse when a live process holds the OS lock"
        );
        assert!(
            !db_path.exists(),
            "must refuse before creating the database"
        );
        assert!(
            stale_upload.exists(),
            "a live-instance refusal must occur before temporary cleanup"
        );
    }

    #[test]
    fn successful_worker_shutdown_preserves_serve_result() {
        let mut primary = Ok(());

        merge_worker_shutdown(&mut primary, Ok(()), "server.test.shutdown");

        assert!(primary.is_ok());
    }

    #[test]
    fn worker_shutdown_error_becomes_primary_after_successful_serve() {
        let mut primary = Ok(());
        merge_worker_shutdown(
            &mut primary,
            Err(anyhow::anyhow!("shutdown failed")),
            "server.test.shutdown",
        );
        assert!(
            primary
                .expect_err("shutdown failure must be returned")
                .to_string()
                .contains("server.test.shutdown")
        );
    }

    #[test]
    fn worker_shutdown_error_preserves_existing_serve_failure() {
        let mut primary = Err(anyhow::anyhow!("serve failed"));
        merge_worker_shutdown(
            &mut primary,
            Err(anyhow::anyhow!("shutdown failed")),
            "server.test.shutdown",
        );
        assert_eq!(
            primary
                .expect_err("serve failure must remain primary")
                .to_string(),
            "serve failed"
        );
    }

    #[test]
    fn first_sigint_starts_graceful_drain() {
        assert_eq!(
            shutdown_transition(ShutdownState::AwaitingSignal, ShutdownSignal::Sigint),
            ShutdownTransition::BeginGracefulDrain
        );
    }

    #[test]
    fn first_sigterm_starts_graceful_drain() {
        assert_eq!(
            shutdown_transition(ShutdownState::AwaitingSignal, ShutdownSignal::Sigterm),
            ShutdownTransition::BeginGracefulDrain
        );
    }

    #[test]
    fn repeated_sigterm_continues_graceful_drain() {
        assert_eq!(
            shutdown_transition(ShutdownState::Draining, ShutdownSignal::Sigterm),
            ShutdownTransition::ContinueGracefulDrain
        );
    }

    #[test]
    fn later_sigint_forces_exit_and_removes_runtime_identity() {
        assert_eq!(
            shutdown_transition(ShutdownState::Draining, ShutdownSignal::Sigint),
            ShutdownTransition::ForceExitAndRemoveRuntimeIdentity
        );
    }

    /// Serves a route that reports the request's Transport Peer and resolved
    /// address on `bind`, sends one forwarded request through `client`, and
    /// returns the route's report.
    async fn live_request_address(
        bind: BindAddress,
        trusted: &[crate::trusted_proxy::TrustedProxy],
        client: reqwest::Client,
    ) -> String {
        async fn context(request: axum::extract::Request) -> String {
            let peer = request
                .extensions()
                .get::<axum::extract::ConnectInfo<crate::trusted_proxy::TransportPeer>>()
                .map(|axum::extract::ConnectInfo(peer)| *peer);
            let address = request
                .extensions()
                .get::<crate::trusted_proxy::RequestAddress>()
                .copied();
            format!("{peer:?} {address:?}")
        }

        let bound = listener::bind(&bind).await.expect("bind listener");
        let trusted_proxies =
            crate::trusted_proxy::TrustedProxyConfig::new(trusted.iter().copied())
                .expect("trusted proxy configuration");
        let instance_id = "123e4567-e89b-12d3-a456-426614174000"
            .parse()
            .expect("instance ID");
        let router = crate::create_router_with_trusted_proxies(
            axum::Router::new().route("/", axum::routing::get(context)),
            &instance_id,
            false,
            false,
            trusted_proxies,
        );
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(bound.listener.serve(router, async move {
            let _ = shutdown_rx.await;
        }));

        let host = match &bound.address {
            BindAddress::Tcp(address) => address.to_string(),
            BindAddress::Unix(_) => "localhost".to_owned(),
        };
        let response = client
            .get(format!("http://{host}/"))
            .header("x-forwarded-for", "203.0.113.10")
            .send()
            .await
            .expect("request live server");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let report = response.text().await.expect("context response");
        shutdown_tx
            .send(())
            .expect("server must still wait for shutdown");
        server
            .await
            .expect("server task")
            .expect("graceful server completion");
        report
    }

    fn loopback_trust() -> crate::trusted_proxy::TrustedProxy {
        crate::trusted_proxy::TrustedProxy::Network("127.0.0.1".parse().expect("loopback CIDR"))
    }

    #[tokio::test]
    async fn live_tcp_server_preserves_connect_info_for_trusted_proxy_context() {
        let report = live_request_address(
            BindAddress::Tcp("127.0.0.1:0".parse().expect("loopback")),
            &[loopback_trust()],
            reqwest::Client::new(),
        )
        .await;
        assert!(report.starts_with("Some(Tcp(127.0.0.1:"), "{report}");
        assert!(
            report.contains("effective_client_ip: Some(203.0.113.10), outcome: Forwarded"),
            "{report}"
        );
    }

    /// A socket path under a short directory: session temp paths can exceed
    /// `sun_path`.
    fn short_socket_dir() -> TempDir {
        tempfile::Builder::new()
            .prefix("jd")
            .tempdir_in("/tmp")
            .expect("short socket directory")
    }

    fn unix_client(path: &Path) -> reqwest::Client {
        reqwest::Client::builder()
            .unix_socket(path)
            .build()
            .expect("Unix socket client")
    }

    #[tokio::test]
    async fn live_unix_server_ignores_forwarding_until_unix_peers_are_trusted() {
        let dir = short_socket_dir();
        let path = dir.path().join("j.sock");

        let untrusted = live_request_address(
            BindAddress::Unix(path.clone()),
            &[loopback_trust()],
            unix_client(&path),
        )
        .await;
        assert_eq!(
            untrusted,
            "Some(Unix) Some(RequestAddress { transport_peer: Some(Unix), \
             effective_client_ip: None, outcome: Socket })"
        );

        let trusted = live_request_address(
            BindAddress::Unix(path.clone()),
            &[crate::trusted_proxy::TrustedProxy::UnixPeers],
            unix_client(&path),
        )
        .await;
        assert_eq!(
            trusted,
            "Some(Unix) Some(RequestAddress { transport_peer: Some(Unix), \
             effective_client_ip: Some(203.0.113.10), outcome: Forwarded })"
        );
    }

    // The shutdown tests below raise a REAL signal to their own process. This is
    // safe only under `cargo nextest` (one process per test): installation is
    // synchronous, so the signal is delivered to this command's handler rather
    // than its default disposition. Bare `cargo test` shares one process, so
    // signal tests could observe each other's signals.
    #[cfg(unix)]
    async fn assert_signal_removes_runtime_file(signal: nix::sys::signal::Signal) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("runtime.json");
        let bound = listener::bind(&BindAddress::Tcp("127.0.0.1:0".parse().unwrap()))
            .await
            .unwrap();
        let guard = StartupLockGuard::acquire(dir.path())
            .expect("startup lock")
            .reserve(&bound.address, 0)
            .expect("runtime reservation");
        assert!(path.exists(), "guard wrote the runtime file");

        // Installs the SIGINT/SIGTERM handlers synchronously, so the raise below
        // cannot beat handler installation.
        let (shutdown_rx, supervisor) = ShutdownSupervisor::install(guard.path().to_path_buf())
            .expect("install shutdown supervisor");
        let handle = tokio::spawn(bound.listener.serve(axum::Router::new(), async move {
            let _ = shutdown_rx.await;
        }));

        nix::sys::signal::raise(signal).unwrap();

        handle
            .await
            .unwrap()
            .expect("serve returns Ok on graceful shutdown");
        supervisor.abort_and_join().await;
        assert!(
            path.exists(),
            "serve completion must not release runtime ownership"
        );
        drop(guard);
        assert!(!path.exists(), "runtime.json removed after {signal:?}");
    }

    /// Runs `cmd_serve` on `storage` and `bind` until it publishes a ready
    /// runtime identity, returning the running command.
    #[cfg(unix)]
    async fn serve_until_ready(
        storage: StorageArgs,
        bind: BindAddress,
    ) -> JoinHandle<anyhow::Result<()>> {
        let runtime_path = runtime_file::canonical_runtime_path(&storage.storage_path);
        let telemetry = test_telemetry(Some("http://127.0.0.1:4317"));
        let mut command = tokio::spawn(async move {
            cmd_serve_with_trusted_proxies(
                &storage,
                &bind,
                false,
                &telemetry,
                false,
                None,
                crate::trusted_proxy::TrustedProxyConfig::default(),
            )
            .await
        });

        wait_for_ready_or_abort(
            Duration::from_secs(5),
            async {
                loop {
                    let ready = fs::read(&runtime_path).ok().is_some_and(|contents| {
                        runtime_file::decode_runtime_record(&contents)
                            .is_ok_and(|record| record.ready)
                    });
                    if ready {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            },
            &mut command,
        )
        .await;
        command
    }

    /// Runs `cmd_serve` on `storage` until it publishes a ready runtime identity,
    /// sends it SIGTERM, and returns its completed result.
    #[cfg(unix)]
    async fn serve_until_sigterm(storage: StorageArgs) -> anyhow::Result<()> {
        let runtime_path = runtime_file::canonical_runtime_path(&storage.storage_path);
        let command = serve_until_ready(
            storage,
            BindAddress::Tcp("127.0.0.1:0".parse().expect("bind address")),
        )
        .await;
        stop_with_sigterm(command, &runtime_path).await
    }

    /// Sends SIGTERM to a ready `cmd_serve` and returns its completed result.
    #[cfg(unix)]
    async fn stop_with_sigterm(
        command: JoinHandle<anyhow::Result<()>>,
        runtime_path: &Path,
    ) -> anyhow::Result<()> {
        nix::sys::signal::raise(nix::sys::signal::Signal::SIGTERM).expect("send SIGTERM");

        // On timeout the panic drops the test runtime, which cancels the task.
        let result = tokio::time::timeout(Duration::from_secs(30), command)
            .await
            .expect("cmd_serve must complete after SIGTERM");
        assert!(
            !runtime_path.exists(),
            "completed cmd_serve must remove its runtime identity"
        );
        result.expect("cmd_serve task must not panic")
    }

    /// Initializes the test database and saves `destination` as the backup
    /// destination.
    async fn initialize_with_backup_destination(storage: &StorageArgs, destination: &Path) {
        let factory = storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("initialize test database");
        let site_config = factory.site_config();
        let destination = destination.to_str().expect("utf-8 path").to_owned();
        confirmed(
            factory
                .write_scope()
                .run(move |transaction| {
                    Box::pin(async move {
                        site_config
                            .set(
                                transaction,
                                SiteConfigKey::BackupDestinationPath,
                                &destination,
                            )
                            .await
                    })
                })
                .await
                .expect("save backup destination"),
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cmd_serve_handles_sigterm_immediately_after_ready_publication() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("initialize test database");

        serve_until_sigterm(storage)
            .await
            .expect("cmd_serve must gracefully shut down");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cmd_serve_serves_on_a_unix_socket_and_removes_it_on_graceful_stop() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        storage::open_database(&storage.db, &StorageRuntimeConfig::default())
            .await
            .expect("initialize test database");
        let socket_dir = short_socket_dir();
        let socket = socket_dir.path().join("j.sock");
        let runtime_path = runtime_file::canonical_runtime_path(&storage.storage_path);

        let command = serve_until_ready(storage, BindAddress::Unix(socket.clone())).await;
        let runtime: serde_json::Value =
            serde_json::from_slice(&fs::read(&runtime_path).expect("runtime identity"))
                .expect("runtime JSON");
        assert_eq!(runtime["socket"], socket.to_str().expect("UTF-8 socket"));
        let response = unix_client(&socket)
            .get("http://localhost/")
            .send()
            .await
            .expect("request over the Unix socket");
        assert_eq!(response.status(), reqwest::StatusCode::OK);

        stop_with_sigterm(command, &runtime_path)
            .await
            .expect("cmd_serve must gracefully shut down");
        assert!(
            fs::symlink_metadata(&socket).is_err(),
            "graceful stop removes the socket it bound"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn graceful_stop_with_saved_destination_takes_one_final_backup() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        let destination = temp.path().join("backups");
        initialize_with_backup_destination(&storage, &destination).await;

        serve_until_sigterm(storage)
            .await
            .expect("cmd_serve must gracefully shut down");

        let backups: Vec<PathBuf> = fs::read_dir(&destination)
            .expect("shutdown backup destination")
            .map(|entry| entry.expect("entry").path())
            .collect();
        assert_eq!(backups.len(), 1, "backups: {backups:?}");
        assert!(backups[0].join("manifest.json").is_file());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn graceful_stop_completes_when_the_final_backup_fails() {
        let temp = TempDir::new().expect("temp dir");
        let storage = sqlite_storage_args(&temp);
        let blocker = temp.path().join("blocker");
        fs::write(&blocker, "x").expect("write blocker");
        initialize_with_backup_destination(&storage, &blocker.join("backups")).await;

        serve_until_sigterm(storage)
            .await
            .expect("a failed final backup must not fail the stop");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sigterm_drains_and_removes_runtime_file() {
        assert_signal_removes_runtime_file(nix::sys::signal::Signal::SIGTERM).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sigint_drains_and_removes_runtime_file() {
        assert_signal_removes_runtime_file(nix::sys::signal::Signal::SIGINT).await;
    }

    #[tokio::test]
    async fn abort_and_join_cancels_the_task() {
        let mut task = tokio::spawn(std::future::pending::<()>());

        let error = abort_and_join(&mut task)
            .await
            .expect_err("aborted task must report cancellation");

        assert!(error.is_cancelled());
    }
    #[cfg(unix)]
    #[test]
    fn continued_shutdown_signal_can_be_logged_directly() {
        ShutdownSupervisor::log_continued_shutdown_signal();
    }

    #[cfg(unix)]
    #[test]
    fn removing_runtime_identity_is_directly_testable() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("runtime.json");
        fs::write(&path, "identity").expect("runtime identity");

        ShutdownSupervisor::remove_runtime_identity(&path);

        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn forced_shutdown_signal_can_be_logged_directly() {
        ShutdownSupervisor::log_forced_shutdown_signal();
    }
    #[tokio::test]
    async fn ready_publication_timeout_aborts_then_panics() {
        let mut command = tokio::spawn(std::future::pending::<()>());
        let timeout = tokio::spawn(async move {
            wait_for_ready_or_abort(Duration::ZERO, std::future::pending::<()>(), &mut command)
                .await;
        });

        let error = timeout.await.expect_err("timeout helper must panic");

        assert!(error.is_panic());
    }
    #[cfg(unix)]
    #[test]
    fn shutdown_dispatch_handles_continue_and_force_without_exiting() {
        let (_sender, _receiver) = tokio::sync::oneshot::channel::<()>();
        let mut graceful = None;
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("runtime.json");
        fs::write(&path, "identity").expect("runtime identity");

        assert!(!ShutdownSupervisor::dispatch_shutdown_transition(
            ShutdownTransition::ContinueGracefulDrain,
            "SIGTERM",
            &mut graceful,
            &path,
        ));
        assert!(ShutdownSupervisor::dispatch_shutdown_transition(
            ShutdownTransition::ForceExitAndRemoveRuntimeIdentity,
            "SIGINT",
            &mut graceful,
            &path,
        ));
        assert!(!path.exists());
    }
}
