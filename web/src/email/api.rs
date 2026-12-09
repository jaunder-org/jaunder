//! Email vertical — API surface: the verification `#[server]` endpoints and
//! their wire types (ADR-0070). Re-exported from `mod.rs`.

#[cfg(feature = "server")]
use {
    crate::auth,
    crate::error::{InternalError, from_write_scope_error},
    crate::mail,
    common::mailer::MailAvailability,
    common::time::UtcInstant,
    leptos::prelude::*,
    std::sync::Arc,
    storage::{
        EmailVerificationStorage, EmailVerified, SiteConfigStorage, UserStorage, WriteScope,
        job_queue::JobQueue, mail_jobs::VerificationMail,
    },
};

use crate::error::WebResult;
// Unconditional: `Email` / `RawToken` are typed `#[server]` arguments, so the generated
// request structs must carry them on both the client (serialize) and server
// (deserialize) sides.
use common::{MutationOutcome, email::Email, token::RawToken};

#[cfg(feature = "server")]
fn finalize_verification(outcome: &MutationOutcome<common::ids::UserId>) -> MutationOutcome<()> {
    match outcome {
        MutationOutcome::Confirmed(user_id) => {
            tracing::info!(
                credential.kind = "email_verification",
                credential.outcome = "consumed",
                user.id = %user_id,
                "credential consumed"
            );
            MutationOutcome::Confirmed(())
        }
        MutationOutcome::CommitIndeterminate(_) => MutationOutcome::CommitIndeterminate(()),
    }
}

/// Enqueues the mail that takes a verification link to `email`, and expires the
/// user's links for other addresses. Requires authentication. The link's token is minted when the mail is sent.
#[macros::server(skip_all)]
pub async fn request_verification(email: Email) -> WebResult<MutationOutcome<()>> {
    // `email` is already validated/normalized: it arrives typed as `Email`, so the
    // arg `Deserialize` ran its `FromStr`. Legitimate clients pre-validate the form
    // field (ADR-0065), so an invalid value only reaches here from a non-browser caller.
    let auth = auth::require_auth().await?;
    let write_scope = expect_context::<WriteScope>();
    let email_verifications = expect_context::<Arc<dyn EmailVerificationStorage>>();
    let jobs = expect_context::<Arc<dyn JobQueue>>();
    let site_config = expect_context::<Arc<dyn SiteConfigStorage>>();
    let mail_availability = expect_context::<MailAvailability>();

    // Refuse at once what could not be mailed.
    mail::require_base_url(&*site_config).await?;
    mail_availability.require()?;

    let now = UtcInstant::now();
    let mail = VerificationMail {
        user_id: auth.user_id,
        address: email,
    };
    let job = mail.new_job(now).map_err(InternalError::server)?;
    write_scope
        .run(|transaction| {
            Box::pin(async move {
                // An earlier link must not verify an address the user has since
                // replaced. The mail's own token does this too, but may wait hours.
                email_verifications
                    .supersede_email_verifications(transaction, mail.user_id, &mail.address)
                    .await
                    .map_err(InternalError::storage)?;
                jobs.enqueue_many(transaction, vec![job], now)
                    .await
                    .map_err(InternalError::storage)
            })
        })
        .await
        .map_err(from_write_scope_error)
}

/// Consumes a verification token and marks the associated email as verified
/// on the user account.
#[macros::server(skip_all)]
pub async fn verify(token: RawToken) -> WebResult<MutationOutcome<()>> {
    let write_scope = expect_context::<WriteScope>();
    let email_verifications = expect_context::<Arc<dyn EmailVerificationStorage>>();
    let users = expect_context::<Arc<dyn UserStorage>>();

    // `token` is a `RawToken` wire arg — its serde bridge already rejected a
    // malformed shape on decode, so no in-body re-parse is needed.
    let outcome = write_scope
        .run(|transaction| {
            Box::pin(async move {
                let consumption = email_verifications
                    .use_email_verification(transaction, &token)
                    .await
                    .map_err(InternalError::storage)?;
                users
                    .set_email(
                        transaction,
                        consumption.user_id,
                        Some(&consumption.email),
                        EmailVerified::VERIFIED,
                    )
                    .await
                    .map_err(InternalError::storage)?;
                Ok(consumption.user_id)
            })
        })
        .await
        .map_err(from_write_scope_error)?;
    Ok(finalize_verification(&outcome))
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::finalize_verification;
    use common::{MutationOutcome, ids::UserId};

    #[test]
    fn verification_indeterminate_outcome_preserves_uncertainty_and_erases_user_id() {
        let outcome =
            finalize_verification(&MutationOutcome::CommitIndeterminate(UserId::from(41)));

        assert!(matches!(outcome, MutationOutcome::CommitIndeterminate(())));
    }
}
