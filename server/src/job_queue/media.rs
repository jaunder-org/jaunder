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
mod tests {
    use std::{io, path::PathBuf};

    use sqlx::Error::PoolClosed;

    use common::{
        media::MediaSource,
        test_support::{parse_content_hash, parse_filename},
    };

    use super::*;

    const MEDIA_PATH: &str =
        "upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/photo.jpg";

    #[test]
    fn each_reclaim_result_ends_its_job_as_agreed() {
        let media = MediaRef {
            source: MediaSource::Upload,
            sha256: parse_content_hash(
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            filename: parse_filename("photo.jpg"),
        };
        let attempt_result = |reclaimed| attempt_result(&media, reclaimed);
        for done in [
            MediaReclaimOutcome::Unlinked,
            MediaReclaimOutcome::AlreadyGone,
            MediaReclaimOutcome::Kept,
        ] {
            assert_eq!(attempt_result(Ok(done)), Ok(()));
        }
        let unresolved = attempt_result(Ok(MediaReclaimOutcome::Unresolved)).expect_err("retried");
        assert_eq!(unresolved.class, FailureClass::Transient);
        assert!(!unresolved.is_terminal());
        assert!(
            unresolved
                .diagnostic
                .expect("diagnosed")
                .as_str()
                .contains(MEDIA_PATH)
        );

        let blocked = MediaReclaimError::Io {
            path: PathBuf::from("/srv/media").join(MEDIA_PATH),
            source: io::Error::from(io::ErrorKind::IsADirectory),
        };
        let failure = attempt_result(Err(blocked)).expect_err("retried");
        assert_eq!(failure.class, FailureClass::Internal);
        assert!(!failure.is_terminal());
        let diagnostic = failure.diagnostic.expect("diagnosed");
        assert!(diagnostic.as_str().contains(MEDIA_PATH));
        assert!(
            diagnostic
                .as_str()
                .contains(&io::Error::from(io::ErrorKind::IsADirectory).to_string())
        );

        let failure =
            attempt_result(Err(MediaReclaimError::Storage(PoolClosed))).expect_err("retried");
        assert_eq!(failure.class, FailureClass::Storage);
        assert!(!failure.is_terminal());
        let diagnostic = failure.diagnostic.expect("diagnosed");
        assert!(diagnostic.as_str().contains(MEDIA_PATH));
        assert!(diagnostic.as_str().contains(&PoolClosed.to_string()));
    }
}
