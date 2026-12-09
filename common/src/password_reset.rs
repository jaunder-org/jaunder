//! What someone submits to begin a password reset.

use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    email::{Email, InvalidEmail},
    username::{InvalidUsername, Username},
};

/// The validated identifier submitted to begin a password reset.
///
/// Classification is deliberate: `@` commits input to the email parser, so a
/// malformed email-looking identifier cannot be accepted as a username.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum PasswordResetIdentifier {
    Username(Username),
    Email(Email),
}

/// Error returned when a password-reset identifier fails its selected parser.
#[derive(Debug, Error)]
pub enum InvalidPasswordResetIdentifier {
    #[error(transparent)]
    Username(#[from] InvalidUsername),
    #[error(transparent)]
    Email(#[from] InvalidEmail),
}

impl InvalidPasswordResetIdentifier {
    /// Stable validation feedback safe to return across the wire boundary.
    #[must_use]
    pub fn user_message(&self) -> &'static str {
        match self {
            Self::Username(_) => "username must be non-empty and match [a-z0-9_-]+",
            Self::Email(_) => "invalid email address",
        }
    }

    /// Bounded reason code for decode-failure telemetry.
    #[must_use]
    pub fn telemetry_code(&self) -> &'static str {
        match self {
            Self::Username(_) => "invalid_username",
            Self::Email(_) => "invalid_email",
        }
    }
}

impl FromStr for PasswordResetIdentifier {
    type Err = InvalidPasswordResetIdentifier;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.contains('@') {
            Ok(Self::Email(value.parse()?))
        } else {
            Ok(Self::Username(value.parse()?))
        }
    }
}

impl TryFrom<String> for PasswordResetIdentifier {
    type Error = InvalidPasswordResetIdentifier;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<PasswordResetIdentifier> for String {
    fn from(value: PasswordResetIdentifier) -> Self {
        match value {
            PasswordResetIdentifier::Username(username) => username.into(),
            PasswordResetIdentifier::Email(email) => email.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_reset_identifier_classifies_and_canonicalizes_input() {
        assert_eq!(
            "Alice".parse::<PasswordResetIdentifier>().unwrap(),
            PasswordResetIdentifier::Username("alice".parse::<Username>().unwrap())
        );
        assert_eq!(
            "Local.Part@EXAMPLE.COM"
                .parse::<PasswordResetIdentifier>()
                .unwrap(),
            PasswordResetIdentifier::Email("Local.Part@example.com".parse::<Email>().unwrap())
        );
    }

    #[test]
    fn password_reset_identifier_rejects_the_selected_invalid_variant() {
        let email_error = "alice@"
            .parse::<PasswordResetIdentifier>()
            .expect_err("email-shaped invalid input is rejected as Email");
        assert!(matches!(
            email_error,
            InvalidPasswordResetIdentifier::Email(_)
        ));
        assert_eq!(email_error.user_message(), "invalid email address");
        assert_eq!(email_error.telemetry_code(), "invalid_email");

        let username_error = "alice.example"
            .parse::<PasswordResetIdentifier>()
            .expect_err("non-email invalid input is rejected as Username");
        assert!(matches!(
            username_error,
            InvalidPasswordResetIdentifier::Username(_)
        ));
        assert_eq!(
            username_error.user_message(),
            "username must be non-empty and match [a-z0-9_-]+"
        );
        assert_eq!(username_error.telemetry_code(), "invalid_username");
    }
}
