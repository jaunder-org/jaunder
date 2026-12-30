//! What every mail handler does the same way: build a link, send a message, and
//! say why either failed.

use std::{fmt, sync::Arc};

use common::{
    email::Email,
    mailer::{EmailMessage, MailError, MailSender},
    tagged_url::{self, MailConfirmUrl},
    token::RawToken,
};
use futures_util::future::BoxFuture;
use host::{
    error::{self, ErrorClass, ErrorKind, SwallowedSource},
    invite::InviteCode,
    mail,
    metrics::EmailKind,
};
use storage::{
    SiteConfigStorage, WriteScope, WriteTransaction,
    job_queue::{Failure, FailureClass},
};

/// Sends the site's mail.
#[derive(Clone)]
pub struct Courier {
    site_config: Arc<dyn SiteConfigStorage>,
    mailer: Arc<dyn MailSender>,
}

impl Courier {
    #[must_use]
    pub fn new(site_config: Arc<dyn SiteConfigStorage>, mailer: Arc<dyn MailSender>) -> Self {
        Self {
            site_config,
            mailer,
        }
    }

    /// An absolute link to `path` on this site.
    pub(super) async fn link(&self, path: &str) -> Result<MailConfirmUrl, Failure> {
        let identity = self
            .site_config
            .get_identity()
            .await
            .map_err(storage_failure)?;
        let base_url = identity.base_url.ok_or(FailureClass::MissingBaseUrl)?;
        Ok(tagged_url::compose(&base_url, path))
    }

    /// A link to `path` that carries a token, which `mint` creates in a write scope
    /// of its own, and the token, which [`send`](Self::send) keeps out of a
    /// failure. The scope has ended when this returns, so none spans the sending.
    pub(super) async fn token_link<E: fmt::Display>(
        &self,
        path: &str,
        write_scope: &WriteScope,
        mint: impl for<'scope> FnOnce(
            &'scope mut WriteTransaction,
        ) -> BoxFuture<'scope, Result<RawToken, E>>
        + Send,
    ) -> Result<(String, RawToken), Failure> {
        // First, so that no token is minted that could not be sent.
        let link = self.link(path).await?;
        // A lost acknowledgement still yields a token, which works if the commit
        // did, so it is sent. The scope has reported the loss.
        let minted = write_scope.run(mint).await.map_err(storage_failure)?;
        let token = minted.value().clone();
        Ok((format!("{link}?token={}", token.as_ref()), token))
    }

    /// Sends a message, which may carry `secret`.
    pub(super) async fn send(
        &self,
        kind: EmailKind,
        recipient: Email,
        subject: &str,
        body_text: String,
        secret: Option<Secret<'_>>,
    ) -> Result<(), Failure> {
        let message = EmailMessage {
            from: None,
            to: vec![recipient],
            subject: subject.to_owned(),
            body_text,
        };
        mail::send_recording_metrics(self.mailer.as_ref(), &message, kind)
            .await
            .map_err(|error| {
                report(
                    ErrorKind::External,
                    ErrorClass::External,
                    "server.job_queue.mail.send",
                );
                failure_of(&error, secret)
            })
    }
}

/// A secret that a message carries, which a reply echoing the message could
/// quote.
#[derive(Clone, Copy)]
pub(super) enum Secret<'a> {
    /// Never stored raw (ADR-0133).
    Token(&'a RawToken),
    /// Lets its holder register.
    InviteCode(&'a InviteCode),
}

impl Secret<'_> {
    /// `text`, with every copy of the secret replaced by its name.
    fn redact(self, text: &str) -> String {
        match self {
            Self::Token(token) => text.replace(token.as_ref(), "[token]"),
            Self::InviteCode(code) => text.replace(code.as_ref(), "[code]"),
        }
    }
}

/// A failure of the database, reported without its text, which only the job keeps.
pub(super) fn storage_failure(error: impl fmt::Display) -> Failure {
    report(
        ErrorKind::Storage,
        ErrorClass::Transient,
        "server.job_queue.mail.storage",
    );
    FailureClass::Storage.diagnosed(error)
}

/// Reports without the error's text, which may quote a row or an SMTP reply.
fn report(kind: ErrorKind, class: ErrorClass, context: &'static str) {
    error::report_swallowed(kind, class, context, SwallowedSource::Redacted);
}

