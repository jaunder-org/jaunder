//! The steps both feed handlers take alike: reporting a failure, enqueueing a
//! job in a transaction, and failing a write in a scope of their own.

use std::fmt;

use common::time::UtcInstant;
use host::error::{self, ErrorClass, ErrorKind, SwallowedSource};
use storage::{
    WriteTransaction,
    job_queue::{Failure, FailureClass, JobQueue, NewJob},
};

/// A failure of class `class`, reported under `context` without the error's
/// text, which may quote a row. The diagnostic keeps the text for operators.
pub(super) fn failure(
    class: FailureClass,
    context: &'static str,
    what: &str,
    error: impl fmt::Display,
) -> Failure {
    let kind = match class {
        FailureClass::Storage => ErrorKind::Storage,
        _ => ErrorKind::Internal,
    };
    error::report_swallowed(
        kind,
        ErrorClass::Transient,
        context,
        SwallowedSource::Redacted,
    );
    class.diagnosed(format_args!("{what}: {error}"))
}

/// The publisher snapshot could not be read.
pub(super) fn snapshot_failure(error: impl fmt::Display) -> Failure {
    let (context, what) = (
        "server.feed.publisher_snapshot",
        "publisher snapshot read failed",
    );
    failure(FailureClass::Storage, context, what, error)
}

/// The publisher gate could not be taken.
pub(super) fn gate_failure(error: impl fmt::Display) -> Failure {
    let context = "server.feed.finalization_guard";
    let what = "publisher finalization unavailable";
    failure(FailureClass::Internal, context, what, error)
}

/// Enqueues `job` in the caller's transaction.
pub(super) async fn enqueue(
    jobs: &dyn JobQueue,
    transaction: &mut WriteTransaction,
    job: NewJob,
    now: UtcInstant,
) -> Result<(), Failure> {
    jobs.enqueue_many(transaction, vec![job], now)
        .await
        .map_err(|error| {
            failure(
                FailureClass::Storage,
                "server.feed.enqueue",
                "feed job enqueue failed",
                error,
            )
        })
}

/// A write scope of a feed job's that could not begin or confirm its commit.
pub(super) fn write_failure(error: &dyn fmt::Display) -> Failure {
    failure(
        FailureClass::Storage,
        "server.feed.write",
        "feed write",
        error,
    )
}
