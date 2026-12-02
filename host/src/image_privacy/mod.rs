//! Mandatory private upload preparation, owned across request cancellation.
//! Metadata removal runs only in the same-executable worker; admission,
//! private files and process reaping stay owned until placement or cleanup.
mod native;
mod process;
mod strip;
#[cfg(any(test, feature = "test-utils"))]
mod test_control;
mod wire;

pub use native::{WORKER_ARGUMENT, run_worker};
pub use process::{UploadAttempt, UploadPreparer};
pub use strip::{Format, Invalid, is_covered_type};
#[cfg(any(test, feature = "test-utils"))]
pub use test_control::{READY_FILE, WorkerTestControl, WorkerTestMode};
pub use wire::PreparationError;
