//! The jobs that send mail, as producers enqueue them.
//!
//! A payload says what to send and to whom. What can change before it is sent is
//! read then. Each constructor gives its job the key and expiry of its kind.

use std::{sync::Arc, time::Duration};

use common::{
    email::Email, ids::UserId, invite::InviteTtlHours, password_reset::PasswordResetIdentifier,
    time::UtcInstant,
};
use host::{error::InternalError, invite::InviteCode};
use serde::{Deserialize, Serialize};

use crate::{
    UserStorage, WriteScope, WriteScopeError,
    job_queue::{Job, JobQueue, NewJob, UnencodableJob},
};

const PASSWORD_RESET_EXPIRY: Duration = Duration::from_hours(1);
const VERIFICATION_EXPIRY: Duration = Duration::from_hours(24);

/// Mails a user a link that resets their password.
#[derive(Serialize, Deserialize)]
pub struct PasswordResetMail {
    pub user_id: UserId,
}

impl Job for PasswordResetMail {
    const KIND: &'static str = "mail.password_reset";
    const VERSION: u16 = 1;
}

impl PasswordResetMail {
    /// A user has one such job, which is worth running for an hour.
    ///
    /// # Errors
    ///
    /// Returns an error when the job has no JSON form.
    pub fn new_job(&self, now: UtcInstant) -> Result<NewJob, UnencodableJob> {
        per_user(
            self,
            self.user_id,
            now.saturating_add(PASSWORD_RESET_EXPIRY),
        )
    }
}

/// `job`, as the one of its kind that `user_id` has.
fn per_user<J: Job>(
    job: &J,
    user_id: UserId,
    expires_at: UtcInstant,
) -> Result<NewJob, UnencodableJob> {
    Ok(NewJob::new(job)?.keyed(user_id).expiring_at(expires_at))
}

