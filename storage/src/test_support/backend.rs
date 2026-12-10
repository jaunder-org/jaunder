//! Both-backend test environment provisioning, rstest templates, and test-held
//! pool/transaction primitives. Postgres clone URL lifecycle lives in [`super::postgres`];
//! this leaf selects and wires that lifecycle into a uniform harness surface.
use super::job_queue::WholeJobQueue;
use super::postgres::{PG_URL_FILE, PostgresDbGuard, PostgresTestConfig, template_postgres_url};
use crate::job_queue::{DeadLetterQueue, JobQueue, RunnerQueue};
#[cfg(test)]
use crate::posts::media::PersistedMediaSubjectKind;
use crate::posts::media::media_advisory_lock_key;
use crate::posts::tags::{INSERT_POST_TAG, UPSERT_TAG_RETURNING_ID};
use crate::sql::QueryStorageExt;
use crate::{
    AudienceStorage, DbConnectOptions, EmailVerificationStorage, FeedCacheStorage, InviteStorage,
    MediaStorage, PasskeyStorage, PasswordResetStorage, PostStorage, PublisherStorage,
    SessionStorage, SiteConfigStorage, StorageFactory, StorageRuntimeConfig, SubscriptionStorage,
    TaggingError, ThemeStorage, UserConfigStorage, UserStorage, WriteScope, WriteScopeError,
};

use common::MutationOutcome;
use common::backup::BackupConfig;
use common::ids::{AudienceId, ChannelId, PostId, RevisionId, SubscriptionId, TagId, UserId};
use common::media::{
    ContentHash, Filename, MaxFileSize, MediaRef, MediaReferenceForm, MediaReferenceKind,
    MediaSource, UserQuota,
};
use common::registration::RegistrationPolicy;
use common::tag::TagLabel;
use common::tagged_url::BaseUrl;
use sqlx::error::DatabaseError;
use sqlx::pool::PoolConnection;
use sqlx::{PgPool, Postgres, Sqlite, SqlitePool, Transaction};
use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::Arc;
use tempfile::TempDir;

/// Returns the pinned valid Passkey adapter fixture shared by storage, server, and web tests.
///
/// # Panics
///
/// Panics if the pinned adapter fixture no longer deserializes.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn passkey_credential_fixture() -> host::passkey::Credential {
    crate::passkeys::credential_fixture_for_test().expect("pinned passkey fixture decodes")
}
#[cfg(test)]
/// Physical post-revision row exposed only to storage tests that assert archival state.
pub(crate) struct RawPostRevision {
    pub(crate) revision_id: RevisionId,
    pub(crate) post_id: PostId,
    pub(crate) user_id: UserId,
    pub(crate) title: Option<common::post_title::PostTitle>,
    pub(crate) rendered_title: Option<common::render::RenderedPostTitle>,
    pub(crate) slug: common::slug::Slug,
    pub(crate) body: common::post_body::PostBody,
    pub(crate) format: common::render::PostFormat,
    pub(crate) rendered_html: crate::posts::models::RenderedHtml,
    pub(crate) summary: Option<common::post_summary::PostSummary>,
    pub(crate) created_at: common::time::UtcInstant,
    pub(crate) updated_at: common::time::UtcInstant,
    pub(crate) published_at: Option<common::time::UtcInstant>,
    pub(crate) deleted_at: Option<common::time::UtcInstant>,
    pub(crate) captured_at: common::time::UtcInstant,
}

/// Database-provided physical identity retained only by the no-write regression.
#[cfg(test)]
#[derive(Debug, macros::SqlxBridge)]
struct PhysicalPostTagRowId(String);

#[cfg(test)]
impl PhysicalPostTagRowId {
    fn into_inner(self) -> String {
        self.0
    }
}

// This crate only defines the templates, so it needs just the `template`
// attribute. `#[export]` is consumed by `#[template]` (no import needed), and the
// `rstest`/`case` attributes the expansion emits are resolved at the *apply* site
// in consumer crates, not here.
use rstest_reuse::template;

#[cfg(any(test, feature = "test-utils"))]
/// Creates the mock write scope used by downstream storage-trait unit tests.
///
/// The scope is minted here at the storage test composition root so test callers
/// cannot choose a backend or construct its transaction capability.
#[must_use]
pub fn mock_write_scope() -> WriteScope {
    WriteScope::mock()
}

/// Creates a mock scope that reports an injected lost commit acknowledgement.
///
/// This is confined to the test composition root: downstream tests can exercise
/// the indeterminate outcome without constructing a backend scope themselves.
#[cfg(any(test, feature = "test-utils"))]
#[must_use]
pub fn mock_write_scope_with_commit_acknowledgement_loss() -> WriteScope {
    WriteScope::mock().with_commit_acknowledgement_loss_after_commit_for_test()
}

/// Clones a real test backend scope while injecting a lost commit acknowledgement.
///
/// This preserves the backend transaction so HTTP integration tests can observe durable writes
/// whose acknowledgement was lost.
#[cfg(any(test, feature = "test-utils"))]
#[must_use]
pub fn write_scope_with_commit_acknowledgement_loss(scope: &WriteScope) -> WriteScope {
    scope.with_commit_acknowledgement_loss_after_commit_for_test()
}

/// Mints a SQLite-backed write scope for a test fixture that owns its pool.
#[must_use]
pub fn sqlite_write_scope(pool: SqlitePool) -> WriteScope {
    WriteScope::sqlite(pool)
}

/// Persists a site-config fixture through a confirmed caller-owned write scope.
///
/// # Errors
///
/// Returns an error when the storage operation fails.
pub async fn set_site_config(
    site_config: Arc<dyn SiteConfigStorage>,
    write_scope: WriteScope,
    key: host::config_key::SiteConfigKey,
    value: &str,
) -> anyhow::Result<()> {
    let value = value.to_owned();
    confirmed(
        write_scope
            .run(move |transaction| {
                Box::pin(async move { site_config.set(transaction, key, &value).await })
            })
            .await?,
    );
    Ok(())
}

/// Runs a successful fixture write and returns its confirmed value.
///
/// Keep result/outcome assertions on `WriteScope::run` directly instead.
///
/// # Panics
///
/// Panics with `action` and the error if the write fails, or if commit
/// acknowledgement is indeterminate.
pub async fn run_confirmed<T, E: std::fmt::Debug>(
    write_scope: &WriteScope,
    action: &str,
    callback: impl for<'scope> FnOnce(
        &'scope mut crate::WriteTransaction,
    ) -> futures_util::future::BoxFuture<'scope, Result<T, E>>,
) -> T {
    let outcome = write_scope
        .run(callback)
        .await
        .unwrap_or_else(|error| panic!("{action} failed: {error:?}"));
    confirmed_for(outcome, action)
}

/// Extracts a mutation value, requiring that commit acknowledgement is confirmed.
///
/// # Panics
///
/// Panics when commit acknowledgement is indeterminate.
pub fn confirmed<T>(outcome: MutationOutcome<T>) -> T {
    confirmed_for(outcome, "fixture mutation")
}

/// Extracts a mutation value, requiring a confirmed commit for `action`.
///
/// # Panics
///
/// Panics when commit acknowledgement is indeterminate.
pub fn confirmed_for<T>(outcome: MutationOutcome<T>, action: &str) -> T {
    match outcome {
        MutationOutcome::Confirmed(value) => value,
        MutationOutcome::CommitIndeterminate(_) => panic!("{action} requires a confirmed commit"),
    }
}

