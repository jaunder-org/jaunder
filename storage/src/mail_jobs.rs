//! The jobs that send mail, and the password-reset request that leads to them,
//! as producers enqueue them.
//!
//! A mail payload says what to send and to whom. What can change before it is sent is
//! read then. Each constructor gives its job the key and expiry of its kind.

use std::time::Duration;

use common::{
    email::Email, ids::UserId, invite::InviteTtlHours, password_reset::PasswordResetIdentifier,
    time::UtcInstant,
};
use host::invite::InviteCode;
use serde::{Deserialize, Serialize};

use crate::job_queue::{Job, NewJob, UnencodableJob, no_secrets};

const PASSWORD_RESET_EXPIRY: Duration = Duration::from_hours(1);
const VERIFICATION_EXPIRY: Duration = Duration::from_hours(24);

/// Someone asked to reset the password of whoever `identifier` names. Its handler
/// looks them up and enqueues a [`PasswordResetMail`] for each one it may mail.
///
/// The identifier is stored as submitted, whether or not it names anyone, like an
/// invitation's recipient.
#[derive(Serialize, Deserialize)]
pub struct PasswordResetRequest {
    pub identifier: PasswordResetIdentifier,
}

impl Job for PasswordResetRequest {
    const KIND: &'static str = "mail.password_reset_request";
    const VERSION: u16 = 1;
    const SECRETS: fn(&Self) -> Vec<&str> = no_secrets;
}

impl PasswordResetRequest {
    /// An identifier has one such job waiting, which is worth running for as long
    /// as the mail it leads to.
    ///
    /// # Errors
    ///
    /// Returns an error when the job has no JSON form.
    pub fn new_job(&self, now: UtcInstant) -> Result<NewJob, UnencodableJob> {
        // The spelling the payload stores; `@` keeps a username's apart from an
        // address's.
        let key = String::from(self.identifier.clone());
        Ok(NewJob::new(self)?
            .keyed(key)
            .expiring_at(now.saturating_add(PASSWORD_RESET_EXPIRY)))
    }
}

/// Mails a user a link that resets their password.
#[derive(Serialize, Deserialize)]
pub struct PasswordResetMail {
    pub user_id: UserId,
}

impl Job for PasswordResetMail {
    const KIND: &'static str = "mail.password_reset";
    const VERSION: u16 = 1;
    const SECRETS: fn(&Self) -> Vec<&str> = no_secrets;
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

/// Mails a user a link that verifies an address as theirs.
#[derive(Serialize, Deserialize)]
pub struct VerificationMail {
    pub user_id: UserId,
    pub address: Email,
}

impl Job for VerificationMail {
    const KIND: &'static str = "mail.email_verification";
    const VERSION: u16 = 1;
    const SECRETS: fn(&Self) -> Vec<&str> = no_secrets;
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
    /// The code, whose holder can register.
    const SECRETS: fn(&Self) -> Vec<&str> = |job| vec![job.code.as_ref()];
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
    use common::test_support::{parse_email, parse_invite_ttl_hours};

    use super::*;
    use crate::test_support::job_queue::at;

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

    fn request(identifier: &str) -> PasswordResetRequest {
        PasswordResetRequest {
            identifier: identifier.parse().expect("identifier"),
        }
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
            stored(&request("alice")),
            stored(&request("Alice@Example.COM")),
            stored(&PasswordResetMail { user_id: user() }),
            stored(&verification("alice@example.com")),
            stored(&invitation()),
        ];
        assert_eq!(
            payloads,
            [
                (
                    "mail.password_reset_request",
                    r#"{"identifier":"alice"}"#.to_owned()
                ),
                (
                    "mail.password_reset_request",
                    r#"{"identifier":"Alice@example.com"}"#.to_owned()
                ),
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
    fn only_an_invitation_holds_a_secret_its_code() {
        let invitation = invitation();
        assert_eq!((InvitationMail::SECRETS)(&invitation), ["distinctive-code"]);
        assert!((PasswordResetRequest::SECRETS)(&request("alice")).is_empty());
        let reset = PasswordResetMail { user_id: user() };
        assert!((PasswordResetMail::SECRETS)(&reset).is_empty());
        let verification = verification("alice@example.com");
        assert!((VerificationMail::SECRETS)(&verification).is_empty());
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
        // One per identifier, spelled as its payload spells it, for as long as the
        // mail it leads to.
        for (identifier, key) in [
            ("alice", "alice"),
            ("Alice@Example.COM", "Alice@example.com"),
        ] {
            let job = request(identifier).new_job(at(0)).expect("job");
            assert_eq!(job.key_and_expiry(), (Some(key.to_owned()), Some(at(HOUR))));
        }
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
}
