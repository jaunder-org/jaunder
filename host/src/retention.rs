//! Bounded vocabulary for transient-data retention maintenance.

/// A database domain with independently owned retention policy.
#[derive(Clone, Copy, Debug)]
pub enum Domain {
    Invites,
    EmailVerifications,
    PasswordResets,
    PasskeyCeremonies,
    BrowserSessions,
    FeedEvents,
    JobQueue,
}

impl Domain {
    /// Returns the bounded structured label shared by maintenance telemetry.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Invites => "invites",
            Self::EmailVerifications => "email_verifications",
            Self::PasswordResets => "password_resets",
            Self::PasskeyCeremonies => "passkey_ceremonies",
            Self::FeedEvents => "feed_events",
            Self::BrowserSessions => "browser_sessions",
            Self::JobQueue => "job_queue",
        }
    }
}

/// Outcome of one domain cleanup attempt.
#[derive(Clone, Copy, Debug)]
pub enum CleanupResult {
    Success,
    Failure,
}

impl CleanupResult {
    /// Returns the bounded structured label shared by maintenance telemetry.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_the_documented_bounded_vocabulary() {
        assert_eq!(Domain::Invites.label(), "invites");
        assert_eq!(Domain::BrowserSessions.label(), "browser_sessions");
        assert_eq!(Domain::EmailVerifications.label(), "email_verifications");
        assert_eq!(Domain::PasswordResets.label(), "password_resets");
        assert_eq!(Domain::FeedEvents.label(), "feed_events");
        assert_eq!(Domain::PasskeyCeremonies.label(), "passkey_ceremonies");
        assert_eq!(Domain::JobQueue.label(), "job_queue");
        assert_eq!(CleanupResult::Success.label(), "success");
        assert_eq!(CleanupResult::Failure.label(), "failure");
    }
}
