//! Mails a user a link that carries a token: one that verifies an address, or one
//! that resets a password. The kinds differ only in what [`TokenMail`] says.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use common::{email::Email, ids::UserId, time::UtcInstant, token::RawToken};
use futures_util::future::BoxFuture;
use host::metrics::{self, EmailKind, PasswordResetEvent};
use storage::{
    EmailVerificationStorage, PasswordResetStorage, UserRecord, UserStorage, WriteScope,
    WriteTransaction,
    job_queue::{Failure, Job, JobAttempts},
    mail_jobs::{PasswordResetMail, VerificationMail},
};

use super::{
    courier::{self, Courier, Secret},
    schedule::BACKOFFS,
};
use crate::job_queue::{Backoffs, Handler};

/// Stores a token's hash in the transaction it is given.
pub type Mint = Box<
    dyn for<'scope> FnOnce(
            &'scope mut WriteTransaction,
        ) -> BoxFuture<'scope, sqlx::Result<RawToken>>
        + Send,
>;

/// What sets one kind of token mail apart.
pub trait TokenMail: Job + Sync {
    /// Where the kind's tokens are kept.
    type Tokens: ?Sized + Send + Sync + 'static;
    const EMAIL_KIND: EmailKind;
    /// The site path that takes the token.
    const PATH: &'static str;
    /// How long a token lives from its sending.
    const LIFETIME: Duration;
    const SUBJECT: &'static str;
    /// What the link does, in the words that follow "Click the link below to".
    const PURPOSE: &'static str;

    fn user_id(&self) -> UserId;

    /// The address that may receive the token now, if any.
    fn recipient(&self, user: UserRecord) -> Option<Email>;

    fn mint(&self, tokens: Arc<Self::Tokens>, expires_at: UtcInstant) -> Mint;

    /// Notes a message that was sent.
    fn sent() {}
}

impl TokenMail for VerificationMail {
    type Tokens = dyn EmailVerificationStorage;
    const EMAIL_KIND: EmailKind = EmailKind::Verification;
    const PATH: &'static str = "/verify-email";
    const LIFETIME: Duration = Duration::from_hours(24);
    const SUBJECT: &'static str = "Verify your email address";
    const PURPOSE: &'static str = "verify your email address";

    fn user_id(&self) -> UserId {
        self.user_id
    }

    // Whether the address is already verified does not matter: the user asked for
    // this mail, and may ask to verify the same address again.
    fn recipient(&self, _user: UserRecord) -> Option<Email> {
        Some(self.address.clone())
    }

    fn mint(&self, tokens: Arc<Self::Tokens>, expires_at: UtcInstant) -> Mint {
        let (user_id, address) = (self.user_id, self.address.clone());
        Box::new(move |transaction| {
            Box::pin(async move {
                tokens
                    .create_email_verification(transaction, user_id, &address, expires_at)
                    .await
            })
        })
    }
}

impl TokenMail for PasswordResetMail {
    type Tokens = dyn PasswordResetStorage;
    const EMAIL_KIND: EmailKind = EmailKind::PasswordReset;
    const PATH: &'static str = "/reset-password";
    const LIFETIME: Duration = Duration::from_hours(1);
    const SUBJECT: &'static str = "Reset your password";
    const PURPOSE: &'static str = "reset your password";

    fn user_id(&self) -> UserId {
        self.user_id
    }

    // The address may have changed, or stopped being the user's, since the
    // request. Only the one verified now may receive a token.
    fn recipient(&self, user: UserRecord) -> Option<Email> {
        user.email.filter(|_| user.email_verified.is_verified())
    }

    fn mint(&self, tokens: Arc<Self::Tokens>, expires_at: UtcInstant) -> Mint {
        let user_id = self.user_id;
        Box::new(move |transaction| {
            Box::pin(async move {
                tokens
                    .create_password_reset(transaction, user_id, expires_at)
                    .await
            })
        })
    }

    fn sent() {
        metrics::password_reset(PasswordResetEvent::Requested);
    }
}

/// Handles one kind of [`TokenMail`].
pub struct TokenMailHandler<J: TokenMail> {
    courier: Courier,
    users: Arc<dyn UserStorage>,
    tokens: Arc<J::Tokens>,
    write_scope: WriteScope,
    clock: fn() -> UtcInstant,
}