/// The storage backend a test runs against. Backend-parametrized tests take a
/// `#[case] backend: Backend` and call [`Backend::setup`].
#[derive(Copy, Clone)]
pub enum Backend {
    Sqlite,
    Postgres,
}
/// A backend-tagged handle to the connection pool behind a [`TestEnv`].
///
/// The pool isn't otherwise exposed through a storage handle, so tests hold this
/// to inject a storage fault by [`close`](CloseablePool::close)-ing it (the next
/// query through any minted handle then errors) or to run raw SQL against the
/// per-test database ([`postgres`](CloseablePool::postgres)).
pub enum CloseablePool {
    Sqlite(SqlitePool),
    Postgres(PgPool),
}

/// Runs a block once for whichever concrete pool variant a [`CloseablePool`]
/// holds.
///
/// This keeps both-backend tests from copy-pasting identical raw SQL bodies just
/// to give `sqlx` a concrete `SqlitePool` or `PgPool` at the call site.
#[macro_export]
macro_rules! with_closeable_pool {
    ($pool:expr, $backend_pool:ident, $body:block) => {
        match $pool {
            $crate::test_support::CloseablePool::Sqlite($backend_pool) => $body,
            $crate::test_support::CloseablePool::Postgres($backend_pool) => $body,
        }
    };
}

impl CloseablePool {
    /// Closes the pool. Afterwards the next query through any storage handle
    /// backed by it returns `sqlx::Error::PoolClosed`, which the storage layer
    /// maps to its `Internal` error variant — the backend-agnostic
    /// storage-error-propagation fault. `sqlx::Pool::close` is generic over the
    /// backend, so the behavior is identical on `SQLite` and Postgres.
    pub async fn close(&self) {
        crate::with_closeable_pool!(self, pool, { pool.close().await });
    }

    /// counterpart to [`close`](CloseablePool::close), dispatched internally so
    /// callers stay backend-agnostic. Its `'static` SQL permits only fixed fixture
    /// structure at this boundary; ordinary fixture values use a local typed query
    /// and [`QueryStorageExt::bind_storage`](crate::sql::QueryStorageExt::bind_storage).
    ///
    /// # Errors
    ///
    /// Returns the `sqlx::Error` if the statement fails to execute.
    pub async fn execute(&self, sql: &'static str) -> Result<(), sqlx::Error> {
        crate::with_closeable_pool!(self, pool, {
            sqlx::query(sqlx::AssertSqlSafe(sql)).execute(pool).await?;
        });
        Ok(())
    }

    /// counterpart to [`execute`](CloseablePool::execute), dispatched per backend
    /// so callers stay backend-agnostic. Its `'static` SQL is fixed fixture
    /// structure; a query carrying values belongs at a local typed bind seam.
    /// # Errors
    ///
    /// Returns the `sqlx::Error` if the query fails.
    pub async fn scalar_i64(&self, sql: &'static str) -> Result<i64, sqlx::Error> {
        crate::with_closeable_pool!(self, pool, {
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_one(pool)
                .await
        })
    }

    /// Fetches every row of a five-`TEXT`-column fixed fixture query. Its
    /// `'static` structural SQL is approved at this test-only boundary.
    ///
    /// # Errors
    ///
    /// Returns the `sqlx::Error` if the query fails.
    pub async fn string_quintuples(
        &self,
        sql: &'static str,
    ) -> Result<Vec<(String, String, String, String, String)>, sqlx::Error> {
        crate::with_closeable_pool!(self, pool, {
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .fetch_all(pool)
                .await
        })
    }

    /// Takes the same write lock `set_post_tags` takes and holds it until the
    /// returned guard commits or drops — which [`execute`](CloseablePool::execute)
    /// cannot do, since it returns its connection to the pool as soon as the
    /// statement finishes.
    ///
    /// The lock's granularity differs per backend, deliberately:
    ///
    /// * `SQLite` — `BEGIN IMMEDIATE` takes a **database-wide** write lock, so the
    ///   guard excludes any concurrent writer, not just one on `post_id`.
    /// * Postgres — `SELECT … FOR UPDATE` locks the **post row**, so exclusion is
    ///   per-post.
    ///
    /// Both serialize two writers on the same post, which is the invariant tests
    /// built on this assert. `post_id` is taken on both arms even though only the
    /// Postgres arm needs it: the guard remembers it, so a caller cannot lock one
    /// post and then write to another.
    ///
    /// # Errors
    ///
    /// Returns the `sqlx::Error` if the connection cannot be acquired or the lock
    /// cannot be taken (including when `post_id` does not exist on Postgres).
    pub async fn lock_post_for_write(
        &self,
        post_id: PostId,
    ) -> Result<PostWriteLock<'_>, sqlx::Error> {
        let held = match self {
            CloseablePool::Sqlite(pool) => {
                // IMMEDIATE, mirroring `SqlitePostStorage::set_post_tags`: takes
                // the write lock up front rather than upgrading a shared lock,
                // which `busy_timeout` cannot rescue (ADR-0021). SQLx tracks
                // this custom begin, so drop schedules rollback before pool reuse.
                HeldWrite::Sqlite(pool.begin_with("BEGIN IMMEDIATE").await?)
            }
            CloseablePool::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                // Mirrors `PostgresPostStorage::set_post_tags`.
                sqlx::query_scalar::<_, PostId>(
                    "SELECT post_id FROM posts WHERE post_id = $1 FOR UPDATE",
                )
                .bind_storage(post_id)
                .fetch_one(&mut *tx)
                .await?;
                HeldWrite::Postgres(tx)
            }
        };
        Ok(PostWriteLock { post_id, held })
    }

    /// The Postgres pool, for raw-SQL seed/inspect against the per-test database
    /// (avoids reconnecting a fresh pool via [`recorded_postgres_url`]).
    ///
    /// # Panics
    ///
    /// If called on a `SQLite` environment.
    #[must_use]
    pub fn postgres(&self) -> &PgPool {
        match self {
            CloseablePool::Postgres(pool) => pool,
            CloseablePool::Sqlite(_) => panic!("postgres() on a SQLite CloseablePool"),
        }
    }
    /// Acquires the same transaction-scoped media-reference lock that Post writes,
    /// guarded deletes, and reclamation use.
    ///
    /// `PostgreSQL` takes the target's advisory lock; `SQLite` takes its sole writer lock
    /// up front. The returned guard must be explicitly committed or rolled back.
    ///
    /// # Errors
    ///
    /// Returns an error if acquiring the database connection, beginning the transaction, or
    /// taking its media-reference lock fails.
    pub async fn lock_media_reference_for_write(
        &self,
        media: &MediaRef,
    ) -> Result<MediaReferenceWriteLock<'_>, sqlx::Error> {
        let held = match self {
            CloseablePool::Sqlite(pool) => {
                let mut conn = pool.acquire().await?;
                sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
                HeldMediaReferenceWrite::Sqlite(conn)
            }
            CloseablePool::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                let key = crate::posts::media::media_advisory_lock_key(media);
                sqlx::query("SELECT pg_advisory_xact_lock($1)")
                    .bind_storage(key)
                    .execute(&mut *tx)
                    .await?;
                HeldMediaReferenceWrite::Postgres(tx)
            }
        };
        Ok(MediaReferenceWriteLock { held })
    }

    /// Whether another transaction holds the media-reference lock that
    /// [`lock_media_reference_for_write`](Self::lock_media_reference_for_write)
    /// takes. It asks without waiting.
    ///
    /// # Errors
    ///
    /// Returns an error if acquiring a connection or asking for the lock fails
    /// other than by finding it held.
    pub async fn media_reference_is_locked(&self, media: &MediaRef) -> Result<bool, sqlx::Error> {
        /// `SQLite`'s result code for a database another connection is writing.
        const SQLITE_BUSY: &str = "5";
        match self {
            CloseablePool::Sqlite(pool) => {
                // Detached, so that neither its zero busy timeout nor a transaction
                // it begins returns to the pool: dropping it closes both.
                let mut conn = pool.acquire().await?.detach();
                sqlx::query("PRAGMA busy_timeout = 0")
                    .execute(&mut conn)
                    .await?;
                match sqlx::query("BEGIN IMMEDIATE").execute(&mut conn).await {
                    Err(error)
                        if error
                            .as_database_error()
                            .and_then(DatabaseError::code)
                            .as_deref()
                            == Some(SQLITE_BUSY) =>
                    {
                        Ok(true)
                    }
                    begun => begun.map(|_| false),
                }
            }
            CloseablePool::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                // A row comes back only when the lock was free and is now ours.
                let taken = sqlx::query("SELECT 1 WHERE pg_try_advisory_xact_lock($1)")
                    .bind_storage(media_advisory_lock_key(media))
                    .fetch_optional(&mut *tx)
                    .await?;
                tx.rollback().await?;
                Ok(taken.is_none())
            }
        }
    }
}

