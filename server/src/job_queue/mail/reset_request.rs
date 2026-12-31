//! Turns a password-reset request into reset mail for each user it names, and
//! logs, with its identifier, a request that leads to no mail.

use std::sync::Arc;

use async_trait::async_trait;
use common::{password_reset::PasswordResetIdentifier, time::UtcInstant};
use storage::{
    UserStorage, WriteScope,
    job_queue::{Failure, FailureClass, JobAttempts, JobQueue, UnencodableJob},
    mail_jobs::{PasswordResetMail, PasswordResetRequest},
};

use super::{courier, schedule::BACKOFFS};
use crate::job_queue::{Backoffs, Handler, write};

/// Handles [`PasswordResetRequest`].
pub struct ResetRequestHandler {
    users: Arc<dyn UserStorage>,
    jobs: Arc<dyn JobQueue>,
    write_scope: WriteScope,
    clock: fn() -> UtcInstant,
}

impl ResetRequestHandler {
    #[must_use]
    pub fn new(
        users: Arc<dyn UserStorage>,
        jobs: Arc<dyn JobQueue>,
        write_scope: WriteScope,
        clock: fn() -> UtcInstant,
    ) -> Self {
        Self {
            users,
            jobs,
            write_scope,
            clock,
        }
    }
}

#[async_trait]
impl Handler for ResetRequestHandler {
    type Job = PasswordResetRequest;
    const SCHEDULE: Backoffs = BACKOFFS;

