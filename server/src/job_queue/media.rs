//! Removes a deleted Media Record's file once nothing names it.
//!
//! Each attempt decides afresh, through [`MediaManager::reclaim`], whether the
//! file may go. A reference whose ownership could not be resolved keeps the file
//! for now, and the attempt is retried rather than completed, so a failed probe
//! only delays the removal.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use common::media::MediaRef;
use storage::{
    MediaManager, MediaReclaimError, MediaReclaimOutcome,
    job_queue::{Failure, FailureClass, JobAttempts},
    media_jobs::MediaReclaim,
};

use crate::job_queue::{Backoffs, Handler};

/// Handles [`MediaReclaim`].
pub struct MediaReclaimHandler {
    manager: Arc<MediaManager>,
}

impl MediaReclaimHandler {
    #[must_use]
    pub fn new(manager: Arc<MediaManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Handler for MediaReclaimHandler {
    type Job = MediaReclaim;

    /// A failed unlink usually needs an operator to fix permissions or disk, so
    /// it is retried for about nine hours before it becomes a dead letter.
    const SCHEDULE: Backoffs = Backoffs {
        first: Duration::from_secs(30),
        rest: &[
            Duration::from_mins(2),
            Duration::from_mins(10),
            Duration::from_mins(30),
            Duration::from_hours(2),
            Duration::from_hours(6),
        ],
    };

    async fn perform(&self, job: &MediaReclaim, _attempt: JobAttempts) -> Result<(), Failure> {
        let media = job.media();
        attempt_result(&media, self.manager.reclaim(&media).await)
    }
}

/// How one reclaim attempt ends its job. A dead letter lists neither payload nor
/// key, so every diagnostic names the file for the operator.
fn attempt_result(
    media: &MediaRef,
    reclaimed: Result<MediaReclaimOutcome, MediaReclaimError>,
) -> Result<(), Failure> {
    match reclaimed {
        Ok(
            MediaReclaimOutcome::Unlinked
            | MediaReclaimOutcome::AlreadyGone
            | MediaReclaimOutcome::Kept,
        ) => Ok(()),
        Ok(MediaReclaimOutcome::Unresolved) => {
            Err(FailureClass::Transient.diagnosed(format_args!(
                "cannot resolve the ownership of a reference to media {}",
                media.path()
            )))
        }
        // The error names the file's full path.
        Err(error @ MediaReclaimError::Io { .. }) => Err(FailureClass::Internal.diagnosed(error)),
        Err(error @ MediaReclaimError::Storage(_)) => Err(FailureClass::Storage.diagnosed(
            format_args!("cannot reclaim media {}: {error}", media.path()),
        )),
    }
}

#[cfg(test)]
mod tests;
