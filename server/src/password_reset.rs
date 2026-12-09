//! Acts on password-reset requests after they have been answered.

use std::sync::Arc;

use common::{password_reset::PasswordResetIdentifier, time::UtcInstant};
use host::error::{self, SwallowedSource};
use storage::{UserStorage, WriteScope, job_queue::JobQueue, mail_jobs};
use tokio_util::task::TaskTracker;
use tracing::instrument::WithSubscriber;
use web::password_reset::PasswordResetAdmission;

/// Looks each request's identifier up in a task of its own and enqueues the mail.
pub struct PasswordResetAdmissions {
    users: Arc<dyn UserStorage>,
    jobs: Arc<dyn JobQueue>,
    write_scope: WriteScope,
    tasks: TaskTracker,
}

impl PasswordResetAdmissions {
    #[must_use]
    pub fn new(
        users: Arc<dyn UserStorage>,
        jobs: Arc<dyn JobQueue>,
        write_scope: WriteScope,
    ) -> Self {
        Self {
            users,
            jobs,
            write_scope,
            tasks: TaskTracker::new(),
        }
    }

    /// Waits for every request admitted so far, including one whose task has not
    /// started.
    pub async fn shutdown(&self) {
        self.tasks.close();
        self.tasks.wait().await;
    }

    /// Whether [`shutdown`](Self::shutdown) has started to wait.
    #[cfg(test)]
    pub(crate) fn is_shutting_down(&self) -> bool {
        self.tasks.is_closed()
    }
}

impl PasswordResetAdmission for PasswordResetAdmissions {
    fn admit(&self, identifier: PasswordResetIdentifier) {
        let users = Arc::clone(&self.users);
        let jobs = Arc::clone(&self.jobs);
        let write_scope = self.write_scope.clone();
        let admission = async move {
            let admitted = mail_jobs::enqueue_password_resets(
                &identifier,
                users.as_ref(),
                jobs,
                &write_scope,
                UtcInstant::now(),
            )
            .await;
            if let Err(error) = admitted {
                // Its text may quote the identifier.
                error::report_swallowed(
                    error.kind(),
                    error.class(),
                    "server.password_reset.admit",
                    SwallowedSource::Redacted,
                );
            }
        };
        // The tracker counts the task from here, not from its first poll.
        self.tasks.spawn(admission.with_current_subscriber());
    }
}

#[cfg(test)]
mod tests {
    use rstest::*;
    use rstest_reuse::*;
    use storage::{
        EmailVerified, MockUserStorage,
        job_queue::{JobError, MockJobQueue},
        test_support::{Backend, SeedUser, backends, mock_write_scope, user_record},
    };

    use super::*;
    use crate::test_support::{trace_capture, trace_text};

    // The test's runtime has one thread, so the task cannot start before shutdown
    // waits for it.
    #[apply(backends)]
    #[tokio::test]
    async fn shutdown_waits_for_a_task_that_has_not_started(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .email("alice@example.com", EmailVerified::VERIFIED)
            .seed(env.users(), env.write_scope())
            .await;
        let admissions =
            PasswordResetAdmissions::new(env.users(), env.job_queue(), env.write_scope());
        admissions.admit(PasswordResetIdentifier::Username(user.username));
        admissions.shutdown().await;
        let jobs = env.base.pool().scalar_i64("SELECT COUNT(*) FROM job_queue");
        assert_eq!(jobs.await.expect("count jobs"), 1);
    }

    // guard:no-backend — mocks inject both failures.
    #[rstest]
    #[case::lookup(true)]
    #[case::enqueue(false)]
    #[tokio::test]
    async fn a_failure_is_reported_once_without_the_identifier(#[case] in_lookup: bool) {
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
            let admissions =
                PasswordResetAdmissions::new(Arc::new(users), Arc::new(jobs), mock_write_scope());
            let (trace, output) = trace_capture();
            admissions.admit(identifier.parse().expect("identifier"));
            admissions.shutdown().await;
            drop(trace);

            let trace = trace_text(&output);
            assert_eq!(
                trace.matches("server.password_reset.admit").count(),
                1,
                "{trace}"
            );
            for field in [
                r#""error.kind":"storage""#,
                r#""error.class":"bug""#,
                r#""error.source":"redacted""#,
            ] {
                assert!(trace.contains(field), "{field} in {trace}");
            }
            assert!(!trace.contains("distinctive"), "{trace}");
        }
    }
}