/// A test-held media-reference write lock, using the production lock namespace.
pub struct MediaReferenceWriteLock<'a> {
    held: HeldMediaReferenceWrite<'a>,
}

enum HeldMediaReferenceWrite<'a> {
    Sqlite(PoolConnection<Sqlite>),
    Postgres(Transaction<'a, Postgres>),
}

impl MediaReferenceWriteLock<'_> {
    /// Commits the held transaction and releases its media-reference lock.
    ///
    /// # Errors
    ///
    /// Returns an error if committing the held transaction fails.
    pub async fn commit(self) -> Result<(), sqlx::Error> {
        match self.held {
            HeldMediaReferenceWrite::Sqlite(mut conn) => {
                sqlx::query("COMMIT").execute(&mut *conn).await?;
            }
            HeldMediaReferenceWrite::Postgres(tx) => tx.commit().await?,
        }
        Ok(())
    }

    /// Rolls back the held transaction and releases its media-reference lock.
    ///
    /// # Errors
    ///
    /// Returns an error if rolling back the held transaction fails.
    pub async fn rollback(self) -> Result<(), sqlx::Error> {
        match self.held {
            HeldMediaReferenceWrite::Sqlite(mut conn) => {
                sqlx::query("ROLLBACK").execute(&mut *conn).await?;
            }
            HeldMediaReferenceWrite::Postgres(tx) => tx.rollback().await?,
        }
        Ok(())
    }
}

/// A held post write lock, from [`CloseablePool::lock_post_for_write`].
///
/// Both arms own a tracked `SQLx` [`Transaction`]. Dropping an unfinished guard
/// starts rollback before its connection can be reused, so neither uncommitted
/// tags nor `SQLite`'s `BEGIN IMMEDIATE` write lock escape the guard.
pub struct PostWriteLock<'a> {
    /// The post the lock was taken for. Held so [`add_tag`](PostWriteLock::add_tag)
    /// cannot be aimed at a post other than the one that is locked.
    post_id: PostId,
    held: HeldWrite<'a>,
}

/// The backend-specific half of a [`PostWriteLock`].
enum HeldWrite<'a> {
    Sqlite(Transaction<'a, Sqlite>),
    Postgres(Transaction<'a, Postgres>),
}

impl PostWriteLock<'_> {
    /// Adds one tag to the locked post from inside the held lock — a rival
    /// writer, for tests that must interleave a competing write with a storage
    /// method.
    ///
    /// Two statements, not one: `post_tags` carries a foreign key to
    /// `tags(tag_id)`, so the tag row must exist before the join row can be
    /// inserted. Both statements are the shared constants the production
    /// reconcile uses, so this carries no SQL of its own — the arms differ only
    /// in which executor the guard is holding.
    ///
    /// # Errors
    ///
    /// Returns the `sqlx::Error` if either statement fails.
    pub async fn add_tag(&mut self, label: &TagLabel) -> Result<(), sqlx::Error> {
        let slug = label.slug();
        let post_id = self.post_id;
        match &mut self.held {
            HeldWrite::Sqlite(conn) => {
                let tag_id = sqlx::query_scalar::<_, TagId>(UPSERT_TAG_RETURNING_ID)
                    .bind_storage(&slug)
                    .fetch_one(&mut **conn)
                    .await?;
                sqlx::query(INSERT_POST_TAG)
                    .bind_storage(post_id)
                    .bind_storage(tag_id)
                    .bind_storage(label)
                    .execute(&mut **conn)
                    .await?;
            }
            HeldWrite::Postgres(tx) => {
                let tag_id = sqlx::query_scalar::<_, TagId>(UPSERT_TAG_RETURNING_ID)
                    .bind_storage(&slug)
                    .fetch_one(&mut **tx)
                    .await?;
                sqlx::query(INSERT_POST_TAG)
                    .bind_storage(post_id)
                    .bind_storage(tag_id)
                    .bind_storage(label)
                    .execute(&mut **tx)
                    .await?;
            }
        }
        Ok(())
    }

    /// Commits the held transaction, releasing the lock and persisting whatever
    /// was written through it.
    ///
    /// # Errors
    ///
    /// Returns the `sqlx::Error` if the commit fails.
    pub async fn commit(self) -> Result<(), sqlx::Error> {
        match self.held {
            HeldWrite::Sqlite(tx) => tx.commit().await?,
            HeldWrite::Postgres(tx) => tx.commit().await?,
        }
        Ok(())
    }
}

/// A ready-to-use test composition root plus the temp dir backing it. `base`
/// doubles as the media-storage root HTTP tests need on both backends, and on
/// `SQLite` it also holds the database file alive for the lifetime of the test.
pub struct TestEnv {
    factory: StorageFactory,
    pub base: TestBase,
}

impl TestEnv {
    /// Mints site-configuration storage for this test's backend.
    #[must_use]
    pub fn site_config(&self) -> Arc<dyn SiteConfigStorage> {
        self.factory.site_config()
    }

    /// Mints user storage for this test's backend.
    #[must_use]
    pub fn users(&self) -> Arc<dyn UserStorage> {
        self.factory.users()
    }

    /// Mints Passkey storage for this test's backend.
    #[must_use]
    pub fn passkeys(&self) -> Arc<dyn PasskeyStorage> {
        self.factory.passkeys()
    }

    /// Mints session storage for this test's backend.
    #[must_use]
    pub fn sessions(&self) -> Arc<dyn SessionStorage> {
        self.factory.sessions()
    }

    /// Mints invitation storage for this test's backend.
    #[must_use]
    pub fn invites(&self) -> Arc<dyn InviteStorage> {
        self.factory.invites()
    }

    /// Mints email-verification storage for this test's backend.
    #[must_use]
    pub fn email_verifications(&self) -> Arc<dyn EmailVerificationStorage> {
        self.factory.email_verifications()
    }

    /// Mints password-reset storage for this test's backend.
    #[must_use]
    pub fn password_resets(&self) -> Arc<dyn PasswordResetStorage> {
        self.factory.password_resets()
    }

    /// Mints post storage for this test's backend.
    #[must_use]
    pub fn posts(&self) -> Arc<dyn PostStorage> {
        self.factory.posts()
    }

    /// Exercises the composition root's startup projection refresh without
    /// exposing its pool-owning factory outside storage.
    ///
    /// # Errors
    /// Returns the refresh's typed storage, render, or checkpoint failure.
    pub async fn refresh_current_post_projections(
        &self,
    ) -> Result<(), crate::PostProjectionRefreshError> {
        self.factory.refresh_current_post_projections().await
    }

