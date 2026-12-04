//! Invites vertical — API surface: the `Info` wire type and the invite
//! `#[server]` endpoints (ADR-0070). Re-exported from `mod.rs`.

#[cfg(feature = "server")]
use {
    crate::auth,
    crate::error::{InternalError, from_write_scope_error as map_write_scope_error},
    crate::mail,
    common::mailer::MailAvailability,
    host::metrics::{self, InviteEvent},
    jiff::ToSpan,
    leptos::prelude::*,
    std::sync::Arc,
    storage::{
        InviteStorage, SiteConfigStorage, UserStorage, WriteScope, job_queue::JobQueue,
        mail_jobs::InvitationMail,
    },
};

use crate::error::WebResult;
use common::{
    MutationOutcome, email::Email, ids::UserId, invite::InviteTtlHours, time::UtcInstant,
};
use serde::{Deserialize, Serialize};

/// Invite metadata returned by [`list`].
///
/// The raw code is deliberately **not** included — a capability token is never sent
/// server→client (#400). Codes are delivered out-of-band (the `jaunder user invite` CLI
/// prints the invitation URL; [`create`] has one emailed).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Info {
    pub created_at: UtcInstant,
    pub expires_at: UtcInstant,
    pub used_at: Option<UtcInstant>,
    pub used_by: Option<UserId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateInviteRequest {
    pub expires_in_hours: Option<InviteTtlHours>,
    pub recipient_email: Email,
}

#[cfg(feature = "server")]
fn invite_expiry(now: UtcInstant, ttl: InviteTtlHours) -> Result<UtcInstant, InternalError> {
    now.checked_add(ttl.value().hours()).map_err(|_| {
        InternalError::server_message("invite expiry is outside application UTC bounds")
    })
}

/// Creates an invite code expiring in `request.expires_in_hours` (default 168 = 7
/// days) and enqueues the mail that takes the invitation link to
/// `request.recipient_email`, which it returns. Requires authentication. The code is
/// never returned to the client (#400) — it is delivered only as the link in the email.
#[macros::server(skip_all)]
pub async fn create(request: CreateInviteRequest) -> WebResult<MutationOutcome<Email>> {
    let CreateInviteRequest {
        expires_in_hours,
        recipient_email,
    } = request;
    let auth = auth::require_auth().await?;
    let site_config = expect_context::<Arc<dyn SiteConfigStorage>>();
    let policy = site_config.get_registration_policy().await?;
    if !policy.requires_invitation() {
        return Err(InternalError::not_found("invites"));
    }

    if !policy.may_issue_invitation(false) {
        let users = expect_context::<Arc<dyn UserStorage>>();
        let Some(user) = users.get_user(auth.user_id).await? else {
            return Err(InternalError::unauthorized("user does not exist"));
        };
        if !policy.may_issue_invitation(user.is_operator.is_operator()) {
            return Err(InternalError::forbidden("invitation authority required"));
        }
    }

    let write_scope = expect_context::<WriteScope>();
    let invites = expect_context::<Arc<dyn InviteStorage>>();
    let jobs = expect_context::<Arc<dyn JobQueue>>();
    let mail_availability = expect_context::<MailAvailability>();

    // Refuse at once what could not be mailed. The recipient is already a validated
    // `Email` — the typed `#[server]` arg rejects a malformed address at decode time
    // (ADR-0065), so no in-handler parse is needed.
    mail::require_base_url(&*site_config).await?;
    mail_availability.require()?;

    let now = UtcInstant::now();
    let ttl = expires_in_hours.unwrap_or_default();
    let expires_at = invite_expiry(now, ttl)?;

    // One transaction, so that no invitation is left without its mail.
    let outcome = write_scope
        .run(|transaction| {
            Box::pin(async move {
                let mail = InvitationMail {
                    code: invites
                        .create_invite(transaction, expires_at)
                        .await
                        .map_err(InternalError::storage)?,
                    recipient: recipient_email,
                    ttl,
                };
                let job = mail
                    .new_job_expiring(expires_at)
                    .map_err(InternalError::server)?;
                jobs.enqueue_many(transaction, vec![job], now)
                    .await
                    .map_err(InternalError::storage)?;
                Ok(mail.recipient)
            })
        })
        .await
        .map_err(map_write_scope_error)?;
    if matches!(&outcome, MutationOutcome::Confirmed(_)) {
        metrics::invite(InviteEvent::Created);
    }
    Ok(outcome)
}

/// Returns invite metadata (never the raw codes) under an invitation registration policy.
#[macros::server]
pub async fn list() -> WebResult<Vec<Info>> {
    auth::require_operator().await?;
    let site_config = expect_context::<Arc<dyn SiteConfigStorage>>();
    let policy = site_config.get_registration_policy().await?;
    if !policy.may_list_invitations(true) {
        return Err(InternalError::not_found("invites"));
    }

    let invites = expect_context::<Arc<dyn InviteStorage>>();
    let records = invites.list_invites().await?;
    Ok(records
        .into_iter()
        .map(|r| Info {
            created_at: r.created_at,
            expires_at: r.expires_at,
            used_at: r.used_at,
            used_by: r.used_by,
        })
        .collect())
}

#[cfg(all(test, feature = "server"))]
mod server_tests {
    use super::{CreateInviteRequest, create};
    use crate::{error::WebError, test_support::auth_parts};
    use common::{ids::UserId, registration::RegistrationPolicy, test_support::parse_email};
    use leptos::prelude::{Owner, provide_context};
    use std::sync::Arc;
    use storage::{MockSiteConfigStorage, MockUserStorage, SiteConfigStorage, UserStorage};

    #[test]
    fn invite_expiry_preserves_requested_ttl_or_returns_exact_failure() {
        use common::{invite::InviteTtlHours, time::UtcInstant};
        let now = "2026-01-01T00:00:00Z".parse().unwrap();
        assert_eq!(
            super::invite_expiry(now, InviteTtlHours::default())
                .unwrap()
                .to_string(),
            "2026-01-08T00:00:00.000000000Z"
        );
        assert_eq!(
            super::invite_expiry(now, common::test_support::parse_invite_ttl_hours("24"))
                .unwrap()
                .to_string(),
            "2026-01-02T00:00:00.000000000Z"
        );
        let error = super::invite_expiry(UtcInstant::MAX, InviteTtlHours::default()).unwrap_err();
        assert_eq!(
            crate::error::project(error.kind(), error.public_message()),
            WebError::server_message("server operation failed")
        );
        assert_eq!(
            error.operator_message(),
            "invite expiry is outside application UTC bounds"
        );
    }

    // guard:no-backend — verifies the authorization rejection precedes all write work.
    #[tokio::test]
    async fn create_rejects_absent_user_before_invite_side_effects() {
        let owner = Owner::new();
        owner.set();
        provide_context(auth_parts(UserId::from(1), "ghost"));

        let mut site_config = MockSiteConfigStorage::new();
        site_config
            .expect_get_registration_policy()
            .times(1)
            .return_once(|| Ok(RegistrationPolicy::OperatorInvites));
        provide_context(Arc::new(site_config) as Arc<dyn SiteConfigStorage>);

        let mut users = MockUserStorage::new();
        users
            .expect_get_user()
            .withf(|user_id| *user_id == UserId::from(1))
            .times(1)
            .return_once(|_| Ok(None));
        provide_context(Arc::new(users) as Arc<dyn UserStorage>);

        let result = create(CreateInviteRequest {
            expires_in_hours: None,
            recipient_email: parse_email("invitee@example.com"),
        })
        .await;
        drop(owner);

        assert_eq!(result.unwrap_err(), WebError::Unauthorized);
    }
}