impl<J: TokenMail> TokenMailHandler<J> {
    #[must_use]
    pub fn new(
        courier: Courier,
        users: Arc<dyn UserStorage>,
        tokens: Arc<J::Tokens>,
        write_scope: WriteScope,
        clock: fn() -> UtcInstant,
    ) -> Self {
        Self {
            courier,
            users,
            tokens,
            write_scope,
            clock,
        }
    }
}

/// "1 hour", or "24 hours".
fn hours(lifetime: Duration) -> String {
    match lifetime.as_secs() / 3600 {
        1 => "1 hour".to_owned(),
        hours => format!("{hours} hours"),
    }
}

#[async_trait]
impl<J: TokenMail> Handler for TokenMailHandler<J> {
    type Job = J;
    const SCHEDULE: Backoffs = BACKOFFS;

    async fn perform(&self, job: &J, _attempt: JobAttempts) -> Result<(), Failure> {
        let user = self
            .users
            .get_user(job.user_id())
            .await
            .map_err(courier::storage_failure)?;
        let Some(address) = user.and_then(|user| job.recipient(user)) else {
            return Ok(());
        };
        let expires_at = (self.clock)().saturating_add(J::LIFETIME);
        let mint = job.mint(Arc::clone(&self.tokens), expires_at);
        let (link, token) = self
            .courier
            .token_link(J::PATH, &self.write_scope, mint)
            .await?;
        let (purpose, lifetime) = (J::PURPOSE, hours(J::LIFETIME));
        self.courier
            .send(
                J::EMAIL_KIND,
                address,
                J::SUBJECT,
                format!(
                    "Click the link below to {purpose}:\n\n{link}\n\nThis link expires in {lifetime}."
                ),
                Some(Secret::Token(&token)),
            )
            .await?;
        J::sent();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use common::test_support::parse_email;
    use host::{config_key::SiteConfigKey, test_support::metrics::CountedMetrics};
    use rstest::*;
    use rstest_reuse::*;
    use storage::{
        EmailVerified,
        test_support::{Backend, SeedUser, TestEnv, backends, backends_matrix, run_confirmed},
    };

    use super::*;
    use crate::job_queue::mail::fixture::{ADDRESS, ScriptedMailer, TokenKind, ago, token};

    async fn seed(env: &TestEnv, verified: EmailVerified) -> UserId {
        let user = SeedUser::new().email(ADDRESS, verified);
        user.seed(env.users(), env.write_scope()).await.user_id
    }

    async fn tokens_stored(env: &TestEnv) -> i64 {
        let pool = env.base.pool();
        let verifications = pool.scalar_i64("SELECT COUNT(*) FROM email_verifications");
        let resets = pool.scalar_i64("SELECT COUNT(*) FROM password_resets");
        verifications.await.expect("count") + resets.await.expect("count")
    }

    #[apply(backends_matrix)]
    #[case::verification(
        TokenKind::Verification,
        "verification",
        "Verify your email address",
        "Click the link below to verify your email address:\n\n\
         https://example.com/verify-email?token={token}\n\n\
         This link expires in 24 hours.",
        [|| ago(Duration::from_mins(24 * 60 - 1)), || ago(Duration::from_mins(24 * 60 + 1))],
        0
    )]
    #[case::reset(
        TokenKind::Reset,
        "password_reset",
        "Reset your password",
        "Click the link below to reset your password:\n\n\
         https://example.com/reset-password?token={token}\n\n\
         This link expires in 1 hour.",
        [|| ago(Duration::from_mins(59)), || ago(Duration::from_mins(61))],
        3
    )]
    #[tokio::test]
    async fn a_user_is_mailed_a_link_that_works_for_its_lifetime_from_its_sending(
        backend: Backend,
        #[case] kind: TokenKind,
        #[case] label: &str,
        #[case] subject: &str,
        #[case] body: &str,
        #[case] clocks: [fn() -> UtcInstant; 2],
        #[case] requested: u64,
    ) {
        let counted = CountedMetrics::install();
        let env = backend.setup().await;
        let user_id = seed(&env, EmailVerified::VERIFIED).await;
        let mailer = ScriptedMailer::sending();
        for clock in [UtcInstant::now, clocks[0], clocks[1]] {
            kind.run(&env, &mailer, clock, user_id).await.expect("sent");
        }

        let sent = mailer.attempted();
        let first = &sent[0];
        assert_eq!(first.from, None);
        assert_eq!(first.to, [ADDRESS]);
        assert_eq!(first.subject, subject);
        let tokens: Vec<&str> = sent.iter().map(token).collect();
        assert_eq!(first.body_text, body.replace("{token}", tokens[0]));
        // A later message leaves an earlier link valid, until it expires.
        let mut spent = Vec::new();
        for token in tokens {
            spent.push(kind.spend(&env, token).await);
        }
        assert_eq!(spent, [Some(user_id), Some(user_id), None]);
        let sends = &[("kind", label), ("result", "success")];
        counted.assert("jaunder.email.sent", sends, 3);
        let event = &[("event", "requested")];
        counted.assert("jaunder.auth.password_resets", event, requested);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_user_who_is_gone_or_may_not_receive_the_mail_is_not_mailed(
        #[case] backend: Backend,
    ) {
        // None needs the base URL, whose absence would otherwise be retried.
        let env = backend.setup().base_url(None).await;
        let unverified = seed(&env, EmailVerified::UNVERIFIED).await;
        let without = SeedUser::new().seed(env.users(), env.write_scope()).await;
        let mailer = ScriptedMailer::sending();
        let gone = UserId::from(9999);
        let quiet = [
            (TokenKind::Verification, gone),
            (TokenKind::Reset, gone),
            (TokenKind::Reset, unverified),
            (TokenKind::Reset, without.user_id),
        ];
        for (kind, user_id) in quiet {
            let run = kind.run(&env, &mailer, UtcInstant::now, user_id).await;
            run.expect("quietly done");
        }
        assert!(mailer.attempted().is_empty());
        assert_eq!(tokens_stored(&env).await, 0);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_reset_goes_to_the_address_verified_when_it_is_sent(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user_id = seed(&env, EmailVerified::VERIFIED).await;
        let users = env.users();
        run_confirmed(&env.write_scope(), "change email", move |transaction| {
            Box::pin(async move {
                let email = parse_email("new@example.com");
                users
                    .set_email(transaction, user_id, Some(&email), EmailVerified::VERIFIED)
                    .await
            })
        })
        .await;
        let mailer = ScriptedMailer::sending();
        let run = TokenKind::Reset.run(&env, &mailer, UtcInstant::now, user_id);
        run.await.expect("sent");
        assert_eq!(mailer.only_message().to, ["new@example.com"]);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn no_transaction_is_open_while_the_mail_is_sent(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user_id = seed(&env, EmailVerified::VERIFIED).await;
        let mailer = ScriptedMailer::held();
        // A write that an open transaction would hold up.
        let probe = async {
            mailer.started(1).await;
            let (site_config, scope) = (env.site_config(), env.write_scope());
            run_confirmed(&scope, "probe", move |transaction| {
                Box::pin(async move {
                    site_config
                        .set(transaction, SiteConfigKey::SiteTitle, "Probed")
                        .await
                })
            })
            .await;
            mailer.release();
        };
        let sending = TokenKind::Reset.run(&env, &mailer, UtcInstant::now, user_id);
        let (sent, ()) = tokio::join!(sending, probe);
        sent.expect("sent");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_reply_that_echoes_the_token_is_kept_without_it(
        #[case] backend: Backend,
        #[values(TokenKind::Verification, TokenKind::Reset)] kind: TokenKind,
    ) {
        let env = backend.setup().await;
        let user_id = seed(&env, EmailVerified::VERIFIED).await;
        let mailer = ScriptedMailer::echoing([550]);
        let run = kind.run(&env, &mailer, UtcInstant::now, user_id);
        let failure = run.await.expect_err("refused");

        let message = mailer.only_message();
        let diagnostic = failure.diagnostic.as_ref().expect("a diagnostic").as_str();
        assert!(!diagnostic.contains(token(&message)), "{diagnostic}");
        assert!(diagnostic.contains("?token=[token]"), "{diagnostic}");
    }
}