    /// Enqueues mail for every user the identifier names whose address is
    /// verified, all of them or none. Without one it writes nothing, and logs
    /// whether the identifier named no account or none with a verified address.
    async fn perform(
        &self,
        job: &PasswordResetRequest,
        _attempt: JobAttempts,
    ) -> Result<(), Failure> {
        let matched = match &job.identifier {
            PasswordResetIdentifier::Username(username) => self
                .users
                .get_user_by_username(username)
                .await
                .map(|user| user.into_iter().collect()),
            PasswordResetIdentifier::Email(email) => self.users.get_users_by_email(email).await,
        }
        .map_err(courier::storage_failure)?;
        let reason = if matched.is_empty() {
            "no_account"
        } else {
            "no_verified_address"
        };
        let now = (self.clock)();
        let mail = matched
            .into_iter()
            .filter(|user| user.email.is_some() && user.email_verified.is_verified())
            .map(|user| {
                PasswordResetMail {
                    user_id: user.user_id,
                }
                .new_job(now)
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(unencodable)?;
        if mail.is_empty() {
            // The request completes and stores nothing, so only this event lets
            // an operator see who was asked for.
            let identifier = String::from(job.identifier.clone());
            tracing::info!(
                message = "password_reset.request.unmatched",
                %identifier,
                reason,
            );
            return Ok(());
        }
        let jobs = Arc::clone(&self.jobs);
        // One batch, so that the users of a shared address get mail all or none.
        // Running again cannot duplicate mail that is still pending, which the
        // user's key replaces.
        write(
            &self.write_scope,
            |error| courier::storage_failure(error),
            move |transaction| {
                Box::pin(async move {
                    jobs.enqueue_many(transaction, mail, now)
                        .await
                        .map_err(courier::storage_failure)
                })
            },
        )
        .await
    }
}

/// A failure inside the server itself: a reset mail with no JSON form.
fn unencodable(error: UnencodableJob) -> Failure {
    FailureClass::Internal.diagnosed(error)
}

#[cfg(test)]
mod tests {
    use common::{
        ids::UserId,
        test_support::{parse_email, parse_username},
    };
    use rstest::*;
    use rstest_reuse::*;
    use serde_json::{Value, json};
    use storage::{
        EmailVerified, MockUserStorage, UserRecord,
        job_queue::{JobError, MockJobQueue},
        test_support::{
            Backend, SeedUser, TestEnv, backends, job_queue::Fixture, job_selection,
            mock_write_scope, user_record, write_scope_with_commit_acknowledgement_loss,
        },
    };

    use super::*;
    use crate::{
        job_queue::mail::fixture,
        test_support::{trace_capture, trace_events, trace_text},
    };

    fn handler(env: &TestEnv, write_scope: WriteScope) -> ResetRequestHandler {
        ResetRequestHandler::new(env.users(), env.job_queue(), write_scope, UtcInstant::now)
    }

    async fn run(env: &TestEnv, identifier: PasswordResetIdentifier) -> Result<(), Failure> {
        let handler = handler(env, env.write_scope());
        fixture::run(&handler, PasswordResetRequest { identifier }).await
    }

    /// Seeds a user with `address` and returns its id and the identifier naming it.
    async fn seed(
        env: &TestEnv,
        address: &str,
        verified: EmailVerified,
    ) -> (UserId, PasswordResetIdentifier) {
        let user = SeedUser::new()
            .email(address, verified)
            .seed(env.users(), env.write_scope())
            .await;
        (
            user.user_id,
            PasswordResetIdentifier::Username(user.username),
        )
    }

    /// The users whose reset mail is pending, in id order.
    async fn mailed(fixture: &Fixture) -> Vec<UserId> {
        let claimed = fixture
            .claim(
                vec![job_selection::<PasswordResetMail>()],
                10,
                UtcInstant::now(),
            )
            .await;
        let mut users: Vec<_> = claimed
            .jobs
            .iter()
            .map(|job| job.decode::<PasswordResetMail>().expect("payload").user_id)
            .collect();
        users.sort();
        users
    }

    fn email(address: &str) -> PasswordResetIdentifier {
        PasswordResetIdentifier::Email(parse_email(address))
    }

    #[apply(backends)]
    #[tokio::test]
    async fn reset_mail_is_enqueued_for_each_verified_user_the_identifier_names(
        #[case] backend: Backend,
    ) {
        let fixture = Fixture::new(backend).await;
        let env = &fixture.env;
        let shared = "shared@example.com";
        let (first, by_username) = seed(env, shared, EmailVerified::VERIFIED).await;
        seed(env, shared, EmailVerified::VERIFIED).await;
        seed(env, shared, EmailVerified::UNVERIFIED).await;
        seed(env, "other@example.com", EmailVerified::VERIFIED).await;

        run(env, by_username).await.expect("performed");
        assert_eq!(mailed(&fixture).await, [first]);

        let fixture = Fixture::new(backend).await;
        let env = &fixture.env;
        let mut verified = Vec::new();
        for verification in [
            EmailVerified::VERIFIED,
            EmailVerified::UNVERIFIED,
            EmailVerified::VERIFIED,
        ] {
            let (user_id, _) = seed(env, shared, verification).await;
            if verification.is_verified() {
                verified.push(user_id);
            }
        }
        run(env, email(shared)).await.expect("performed");
        assert_eq!(mailed(&fixture).await, verified);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn without_a_user_who_may_be_mailed_no_write_scope_is_opened(#[case] backend: Backend) {
        let fixture = Fixture::new(backend).await;
        // A scope over a closed pool cannot be opened.
        let write_scope = fixture.env.write_scope();
        fixture.env.base.close_pool().await;
        let perform = async |user: Option<UserRecord>| {
            let mut users = MockUserStorage::new();
            users
                .expect_get_user_by_username()
                .return_once(move |_| Ok(user));
            let handler = ResetRequestHandler::new(
                Arc::new(users),
                Arc::new(MockJobQueue::new()),
                write_scope.clone(),
                UtcInstant::now,
            );
            let identifier = PasswordResetIdentifier::Username(parse_username("alice"));
            fixture::run(&handler, PasswordResetRequest { identifier }).await
        };
        let shared = "shared@example.com";
        perform(None).await.expect("absent");
        let unverified = user_record(1, shared, EmailVerified::UNVERIFIED);
        perform(Some(unverified)).await.expect("unverified");
        let mut without = user_record(1, shared, EmailVerified::VERIFIED);
        without.email = None;
        perform(Some(without)).await.expect("no address");
        let verified = user_record(1, shared, EmailVerified::VERIFIED);
        let opened = perform(Some(verified)).await.expect_err("closed");
        assert_eq!(opened.class, FailureClass::Storage);
    }

    // A rerun after an unacknowledged commit, whose mail is still pending, leaves
    // one mail for the user.
    #[apply(backends)]
    #[tokio::test]
    async fn an_unacknowledged_commit_is_retried_without_duplicating_pending_mail(
        #[case] backend: Backend,
    ) {
        let fixture = Fixture::new(backend).await;
        let env = &fixture.env;
        let (user_id, by_username) = seed(env, "alice@example.com", EmailVerified::VERIFIED).await;
        let lossy = handler(
            env,
            write_scope_with_commit_acknowledgement_loss(&env.write_scope()),
        );
        let job = PasswordResetRequest {
            identifier: by_username.clone(),
        };
        let failure = fixture::run(&lossy, job).await.expect_err("retried");
        assert_eq!(failure.class, FailureClass::Storage);
        run(env, by_username).await.expect("performed");
        assert_eq!(mailed(&fixture).await, [user_id]);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_failed_lookup_or_enqueue_is_retried(#[case] backend: Backend) {
        let fixture = Fixture::new(backend).await;
        let env = &fixture.env;
        let (_, by_username) = seed(env, "alice@example.com", EmailVerified::VERIFIED).await;
        env.execute_raw_sql("DROP TABLE job_queue").await;
        let enqueue = run(env, by_username.clone()).await.expect_err("no table");
        assert_eq!(enqueue.class, FailureClass::Storage);
        env.base.close_pool().await;
        for identifier in [by_username, email("alice@example.com")] {
            let lookup = run(env, identifier).await.expect_err("closed");
            assert_eq!(lookup.class, FailureClass::Storage);
            assert!(lookup.diagnostic.is_some());
        }
    }

    #[test]
    fn a_mail_that_cannot_be_encoded_is_an_internal_failure() {
        let failure = unencodable(UnencodableJob);
        assert_eq!(failure.class, FailureClass::Internal);
        let diagnostic = failure.diagnostic.expect("a diagnostic");
        assert_eq!(diagnostic.as_str(), "a job could not be encoded");
    }

    /// Performs a request for `identifier`, which names the users `found`, and
    /// returns the fields of each unmatched event it emitted.
    async fn unmatched(identifier: &str, found: Vec<UserRecord>) -> Vec<Value> {
        let mut users = MockUserStorage::new();
        let first = found.first().cloned();
        users
            .expect_get_user_by_username()
            .return_once(move |_| Ok(first));
        users
            .expect_get_users_by_email()
            .return_once(move |_| Ok(found));
        let mut jobs = MockJobQueue::new();
        jobs.expect_enqueue_many().returning(|_, _, _| Ok(()));
        let handler = ResetRequestHandler::new(
            Arc::new(users),
            Arc::new(jobs),
            mock_write_scope(),
            UtcInstant::now,
        );
        let (trace, output) = trace_capture();
        let job = PasswordResetRequest {
            identifier: identifier.parse().expect("identifier"),
        };
        fixture::run(&handler, job).await.expect("performed");
        drop(trace);
        trace_events(
            &output,
            "jaunder::job_queue::mail::reset_request",
            "password_reset.request.unmatched",
        )
    }

    // guard:no-backend — mocks say whom each identifier names.
    #[tokio::test]
    async fn a_request_that_leads_to_no_mail_is_logged_with_its_identifier_and_why() {
        let shared = "alice@example.com";
        let unverified = user_record(1, shared, EmailVerified::UNVERIFIED);
        let mut without = user_record(2, shared, EmailVerified::VERIFIED);
        without.email = None;
        let verified = user_record(3, shared, EmailVerified::VERIFIED);
        let cases = [
            ("alice", Vec::new(), Some(("alice", "no_account"))),
            // As the payload spells it.
            (
                "Alice@Example.COM",
                Vec::new(),
                Some(("Alice@example.com", "no_account")),
            ),
            (
                "alice",
                vec![unverified.clone()],
                Some(("alice", "no_verified_address")),
            ),
            (
                shared,
                vec![unverified, without],
                Some((shared, "no_verified_address")),
            ),
            (shared, vec![verified], None),
        ];
        for (identifier, found, logged) in cases {
            let expected = logged
                .map(|(identifier, reason)| json!({ "identifier": identifier, "reason": reason }));
            let expected: Vec<_> = expected.into_iter().collect();
            assert_eq!(unmatched(identifier, found).await, expected, "{identifier}");
        }
    }

    // guard:no-backend — mocks count the batches.
    #[tokio::test]
    async fn the_users_of_a_shared_address_are_enqueued_in_one_batch() {
        let mut users = MockUserStorage::new();
        users.expect_get_users_by_email().return_once(|_| {
            Ok([1, 2, 3]
                .map(|id| user_record(id, "shared@example.com", EmailVerified::VERIFIED))
                .into())
        });
        let mut jobs = MockJobQueue::new();
        jobs.expect_enqueue_many()
            .withf(|_, jobs, _| jobs.len() == 3)
            .times(1)
            .returning(|_, _, _| Ok(()));
        let handler = ResetRequestHandler::new(
            Arc::new(users),
            Arc::new(jobs),
            mock_write_scope(),
            UtcInstant::now,
        );
        let job = PasswordResetRequest {
            identifier: email("shared@example.com"),
        };
        fixture::run(&handler, job).await.expect("performed");
    }

    // guard:no-backend — mocks inject both failures.
    #[rstest]
    #[case::lookup(true)]
    #[case::enqueue(false)]
    #[tokio::test]
    async fn a_failure_is_traced_without_the_identifier(#[case] in_lookup: bool) {
        let failure = || sqlx::Error::Protocol("distinctive@example.com".to_owned());
        for identifier in ["distinctive-name", "distinctive@example.com"] {
            let found = move || {
                if in_lookup {
                    Err(failure())
                } else {
                    Ok(user_record(
                        1,
                        "distinctive@example.com",
                        EmailVerified::VERIFIED,
                    ))
                }
            };
            let mut users = MockUserStorage::new();
            users
                .expect_get_user_by_username()
                .returning(move |_| found().map(Some));
            users
                .expect_get_users_by_email()
                .returning(move |_| found().map(|user| vec![user]));
            let mut jobs = MockJobQueue::new();
            jobs.expect_enqueue_many()
                .returning(move |_, _, _| Err(JobError::Db(failure())));
            let handler = ResetRequestHandler::new(
                Arc::new(users),
                Arc::new(jobs),
                mock_write_scope(),
                UtcInstant::now,
            );
            let (trace, output) = trace_capture();
            let job = PasswordResetRequest {
                identifier: identifier.parse().expect("identifier"),
            };
            let failed = fixture::run(&handler, job).await.expect_err("failed");
            drop(trace);

            // Only the stored diagnostic may quote it.
            let diagnostic = failed.diagnostic.as_ref().expect("a diagnostic");
            assert!(diagnostic.as_str().contains("distinctive"));
            let trace = trace_text(&output);
            assert!(trace.contains("server.job_queue.mail.storage"), "{trace}");
            assert!(!trace.contains("distinctive"), "{trace}");
        }
    }
}
