//! Password-reset vertical — API surface: the reset `#[server]` endpoints and
//! their wire arg types (ADR-0070). Re-exported from `mod.rs`.

#[cfg(feature = "server")]
use {
    super::PasswordResetAdmission,
    crate::error::{self, InternalError},
    axum::http::{HeaderName, HeaderValue},
    common::time::UtcInstant,
    host::{
        metrics::{self, PasswordResetEvent},
        password,
    },
    leptos::prelude::*,
    leptos_axum::ResponseOptions,
    std::sync::Arc,
    storage::{
        PasswordResetStorage, SessionStorage, UserStorage, WriteScope, account_mutations,
        job_queue::JobQueue, mail_jobs::PasswordResetRequest,
    },
};

use crate::error::WebResult;
// `PasswordResetIdentifier` / `ProfferedPassword` / `RawToken` are ungated: they type
// request wire arguments, so generated inputs reference them on both client and
// server builds.
use common::password_reset::PasswordResetIdentifier;
use common::{MutationOutcome, password::ProfferedPassword, token::RawToken};

#[cfg(feature = "server")]
fn finalize_password_reset(outcome: &MutationOutcome<common::ids::UserId>) -> MutationOutcome<()> {
    match outcome {
        MutationOutcome::Confirmed(user_id) => {
            tracing::info!(
                credential.kind = "password_reset",
                credential.outcome = "consumed",
                user.id = %user_id,
                "credential consumed"
            );
            metrics::password_reset(PasswordResetEvent::Completed);
            MutationOutcome::Confirmed(())
        }
        MutationOutcome::CommitIndeterminate(_) => MutationOutcome::CommitIndeterminate(()),
    }
}

/// The response header, fixed for every reset request, by which an operator's
/// fail2ban counts them in Caddy's access log (#2304).
#[cfg(feature = "server")]
const SIGNAL: (HeaderName, HeaderValue) = (
    HeaderName::from_static("jaunder-signal"),
    HeaderValue::from_static("password-reset-request"),
);

