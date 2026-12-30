//! What a claim returns: the jobs it claimed, and the dead jobs its sweeps
//! deleted. The rules it keeps are in the [parent module](super).

use sqlx::FromRow;

use super::{
    ClaimedJob, Failure, FailureClass, Job, JobAttempts, JobDiagnostic, JobKind, JobVersion,
    StoredJobPayload,
};

/// What one claim did: the jobs it claimed, and those its sweeps killed.
#[derive(Debug, Default)]
pub struct Claimed {
    pub jobs: Vec<ClaimedJob>,
    pub dead: Vec<DeadJob>,
}

/// A job that a claim deleted because its expiry had passed, as it was stored.
#[derive(Clone, Debug, FromRow)]
pub struct DeadJob {
    kind: JobKind,
    #[sqlx(rename = "payload_version")]
    version: JobVersion,
    attempts: JobAttempts,
    payload: StoredJobPayload,
    /// The last failure's, if it had failed before.
    diagnostic: Option<JobDiagnostic>,
}

impl DeadJob {
    #[must_use]
    pub fn kind(&self) -> &JobKind {
        &self.kind
    }

    #[must_use]
    pub fn version(&self) -> JobVersion {
        self.version
    }

    /// How many times it was started.
    #[must_use]
    pub fn attempts(&self) -> JobAttempts {
        self.attempts
    }

    /// What killed it, which for a job a claim deletes is always its expiry.
    #[must_use]
    pub fn failure(&self) -> FailureClass {
        FailureClass::Expired
    }

    #[must_use]
    pub fn diagnostic(&self) -> Option<&JobDiagnostic> {
        self.diagnostic.as_ref()
    }

    /// Reads the payload as a `J`.
    ///
    /// # Errors
    ///
    /// Returns a terminal failure when the payload is not a `J`, diagnosed by
    /// serde's error, which may quote the payload.
    pub fn decode<J: Job>(&self) -> Result<J, Failure> {
        self.payload.decode()
    }
}