    /// Mints subscription storage for this test's backend.
    #[must_use]
    pub fn subscriptions(&self) -> Arc<dyn SubscriptionStorage> {
        self.factory.subscriptions()
    }

    /// Mints audience storage for this test's backend.
    #[must_use]
    pub fn audiences(&self) -> Arc<dyn AudienceStorage> {
        self.factory.audiences()
    }

    /// Mints media storage for this test's backend.
    #[must_use]
    pub fn media(&self) -> Arc<dyn MediaStorage> {
        self.factory.media()
    }

    /// Constructs an upload-ready manager without exposing the private factory.
    #[must_use]
    pub fn media_manager(
        &self,
        content_locks: Arc<crate::MediaContentLocks>,
        instance_id: crate::InstanceId,
        ownership_resolver: Arc<dyn crate::MediaReferenceOwnershipResolver>,
        preparer: Arc<host::image_privacy::UploadPreparer>,
    ) -> crate::MediaManager {
        self.factory
            .media_manager(content_locks, instance_id, ownership_resolver, preparer)
    }

    /// Mints user-configuration storage for this test's backend.
    #[must_use]
    pub fn user_config(&self) -> Arc<dyn UserConfigStorage> {
        self.factory.user_config()
    }

    /// Mints Syndication Feed cache storage for this test's backend.
    #[must_use]
    pub fn feed_cache(&self) -> Arc<dyn FeedCacheStorage> {
        self.factory.feed_cache()
    }

    /// Mints the background job queue's producer handle, as a producer receives
    /// it, for this test's backend.
    #[must_use]
    pub fn jobs(&self) -> Arc<dyn JobQueue> {
        self.factory.job_queue()
    }

    /// Mints the whole background job queue for this test's backend.
    #[must_use]
    pub fn job_queue(&self) -> Arc<dyn WholeJobQueue> {
        self.factory.whole_job_queue()
    }

    /// Mints the background job queue's producer, runner and dead-letter
    /// handles, as production code receives them, for this test's backend.
    #[must_use]
    pub fn job_queue_parts(
        &self,
    ) -> (
        Arc<dyn JobQueue>,
        Arc<dyn RunnerQueue>,
        Arc<dyn DeadLetterQueue>,
    ) {
        (
            self.factory.job_queue(),
            self.factory.runner_queue(),
            self.factory.dead_letter_queue(),
        )
    }

    /// Mints publisher storage for this test's backend.
    #[must_use]
    pub fn publisher(&self) -> Arc<dyn PublisherStorage> {
        self.factory.publisher()
    }

    /// Mints theme storage for this test's backend.
    #[must_use]
    pub fn themes(&self) -> Arc<dyn ThemeStorage> {
        self.factory.themes()
    }

    /// Mints a write scope for this test's backend.
    #[must_use]
    pub fn write_scope(&self) -> WriteScope {
        self.factory.write_scope()
    }

    #[must_use]
    pub fn media_content_locks(&self) -> crate::MediaContentLocks {
        crate::MediaContentLocks::new(Arc::new(self.base.path().to_path_buf()))
    }

    /// Physically injects an invalid site-config row for defensive-read tests.
    ///
    /// This deliberately bypasses typed storage: legacy database state can contain
    /// values rejected at normal write boundaries.
    ///
    /// # Errors
    ///
    /// Returns an error if inserting the physical row fails.
    pub async fn inject_invalid_site_config(
        &self,
        key: host::config_key::SiteConfigKey,
        value: &str,
    ) -> Result<(), sqlx::Error> {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query(
                "INSERT INTO site_config (key, value) VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            )
            .bind(key)
            .bind(value)
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    /// Removes one physical media accounting row for a defensive-read test.
    ///
    /// # Errors
    ///
    /// Returns an error if the physical row cannot be removed.
    pub async fn delete_media_accounting_row(
        &self,
        user_id: UserId,
        media: &MediaRef,
    ) -> Result<(), sqlx::Error> {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query(
                "DELETE FROM media WHERE user_id = $1 AND source = $2 AND sha256 = $3 AND filename = $4",
            )
            .bind_storage(user_id)
            .bind_storage(media.source)
            .bind_storage(&media.sha256)
            .bind_storage(&media.filename)
            .execute(pool)
            .await
            .map(|_| ())
        })
    }

