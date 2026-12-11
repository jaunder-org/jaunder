//! Transport-neutral mail types: the [`MailSender`] trait, [`EmailMessage`],
//! [`MailError`], and the dependency-free [`NoopMailSender`] (plus the
//! `test_utils::CapturingMailSender` test double).
//!
//! These live in `common` — which is compiled to WebAssembly as part of the
//! `web` CSR client — because they pull in no native-only crates, so the web layer
//! can name `MailAvailability` in its `#[server]` functions. `common` uses only
//! lettre's featureless address parser (for `Email`, #2287). The concrete
//! senders that need a SMTP stack or filesystem I/O (`LettreMailSender`,
//! `FileMailSender`) would drag lettre's transport into the wasm build, so they
//! live in `server::mailer` instead and are injected per-consumer (see
//! ADR-0016).

use async_trait::async_trait;
use thiserror::Error;

use crate::email::Email;

/// A transport-neutral representation of an outbound email message.
///
/// `LettreMailSender` converts this to a `lettre::Message` internally.
/// When HTML support is needed, add `body_html: Option<String>` here —
/// the sender will build a `MultiPart::alternative()` when it is `Some`.
#[derive(Debug, Clone)]
pub struct EmailMessage {
    /// Sender address — a bare addr-spec (e.g. `noreply@example.com`), never
    /// the `Name <addr>` display form, which [`Email`] does not accept.
    /// When `None`, the sender from `SmtpConfig` is used, and that one *may*
    /// carry a display name.
    pub from: Option<Email>,
    /// Recipient addresses. Must contain at least one entry — a `Vec` cannot
    /// say so, and the transport rejects an empty one rather than letting it
    /// surface as an obscure error from inside the mail library.
    pub to: Vec<Email>,
    /// The message subject line.
    pub subject: String,
    /// The plain-text body of the message.
    pub body_text: String,
}

// ---------------------------------------------------------------------------
// MailError
// ---------------------------------------------------------------------------

