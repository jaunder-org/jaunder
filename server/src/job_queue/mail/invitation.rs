//! Mails someone an invitation to register.

use std::sync::Arc;

use async_trait::async_trait;
use host::metrics::EmailKind;
use storage::{
    InviteStorage, UseInviteError,
    job_queue::{Failure, JobAttempts},
    mail_jobs::InvitationMail,
};

use super::{
    courier::{self, Courier, Secret},
    schedule::BACKOFFS,
};
use crate::job_queue::{Backoffs, Handler};

/// Handles [`InvitationMail`].
pub struct InvitationHandler {
    courier: Courier,
    invites: Arc<dyn InviteStorage>,
}

impl InvitationHandler {
    #[must_use]
    pub fn new(courier: Courier, invites: Arc<dyn InviteStorage>) -> Self {
        Self { courier, invites }
    }
}

#[async_trait]
impl Handler for InvitationHandler {
    type Job = InvitationMail;
    const SCHEDULE: Backoffs = BACKOFFS;

    async fn perform(&self, job: &InvitationMail, _attempt: JobAttempts) -> Result<(), Failure> {
        match self.invites.precheck_invite(&job.code).await {
            Ok(()) => {}
            // Nobody could register with it now.
            Err(
                UseInviteError::NotFound | UseInviteError::Expired | UseInviteError::AlreadyUsed,
            ) => return Ok(()),
            Err(UseInviteError::Internal(error)) => return Err(courier::storage_failure(error)),
        }
        let register_url = self.courier.link("/register").await?;
        // The link is the code's one way to its recipient.
        let link = format!("{register_url}?invite_code={}", job.code.as_ref());
        let hours = job.ttl.value();
        self.courier
            .send(
                EmailKind::Invite,
                job.recipient.clone(),
                "You've been invited to Jaunder",
                format!(
                    "You've been invited to create an account. Click the link below to register:\n\n{link}\n\nThis invitation expires in {hours} hours."
                ),
                Some(Secret::InviteCode(&job.code)),
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use common::{
        test_support::{parse_email, parse_invite_ttl_hours},
        time::UtcInstant,
    };
    use host::{invite::InviteCode, test_support::metrics::CountedMetrics};
    use rstest::*;
    use rstest_reuse::*;
    use storage::{
        job_queue::FailureClass,
        test_support::{Backend, SeedUser, TestEnv, backends, run_confirmed},
    };

    use super::*;
    use crate::job_queue::mail::fixture::{self, ScriptedMailer};

    async fn invite(env: &TestEnv, expires_at: UtcInstant) -> InviteCode {
        let invites = env.invites();
        run_confirmed(&env.write_scope(), "invite", move |transaction| {
            Box::pin(async move { invites.create_invite(transaction, expires_at).await })
        })
        .await
    }

    async fn live_invite(env: &TestEnv) -> InviteCode {
        invite(env, "2099-01-02T03:04:05Z".parse().expect("instant")).await
    }

    async fn run(
        env: &TestEnv,
        mailer: &Arc<ScriptedMailer>,
        code: InviteCode,
    ) -> Result<(), Failure> {
        let courier = Courier::new(env.site_config(), Arc::clone(mailer) as _);
        let handler = InvitationHandler::new(courier, env.invites());
        let job = InvitationMail {
            code,
            recipient: parse_email("invitee@example.com"),
            ttl: parse_invite_ttl_hours("37"),
        };
        fixture::run(&handler, job).await
    }

    #[apply(backends)]
    #[tokio::test]
    async fn the_recipient_is_mailed_the_link_and_the_requested_hours(#[case] backend: Backend) {
        let counted = CountedMetrics::install();
        let env = backend.setup().await;
        let code = live_invite(&env).await;
        let mailer = ScriptedMailer::sending();
        run(&env, &mailer, code.clone()).await.expect("sent");

        let sent = mailer.only_message();
        assert_eq!(sent.from, None);
        assert_eq!(sent.to, ["invitee@example.com"]);
        assert_eq!(sent.subject, "You've been invited to Jaunder");
        let code = code.as_ref();
        assert_eq!(
            sent.body_text,
            format!(
                "You've been invited to create an account. \
                 Click the link below to register:\n\n\
                 https://example.com/register?invite_code={code}\n\n\
                 This invitation expires in 37 hours."
            )
        );
        let sends = &[("kind", "invite"), ("result", "success")];
        counted.assert("jaunder.email.sent", sends, 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_reply_that_echoes_the_code_is_kept_without_it(#[case] backend: Backend) {
        let env = backend.setup().await;
        let code = live_invite(&env).await;
        let mailer = ScriptedMailer::echoing([550]);
        let failure = run(&env, &mailer, code.clone()).await.expect_err("refused");

        let diagnostic = failure.diagnostic.as_ref().expect("a diagnostic").as_str();
        assert!(!diagnostic.contains(code.as_ref()), "{diagnostic}");
        assert!(diagnostic.contains("?invite_code=[code]"), "{diagnostic}");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn an_unusable_invitation_is_not_sent_and_a_failed_database_is_retried(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().base_url(None).await;
        let used = live_invite(&env).await;
        let user = SeedUser::new().seed(env.users(), env.write_scope()).await;
        let (invites, claimed) = (env.invites(), used.clone());
        run_confirmed(&env.write_scope(), "claim invite", move |transaction| {
            Box::pin(async move {
                invites
                    .claim_invite(transaction, &claimed, user.user_id)
                    .await
            })
        })
        .await;
        let expired = invite(&env, fixture::ago(Duration::from_mins(1))).await;
        let pruned = "never-stored".parse().expect("code");

        let mailer = ScriptedMailer::sending();
        for code in [used.clone(), expired, pruned] {
            run(&env, &mailer, code).await.expect("quietly done");
        }
        assert!(mailer.attempted().is_empty());

        // A failed database is retried.
        env.base.pool().close().await;
        let failure = run(&env, &mailer, used).await.expect_err("no database");
        assert_eq!(failure.class, FailureClass::Storage);
        assert!(failure.diagnostic.is_some());
        assert!(mailer.attempted().is_empty());
    }
}
