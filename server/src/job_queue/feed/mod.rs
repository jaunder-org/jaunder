//! The handlers of the jobs that keep syndication feeds current and announce them
//! to a `WebSub` hub.
//!
//! A regeneration renders a feed from one publisher snapshot, then commits it,
//! fenced by the snapshot's generation, and enqueues the feed's publication in the
//! same short write scope. A publication announces the cached feed. Each takes
//! the publisher gate after its reads and before any transaction of its own, the
//! gate's lock order (ADR-0173), and holds it through the commit or the ping it
//! guards.

mod publication;
mod regeneration;

pub use publication::PublicationHandler;
pub use regeneration::RegenerationHandler;

use std::fmt;

use common::{MutationOutcome, time::UtcInstant};
use futures_util::future::BoxFuture;
use host::error::{self, ErrorClass, ErrorKind, SwallowedSource};
use storage::{
    WriteScope, WriteScopeError, WriteTransaction,
    job_queue::{Failure, FailureClass, JobQueue, NewJob},
};

/// A failure of class `class`, reported under `context` without the error's
/// text, which may quote a row. The diagnostic keeps the text for operators.
fn failure(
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

/// Enqueues `job` in the caller's transaction.
async fn enqueue(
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

/// Runs `operation` in a write scope of its own. A commit that is not
/// acknowledged fails the attempt, so the job runs again rather than lose what
/// the commit may not have kept.
async fn write<T>(
    write_scope: &WriteScope,
    operation: impl for<'scope> FnOnce(
        &'scope mut WriteTransaction,
    ) -> BoxFuture<'scope, Result<T, Failure>>,
) -> Result<T, Failure> {
    let (class, context) = (FailureClass::Storage, "server.feed.write");
    match write_scope.run(operation).await {
        Ok(MutationOutcome::Confirmed(value)) => Ok(value),
        Ok(MutationOutcome::CommitIndeterminate(_)) => Err(failure(
            class,
            context,
            "feed write",
            "commit acknowledgement was indeterminate",
        )),
        Err(WriteScopeError::Operation(failure)) => Err(failure),
        Err(WriteScopeError::Begin(error)) => Err(failure(class, context, "feed write", error)),
    }
}

#[cfg(test)]
mod fixture;
