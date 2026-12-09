//! Sending mail with the metrics that every send reports.

use std::time::Instant;

use common::mailer::{EmailMessage, MailError, MailSender};

use crate::metrics::{self, EmailKind, SendResult};

/// Reports a send when it ends, however it ends. Unless told of its success it
/// counts as failed, as does one that panics or whose future is dropped.
struct Attempt {
    kind: EmailKind,
    started: Instant,
    result: SendResult,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        metrics::email_send_duration_ms(
            u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
        );
        metrics::email_sent(self.kind, self.result);
    }
}

/// Sends `message`, counting the attempt and timing it under `kind`.
///
/// # Errors
///
/// Returns the sender's error.
pub async fn send_recording_metrics(
    mailer: &dyn MailSender,
    message: &EmailMessage,
    kind: EmailKind,
) -> Result<(), MailError> {
    let mut attempt = Attempt {
        kind,
        started: Instant::now(),
        result: SendResult::Failure,
    };
    mailer.send_email(message).await?;
    attempt.result = SendResult::Success;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use async_trait::async_trait;
    use common::{mailer::NoopMailSender, test_support::parse_email};

    use super::*;
    use crate::test_support::metrics::CountedMetrics;

    enum Ending {
        Sends,
        Hangs,
    }

    #[async_trait]
    impl MailSender for Ending {
        async fn send_email(&self, _message: &EmailMessage) -> Result<(), MailError> {
            match self {
                Self::Sends => Ok(()),
                Self::Hangs => std::future::pending().await,
            }
        }
    }

    async fn send(mailer: Arc<dyn MailSender>) -> Result<(), MailError> {
        let message = EmailMessage {
            from: None,
            to: vec![parse_email("bob@example.com")],
            subject: "Subject".to_owned(),
            body_text: "Body".to_owned(),
        };
        send_recording_metrics(mailer.as_ref(), &message, EmailKind::Invite).await
    }

    #[tokio::test]
    async fn a_send_is_counted_and_timed_however_it_ends() {
        let counted = CountedMetrics::install();
        let assert = |sent, failed| {
            for (result, value) in [("success", sent), ("failure", failed)] {
                counted.assert(
                    "jaunder.email.sent",
                    &[("kind", "invite"), ("result", result)],
                    value,
                );
            }
            counted.assert("jaunder.email.send_duration", &[], sent + failed);
        };
        assert(0, 0);

        send(Arc::new(Ending::Sends)).await.expect("sent");
        assert(1, 0);
        send(Arc::new(NoopMailSender)).await.expect_err("refused");
        assert(1, 1);
        let hanging = send(Arc::new(Ending::Hangs));
        tokio::time::timeout(Duration::from_millis(1), hanging)
            .await
            .expect_err("dropped while sending");
        assert(1, 2);
    }
}
