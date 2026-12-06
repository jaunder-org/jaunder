//! The contract a job handler implements, and its type-erased twin, through which
//! one runner holds handlers of every kind.

use async_trait::async_trait;
use storage::job_queue::{ClaimedJob, Failure, Job, JobAttempts};

/// Runs one kind of job.
///
/// The runner turns a panic into a failed attempt and reports it without its
/// message, but the process's panic hook still writes that message to stderr and
/// the diagnostic log. A handler must not panic with text from a payload.
#[async_trait]
pub trait Handler: Send + Sync + 'static {
    type Job: Job;

    /// Does the job's work outside any transaction of the runner's. It may open
    /// short write scopes of its own. `attempt` counts from one.
    async fn perform(&self, job: &Self::Job, attempt: JobAttempts) -> Result<(), Failure>;
}

/// A [`Handler`] whose job type is erased.
#[async_trait]
pub(super) trait ErasedHandler: Send + Sync {
    async fn perform(&self, claimed: &ClaimedJob) -> Result<(), Failure>;
}

#[async_trait]
impl<H: Handler> ErasedHandler for H {
    async fn perform(&self, claimed: &ClaimedJob) -> Result<(), Failure> {
        let job = claimed.decode()?;
        Handler::perform(self, &job, claimed.attempt()).await
    }
}