/// What the queue stores of `error`: its class, and its text, which quotes any
/// SMTP reply with its code, without `secret`. A refusal for good means the
/// message can never be delivered, so its failure is unfulfillable and the mail
/// dies rather than waiting to be redriven.
fn failure_of(error: &MailError, secret: Option<Secret<'_>>) -> Failure {
    let class = match error {
        MailError::NotConfigured => FailureClass::NotConfigured,
        // These ask for authentication, or for a different one, which an
        // operator can put right while the message waits.
        MailError::Refused {
            status: 530 | 534 | 535 | 538,
            ..
        } => FailureClass::Transient,
        MailError::Refused {
            status: 500..=599, ..
        } => FailureClass::Rejected,
        MailError::Refused { .. } | MailError::Send(_) => FailureClass::Transient,
    };
    let mut text = error.to_string();
    if let Some(secret) = secret {
        text = secret.redact(&text);
    }
    let failure = class.diagnosed(text);
    if class == FailureClass::Rejected {
        failure.unfulfillable()
    } else {
        failure
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use common::{smtp_tls_mode::SmtpTlsMode, test_support::parse_email, time::UtcInstant};
    use host::{config_key::SiteConfigKey, smtp_config::SmtpConfig};
    use rstest::*;
    use rstest_reuse::*;
    use storage::{
        mail_jobs::VerificationMail,
        test_support::{
            Backend, SeedUser, backends, set_site_config,
            write_scope_with_commit_acknowledgement_loss,
        },
    };
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    use storage::job_queue::JobDiagnostic;

    use super::*;
    use crate::{
        job_queue::mail::{
            TokenMail,
            fixture::{ADDRESS, ScriptedMailer, TokenKind},
        },
        mailer::{FileMailSender, LettreMailSender},
        test_support::{trace_capture, trace_text},
    };

    fn message(to: Vec<Email>) -> EmailMessage {
        EmailMessage {
            from: None,
            to,
            subject: "Subject".to_owned(),
            body_text: "Body".to_owned(),
        }
    }

    fn smtp(port: u16) -> LettreMailSender {
        let config = SmtpConfig {
            host: "127.0.0.1".parse().expect("host"),
            port: port.to_string().parse().expect("port"),
            tls_mode: SmtpTlsMode::Plain,
            username: None,
            password: None,
            sender: "Jaunder <noreply@example.com>".parse().expect("sender"),
        };
        LettreMailSender::from_config(&config).expect("mailer")
    }

    async fn failure(mailer: &dyn MailSender, to: Vec<Email>) -> Failure {
        let error = mailer
            .send_email(&message(to))
            .await
            .expect_err("the send must fail");
        failure_of(&error, None)
    }

    /// Sends to a server that greets every connection with `status`.
    async fn refusal(status: u16) -> Failure {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let reply = format!("{status} distinctive reply text\r\n");
            stream.write_all(reply.as_bytes()).await.expect("reply");
        });
        let failure = failure(&smtp(port), vec![parse_email("bob@example.com")]).await;
        server.await.expect("server");
        failure
    }

    /// Only a refusal for good, and not one that asks for authentication, marks
    /// the mail as one that nothing could fulfil.
    #[rstest]
    #[case(421, FailureClass::Transient, false)]
    #[case(450, FailureClass::Transient, false)]
    #[case(451, FailureClass::Transient, false)]
    #[case(500, FailureClass::Rejected, true)]
    #[case(521, FailureClass::Rejected, true)]
    #[case(530, FailureClass::Transient, false)]
    #[case(534, FailureClass::Transient, false)]
    #[case(535, FailureClass::Transient, false)]
    #[case(538, FailureClass::Transient, false)]
    #[case(550, FailureClass::Rejected, true)]
    #[case(553, FailureClass::Rejected, true)]
    #[case(554, FailureClass::Rejected, true)]
    #[tokio::test]
    async fn an_smtp_reply_is_classified_by_its_status_and_kept_whole(
        #[case] status: u16,
        #[case] class: FailureClass,
        #[case] unfulfillable: bool,
    ) {
        let failure = refusal(status).await;
        assert_eq!(failure.class, class);
        assert_eq!(failure.is_terminal(), class == FailureClass::Rejected);
        let diagnostic = diagnostic(&failure);
        assert!(diagnostic.contains(&format!("({status})")), "{diagnostic}");
        assert!(
            diagnostic.contains("distinctive reply text"),
            "{diagnostic}"
        );
        let unmarked = class.diagnosed(diagnostic);
        let marked = if unfulfillable {
            unmarked.unfulfillable()
        } else {
            unmarked
        };
        assert_eq!(failure, marked);
    }

    #[test]
    fn a_reply_that_quotes_a_secret_is_kept_without_it() {
        let refusal = |reply: &str| MailError::Refused {
            status: 550,
            source: reply.to_owned().into(),
        };
        let token = RawToken::from_generated("distinctive-token");
        let code: InviteCode = "distinctive-code".parse().expect("code");
        for (secret, raw, name) in [
            (Secret::Token(&token), "distinctive-token", "[token]"),
            (Secret::InviteCode(&code), "distinctive-code", "[code]"),
        ] {
            let reply = format!("no mailbox for {raw}, quoting {raw}");
            let failure = failure_of(&refusal(&reply), Some(secret));
            let text = diagnostic(&failure);
            let kept = format!("no mailbox for {name}, quoting {name}");
            assert!(text.contains(&kept), "{text}");
        }
    }

    fn diagnostic(failure: &Failure) -> &str {
        failure
            .diagnostic
            .as_ref()
            .map(JobDiagnostic::as_str)
            .expect("a diagnostic")
    }

    #[tokio::test]
    async fn a_failure_without_a_reply_is_retried_unless_mail_is_not_configured() {
        let bob = || vec![parse_email("bob@example.com")];
        let transient = |failure: Failure| {
            assert_eq!(failure.class, FailureClass::Transient);
            assert!(!failure.is_terminal());
            assert!(!diagnostic(&failure).is_empty());
        };

        // Nothing listens on port 1.
        transient(failure(&smtp(1), bob()).await);
        transient(failure(&smtp(1), Vec::new()).await);
        let directory = tempfile::tempdir().expect("directory");
        let capture = FileMailSender::new(directory.path());
        transient(failure(&capture, bob()).await);
        let bad_address = "bad address"
            .parse::<lettre::Address>()
            .expect_err("not an address");
        let error = MailError::Send(Box::new(bad_address));
        transient(failure_of(&error, None));

        let unconfigured = failure(&common::mailer::NoopMailSender, bob()).await;
        assert_eq!(unconfigured.class, FailureClass::NotConfigured);
        assert!(unconfigured.is_terminal());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_failed_send_is_reported_without_the_reply_or_the_message(#[case] backend: Backend) {
        let env = backend.setup().await;
        let courier = Courier::new(env.site_config(), ScriptedMailer::refusing([550]));
        let (trace, output) = trace_capture();
        let failure = courier
            .send(
                EmailKind::Invite,
                parse_email("distinctive@example.com"),
                "distinctive subject",
                "distinctive body".to_owned(),
                None,
            )
            .await
            .expect_err("refused");
        drop(trace);

        assert_eq!(failure.class, FailureClass::Rejected);
        let kept = diagnostic(&failure);
        assert!(kept.contains("distinctive-reply"), "{kept}");
        let trace = trace_text(&output);
        assert!(trace.contains("server.job_queue.mail.send"), "{trace}");
        assert!(!trace.contains("distinctive"), "{trace}");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_token_link_needs_a_base_url_and_a_database_and_outlives_a_lost_acknowledgement(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().base_url(None).await;
        let user = SeedUser::new().seed(env.users(), env.write_scope()).await;
        let courier = Courier::new(env.site_config(), Arc::new(common::mailer::NoopMailSender));
        let mail = VerificationMail {
            user_id: user.user_id,
            address: parse_email(ADDRESS),
        };
        let expires_at = UtcInstant::now().saturating_add(Duration::from_hours(1));
        let mint = || mail.mint(env.email_verifications(), expires_at);
        let (scope, path) = (env.write_scope(), "/verify-email");
        let tokens = "SELECT COUNT(*) FROM email_verifications";

        // No token is minted that could not be sent.
        let missing = courier.token_link(path, &scope, mint()).await;
        assert_eq!(missing.err(), Some(FailureClass::MissingBaseUrl.into()));
        assert_eq!(env.base.pool().scalar_i64(tokens).await.expect("count"), 0);

        // The token works if its commit did, though that was never acknowledged.
        let (site_config, base_url) = (env.site_config(), SiteConfigKey::SiteBaseUrl);
        set_site_config(site_config, scope.clone(), base_url, "https://example.com")
            .await
            .expect("base URL");
        let lossy = write_scope_with_commit_acknowledgement_loss(&scope);
        let (link, minted) = courier
            .token_link(path, &lossy, mint())
            .await
            .expect("link");
        let token = link.strip_prefix("https://example.com/verify-email?token=");
        assert_eq!(token, Some(minted.as_ref()));
        let spent = TokenKind::Verification.spend(&env, minted.as_ref()).await;
        assert_eq!(spent, Some(user.user_id));

        env.execute_raw_sql("DROP TABLE email_verifications").await;
        let failed = courier.token_link(path, &scope, mint()).await;
        let failed = failed.expect_err("no table");
        assert_eq!(failed.class, FailureClass::Storage);
        let text = diagnostic(&failed);
        assert!(text.contains("email_verifications"), "{text}");

        env.base.pool().close().await;
        let failed = courier.token_link(path, &scope, mint()).await;
        let failed = failed.expect_err("no database");
        assert_eq!(failed.class, FailureClass::Storage);
        let text = diagnostic(&failed);
        assert!(text.contains("closed"), "{text}");
    }
}