    /// Inserts a deliberately corrupt physical media row for a decoder test.
    ///
    /// # Errors
    ///
    /// Returns an error if the physical row cannot be inserted.
    pub async fn insert_corrupt_media(
        &self,
        user_id: UserId,
        sha256: &common::media::ContentHash,
        sql: &'static str,
    ) -> Result<(), sqlx::Error> {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query(sql)
                .bind_storage(user_id)
                .bind_storage(sha256)
                .execute(pool)
                .await
                .map(|_| ())
        })
    }
    /// Counts physical post-revision rows for a test-owned database.
    ///
    /// # Errors
    ///
    /// Returns an error if the revision count cannot be read.
    pub async fn count_post_revisions(&self, post_id: PostId) -> Result<i64, sqlx::Error> {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM post_revisions WHERE post_id = $1")
                .bind_storage(post_id)
                .fetch_one(pool)
                .await
        })
    }

    /// Reads the physical audience rows for one post from this test-owned database.
    ///
    /// # Panics
    ///
    /// Panics when the physical rows cannot be read.
    pub async fn post_audience_rows(&self, post_id: PostId) -> Vec<(String, Option<AudienceId>)> {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query_as(
                "SELECT tk.name, pa.audience_id
                 FROM post_audiences pa
                 JOIN target_kinds tk ON tk.kind_id = pa.target_kind_id
                 WHERE pa.post_id = $1
                 ORDER BY tk.name, pa.audience_id",
            )
            .bind_storage(post_id)
            .fetch_all(pool)
            .await
            .expect("read physical post audience rows")
        })
    }

    /// Reads a Post's current-subject physical media rows from this test-owned database.
    ///
    /// # Panics
    ///
    /// Panics when the physical rows cannot be read.
    pub async fn current_post_media(
        &self,
        post_id: PostId,
    ) -> Vec<(MediaRef, MediaReferenceKind, MediaReferenceForm)> {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query_as::<
                _,
                (
                    MediaSource,
                    ContentHash,
                    Filename,
                    MediaReferenceKind,
                    MediaReferenceForm,
                ),
            >(
                "SELECT source, sha256, filename, reference_kind, reference_form FROM post_media
                 WHERE post_id = $1 AND subject_kind = 'current' AND revision_id = 0
                 ORDER BY source, sha256, filename, reference_kind, reference_form",
            )
            .bind_storage(post_id)
            .fetch_all(pool)
            .await
        })
        .expect("read current post media rows")
        .into_iter()
        .map(|(source, sha256, filename, kind, form)| {
            (
                MediaRef {
                    source,
                    sha256,
                    filename,
                },
                kind,
                form,
            )
        })
        .collect()
    }
    /// Installs deliberately invalid Rendered Title bytes in both read surfaces.
    ///
    /// This test-only physical-write seam proves strict typed reconstruction at
    /// current-Post and full-Revision reads without involving authoring renderers.
    ///
    /// # Errors
    ///
    /// Returns the database error if either fixture update fails.
    pub async fn inject_invalid_rendered_title(
        &self,
        post_id: PostId,
        revision_id: RevisionId,
        rendered_title: &str,
    ) -> Result<(), sqlx::Error> {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query("UPDATE posts SET rendered_title = $1 WHERE post_id = $2")
                .bind(rendered_title)
                .bind(post_id)
                .execute(pool)
                .await?;
            sqlx::query("UPDATE post_revisions SET rendered_title = $1 WHERE revision_id = $2")
                .bind(rendered_title)
                .bind(revision_id)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// Executes deliberately raw fixture SQL against this test-owned database.
    ///
    /// # Panics
    ///
    /// Panics when the fixture SQL cannot be executed.
    pub async fn execute_raw_sql(&self, sql: &'static str) {
        let result = crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(pool)
                .await
                .map(|_| ())
        });
        result.unwrap_or_else(|error| panic!("raw fixture SQL failed: {error}\nSQL: {sql}"));
    }

    /// Reads a fixed channel row without using channel storage.
    ///
    /// # Panics
    ///
    /// Panics when the fixed channel row cannot be read.
    pub async fn channel_id_by_fixed_name(&self, name: &str) -> ChannelId {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query_scalar::<_, ChannelId>("SELECT channel_id FROM channels WHERE name = $1")
                .bind(name)
                .fetch_one(pool)
                .await
                .expect("read fixed channel")
        })
    }

    /// Overrides one subscription timestamp through a physical fixture update.
    ///
    /// # Panics
    ///
    /// Panics when the subscription row cannot be updated.
    pub async fn update_subscription_created_at(
        &self,
        subscription_id: SubscriptionId,
        created_at: common::time::UtcInstant,
    ) {
        let result = crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query("UPDATE subscriptions SET created_at = $1 WHERE subscription_id = $2")
                .bind(created_at)
                .bind(subscription_id)
                .execute(pool)
                .await
                .map(|_| ())
        });
        result.expect("update subscription timestamp");
    }

    /// Reads the physical identities of a post's tag rows.
    #[cfg(test)]
    pub(crate) async fn physical_post_tag_row_ids(&self, post_id: PostId) -> Vec<String> {
        match self.base.pool() {
            CloseablePool::Postgres(pool) => {
                sqlx::query_scalar::<_, PhysicalPostTagRowId>(
                    "SELECT ctid::text FROM post_tags WHERE post_id = $1 ORDER BY tag_id",
                )
                .bind_storage(post_id)
                .fetch_all(pool)
                .await
            }
            CloseablePool::Sqlite(pool) => {
                sqlx::query_scalar::<_, PhysicalPostTagRowId>(
                    "SELECT CAST(rowid AS TEXT) FROM post_tags WHERE post_id = $1 ORDER BY tag_id",
                )
                .bind_storage(post_id)
                .fetch_all(pool)
                .await
            }
        }
        .expect("read physical post-tag row ids")
        .into_iter()
        .map(PhysicalPostTagRowId::into_inner)
        .collect()
    }

    /// Reads a post's sole physical archival revision row.
    #[cfg(test)]
    pub(crate) async fn single_post_revision(&self, post_id: PostId) -> RawPostRevision {
        use sqlx::Row;

        macro_rules! decode {
            ($row:expr) => {{
                let row = $row;
                RawPostRevision {
                    revision_id: row.try_get("revision_id").unwrap(),
                    post_id: row.try_get("post_id").unwrap(),
                    user_id: row.try_get("user_id").unwrap(),
                    title: row.try_get("title").unwrap(),
                    rendered_title: row.try_get("rendered_title").unwrap(),
                    slug: row.try_get("slug").unwrap(),
                    body: row.try_get("body").unwrap(),
                    format: row.try_get("format").unwrap(),
                    rendered_html: row.try_get("rendered_html").unwrap(),
                    summary: row.try_get("summary").unwrap(),
                    created_at: row.try_get("created_at").unwrap(),
                    updated_at: row.try_get("updated_at").unwrap(),
                    published_at: row.try_get("published_at").unwrap(),
                    deleted_at: row.try_get("deleted_at").unwrap(),
                    captured_at: row.try_get("captured_at").unwrap(),
                }
            }};
        }

        let sql = "SELECT revision_id, post_id, user_id, title, rendered_title, slug, body, format, rendered_html, summary,
                          created_at, updated_at, published_at, deleted_at, captured_at
                   FROM post_revisions WHERE post_id = $1";
        match self.base.pool() {
            CloseablePool::Postgres(pool) => decode!(
                sqlx::query(sql)
                    .bind_storage(post_id)
                    .fetch_one(pool)
                    .await
                    .expect("read revision")
            ),
            CloseablePool::Sqlite(pool) => decode!(
                sqlx::query(sql)
                    .bind_storage(post_id)
                    .fetch_one(pool)
                    .await
                    .expect("read revision")
            ),
        }
    }

    /// Reads physical media references for one current or archival post subject.
    #[cfg(test)]
    pub(crate) async fn post_media_for_subject(
        &self,
        post_id: PostId,
        subject_kind: PersistedMediaSubjectKind,
        revision_id: RevisionId,
    ) -> Vec<(MediaRef, MediaReferenceKind, MediaReferenceForm)> {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query_as::<_, (String, String, String, String, String)>(
                "SELECT source, sha256, filename, reference_kind, reference_form
                 FROM post_media
                 WHERE post_id = $1 AND subject_kind = $2 AND revision_id = $3
                 ORDER BY source, sha256, filename, reference_kind, reference_form",
            )
            .bind_storage(post_id)
            .bind_storage(subject_kind)
            .bind_storage(revision_id)
            .fetch_all(pool)
            .await
        })
        .expect("read post media subject")
        .into_iter()
        .map(|(source, sha256, filename, kind, form)| {
            (
                MediaRef {
                    source: source.parse().expect("valid media source"),
                    sha256: sha256.parse().expect("valid media hash"),
                    filename: filename.parse().expect("valid media filename"),
                },
                kind.parse().expect("valid media reference kind"),
                form.parse().expect("valid media reference form"),
            )
        })
        .collect()
    }

    /// Counts physical media references for one current or archival post subject.
    #[cfg(test)]
    pub(crate) async fn count_post_media_for_subject(
        &self,
        post_id: PostId,
        subject_kind: PersistedMediaSubjectKind,
        revision_id: RevisionId,
    ) -> i64 {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM post_media
                 WHERE post_id = $1 AND subject_kind = $2 AND revision_id = $3",
            )
            .bind_storage(post_id)
            .bind_storage(subject_kind)
            .bind_storage(revision_id)
            .fetch_one(pool)
            .await
        })
        .expect("count post media subject")
    }

    /// Reads physical tag rows copied into one archival revision.
    #[cfg(test)]
    pub(crate) async fn post_revision_tags(
        &self,
        revision_id: RevisionId,
    ) -> Vec<(String, String)> {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query_as::<_, (String, String)>(
                "SELECT tag_slug, tag_display FROM post_revision_tags
                 WHERE revision_id = $1 ORDER BY tag_slug",
            )
            .bind_storage(revision_id)
            .fetch_all(pool)
            .await
        })
        .expect("read revision tags")
    }

    /// Reads physical audience rows copied into one archival revision.
    #[cfg(test)]
    pub(crate) async fn post_revision_audiences(
        &self,
        revision_id: RevisionId,
    ) -> Vec<(String, String)> {
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query_as::<_, (String, String)>(
                "SELECT target_kind, COALESCE(CAST(audience_id AS TEXT), '')
                 FROM post_revision_audiences
                 WHERE revision_id = $1 ORDER BY target_kind, audience_id",
            )
            .bind_storage(revision_id)
            .fetch_all(pool)
            .await
        })
        .expect("read revision audiences")
    }
    /// Reads a fixed lookup table's names through this test-owned database.
    ///
    /// # Panics
    ///
    /// Panics when the lookup-table rows cannot be read.
    pub async fn lookup_table_names(&self, table: &str) -> Vec<String> {
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT name FROM \"{}\" ORDER BY name",
            table.replace('"', "\"\"")
        ));
        crate::with_closeable_pool!(self.base.pool(), pool, {
            sqlx::query_scalar(sql)
                .fetch_all(pool)
                .await
                .expect("read lookup-table names")
        })
    }
}

