//! Reading a stored payload back, which claimed and dead jobs share.

use serde_json::from_str;

use super::{Failure, FailureClass, Job, StoredJobPayload};

impl StoredJobPayload {
    /// Reads the payload as a `J`, or fails terminally, diagnosed by serde's
    /// error, which may quote the payload.
    pub(super) fn decode<J: Job>(&self) -> Result<J, Failure> {
        from_str(&self.0).map_err(|error| FailureClass::UndecodablePayload.diagnosed(error))
    }
}
