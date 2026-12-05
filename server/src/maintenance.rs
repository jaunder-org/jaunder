//! Scheduled database retention maintenance.
//!
//! This composition-root worker invokes each storage domain's bounded cleanup
//! operation with one shared cutoff instant. Policy, batching, and SQL remain
//! owned by the individual storage domains.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use crate::scheduled_worker::{self, ScheduledWorkerGuard};
use anyhow::Result;
use common::{MutationOutcome, pagination::RowLimit, time::UtcInstant};
use host::{
    error::{self, ErrorClass, ErrorKind, SwallowedSource},
    metrics,
    retention::{CleanupResult, Domain},
};
use storage::{
    EmailVerificationStorage, FeedEventStorage, InviteStorage, PasskeyStorage,
    PasswordResetStorage, SessionStorage, WriteScope, job_queue::DeadLetterQueue,
};
use tokio::time::Instant;

pub(crate) const DATABASE_MAINTENANCE_INTERVAL: Duration = Duration::new(86_400, 0);

/// Runs the bounded, domain-owned database cleanup operations.
///
/// This composition-root service knows the schedule and ordering only. Cutoffs,
/// batches, and SQL remain owned by each storage domain.
pub(crate) struct DatabaseMaintenance {
    invites: Arc<dyn InviteStorage>,
    email_verifications: Arc<dyn EmailVerificationStorage>,
    password_resets: Arc<dyn PasswordResetStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    passkeys: Option<(Arc<dyn PasskeyStorage>, WriteScope)>,
    sessions: Option<Arc<dyn SessionStorage>>,
    dead_letter_queue: Option<(Arc<dyn DeadLetterQueue>, WriteScope)>,
}

impl DatabaseMaintenance {
    pub(crate) fn new(
        invites: Arc<dyn InviteStorage>,
        email_verifications: Arc<dyn EmailVerificationStorage>,
        password_resets: Arc<dyn PasswordResetStorage>,
        feed_events: Arc<dyn FeedEventStorage>,
    ) -> Self {
        Self {
            invites,
            email_verifications,
            password_resets,
            feed_events,
            passkeys: None,
            sessions: None,
            dead_letter_queue: None,
        }
    }

    /// Adds the Passkey ceremony retention domain at the production composition root.
    #[must_use]
    pub(crate) fn with_passkeys(
        mut self,
        passkeys: Arc<dyn PasskeyStorage>,
        write_scope: WriteScope,
    ) -> Self {
        self.passkeys = Some((passkeys, write_scope));
        self
    }

    /// Adds typed Browser Session retention at the production composition root.
    #[must_use]
    pub(crate) fn with_sessions(mut self, sessions: Arc<dyn SessionStorage>) -> Self {
        self.sessions = Some(sessions);
        self
    }

    /// Adds job dead-letter retention at the production composition root.
    #[must_use]
    pub(crate) fn with_job_queue(
        mut self,
        queue: Arc<dyn DeadLetterQueue>,
        write_scope: WriteScope,
    ) -> Self {
        self.dead_letter_queue = Some((queue, write_scope));
        self
    }

    /// Runs every cleanup domain against one frozen eligibility instant.
    pub(crate) async fn run_at(&self, now: UtcInstant) {
        report_cleanup(Domain::Invites, self.invites.prune_invites(now).await);
        report_cleanup(
            Domain::EmailVerifications,
            self.email_verifications
                .prune_email_verifications(now)
                .await,
        );
        report_cleanup(
            Domain::PasswordResets,
            self.password_resets.prune_password_resets(now).await,
        );
        report_cleanup(
            Domain::FeedEvents,
            self.feed_events.prune_terminal_events(now).await,
        );
        if let Some(sessions) = &self.sessions {
            // Database diagnostics can contain tokens or row values. Report only
            // this bounded domain failure; the next pass retries remaining rows.
            let result = sessions
                .prune_expired_browser_sessions(now)
                .await
                .map_err(|_| std::io::Error::other("browser Session cleanup failed"));
            report_cleanup(Domain::BrowserSessions, result);
        }
        if let Some((passkeys, write_scope)) = &self.passkeys {
            report_cleanup(
                Domain::PasskeyCeremonies,
                prune_passkey_ceremonies(passkeys, write_scope, now).await,
            );
        }
        if let Some((queue, write_scope)) = &self.dead_letter_queue {
            report_cleanup(
                Domain::JobQueue,
                prune_job_queue(queue, write_scope, now).await,
            );
        }
    }