/// Creates the shared lock seam for fixture Post writers that receive only a
/// media root, not their enclosing [`TestEnv`].
#[must_use]
pub fn fixture_media_content_locks() -> crate::MediaContentLocks {
    crate::MediaContentLocks::new(Arc::new(
        std::env::temp_dir().join("jaunder-test-media-content-locks"),
    ))
}

/// Reconciles post tags through a scope and requires a confirmed setup write.
///
/// Fixture setup needs a durable row before its assertions run, so an
/// unacknowledged commit is not usable as a successful setup result.
///
/// # Errors
///
/// Returns the scope's begin or tagging error when the setup write fails before
/// commit.
///
/// # Panics
///
/// Panics when commit acknowledgement is indeterminate because fixture setup
/// requires a confirmed durable write.
pub async fn set_post_tags_confirmed(
    write_scope: &WriteScope,
    posts: Arc<dyn PostStorage>,
    post_id: PostId,
    user_id: UserId,
    desired: &[TagLabel],
) -> Result<(), WriteScopeError<TaggingError>> {
    let desired = desired.to_vec();
    let outcome = write_scope
        .run(move |transaction| {
            Box::pin(async move {
                posts
                    .set_post_tags(transaction, post_id, user_id, &desired)
                    .await
            })
        })
        .await?;
    confirmed_for(outcome, "tag fixture setup");
    Ok(())
}

/// Owns a test's temp dir and, on Postgres, a [`PostgresDbGuard`] that drops the
/// per-test database on teardown so the ephemeral cluster's data dir does not
/// grow with the suite (the disk-exhaustion fix for issue #28). `Deref`s to the
/// inner `TempDir`, so existing `base.path()` and `&base` uses keep compiling
/// unchanged.
pub struct TestBase {
    dir: TempDir,
    /// The persistent identity returned by the opening path that built this harness.
    instance_id: crate::InstanceId,
    /// A clone of the pool behind [`TestEnv::state`], so tests can fault it
    /// ([`close_pool`](TestBase::close_pool)) or run raw SQL through it
    /// ([`pool`](TestBase::pool)).
    pool: CloseablePool,
    /// `Some` on Postgres (drops the per-test database on teardown); `None` on
    /// `SQLite`. Declared after `pool` so the pool drops first.
    _pg: Option<PostgresDbGuard>,
}

impl TestBase {
    fn sqlite(dir: TempDir, pool: SqlitePool, instance_id: crate::InstanceId) -> Self {
        Self {
            dir,
            instance_id,
            pool: CloseablePool::Sqlite(pool),
            _pg: None,
        }
    }

    fn postgres(
        dir: TempDir,
        pg: PostgresDbGuard,
        pool: PgPool,
        instance_id: crate::InstanceId,
    ) -> Self {
        Self {
            dir,
            instance_id,
            pool: CloseablePool::Postgres(pool),
            _pg: Some(pg),
        }
    }
    /// Injects a storage fault: closes this env's pool, so the next query
    /// through any minted handle returns an `Internal` error.
    pub async fn close_pool(&self) {
        self.pool.close().await;
    }

    /// The pool behind this env, for raw-SQL seed/inspect.
    #[must_use]
    pub fn pool(&self) -> &CloseablePool {
        &self.pool
    }

    /// The immutable identity created by the production opening path.
    #[must_use]
    pub fn instance_id(&self) -> &crate::InstanceId {
        &self.instance_id
    }
}

impl std::ops::Deref for TestBase {
    type Target = TempDir;

    fn deref(&self) -> &Self::Target {
        &self.dir
    }
}

enum BaseUrlSeed {
    Default,
    Value(Option<BaseUrl>),
}

/// Owned, typed configuration for a fresh [`TestEnv`].
pub struct SetupBuilder {
    backend: Backend,
    registration: Option<RegistrationPolicy>,
    base_url: BaseUrlSeed,
    backup: Option<BackupConfig>,
    media_limits: Option<(MaxFileSize, UserQuota)>,
    media_uploads_enabled: Option<bool>,
    pristine: bool,
}

impl SetupBuilder {
    fn new(backend: Backend) -> Self {
        Self {
            backend,
            registration: None,
            base_url: BaseUrlSeed::Default,
            backup: None,
            media_limits: None,
            media_uploads_enabled: None,
            pristine: false,
        }
    }

    fn assert_can_override(&self, option: &str) {
        assert!(
            !self.pristine,
            "fixture configuration cannot combine pristine with {option}"
        );
    }

    /// Overrides the default Open registration policy.
    ///
    /// # Panics
    ///
    /// Panics if registration was already specified or the fixture is pristine.
    #[must_use]
    pub fn registration(mut self, policy: RegistrationPolicy) -> Self {
        self.assert_can_override("registration");
        assert!(
            self.registration.replace(policy).is_none(),
            "fixture configuration specifies registration more than once"
        );
        self
    }

    /// Overrides the default base URL; `None` omits only its row.
    ///
    /// # Panics
    ///
    /// Panics if the base URL was already specified or the fixture is pristine.
    #[must_use]
    pub fn base_url(mut self, base_url: Option<BaseUrl>) -> Self {
        self.assert_can_override("base URL");
        assert!(
            matches!(self.base_url, BaseUrlSeed::Default),
            "fixture configuration specifies base URL more than once"
        );
        self.base_url = BaseUrlSeed::Value(base_url);
        self
    }

    /// Seeds the aggregate backup configuration.
    ///
    /// # Panics
    ///
    /// Panics if backup config was already specified or the fixture is pristine.
    #[must_use]
    pub fn backup(mut self, backup: BackupConfig) -> Self {
        self.assert_can_override("backup");
        assert!(
            self.backup.replace(backup).is_none(),
            "fixture configuration specifies backup more than once"
        );
        self
    }

    /// Seeds the aggregate media limits.
    ///
    /// # Panics
    ///
    /// Panics if media limits were already specified or the fixture is pristine.
    #[must_use]
    pub fn media_limits(mut self, max_file_size: MaxFileSize, user_quota: UserQuota) -> Self {
        self.assert_can_override("media limits");
        assert!(
            self.media_limits
                .replace((max_file_size, user_quota))
                .is_none(),
            "fixture configuration specifies media limits more than once"
        );
        self
    }

    /// Seeds the site-wide media upload capability.
    ///
    /// # Panics
    ///
    /// Panics if the capability was already specified or the fixture is pristine.
    #[must_use]
    pub fn media_uploads_enabled(mut self, enabled: bool) -> Self {
        self.assert_can_override("media upload capability");
        assert!(
            self.media_uploads_enabled.replace(enabled).is_none(),
            "fixture configuration specifies media upload capability more than once"
        );
        self
    }

    /// Seeds no site-config rows.
    ///
    /// # Panics
    ///
    /// Panics if pristine or any override was already specified.
    #[must_use]
    pub fn pristine(mut self) -> Self {
        assert!(
            self.registration.is_none()
                && matches!(self.base_url, BaseUrlSeed::Default)
                && self.backup.is_none()
                && self.media_limits.is_none()
                && self.media_uploads_enabled.is_none(),
            "fixture configuration cannot combine pristine with overrides"
        );
        assert!(
            !self.pristine,
            "fixture configuration specifies pristine more than once"
        );
        self.pristine = true;
        self
    }

