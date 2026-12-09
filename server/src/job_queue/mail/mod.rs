//! The handlers of the jobs that send mail.
//!
//! Each reads what it needs when it performs, not when it was enqueued. One that
//! mails a token mints it then, and stores its hash in a write scope of its own
//! before sending: no transaction is open during SMTP, a raw token is never stored,
//! and a token's lifetime starts when its message is sent.

use std::time::Duration;

use super::Backoffs;

mod courier;
mod invitation;
mod token;

/// Retries for about nine hours, so that mail outlasts a relay's ordinary outage.
const BACKOFFS: Backoffs = Backoffs {
    first: Duration::from_secs(30),
    rest: &[
        Duration::from_mins(2),
        Duration::from_mins(10),
        Duration::from_mins(30),
        Duration::from_hours(2),
        Duration::from_hours(6),
    ],
};

#[cfg(test)]
pub(crate) mod fixture;

pub use courier::Courier;
pub use invitation::InvitationHandler;
pub use token::{Mint, TokenMail, TokenMailHandler};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mail_is_retried_for_about_nine_hours() {
        let seconds = |wait: Duration| wait.as_secs();
        assert_eq!(seconds(BACKOFFS.first), 30);
        let rest: Vec<_> = BACKOFFS.rest.iter().copied().map(seconds).collect();
        assert_eq!(rest, [120, 600, 1800, 7200, 21600]);
    }
}