/// Enqueues reset mail for every user that `identifier` names and whose address is
/// verified, all of them or none. Without one it writes nothing, so a flood of
/// requests for accounts that do not exist never takes the write lock.
///
/// # Errors
///
/// Returns an error when the lookup or the enqueue fails. Its source may quote a
/// row or the identifier.
pub async fn enqueue_password_resets(
    identifier: &PasswordResetIdentifier,
    users: &dyn UserStorage,
    jobs: Arc<dyn JobQueue>,
    write_scope: &WriteScope,
    now: UtcInstant,
) -> Result<(), InternalError> {
    let matched = match identifier {
        PasswordResetIdentifier::Username(username) => users
            .get_user_by_username(username)
            .await
            .map(|user| user.into_iter().collect()),
        PasswordResetIdentifier::Email(email) => users.get_users_by_email(email).await,
    }
    .map_err(InternalError::storage)?;
    let mail = matched
        .into_iter()
        .filter(|user| user.email.is_some() && user.email_verified.is_verified())
        .map(|user| {
            PasswordResetMail {
                user_id: user.user_id,
            }
            .new_job(now)
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(InternalError::server)?;
    if mail.is_empty() {
        return Ok(());
    }
    // Either outcome is the same to the user, who sees no mail and asks again. The
    // scope has reported a lost acknowledgement.
    write_scope
        .run(move |transaction| {
            Box::pin(async move { jobs.enqueue_many(transaction, mail, now).await })
        })
        .await
        .map(|_| ())
        .map_err(|error| match error {
            WriteScopeError::Begin(error) => InternalError::storage(error),
            WriteScopeError::Operation(error) => InternalError::storage(error),
        })
}

/// Mails a user a link that verifies an address as theirs.
#[derive(Serialize, Deserialize)]
pub struct VerificationMail {
    pub user_id: UserId,
    pub address: Email,
}

impl Job for VerificationMail {
    const KIND: &'static str = "mail.email_verification";
    const VERSION: u16 = 1;
}

impl VerificationMail {
    /// A user has one such job, whatever the address, which is worth running for a
    /// day.
    ///
    /// # Errors
    ///
    /// Returns an error when the job has no JSON form.
    pub fn new_job(&self, now: UtcInstant) -> Result<NewJob, UnencodableJob> {
        per_user(self, self.user_id, now.saturating_add(VERIFICATION_EXPIRY))
    }
}

/// Mails someone an invitation to register.
#[derive(Serialize, Deserialize)]
pub struct InvitationMail {
    #[serde(with = "stored_code")]
    pub code: InviteCode,
    pub recipient: Email,
    /// How long the invitation was issued for, which the message says.
    pub ttl: InviteTtlHours,
}

impl Job for InvitationMail {
    const KIND: &'static str = "mail.invitation";
    const VERSION: u16 = 1;
}

impl InvitationMail {
    /// Each invitation has its own job, which is worth running while the
    /// invitation is.
    ///
    /// # Errors
    ///
    /// Returns an error when the job has no JSON form.
    pub fn new_job_expiring(&self, expires_at: UtcInstant) -> Result<NewJob, UnencodableJob> {
        Ok(NewJob::new(self)?.expiring_at(expires_at))
    }
}

/// How a stored payload spells an invitation code: as the raw code.
///
/// [`InviteCode`] itself has no serde, so this is a deliberate way out for the
/// secret. It leads only to the `job_queue` table, in the database that holds the same
/// code raw in `invites`.
mod stored_code {
    use host::invite::InviteCode;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub(super) fn serialize<S: Serializer>(
        code: &InviteCode,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(code.as_ref())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<InviteCode, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use common::test_support::{parse_email, parse_invite_ttl_hours, parse_username};
    use host::error::ErrorKind;
    use rstest::*;
    use rstest_reuse::*;

    use super::*;
    use crate::{
        EmailVerified, MockUserStorage, UserRecord,
        job_queue::{ClaimedJob, MockJobQueue},
        test_support::{
            Backend, SeedUser, backends,
            job_queue::{Fixture, at},
            job_selection, mock_write_scope, user_record,
            write_scope_with_commit_acknowledgement_loss,
        },
    };

    const HOUR: u64 = 60 * 60;

    fn user() -> UserId {
        UserId::from(7)
    }

    fn invitation() -> InvitationMail {
        InvitationMail {
            code: "distinctive-code".parse().expect("code"),
            recipient: parse_email("invitee@example.com"),
            ttl: parse_invite_ttl_hours("37"),
        }
    }

    fn verification(address: &str) -> VerificationMail {
        VerificationMail {
            user_id: user(),
            address: parse_email(address),
        }
    }

    async fn claim<J: Job>(fixture: &Fixture, seconds: u64) -> Vec<ClaimedJob> {
        fixture
            .claim(vec![job_selection::<J>()], 10, at(seconds))
            .await
    }

    #[test]
    fn mail_job_kinds_and_payloads_are_stable() {
        fn stored<J: Job + Serialize + for<'de> Deserialize<'de>>(
            job: &J,
        ) -> (&'static str, String) {
            let payload = serde_json::to_string(job).expect("encode");
            let decoded: J = serde_json::from_str(&payload).expect("decode");
            assert_eq!(serde_json::to_string(&decoded).expect("encode"), payload);
            (J::KIND, payload)
        }
        let payloads = [
            stored(&PasswordResetMail { user_id: user() }),
            stored(&verification("alice@example.com")),
            stored(&invitation()),
        ];
        assert_eq!(
            payloads,
            [
                ("mail.password_reset", r#"{"user_id":7}"#.to_owned()),
                (
                    "mail.email_verification",
                    r#"{"user_id":7,"address":"alice@example.com"}"#.to_owned()
                ),
                (
                    "mail.invitation",
                    r#"{"code":"distinctive-code","recipient":"invitee@example.com","ttl":37}"#
                        .to_owned()
                ),
            ]
        );
    }

    #[test]
    fn a_malformed_stored_code_is_refused() {
        let payload = r#"{"code":"bad code","recipient":"invitee@example.com","ttl":37}"#;
        assert!(serde_json::from_str::<InvitationMail>(payload).is_err());
        let payload = r#"{"code":37,"recipient":"invitee@example.com","ttl":37}"#;
        assert!(serde_json::from_str::<InvitationMail>(payload).is_err());
    }

    #[test]
    fn each_kind_of_mail_has_its_key_and_expiry() {
        let reset = PasswordResetMail { user_id: user() }.new_job(at(0));
        let reset = reset.expect("job").key_and_expiry();
        assert_eq!(reset, (Some("7".to_owned()), Some(at(HOUR))));
        // One per user, whatever the address.
        let verification = verification("first@example.com").new_job(at(0));
        let verification = verification.expect("job").key_and_expiry();
        assert_eq!(verification, (Some("7".to_owned()), Some(at(24 * HOUR))));
        // Each invitation is its own, and expires with the invitation.
        let invitation = invitation().new_job_expiring(at(HOUR));
        let invitation = invitation.expect("job").key_and_expiry();
        assert_eq!(invitation, (None, Some(at(HOUR))));
    }

    fn username(name: &str) -> PasswordResetIdentifier {
        PasswordResetIdentifier::Username(parse_username(name))
    }

    fn email(address: &str) -> PasswordResetIdentifier {
        PasswordResetIdentifier::Email(parse_email(address))
    }

    /// Seeds a user with `address` and returns its id and username.
    async fn seed(
        fixture: &Fixture,
        address: &str,
        verified: EmailVerified,
    ) -> (UserId, PasswordResetIdentifier) {
        let env = &fixture.env;
        let user = SeedUser::new()
            .email(address, verified)
            .seed(env.users(), env.write_scope())
            .await;
        (
            user.user_id,
            PasswordResetIdentifier::Username(user.username),
        )
    }

    async fn admit(
        fixture: &Fixture,
        identifier: &PasswordResetIdentifier,
    ) -> Result<(), InternalError> {
        let env = &fixture.env;
        enqueue_password_resets(
            identifier,
            env.users().as_ref(),
            env.job_queue(),
            &env.write_scope(),
            at(0),
        )
        .await
    }

    async fn reset_users(fixture: &Fixture) -> Vec<UserId> {
        let mut users: Vec<_> = claim::<PasswordResetMail>(fixture, 0)
            .await
            .iter()
            .map(|job| job.decode::<PasswordResetMail>().expect("payload").user_id)
            .collect();
        users.sort();
        users
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_reset_is_enqueued_for_each_verified_user_the_identifier_names(
        #[case] backend: Backend,
    ) {
        let fixture = Fixture::new(backend).await;
        let shared = "shared@example.com";
        let (first, by_username) = seed(&fixture, shared, EmailVerified::VERIFIED).await;
        seed(&fixture, shared, EmailVerified::VERIFIED).await;
        seed(&fixture, shared, EmailVerified::UNVERIFIED).await;
        seed(&fixture, "other@example.com", EmailVerified::VERIFIED).await;

        admit(&fixture, &by_username).await.expect("admitted");
        assert_eq!(reset_users(&fixture).await, [first]);

        let fixture = Fixture::new(backend).await;
        let mut verified = Vec::new();
        for verification in [
            EmailVerified::VERIFIED,
            EmailVerified::UNVERIFIED,
            EmailVerified::VERIFIED,
        ] {
            let (user_id, _) = seed(&fixture, shared, verification).await;
            if verification.is_verified() {
                verified.push(user_id);
            }
        }
        admit(&fixture, &email(shared)).await.expect("admitted");
        assert_eq!(reset_users(&fixture).await, verified);
    }

    // The user sees no difference, and the mail is sent if the commit took effect.
    #[apply(backends)]
    #[tokio::test]
    async fn a_reset_whose_commit_is_not_acknowledged_is_admitted(#[case] backend: Backend) {
        let fixture = Fixture::new(backend).await;
        let (user_id, by_username) =
            seed(&fixture, "alice@example.com", EmailVerified::VERIFIED).await;
        let env = &fixture.env;
        enqueue_password_resets(
            &by_username,
            env.users().as_ref(),
            env.job_queue(),
            &write_scope_with_commit_acknowledgement_loss(&env.write_scope()),
            at(0),
        )
        .await
        .expect("admitted");
        assert_eq!(reset_users(&fixture).await, [user_id]);
    }

    // guard:no-backend — mocks count the batches.
    #[tokio::test]
    async fn the_users_of_a_shared_address_are_enqueued_in_one_batch() {
        let mut users = MockUserStorage::new();
        users.expect_get_users_by_email().return_once(|_| {
            Ok([1, 2, 3]
                .map(|id| user_record(id, "shared@example.com", EmailVerified::VERIFIED))
                .into())
        });
        let mut jobs = MockJobQueue::new();
        jobs.expect_enqueue_many()
            .withf(|_, jobs, _| jobs.len() == 3)
            .times(1)
            .returning(|_, _, _| Ok(()));
        enqueue_password_resets(
            &email("shared@example.com"),
            &users,
            Arc::new(jobs),
            &mock_write_scope(),
            at(0),
        )
        .await
        .expect("admitted");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn without_a_verified_user_no_write_scope_is_opened(#[case] backend: Backend) {
        let fixture = Fixture::new(backend).await;
        // A scope over a closed pool cannot be opened.
        let write_scope = fixture.env.write_scope();
        fixture.env.base.close_pool().await;
        let admit = async |user: Option<UserRecord>| {
            let mut users = MockUserStorage::new();
            users
                .expect_get_user_by_username()
                .return_once(move |_| Ok(user));
            enqueue_password_resets(
                &username("alice"),
                &users,
                Arc::new(MockJobQueue::new()),
                &write_scope,
                at(0),
            )
            .await
        };
        admit(None).await.expect("absent");
        admit(Some(user_record(
            1,
            "shared@example.com",
            EmailVerified::UNVERIFIED,
        )))
        .await
        .expect("unverified");
        let mut without = user_record(1, "shared@example.com", EmailVerified::VERIFIED);
        without.email = None;
        admit(Some(without)).await.expect("no address");
        let opened = admit(Some(user_record(
            1,
            "shared@example.com",
            EmailVerified::VERIFIED,
        )))
        .await;
        assert_eq!(opened.expect_err("closed").kind(), ErrorKind::Storage);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_failed_lookup_or_enqueue_is_an_error(#[case] backend: Backend) {
        let fixture = Fixture::new(backend).await;
        let (_, by_username) = seed(&fixture, "alice@example.com", EmailVerified::VERIFIED).await;
        fixture.env.execute_raw_sql("DROP TABLE job_queue").await;
        let enqueue = admit(&fixture, &by_username).await.expect_err("no table");
        assert_eq!(enqueue.kind(), ErrorKind::Storage);
        fixture.env.base.close_pool().await;
        for identifier in [by_username, email("alice@example.com")] {
            let lookup = admit(&fixture, &identifier).await.expect_err("closed");
            assert_eq!(lookup.kind(), ErrorKind::Storage);
        }
    }
}