    fn seed(self) -> SiteConfigSeed {
        if self.pristine {
            SiteConfigSeed::Pristine
        } else {
            SiteConfigSeed::Configured {
                registration: self.registration.unwrap_or(RegistrationPolicy::Open),
                base_url: match self.base_url {
                    BaseUrlSeed::Default => Some(
                        "https://example.com/"
                            .parse()
                            .expect("valid default base URL"),
                    ),
                    BaseUrlSeed::Value(base_url) => base_url,
                },
                backup: self.backup,
                media_limits: self.media_limits,
                media_uploads_enabled: self.media_uploads_enabled,
            }
        }
    }
}

impl IntoFuture for SetupBuilder {
    type Output = TestEnv;
    type IntoFuture = Pin<Box<dyn Future<Output = TestEnv> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let env = self.backend.provision().await;
            let site_config = env.site_config();
            let write_scope = env.write_scope();
            seed_site_config(site_config, write_scope, self.seed(), SeedFailure::Never)
                .await
                .expect("seed site-config fixture");
            env
        })
    }
}

enum SiteConfigSeed {
    Pristine,
    Configured {
        registration: RegistrationPolicy,
        base_url: Option<BaseUrl>,
        backup: Option<BackupConfig>,
        media_limits: Option<(MaxFileSize, UserQuota)>,
        media_uploads_enabled: Option<bool>,
    },
}

#[derive(Copy, Clone)]
enum SeedFailure {
    Never,
    #[cfg(test)]
    AfterFirst,
}

async fn seed_site_config(
    site_config: Arc<dyn SiteConfigStorage>,
    write_scope: WriteScope,
    seed: SiteConfigSeed,
    failure: SeedFailure,
) -> anyhow::Result<()> {
    let SiteConfigSeed::Configured {
        registration,
        base_url,
        backup,
        media_limits,
        media_uploads_enabled,
    } = seed
    else {
        return Ok(());
    };
    #[cfg(test)]
    let fail_after_first = matches!(failure, SeedFailure::AfterFirst);
    #[cfg(not(test))]
    let fail_after_first = {
        let _ = failure;
        false
    };
    let outcome = write_scope
        .run(move |transaction| {
            Box::pin(async move {
                site_config
                    .set_registration_policy(transaction, registration)
                    .await?;
                if fail_after_first {
                    return Err(sqlx::Error::Protocol(
                        "forced site-config seed failure".to_owned(),
                    ));
                }
                if let Some(base_url) = base_url {
                    site_config
                        .set_base_url(transaction, Some(base_url))
                        .await?;
                }
                if let Some(backup) = backup.as_ref() {
                    site_config.set_backup_config(transaction, backup).await?;
                }
                if let Some((max_file_size, user_quota)) = media_limits {
                    site_config
                        .set_media_limits(transaction, max_file_size, user_quota)
                        .await?;
                }
                if let Some(enabled) = media_uploads_enabled {
                    site_config
                        .set_media_uploads_enabled(transaction, enabled)
                        .await?;
                }
                Ok(())
            })
        })
        .await?;
    confirmed(outcome);
    Ok(())
}

impl Backend {
    /// Starts configuring a fresh [`TestEnv`] for this backend.
    #[must_use]
    pub fn setup(self) -> SetupBuilder {
        SetupBuilder::new(self)
    }

