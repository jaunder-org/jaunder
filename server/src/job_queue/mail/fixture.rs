//! What the mail tests share: a mailer that ends as scripted, and a run of a
//! handler with no runner.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use common::{
    ids::UserId,
    mailer::{EmailMessage, MailError, MailSender, test_utils::CapturingMailSender},
    test_support::parse_email,
    time::UtcInstant,
};
use storage::{
    UseEmailVerificationError, UsePasswordResetError, WriteScopeError,
    job_queue::{Failure, JobAttempts},
    mail_jobs::{PasswordResetMail, VerificationMail},
    test_support::{TestEnv, confirmed},
};
use tokio::sync::Semaphore;

use super::{Courier, TokenMail, TokenMailHandler};
use crate::job_queue::Handler;

/// Keeps every message it is given, refuses as many as it has statuses for, and,
/// when held, lets each send end only once released. A refusal names the
/// recipient and, when echoing, quotes the whole message.
pub(crate) struct ScriptedMailer {
    refusals: Mutex<VecDeque<u16>>,
    echoes: bool,
    attempted: CapturingMailSender,
    /// Gains a permit as each send starts.
    started: Semaphore,
    held: Option<Semaphore>,
}

impl ScriptedMailer {
    fn new(refusals: VecDeque<u16>, held: bool, echoes: bool) -> Arc<Self> {
        Arc::new(Self {
            refusals: Mutex::new(refusals),
            echoes,
            attempted: CapturingMailSender::new(),
            started: Semaphore::new(0),
            held: held.then(|| Semaphore::new(0)),
        })
    }

    pub(crate) fn sending() -> Arc<Self> {
        Self::refusing([])
    }

    pub(crate) fn refusing(statuses: impl Into<VecDeque<u16>>) -> Arc<Self> {
        Self::new(statuses.into(), false, false)
    }

    pub(crate) fn echoing(statuses: impl Into<VecDeque<u16>>) -> Arc<Self> {
        Self::new(statuses.into(), false, true)
    }

    pub(crate) fn held() -> Arc<Self> {
        Self::new(VecDeque::new(), true, false)
    }

    /// Lets one held send end.
    pub(crate) fn release(&self) {
        self.held.as_ref().expect("a held mailer").add_permits(1);
    }

    /// Waits until `sends` more sends have started.
    pub(crate) async fn started(&self, sends: u32) {
        let started = self.started.acquire_many(sends).await;
        started.expect("started").forget();
    }

    /// Every message it was asked to send, whether sent or refused.
    pub(crate) fn attempted(&self) -> Vec<EmailMessage> {
        self.attempted.sent()
    }

    pub(crate) fn only_message(&self) -> EmailMessage {
        let mut attempted = self.attempted();
        assert_eq!(attempted.len(), 1);
        attempted.remove(0)
    }
}

#[async_trait]
impl MailSender for ScriptedMailer {
    async fn send_email(&self, message: &EmailMessage) -> Result<(), MailError> {
        self.attempted.send_email(message).await?;
        self.started.add_permits(1);
        if let Some(held) = &self.held {
            held.acquire().await.expect("release").forget();
        }
        match self.refusals.lock().expect("refusals").pop_front() {
            None => Ok(()),
            Some(status) => {
                let mut reply = format!("{status} distinctive-reply for {:?}", message.to);
                if self.echoes {
                    reply = format!("{reply}: {}", message.body_text);
                }
                Err(MailError::Refused {
                    status,
                    source: reply.into(),
                })
            }
        }
    }
}

/// Performs `job` as its first attempt.
pub(crate) async fn run<H: Handler>(handler: &H, job: H::Job) -> Result<(), Failure> {
    handler.perform(&job, JobAttempts::saturating(1)).await
}

/// The token that a message's link carries.
pub(crate) fn token(message: &EmailMessage) -> &str {
    let (_, rest) = message.body_text.split_once("token=").expect("a token");
    rest.split_whitespace().next().expect("a word")
}

pub(crate) fn ago(wait: Duration) -> UtcInstant {
    UtcInstant::now().checked_sub(wait).expect("instant")
}

/// Performs `job` with the handler of its kind.
async fn mail<J: TokenMail>(
    env: &TestEnv,
    mailer: &Arc<ScriptedMailer>,
    clock: fn() -> UtcInstant,
    tokens: Arc<J::Tokens>,
    job: J,
) -> Result<(), Failure> {
    let courier = Courier::new(env.site_config(), Arc::clone(mailer) as _);
    let handler = TokenMailHandler::new(courier, env.users(), tokens, env.write_scope(), clock);
    run(&handler, job).await
}

/// Where the token mail of these tests goes.
pub(crate) const ADDRESS: &str = "alice@example.com";

/// A kind of token mail, as its tests drive it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum TokenKind {
    Verification,
    Reset,
}

impl TokenKind {
    /// Performs mail of this kind to `user_id`, as of `clock`.
    pub(crate) async fn run(
        self,
        env: &TestEnv,
        mailer: &Arc<ScriptedMailer>,
        clock: fn() -> UtcInstant,
        user_id: UserId,
    ) -> Result<(), Failure> {
        match self {
            Self::Verification => {
                let job = VerificationMail {
                    user_id,
                    address: parse_email(ADDRESS),
                };
                mail(env, mailer, clock, env.email_verifications(), job).await
            }
            Self::Reset => {
                let job = PasswordResetMail { user_id };
                mail(env, mailer, clock, env.password_resets(), job).await
            }
        }
    }

    /// Spends `token`, and returns whose it was, or `None` if it has expired.
    pub(crate) async fn spend(self, env: &TestEnv, token: &str) -> Option<UserId> {
        let (scope, token) = (env.write_scope(), token.parse().expect("token"));
        match self {
            Self::Verification => {
                let tokens = env.email_verifications();
                let used = scope
                    .run(move |transaction| {
                        Box::pin(
                            async move { tokens.use_email_verification(transaction, &token).await },
                        )
                    })
                    .await
                    .map(confirmed);
                match used {
                    Err(WriteScopeError::Operation(UseEmailVerificationError::Expired)) => None,
                    used => {
                        let consumption = used.expect("a usable token");
                        assert_eq!(consumption.email, ADDRESS);
                        Some(consumption.user_id)
                    }
                }
            }
            Self::Reset => {
                let tokens = env.password_resets();
                let used = scope
                    .run(move |transaction| {
                        Box::pin(
                            async move { tokens.use_password_reset(transaction, &token).await },
                        )
                    })
                    .await
                    .map(confirmed);
                match used {
                    Err(WriteScopeError::Operation(UsePasswordResetError::Expired)) => None,
                    used => Some(used.expect("a usable token")),
                }
            }
        }
    }
}