    /// Runs startup maintenance, then schedules subsequent runs at `interval`.
    ///
    /// # Errors
    ///
    /// Returns an error when `interval` is zero. Cleanup failures are reported
    /// and swallowed per domain so they do not fail startup.
    pub(crate) async fn start(self, interval: Duration) -> Result<ScheduledWorkerGuard> {
        anyhow::ensure!(
            !interval.is_zero(),
            "database maintenance interval must be non-zero"
        );

        self.run_at(UtcInstant::now()).await;

        let maintenance = Arc::new(self);
        Ok(ScheduledWorkerGuard::spawn(
            "server.maintenance.run",
            scheduled_worker::every(Instant::now() + interval, interval),
            move || {
                let maintenance = Arc::clone(&maintenance);
                async move { maintenance.run_at(UtcInstant::now()).await }
            },
        ))
    }
}
async fn prune_passkey_ceremonies(
    passkeys: &Arc<dyn PasskeyStorage>,
    write_scope: &WriteScope,
    now: UtcInstant,
) -> Result<u64, sqlx::Error> {
    const BATCH_SIZE: RowLimit = RowLimit::at_most(100);
    let mut pruned = 0;
    loop {
        let passkeys = Arc::clone(passkeys);
        let outcome = write_scope
            .run(move |transaction| {
                Box::pin(async move {
                    passkeys
                        .prune_ceremonies(transaction, now, BATCH_SIZE)
                        .await
                })
            })
            .await
            .map_err(|error| match error {
                storage::WriteScopeError::Begin(error)
                | storage::WriteScopeError::Operation(error) => error,
            })?;
        let batch = confirmed_passkey_prune(&outcome)?;
        if batch != 0 {
            metrics::retention_pruned(Domain::PasskeyCeremonies, batch);
        }
        pruned += batch;
        if batch < BATCH_SIZE.value().unsigned_abs() {
            return Ok(pruned);
        }
    }
}

fn confirmed_passkey_prune(outcome: &MutationOutcome<u64>) -> Result<u64, sqlx::Error> {
    match outcome {
        MutationOutcome::Confirmed(batch) => Ok(*batch),
        MutationOutcome::CommitIndeterminate(_) => Err(sqlx::Error::Protocol(
            "passkey ceremony cleanup commit acknowledgement was indeterminate".to_owned(),
        )),
    }
}

/// Deletes every dead letter past retention in one write scope. Its error says
/// no more than that, as with Sessions: a diagnostic can quote a payload or a key.
async fn prune_job_queue(
    queue: &Arc<dyn DeadLetterQueue>,
    write_scope: &WriteScope,
    now: UtcInstant,
) -> Result<u64, std::io::Error> {
    let queue = Arc::clone(queue);
    let outcome = write_scope
        .run(move |transaction| Box::pin(async move { queue.prune(transaction, now).await }))
        .await;
    let Ok(MutationOutcome::Confirmed(pruned)) = outcome else {
        return Err(std::io::Error::other("job cleanup failed"));
    };
    if pruned != 0 {
        metrics::retention_pruned(Domain::JobQueue, pruned);
    }
    Ok(pruned)
}

