//! Background jobs: what a handler of one kind supplies, and the runner that
//! carries a claimed job through it.
//!
//! A handler performs a job's work with no database transaction of the runner's
//! open. The runner then completes the job in a transaction of its own. Delivery
//! is at-least-once: a job whose completion does not commit performs again.

pub mod feed;
pub mod mail;
pub mod media;

mod handler;
pub use handler::{Backoffs, Handler};

mod runner;
pub(crate) use runner::LEASE;
pub use runner::{JobRunner, JobRunnerGuard, POLL_INTERVAL, Registration};

mod write;
pub(crate) use write::write;

#[cfg(test)]
mod test_support;
