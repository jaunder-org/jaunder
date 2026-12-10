//! The contract a job handler implements, and its type-erased twin, through which
//! one runner holds handlers of every kind.

use std::time::Duration;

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

    /// How long a job of this kind waits after each failed attempt, and so how
    /// many attempts it gets. Each kind's schedule fits how long the system it
    /// depends on is expected to stay down.
    const SCHEDULE: Backoffs;

    /// Does the job's work outside any transaction of the runner's. It may open
    /// short write scopes of its own. `attempt` counts from one.
    async fn perform(&self, job: &Self::Job, attempt: JobAttempts) -> Result<(), Failure>;
}

/// How long a job waits after each failed attempt. The attempt after the last
/// wait is the job's last.
#[derive(Clone, Copy, Debug)]
pub struct Backoffs {
    pub first: Duration,
    pub rest: &'static [Duration],
}

impl Backoffs {
    #[must_use]
    pub fn attempt_budget(self) -> JobAttempts {
        // The first attempt, the one after `first`, and one after each of `rest`.
        JobAttempts::saturating(2 + self.rest.len())
    }

    /// Whether `attempt` is the last this schedule allows.
    #[must_use]
    pub fn is_last(self, attempt: JobAttempts) -> bool {
        attempt >= self.attempt_budget()
    }

    /// The wait after `attempt` failed. The queue gives up on the last attempt,
    /// whose wait therefore does not matter.
    #[must_use]
    pub fn after(self, attempt: JobAttempts) -> Duration {
        usize::try_from(attempt.value())
            .ok()
            .and_then(|attempt| attempt.checked_sub(2))
            .and_then(|index| self.rest.get(index).copied())
            .unwrap_or(self.first)
    }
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
