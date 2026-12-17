//! Password-reset vertical — API surface: the reset `#[server]` endpoints and
//! their wire arg types (ADR-0070). Re-exported from `mod.rs`.

#[cfg(feature = "server")]
use {
    crate::error::{self, InternalError},
    common::time::UtcInstant,
    host::{
        metrics::{self, PasswordResetEvent},
        password,
    },
    leptos::prelude::*,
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

/// Stores the request as a job and answers the same whoever it names: nothing
/// here may depend on an account, or wait for work that does. The job looks the
/// accounts up.
#[macros::server(skip_all)]
pub async fn request(identifier: PasswordResetIdentifier) -> WebResult<()> {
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
    use common::test_support::{parse_email, parse_username};
    use std::sync::{Mutex, PoisonError};
    use storage::{job_queue::MockJobQueue, test_support::mock_write_scope};

    #[test]
    fn password_reset_indeterminate_outcome_preserves_uncertainty_and_erases_consumption() {
        let outcome = finalize_password_reset(&MutationOutcome::CommitIndeterminate(
            common::ids::UserId::from(42),
        ));

        assert!(matches!(outcome, MutationOutcome::CommitIndeterminate(())));
    }

    // guard:no-backend — the context holds nothing but a write scope and the queue,
    // so a request that read an account, the site or a mailer would panic.
    #[tokio::test]
    async fn a_request_only_enqueues_one_job() {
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
        provide_context(mock_write_scope());
        provide_context(Arc::new(jobs) as Arc<dyn JobQueue>);
        let identifiers = [
            PasswordResetIdentifier::Username(parse_username("alice")),
            PasswordResetIdentifier::Email(parse_email("nobody@example.com")),
        ];
        for identifier in identifiers {
            assert_eq!(request(identifier).await, Ok(()));
        }
        assert_eq!(*enqueued.lock().expect("enqueued"), [1, 1]);
        drop(owner);
    }
}