fn report_cleanup<E>(domain: Domain, result: Result<u64, E>)
where
    E: Error + 'static,
{
    match result {
        Ok(pruned) => {
            metrics::retention_run(domain, CleanupResult::Success);
            let domain = domain.label();
            tracing::info!(
                retention.domain = domain,
                pruned,
                "database.maintenance.completed"
            );
        }
        Err(error) => {
            let _span = tracing::info_span!(
                "database.maintenance.cleanup",
                retention.domain = domain.label()
            )
            .entered();
            metrics::retention_run(domain, CleanupResult::Failure);
            error::report_swallowed(
                ErrorKind::Storage,
                ErrorClass::Transient,
                "server.maintenance",
                SwallowedSource::Error(&error),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{trace_capture, trace_text};
    use common::{
        idempotency_key::IdempotencyKey, test_support::parse_post_body, visibility::AudienceTarget,
    };
    use rstest::*;
    use rstest_reuse::*;
    use sqlx::Error as SqlxError;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use storage::{
        FeedEventError, MockEmailVerificationStorage, MockFeedEventStorage, MockInviteStorage,
        MockPasskeyStorage, MockPasswordResetStorage, MockSessionStorage, PerformCreationError,
        PostBookkeepingExpectation, PostCreation, PostFormat,
        job_queue::FailureClass,
        perform_post_creation_at,
        test_support::{
            Backend, JobWrite, SeedUser, TestEnv, backends, bury, confirmed, fail_job_writes,
            job_queue::{Letter, letter},
            mend_job_writes, mock_write_scope,
        },
    };
    use tokio::time;
    fn maintenance(
        invites: MockInviteStorage,
        email_verifications: MockEmailVerificationStorage,
        password_resets: MockPasswordResetStorage,
        feed_events: MockFeedEventStorage,
    ) -> DatabaseMaintenance {
        DatabaseMaintenance::new(
            Arc::new(invites),
            Arc::new(email_verifications),
            Arc::new(password_resets),
            Arc::new(feed_events),
        )
    }

    #[apply(backends)]
    #[tokio::test]
    async fn maintenance_keeps_aged_keyed_post_replayable(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(Arc::clone(&env.users()), env.write_scope())
            .await
            .user_id;
        let posts = env.posts();
        let key: IdempotencyKey = "maintenance-survival-key".parse().expect("valid key");
        let created_at: UtcInstant = "2026-08-31T12:00:00Z".parse().expect("fixed instant");
        let created = confirmed(
            perform_post_creation_at(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&posts),
                env.feed_events(),
                created_at,
                PostCreation {
                    timezone: common::time::PublicationTimezone::utc(),
                    user_id,
                    body: parse_post_body("original body"),
                    title: None,
                    format: PostFormat::Markdown,
                    slug_override: None,
                    published_at: Some(created_at),
                    max_attempts: 100,
                    summary: None,
                    audiences: vec![AudienceTarget::Public],
                    tags: Vec::new(),
                    idempotency_key: Some(&key),
                    expectations: PostBookkeepingExpectation::default(),
                },
            )
            .await
            .expect("keyed create"),
        );
        env.base
            .pool()
            .execute(
                "UPDATE idempotency_keys SET created_at = '2000-01-01T00:00:00.000000000Z' \
                 WHERE key = 'maintenance-survival-key'",
            )
            .await
            .expect("age retained mapping");

        DatabaseMaintenance::new(
            env.invites(),
            env.email_verifications(),
            env.password_resets(),
            env.feed_events(),
        )
        .with_passkeys(env.passkeys(), env.write_scope())
        .run_at("2030-08-31T12:00:00Z".parse().expect("maintenance instant"))
        .await;

        let replay = perform_post_creation_at(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&posts),
            env.feed_events(),
            "2030-08-31T12:00:00Z".parse().expect("replay instant"),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("replacement body"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: Some(created_at),
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: Some(&key),
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .expect_err("maintenance must not retire the durable mapping");
        assert!(matches!(
            replay,
            PerformCreationError::IdempotencyConflict(post_id) if post_id == created.post_id
        ));
        assert_eq!(
            env.base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM posts")
                .await
                .expect("count Posts"),
            1
        );
    }

    #[tokio::test]
    async fn passkey_cleanup_retries_when_one_ceremony_domain_fills_a_batch() {
        let now = "2026-09-13T12:00:00Z".parse().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let expected_calls = Arc::clone(&calls);
        let mut passkeys = MockPasskeyStorage::new();
        passkeys
            .expect_prune_ceremonies()
            .times(2)
            .returning(move |_, actual_now, batch_size| {
                assert_eq!(actual_now, now);
                assert_eq!(batch_size, RowLimit::at_most(100));
                let pruned = if expected_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    100_u64
                } else {
                    0_u64
                };
                Box::pin(async move { Ok(pruned) })
            });
        let passkeys: Arc<dyn PasskeyStorage> = Arc::new(passkeys);
        let pruned = prune_passkey_ceremonies(&passkeys, &mock_write_scope(), now)
            .await
            .unwrap();

        assert_eq!(pruned, 100);
    }

    #[tokio::test]
    async fn passkey_cleanup_surfaces_a_prune_operation_failure() {
        let mut passkeys = MockPasskeyStorage::new();
        passkeys
            .expect_prune_ceremonies()
            .times(1)
            .returning(|_, _, _| Box::pin(async { Err(SqlxError::PoolClosed) }));
        let passkeys: Arc<dyn PasskeyStorage> = Arc::new(passkeys);

        let error = prune_passkey_ceremonies(
            &passkeys,
            &mock_write_scope(),
            "2026-09-13T12:00:00Z".parse().unwrap(),
        )
        .await
        .expect_err("a pruning operation failure escapes the write scope");

        assert!(matches!(error, SqlxError::PoolClosed));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn passkey_cleanup_surfaces_a_write_scope_begin_failure(#[case] backend: Backend) {
        let env = backend.setup().await;
        env.base.close_pool().await;
        let passkeys = env.passkeys();

        let error = prune_passkey_ceremonies(
            &passkeys,
            &env.write_scope(),
            "2026-09-13T12:00:00Z".parse().unwrap(),
        )
        .await
        .expect_err("a closed pool prevents starting a write scope");

        assert!(matches!(error, SqlxError::PoolClosed));
    }

    #[test]
    fn passkey_cleanup_keeps_indeterminate_commits_error_like() {
        let error = confirmed_passkey_prune(&MutationOutcome::CommitIndeterminate(3))
            .expect_err("an unconfirmed cleanup is not successful");
        assert!(
            error
                .to_string()
                .contains("commit acknowledgement was indeterminate")
        );
    }

    /// Leaves `count` dead letters behind, terminated at `now`.
    async fn bury_letters(env: &TestEnv, count: usize, now: UtcInstant) {
        let letters = (0..count).map(|_| letter("a")).collect();
        let failure = FailureClass::Rejected.into();
        bury::<Letter>(env.job_queue(), &env.write_scope(), letters, failure, now).await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn job_cleanup_deletes_dead_letters_past_retention(#[case] backend: Backend) {
        let env = backend.setup().await;
        let terminal_at: UtcInstant = "2026-11-01T12:00:00Z".parse().unwrap();
        bury_letters(&env, 2, terminal_at).await;
        let retained: UtcInstant = "2026-11-02T12:00:00Z".parse().unwrap();
        bury_letters(&env, 1, retained).await;

        let (guard, output) = trace_capture();
        let now = "2026-11-08T12:00:00Z".parse().unwrap();
        let stores = successful_stores(now);
        maintenance(stores.0, stores.1, stores.2, stores.3)
            .with_job_queue(env.job_queue(), env.write_scope())
            .run_at(now)
            .await;
        drop(guard);

        let trace = trace_text(&output);
        assert!(
            trace.contains(r#""retention.domain":"job_queue","pruned":2"#),
            "{trace}"
        );
        let left = "SELECT COUNT(*) FROM job_queue";
        assert_eq!(env.base.pool().scalar_i64(left).await.unwrap(), 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn job_cleanup_failure_is_isolated_redacted_and_retried(#[case] backend: Backend) {
        let env = backend.setup().await;
        let terminal_at: UtcInstant = "2026-11-01T12:00:00Z".parse().unwrap();
        bury_letters(&env, 1, terminal_at).await;
        fail_job_writes(&env, JobWrite::Delete).await;
        let now = "2026-11-30T12:00:00Z".parse().unwrap();
        let stores = successful_stores(now);
        let service = maintenance(stores.0, stores.1, stores.2, stores.3)
            .with_job_queue(env.job_queue(), env.write_scope());
        let (guard, output) = trace_capture();
        service.run_at(now).await;
        drop(guard);
        let trace = trace_text(&output);
        assert!(trace.contains("job cleanup failed"), "{trace}");
        assert!(
            trace.contains(r#""retention.domain":"feed_events","pruned":5"#),
            "{trace}"
        );
        assert!(!trace.contains("secret payload"), "{trace}");

        mend_job_writes(&env).await;
        service.run_at(now).await;
        let left = "SELECT COUNT(*) FROM job_queue";
        assert_eq!(env.base.pool().scalar_i64(left).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn run_at_composes_passkey_cleanup_with_every_existing_domain() {
        let now = "2026-09-13T12:00:00Z".parse().unwrap();
        let stores = successful_stores(now);
        let mut passkeys = MockPasskeyStorage::new();
        passkeys
            .expect_prune_ceremonies()
            .withf(move |_, actual_now, batch_size| {
                *actual_now == now && *batch_size == RowLimit::at_most(100)
            })
            .times(1)
            .returning(|_, _, _| Box::pin(async { Ok(3) }));
        DatabaseMaintenance::new(
            Arc::new(stores.0),
            Arc::new(stores.1),
            Arc::new(stores.2),
            Arc::new(stores.3),
        )
        .with_passkeys(Arc::new(passkeys), mock_write_scope())
        .run_at(now)
        .await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn browser_cleanup_database_failure_isolated_and_retried(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(env.users(), env.write_scope())
            .await
            .user_id;
        let sessions = env.sessions();
        storage::test_support::run_confirmed(
            &env.write_scope(),
            "retention Session fixture",
            |transaction| {
                Box::pin(async move {
                    for kind in [
                        storage::SessionKind::Browser,
                        storage::SessionKind::Machine,
                        storage::SessionKind::Unknown,
                    ] {
                        sessions
                            .create_session(
                                transaction,
                                user_id,
                                &common::test_support::parse_session_label("retention"),
                                kind,
                            )
                            .await?;
                    }
                    Ok::<_, SqlxError>(())
                })
            },
        )
        .await;
        env.base
            .pool()
            .execute("UPDATE sessions SET last_used_at = '2026-01-01T00:00:00.000000000Z'")
            .await
            .unwrap();
        if matches!(backend, Backend::Postgres) {
            env.base.pool().execute("CREATE FUNCTION fail_browser_cleanup() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected cleanup failure'; END $$").await.unwrap();
        }
        let install = match backend {
            Backend::Sqlite => {
                "CREATE TRIGGER fail_browser_cleanup BEFORE DELETE ON sessions BEGIN SELECT RAISE(ABORT, 'injected cleanup failure'); END"
            }
            Backend::Postgres => {
                "CREATE TRIGGER fail_browser_cleanup BEFORE DELETE ON sessions FOR EACH ROW EXECUTE FUNCTION fail_browser_cleanup()"
            }
        };
        env.base.pool().execute(install).await.unwrap();
        let now = "2026-01-31T00:00:00Z".parse().unwrap();
        let stores = successful_stores(now);
        let mut passkeys = MockPasskeyStorage::new();
        passkeys
            .expect_prune_ceremonies()
            .times(2)
            .returning(|_, _, _| Box::pin(async { Ok(0) }));
        let service = maintenance(stores.0, stores.1, stores.2, stores.3)
            .with_sessions(env.sessions())
            .with_passkeys(Arc::new(passkeys), mock_write_scope());
        service.run_at(now).await;
        assert_eq!(
            env.sessions().list_sessions(user_id).await.unwrap().len(),
            3
        );
        let remove = match backend {
            Backend::Sqlite => "DROP TRIGGER fail_browser_cleanup",
            Backend::Postgres => "DROP TRIGGER fail_browser_cleanup ON sessions",
        };
        env.base.pool().execute(remove).await.unwrap();
        service.run_at(now).await;
        let survivors = env.sessions().list_sessions(user_id).await.unwrap();
        assert_eq!(survivors.len(), 2);
        assert!(
            survivors
                .iter()
                .all(|row| row.kind != storage::SessionKind::Browser)
        );
    }

    // guard:no-backend — domain mocks prove failure isolation, sanitized reporting and retry.
    #[tokio::test]
    async fn browser_cleanup_failure_continues_later_domains_and_retries_next_pass() {
        let now = "2026-10-28T12:00:00Z".parse().unwrap();
        let stores = successful_stores(now);
        let attempts = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&attempts);
        let mut sessions = MockSessionStorage::new();
        sessions
            .expect_prune_expired_browser_sessions()
            .times(2)
            .returning(move |actual| {
                assert_eq!(actual, now);
                if observed.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(SqlxError::Protocol(
                        "secret-token user@example.test".to_owned(),
                    ))
                } else {
                    Ok(1)
                }
            });
        let mut passkeys = MockPasskeyStorage::new();
        passkeys
            .expect_prune_ceremonies()
            .times(2)
            .returning(|_, _, _| Box::pin(async { Ok(0) }));
        let service = maintenance(stores.0, stores.1, stores.2, stores.3)
            .with_sessions(Arc::new(sessions))
            .with_passkeys(Arc::new(passkeys), mock_write_scope());
        let (guard, output) = trace_capture();
        service.run_at(now).await;
        service.run_at(now).await;
        drop(guard);
        let trace = trace_text(&output);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(trace.contains("browser_sessions"), "{trace}");
        assert!(trace.contains("browser Session cleanup failed"), "{trace}");
        assert!(
            !trace.contains("secret-token") && !trace.contains("user@example.test"),
            "{trace}"
        );
    }

    fn successful_stores(
        expected_now: UtcInstant,
    ) -> (
        MockInviteStorage,
        MockEmailVerificationStorage,
        MockPasswordResetStorage,
        MockFeedEventStorage,
    ) {
        let mut invites = MockInviteStorage::new();
        invites
            .expect_prune_invites()
            .withf(move |actual| *actual == expected_now)
            .returning(|_| Ok(2));
        let mut email_verifications = MockEmailVerificationStorage::new();
        email_verifications
            .expect_prune_email_verifications()
            .withf(move |actual| *actual == expected_now)
            .returning(|_| Ok(3));
        let mut password_resets = MockPasswordResetStorage::new();
        password_resets
            .expect_prune_password_resets()
            .withf(move |actual| *actual == expected_now)
            .returning(|_| Ok(4));
        let mut feed_events = MockFeedEventStorage::new();
        feed_events
            .expect_prune_terminal_events()
            .withf(move |actual| *actual == expected_now)
            .returning(|_| Ok(5));
        (invites, email_verifications, password_resets, feed_events)
    }

    // guard:no-backend — storage mocks verify composition-root time and isolation.
    #[tokio::test]
    async fn run_at_freezes_one_instant_for_every_domain() {
        let now: UtcInstant = "2026-08-31T12:00:00Z".parse().expect("fixed instant");
        let stores = successful_stores(now);
        maintenance(stores.0, stores.1, stores.2, stores.3)
            .run_at(now)
            .await;
    }

    // guard:no-backend — storage mocks prove later domains survive an earlier failure.
    #[tokio::test]
    async fn run_at_continues_after_each_domain_failure() {
        let now: UtcInstant = "2026-08-31T12:00:00Z".parse().expect("fixed instant");
        let mut invites = MockInviteStorage::new();
        invites
            .expect_prune_invites()
            .withf(move |actual| *actual == now)
            .times(1)
            .returning(|_| Err(SqlxError::PoolClosed));
        let mut email_verifications = MockEmailVerificationStorage::new();
        email_verifications
            .expect_prune_email_verifications()
            .withf(move |actual| *actual == now)
            .times(1)
            .returning(|_| Err(SqlxError::PoolClosed));
        let mut password_resets = MockPasswordResetStorage::new();
        password_resets
            .expect_prune_password_resets()
            .withf(move |actual| *actual == now)
            .times(1)
            .returning(|_| Err(SqlxError::PoolClosed));
        let mut feed_events = MockFeedEventStorage::new();
        feed_events
            .expect_prune_terminal_events()
            .withf(move |actual| *actual == now)
            .times(1)
            .returning(|_| Err(FeedEventError::Db(SqlxError::PoolClosed)));

        let mut sessions = MockSessionStorage::new();
        sessions
            .expect_prune_expired_browser_sessions()
            .withf(move |actual| *actual == now)
            .times(1)
            .returning(|_| Ok(1));
        maintenance(invites, email_verifications, password_resets, feed_events)
            .with_sessions(Arc::new(sessions))
            .run_at(now)
            .await;
    }
    // guard:no-backend — mocks prove a swallowed failure remains eligible next run.
    #[tokio::test]
    async fn failed_domain_is_retried_on_the_next_run() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let invite_attempts = Arc::clone(&attempts);
        let mut invites = MockInviteStorage::new();
        invites.expect_prune_invites().times(2).returning(move |_| {
            if invite_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(SqlxError::PoolClosed)
            } else {
                Ok(0)
            }
        });
        let mut email_verifications = MockEmailVerificationStorage::new();
        email_verifications
            .expect_prune_email_verifications()
            .times(2)
            .returning(|_| Ok(0));
        let mut password_resets = MockPasswordResetStorage::new();
        password_resets
            .expect_prune_password_resets()
            .times(2)
            .returning(|_| Ok(0));
        let mut feed_events = MockFeedEventStorage::new();
        feed_events
            .expect_prune_terminal_events()
            .times(2)
            .returning(|_| Ok(0));
        let maintenance = maintenance(invites, email_verifications, password_resets, feed_events);

        let first: UtcInstant = "2026-08-31T12:00:00Z".parse().expect("first instant");
        let second: UtcInstant = "2026-09-01T12:00:00Z".parse().expect("second instant");
        maintenance.run_at(first).await;
        maintenance.run_at(second).await;

        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    // guard:no-backend — failing storage mocks prove maintenance is startup-best-effort.
    #[tokio::test]
    async fn start_survives_database_cleanup_failures() {
        let mut invites = MockInviteStorage::new();
        invites
            .expect_prune_invites()
            .times(1)
            .returning(|_| Err(SqlxError::PoolClosed));
        let mut email_verifications = MockEmailVerificationStorage::new();
        email_verifications
            .expect_prune_email_verifications()
            .times(1)
            .returning(|_| Err(SqlxError::PoolClosed));
        let mut password_resets = MockPasswordResetStorage::new();
        password_resets
            .expect_prune_password_resets()
            .times(1)
            .returning(|_| Err(SqlxError::PoolClosed));
        let mut feed_events = MockFeedEventStorage::new();
        feed_events
            .expect_prune_terminal_events()
            .times(1)
            .returning(|_| Err(FeedEventError::Db(SqlxError::PoolClosed)));

        let worker = maintenance(invites, email_verifications, password_resets, feed_events)
            .start(Duration::from_mins(1))
            .await
            .expect("cleanup failures must not fail worker startup");
        worker.shutdown().await;
    }

    // guard:no-backend — mock storage proves the startup run and the daily cadence.
    #[tokio::test(start_paused = true)]
    async fn start_runs_immediately_then_at_every_interval() {
        let calls = Arc::new(AtomicUsize::new(0));
        let invite_calls = Arc::clone(&calls);
        let mut invites = MockInviteStorage::new();
        invites.expect_prune_invites().returning(move |_| {
            invite_calls.fetch_add(1, Ordering::SeqCst);
            Ok(0)
        });
        let mut email_verifications = MockEmailVerificationStorage::new();
        email_verifications
            .expect_prune_email_verifications()
            .returning(|_| Ok(0));
        let mut password_resets = MockPasswordResetStorage::new();
        password_resets
            .expect_prune_password_resets()
            .returning(|_| Ok(0));
        let mut feed_events = MockFeedEventStorage::new();
        feed_events
            .expect_prune_terminal_events()
            .returning(|_| Ok(0));

        let worker = maintenance(invites, email_verifications, password_resets, feed_events)
            .start(DATABASE_MAINTENANCE_INTERVAL)
            .await
            .expect("start maintenance worker");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        time::sleep(Duration::from_hours(23)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        time::sleep(Duration::from_hours(2)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        time::sleep(Duration::from_hours(24)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        worker.shutdown().await;
    }

    // guard:no-backend — rejected before any storage call.
    #[tokio::test]
    async fn start_rejects_a_zero_interval() {
        let error = maintenance(
            MockInviteStorage::new(),
            MockEmailVerificationStorage::new(),
            MockPasswordResetStorage::new(),
            MockFeedEventStorage::new(),
        )
        .start(Duration::ZERO)
        .await
        .err()
        .expect("a zero interval must be rejected");
        assert_eq!(
            error.to_string(),
            "database maintenance interval must be non-zero"
        );
    }

    #[test]
    fn report_cleanup_logs_a_bounded_successful_domain_result() {
        let (guard, output) = trace_capture();

        report_cleanup(Domain::Invites, Ok::<u64, std::io::Error>(3));

        drop(guard);
        let trace = trace_text(&output);
        assert_eq!(
            trace
                .matches(r#""message":"database.maintenance.completed""#)
                .count(),
            1,
            "trace: {trace}"
        );
        assert!(
            trace.contains(r#""retention.domain":"invites""#),
            "trace: {trace}"
        );
        assert!(trace.contains(r#""pruned":3"#), "trace: {trace}");
        assert!(
            !trace.contains(r#""error":"#),
            "a successful cleanup must not produce an error field: {trace}"
        );
    }
    #[test]
    fn report_cleanup_emits_passkey_ceremony_telemetry() {
        let (guard, output) = trace_capture();

        report_cleanup(Domain::PasskeyCeremonies, Ok::<u64, std::io::Error>(4));

        drop(guard);
        let trace = trace_text(&output);
        assert!(
            trace.contains(r#""retention.domain":"passkey_ceremonies""#),
            "trace: {trace}"
        );
        assert!(trace.contains(r#""pruned":4"#), "trace: {trace}");
    }

    #[test]
    fn report_cleanup_reports_a_bounded_failure_once() {
        let (guard, output) = trace_capture();

        report_cleanup(
            Domain::FeedEvents,
            Err::<u64, _>(std::io::Error::other("cleanup storage unavailable")),
        );

        drop(guard);
        let trace = trace_text(&output);
        assert_eq!(
            trace
                .matches(r#""message":"error swallowed after reporting""#)
                .count(),
            1,
            "failure must produce exactly one warning: {trace}"
        );
        assert!(
            !trace.contains("database.maintenance.failed"),
            "the swallowed-error reporter owns the warning: {trace}"
        );
        assert!(
            trace.contains(r#""error.source":"cleanup storage unavailable""#),
            "trace: {trace}"
        );
        assert_eq!(
            trace
                .matches(r#""error.context":"server.maintenance""#)
                .count(),
            1,
            "failure must be reported once: {trace}"
        );
        assert!(
            trace.contains(r#""error.kind":"storage""#),
            "trace: {trace}"
        );
        assert!(
            trace.contains(r#""error.class":"transient""#),
            "trace: {trace}"
        );
        assert!(
            trace.contains(r#""error.disposition":"swallowed""#),
            "trace: {trace}"
        );
        assert!(
            !trace.contains("http://") && !trace.contains("user@"),
            "bounded maintenance reporting must not include fixture PII: {trace}"
        );
    }

    #[test]
    fn production_cadence_is_exactly_daily() {
        assert_eq!(DATABASE_MAINTENANCE_INTERVAL.as_secs(), 86_400);
    }
}