/// Stores the request as a job and answers the same whoever it names: nothing
/// here may depend on an account, or wait for work that does. The job looks the
/// accounts up.
#[macros::server(skip_all)]
pub async fn request(identifier: PasswordResetIdentifier) -> WebResult<()> {
    let (name, value) = SIGNAL;
    expect_context::<ResponseOptions>().insert_header(name, value);
    // Before the write, so that a flood costs no write and no queued job.
    if !expect_context::<Arc<PasswordResetAdmission>>().admit() {
        return Err(InternalError::rate_limited(
            "Too many password-reset requests right now. Try again in a few minutes.",
        ));
    }
    let write_scope = expect_context::<WriteScope>();
    let jobs = expect_context::<Arc<dyn JobQueue>>();
    let now = UtcInstant::now();
    let job = PasswordResetRequest { identifier }
        .new_job(now)
        .map_err(InternalError::server)?;
    // A commit that may have taken effect is answered as one that did: the
    // requester who sees no mail asks again.
    write_scope
        .run(|transaction| {
            Box::pin(async move {
                jobs.enqueue_many(transaction, vec![job], now)
                    .await
                    .map_err(InternalError::storage)
            })
        })
        .await
        .map_err(error::from_write_scope_error)?;
    Ok(())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ConfirmPasswordResetRequest {
    pub token: RawToken,
    pub new_password: ProfferedPassword,
}

#[macros::server(skip_all)]
pub async fn confirm(request: ConfirmPasswordResetRequest) -> WebResult<MutationOutcome<()>> {
    let ConfirmPasswordResetRequest {
        token,
        new_password,
    } = request;
    let write_scope = expect_context::<WriteScope>();
    let password_resets = expect_context::<Arc<dyn PasswordResetStorage>>();
    let users = expect_context::<Arc<dyn UserStorage>>();
    let sessions = expect_context::<Arc<dyn SessionStorage>>();

    // `new_password` is the inbound-secret twin (ADR-0063); convert into the
    // serde-free domain `Password` at the boundary. `token` is a `RawToken` wire
    // arg — its serde bridge already rejected a malformed shape on decode.
    let password = password::Password::try_from(new_password)?;

    let outcome = write_scope
        .run(|transaction| {
            Box::pin(async move {
                account_mutations::confirm_password_reset(
                    transaction,
                    password_resets.as_ref(),
                    users.as_ref(),
                    sessions.as_ref(),
                    &token,
                    &password,
                )
                .await
                .map_err(Into::into)
            })
        })
        .await
        .map_err(error::from_write_scope_error)?;
    Ok(finalize_password_reset(&outcome))
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use crate::error::WebError;
    use common::test_support::{parse_email, parse_username};
    use std::sync::{Mutex, PoisonError};
    use storage::{
        job_queue::{JobError, MockJobQueue},
        test_support::mock_write_scope,
    };

    #[test]
    fn password_reset_indeterminate_outcome_preserves_uncertainty_and_erases_consumption() {
        let outcome = finalize_password_reset(&MutationOutcome::CommitIndeterminate(
            common::ids::UserId::from(42),
        ));

        assert!(matches!(outcome, MutationOutcome::CommitIndeterminate(())));
    }

    /// Provides a request's context: a write scope, `jobs`, a limit of `burst`
    /// and fresh response options, which it returns.
    fn provide_request_context(jobs: MockJobQueue, burst: u32) -> ResponseOptions {
        let response = ResponseOptions::default();
        provide_context(response.clone());
        provide_context(mock_write_scope());
        provide_context(Arc::new(jobs) as Arc<dyn JobQueue>);
        provide_context(Arc::new(PasswordResetAdmission::with_burst(burst)));
        response
    }

    fn signalled(response: &ResponseOptions) -> bool {
        let (name, value) = SIGNAL;
        response
            .0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .headers
            .get(name)
            == Some(&value)
    }

    fn identifiers() -> [PasswordResetIdentifier; 2] {
        [
            PasswordResetIdentifier::Username(parse_username("alice")),
            PasswordResetIdentifier::Email(parse_email("nobody@example.com")),
        ]
    }

    // guard:no-backend — the context holds nothing but a write scope, the queue,
    // the limit and the response options, so a request that read an account, the
    // site or a mailer would panic.
    #[tokio::test]
    async fn each_request_takes_one_admission_and_enqueues_one_job_until_the_limit_is_spent() {
        let owner = Owner::new();
        owner.set();
        let enqueued = Arc::new(Mutex::new(Vec::new()));
        let mut jobs = MockJobQueue::new();
        let recorded = Arc::clone(&enqueued);
        jobs.expect_enqueue_many().returning(move |_, jobs, _| {
            recorded
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(jobs.len());
            Ok(())
        });
        let response = provide_request_context(jobs, 2);
        for identifier in identifiers() {
            assert_eq!(request(identifier).await, Ok(()));
            assert!(signalled(&response));
        }
        // Whatever they name, the next requests find the limit spent.
        for identifier in identifiers() {
            let refused = request(identifier).await.expect_err("refused");
            assert_eq!(
                refused,
                WebError::Unavailable {
                    message: "Too many password-reset requests right now. Try again in a few \
                              minutes."
                        .to_owned()
                }
            );
            assert!(signalled(&response));
        }
        assert_eq!(*enqueued.lock().expect("enqueued"), [1, 1]);
        drop(owner);
    }

    // guard:no-backend — the mock queue fails the write.
    #[tokio::test]
    async fn a_failed_write_still_carries_the_signal() {
        let owner = Owner::new();
        owner.set();
        let mut jobs = MockJobQueue::new();
        jobs.expect_enqueue_many()
            .returning(|_, _, _| Err(JobError::Db(sqlx::Error::PoolClosed)));
        let response = provide_request_context(jobs, 1);
        let [identifier, _] = identifiers();
        assert!(request(identifier).await.is_err());
        assert!(signalled(&response));
        drop(owner);
    }
}