    async fn provision(self) -> TestEnv {
        let dir = TempDir::new().unwrap();
        let runtime = StorageRuntimeConfig::default();
        let (factory, base) = match self {
            Backend::Sqlite => {
                let DbConnectOptions::Sqlite(options) = sqlite_url(&dir) else {
                    unreachable!("sqlite_url always yields Sqlite")
                };
                let (factory, pool, instance_id) = crate::sqlite::open_sqlite_database_with_pool(
                    &options,
                    true,
                    &runtime,
                    &|| Ok(()),
                )
                .await
                .unwrap();
                (factory, TestBase::sqlite(dir, pool, instance_id))
            }
            Backend::Postgres => {
                let config = PostgresTestConfig::from_env();
                let (url, guard) = template_postgres_url(&config).await;
                let DbConnectOptions::Postgres { options, .. } = &url else {
                    unreachable!("template_postgres_url always yields Postgres")
                };
                let (factory, pool, instance_id) =
                    crate::postgres::open_postgres_database_with_pool(
                        options,
                        &runtime,
                        &|| Ok(()),
                    )
                    .await
                    .unwrap();
                std::fs::write(dir.path().join(PG_URL_FILE), url.expose_url())
                    .expect("write recorded Postgres URL");
                (factory, TestBase::postgres(dir, guard, pool, instance_id))
            }
        };
        TestEnv { factory, base }
    }
}
#[template]
#[export]
#[rstest]
#[case::sqlite(Backend::Sqlite)]
pub fn sqlite_only(#[case] backend: Backend) {}

#[template]
#[export]
#[rstest]
#[case::postgres(Backend::Postgres)]
pub fn postgres_only(#[case] backend: Backend) {}

// `#[export]` adds `#[macro_export]` to the generated template macro so it is
// reachable at this crate's root and `#[apply]`-able from *other* crates
// (`server`'s test crate, via the `storage::test_support` re-export). Without it
// the macro is `pub(crate)` and a cross-crate `use storage::test_support::backends`
// fails with "private macro".
#[template]
#[export]
#[rstest]
#[case::sqlite(Backend::Sqlite)]
#[case::postgres(Backend::Postgres)]
pub fn backends(#[case] backend: Backend) {}

/// Dual-backend matrix template: a `#[values]`-based backend axis that composes
/// with a test's own local `#[case]`/`#[values]` matrix (the `#[case]`-based
/// `backends` template cannot — its case rows collide with local case rows).
#[template]
#[export]
#[rstest]
pub fn backends_matrix(#[values(Backend::Sqlite, Backend::Postgres)] backend: Backend) {}

/// The `SQLite` connect options for a `test.db` under `base`.
///
/// # Panics
///
/// If the constructed `sqlite:` URL fails to parse.
#[must_use]
pub fn sqlite_url(base: &TempDir) -> DbConnectOptions {
    format!("sqlite:{}", base.path().join("test.db").display())
        .parse()
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::{
        Backend, CloseablePool, SeedFailure, SetupBuilder, SiteConfigSeed, confirmed_for,
        seed_site_config,
    };
    use crate::test_support::backends;
    use common::backup::BackupConfig;
    use common::media::{MaxFileSize, UserQuota};
    use common::registration::RegistrationPolicy;
    use futures_util::FutureExt;
    use rstest::*;
    use rstest_reuse::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[derive(Copy, Clone)]
    enum FixtureOverride {
        Registration,
        BaseUrl,
        Backup,
        MediaLimits,
        MediaUploadsEnabled,
    }

    impl FixtureOverride {
        fn apply(self, setup: SetupBuilder) -> SetupBuilder {
            match self {
                Self::Registration => setup.registration(RegistrationPolicy::OperatorInvites),
                Self::BaseUrl => setup.base_url(Some("https://override.example/".parse().unwrap())),
                Self::Backup => setup.backup(BackupConfig::default()),
                Self::MediaLimits => setup.media_limits("5".parse().unwrap(), "6".parse().unwrap()),
                Self::MediaUploadsEnabled => setup.media_uploads_enabled(false),
            }
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn bare_setup_seeds_open_registration_and_canonical_base_url(#[case] backend: Backend) {
        let env = backend.setup().await;
        let storage = &*env.site_config();
        assert_eq!(
            storage.get_registration_policy().await.unwrap(),
            RegistrationPolicy::Open
        );
        assert_eq!(
            storage.get_identity().await.unwrap().base_url.as_deref(),
            Some("https://example.com/")
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn setup_overrides_seeded_values(#[case] backend: Backend) {
        let base_url = "https://configured.example/".parse().unwrap();
        let max_file_size = "1024".parse::<MaxFileSize>().unwrap();
        let user_quota = "2048".parse::<UserQuota>().unwrap();
        let backup = BackupConfig::default();
        let env = backend
            .setup()
            .registration(RegistrationPolicy::OperatorInvites)
            .base_url(Some(base_url))
            .backup(backup.clone())
            .media_limits(max_file_size, user_quota)
            .media_uploads_enabled(false)
            .await;
        let storage = &*env.site_config();
        assert_eq!(
            storage.get_registration_policy().await.unwrap(),
            RegistrationPolicy::OperatorInvites
        );
        assert_eq!(
            storage.get_identity().await.unwrap().base_url.as_deref(),
            Some("https://configured.example/")
        );
        assert_eq!(storage.get_backup_config().await.unwrap(), backup);
        assert_eq!(
            storage.get_media_max_file_size().await.unwrap(),
            max_file_size
        );
        assert_eq!(storage.get_media_user_quota().await.unwrap(), user_quota);
        assert!(!storage.get_media_uploads_enabled().await.unwrap());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn base_url_none_omits_only_the_base_url_row(#[case] backend: Backend) {
        let env = backend.setup().base_url(None).await;
        let storage = &*env.site_config();
        assert_eq!(
            storage.get_registration_policy().await.unwrap(),
            RegistrationPolicy::Open
        );
        assert_eq!(
            storage
                .get_raw(host::config_key::SiteConfigKey::SiteBaseUrl)
                .await
                .unwrap(),
            None
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn pristine_setup_seeds_no_site_config_rows(#[case] backend: Backend) {
        let env = backend.setup().pristine().await;
        let storage = &*env.site_config();
        assert!(storage.list().await.unwrap().is_empty());
        assert_eq!(
            storage.get_registration_policy().await.unwrap(),
            RegistrationPolicy::Closed
        );
    }

    #[apply(backends)]
    #[test]
    fn setup_options_reject_duplicates_and_pristine_combinations(#[case] backend: Backend) {
        assert!(
            std::panic::catch_unwind(|| {
                let _ = backend
                    .setup()
                    .registration(RegistrationPolicy::Open)
                    .registration(RegistrationPolicy::Closed);
            })
            .is_err()
        );
        assert!(
            std::panic::catch_unwind(|| {
                let _ = backend
                    .setup()
                    .base_url(Some("https://first.example/".parse().unwrap()))
                    .base_url(None);
            })
            .is_err()
        );
        assert!(
            std::panic::catch_unwind(|| {
                let _ = backend
                    .setup()
                    .backup(BackupConfig::default())
                    .backup(BackupConfig::default());
            })
            .is_err()
        );
        assert!(
            std::panic::catch_unwind(|| {
                let _ = backend
                    .setup()
                    .media_limits("1".parse().unwrap(), "2".parse().unwrap())
                    .media_limits("3".parse().unwrap(), "4".parse().unwrap());
            })
            .is_err()
        );
        assert!(
            std::panic::catch_unwind(|| {
                let _ = backend
                    .setup()
                    .media_uploads_enabled(true)
                    .media_uploads_enabled(false);
            })
            .is_err()
        );
        for setup_override in [
            FixtureOverride::Registration,
            FixtureOverride::BaseUrl,
            FixtureOverride::Backup,
            FixtureOverride::MediaLimits,
            FixtureOverride::MediaUploadsEnabled,
        ] {
            assert!(
                std::panic::catch_unwind(|| {
                    let _ = setup_override.apply(backend.setup().pristine());
                })
                .is_err()
            );
            assert!(
                std::panic::catch_unwind(|| {
                    let _ = setup_override.apply(backend.setup()).pristine();
                })
                .is_err()
            );
        }
        assert!(
            std::panic::catch_unwind(|| {
                let _ = backend.setup().pristine().pristine();
            })
            .is_err()
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn seed_failure_after_first_write_rolls_back_every_selected_row(
        #[case] backend: Backend,
    ) {
        let env = backend.provision().await;
        let result = seed_site_config(
            env.site_config(),
            env.write_scope(),
            SiteConfigSeed::Configured {
                registration: RegistrationPolicy::Open,
                base_url: Some("https://example.com/".parse().unwrap()),
                backup: None,
                media_limits: None,
                media_uploads_enabled: None,
            },
            SeedFailure::AfterFirst,
        )
        .await;
        assert!(result.is_err());
        assert!(env.site_config().list().await.unwrap().is_empty());
    }

    // guard:no-backend — harness type-guard on the SQLite CloseablePool variant; no database ops
    #[tokio::test]
    #[should_panic(expected = "postgres() on a SQLite CloseablePool")]
    async fn postgres_accessor_rejects_a_sqlite_pool() {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        let _ = CloseablePool::Sqlite(pool).postgres();
    }

    fn counted_fixture_callback(
        calls: Arc<AtomicUsize>,
    ) -> impl for<'scope> FnOnce(
        &'scope mut crate::WriteTransaction,
    )
        -> futures_util::future::BoxFuture<'scope, Result<i32, sqlx::Error>> {
        move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(42) })
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn run_confirmed_returns_fixture_value(#[case] backend: Backend) {
        let env = backend.setup().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let value = super::run_confirmed(
            &env.write_scope(),
            "fixture value",
            counted_fixture_callback(Arc::clone(&calls)),
        )
        .await;
        assert_eq!(value, 42);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    // guard:no-backend — mock scope exercises fixture operation-error diagnostics
    #[tokio::test]
    #[should_panic(expected = "rejected fixture failed: Operation(\"injected rejection\")")]
    async fn run_confirmed_rejects_operation_error() {
        super::run_confirmed(&super::mock_write_scope(), "rejected fixture", |_| {
            Box::pin(async { Err::<(), _>("injected rejection") })
        })
        .await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn run_confirmed_rejects_begin_error(#[case] backend: Backend) {
        let env = backend.setup().await;
        let calls = Arc::new(AtomicUsize::new(0));
        env.base.pool().close().await;
        let scope = env.write_scope();
        let result = std::panic::AssertUnwindSafe(super::run_confirmed(
            &scope,
            "closed fixture",
            counted_fixture_callback(Arc::clone(&calls)),
        ))
        .catch_unwind()
        .await;
        let panic = result.expect_err("a closed pool must reject the fixture write");
        assert_eq!(
            *panic.downcast::<String>().unwrap(),
            "closed fixture failed: Begin(PoolClosed)"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    // guard:no-backend — injected acknowledgement loss exercises fixture confirmation
    #[tokio::test]
    #[should_panic(expected = "uncertain fixture requires a confirmed commit")]
    async fn run_confirmed_rejects_indeterminate_commit() {
        let scope = super::mock_write_scope_with_commit_acknowledgement_loss();
        super::run_confirmed(&scope, "uncertain fixture", |_| {
            Box::pin(async { Ok::<_, sqlx::Error>(42) })
        })
        .await;
    }

    #[test]
    #[should_panic(expected = "fixture action requires a confirmed commit")]
    fn confirmed_for_rejects_indeterminate_commit() {
        confirmed_for(
            common::MutationOutcome::CommitIndeterminate(()),
            "fixture action",
        );
    }
}