/// Errors that can occur when sending an email.
#[derive(Debug, Error)]
pub enum MailError {
    /// No mailer is configured (e.g. SMTP host not set).
    #[error("mail sender is not configured")]
    NotConfigured,
    /// The underlying transport returned an error.
    ///
    /// Carries the originating error (lettre address/SMTP error, JSON
    /// serialization, or file-capture I/O) as a typed source rather than a
    /// flattened string.
    #[error("failed to send email: {0}")]
    Send(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The SMTP server answered with a failure status. The source carries the
    /// reply's text, which can name a recipient.
    #[error("failed to send email: {source}")]
    Refused {
        status: u16,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// Whether this process has a way to send mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailAvailability {
    Available,
    Unavailable,
}

impl MailAvailability {
    /// Fails as sending would, so that work whose mail could not be sent is
    /// refused before it is stored.
    ///
    /// # Errors
    ///
    /// Returns [`MailError::NotConfigured`] when mail cannot be sent.
    pub fn require(self) -> Result<(), MailError> {
        match self {
            Self::Available => Ok(()),
            Self::Unavailable => Err(MailError::NotConfigured),
        }
    }
}

// ---------------------------------------------------------------------------
// MailSender trait
// ---------------------------------------------------------------------------

/// Abstraction over different email transports.
#[async_trait]
pub trait MailSender: Send + Sync {
    /// Send an email described by `message`.
    async fn send_email(&self, message: &EmailMessage) -> Result<(), MailError>;

    /// Whether this sender has anywhere to send to.
    fn availability(&self) -> MailAvailability {
        MailAvailability::Available
    }
}

// ---------------------------------------------------------------------------
// NoopMailSender
// ---------------------------------------------------------------------------

/// A mail sender that always returns [`MailError::NotConfigured`].
///
/// Used as the default when no SMTP configuration is present.
pub struct NoopMailSender;

#[async_trait]
impl MailSender for NoopMailSender {
    async fn send_email(&self, _message: &EmailMessage) -> Result<(), MailError> {
        Err(MailError::NotConfigured)
    }

    fn availability(&self) -> MailAvailability {
        MailAvailability::Unavailable
    }
}

// ---------------------------------------------------------------------------
// CapturingMailSender (test utilities)
// ---------------------------------------------------------------------------

#[cfg(any(test, feature = "test-utils"))]
pub mod test_utils {
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::{EmailMessage, MailError, MailSender};

    /// A mail sender that captures all sent messages for inspection in tests.
    #[derive(Default)]
    pub struct CapturingMailSender {
        sent: Mutex<Vec<EmailMessage>>,
    }

    impl CapturingMailSender {
        /// Create a new, empty `CapturingMailSender`.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// Return a clone of all messages sent so far.
        ///
        /// Recovers from a poisoned mutex (the guarded `Vec` is always in a
        /// consistent state), so this never panics.
        pub fn sent(&self) -> Vec<EmailMessage> {
            self.sent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }
    }

    #[async_trait]
    impl MailSender for CapturingMailSender {
        async fn send_email(&self, message: &EmailMessage) -> Result<(), MailError> {
            self.sent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(message.clone());
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mailer::test_utils::CapturingMailSender;
    use crate::test_support::parse_email;

    fn create_test_message(from: Option<&str>, to: Vec<&str>, subject: &str) -> EmailMessage {
        EmailMessage {
            from: from.map(parse_email),
            to: to.into_iter().map(parse_email).collect(),
            subject: subject.to_string(),
            body_text: "Hello".to_string(),
        }
    }

    #[tokio::test]
    async fn noop_mail_sender_returns_not_configured() {
        let sender = NoopMailSender;
        let msg = create_test_message(None, vec!["alice@example.com"], "Test");
        let result = sender.send_email(&msg).await;
        assert!(
            matches!(result, Err(MailError::NotConfigured)),
            "expected NotConfigured, got {result:?}"
        );
    }

    #[test]
    fn only_an_unconfigured_sender_is_unavailable() {
        assert_eq!(NoopMailSender.availability(), MailAvailability::Unavailable);
        assert!(matches!(
            NoopMailSender.availability().require(),
            Err(MailError::NotConfigured)
        ));
        let capturing = CapturingMailSender::new();
        assert_eq!(capturing.availability(), MailAvailability::Available);
        assert!(capturing.availability().require().is_ok());
    }

    #[test]
    fn mail_error_send_preserves_typed_source() {
        use std::error::Error;
        // §3.1a: Send carries the originating error as a typed source rather
        // than a flattened string.
        let io = std::io::Error::other("boom");
        let err = MailError::Send(Box::new(io));
        let source = err.source().expect("Send should expose a source");
        assert!(source.downcast_ref::<std::io::Error>().is_some());
    }

    #[tokio::test]
    async fn capturing_mail_sender_stores_messages() {
        let sender = CapturingMailSender::new();
        let msg = create_test_message(
            Some("sender@example.com"),
            vec!["alice@example.com"],
            "Hello",
        );
        sender.send_email(&msg).await.expect("send should succeed");

        let sent = sender.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].subject, "Hello");
        assert_eq!(sent[0].to, vec![parse_email("alice@example.com")]);
    }

    #[test]
    fn email_message_fields_are_accessible() {
        let msg = EmailMessage {
            from: Some(parse_email("sender@example.com")),
            to: vec![
                parse_email("alice@example.com"),
                parse_email("bob@example.com"),
            ],
            subject: "Hello".to_string(),
            body_text: "Hi there!".to_string(),
        };
        assert_eq!(msg.from, Some(parse_email("sender@example.com")));
        assert_eq!(
            msg.to,
            vec![
                parse_email("alice@example.com"),
                parse_email("bob@example.com"),
            ]
        );
        assert_eq!(msg.subject, "Hello");
        assert_eq!(msg.body_text, "Hi there!");
    }

    #[test]
    fn email_message_from_defaults_to_none() {
        let msg = create_test_message(None, vec!["alice@example.com"], "Hello");
        assert!(msg.from.is_none());
    }
}
