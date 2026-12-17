//! A handler's write in a scope of its own.

use std::fmt;

use common::MutationOutcome;
use futures_util::future::BoxFuture;
use storage::{WriteScope, WriteScopeError, WriteTransaction, job_queue::Failure};

/// Runs `operation` in a write scope of its own. A commit that is not
/// acknowledged fails the attempt, so the job runs again rather than lose what
/// the commit may not have kept. `failed` makes the kind's failure of a scope
/// that could not begin or confirm its commit.
pub(crate) async fn write<T>(
    write_scope: &WriteScope,
    failed: impl FnOnce(&dyn fmt::Display) -> Failure,
    operation: impl for<'scope> FnOnce(
        &'scope mut WriteTransaction,
    ) -> BoxFuture<'scope, Result<T, Failure>>,
) -> Result<T, Failure> {
    match write_scope.run(operation).await {
        Ok(MutationOutcome::Confirmed(value)) => Ok(value),
        Ok(MutationOutcome::CommitIndeterminate(_)) => {
            Err(failed(&"commit acknowledgement was indeterminate"))
        }
        Err(WriteScopeError::Operation(failure)) => Err(failure),
        Err(WriteScopeError::Begin(error)) => Err(failed(&error)),
    }
}
