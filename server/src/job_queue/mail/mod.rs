//! The handlers of the jobs that send mail, and of the password-reset request that
//! decides whom reset mail goes to.
//!
//! Each reads what it needs when it performs, not when it was enqueued. One that
//! mails a token mints it then, and stores its hash in a write scope of its own
//! before sending: no transaction is open during SMTP, a raw token is never stored,
//! and a token's lifetime starts when its message is sent.

mod courier;
mod invitation;
mod reset_request;
mod schedule;
mod token;

#[cfg(test)]
pub(crate) mod fixture;

pub use courier::Courier;
pub use invitation::InvitationHandler;
pub use reset_request::ResetRequestHandler;
pub use token::{Mint, TokenMail, TokenMailHandler};
