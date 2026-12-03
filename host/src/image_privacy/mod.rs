//! Mandatory private upload preparation, owned across request cancellation.
//! Metadata removal runs only in the same-executable worker; admission,
//! private files and process reaping stay owned until placement or cleanup.
mod native;
mod process;
#[cfg(any(test, feature = "test-utils"))]
mod test_control;
mod wire;

/// The upload's covered claim, which [`UploadAttempt::prepare`] and
/// [`run_worker`] carry to the walkers.
pub use image_strip::Claim;
pub use native::{WORKER_ARGUMENT, run_worker};
pub use process::{UploadAttempt, UploadPreparer};
#[cfg(any(test, feature = "test-utils"))]
pub use test_control::{READY_FILE, WorkerTestControl, WorkerTestMode};
pub use wire::PreparationError;
