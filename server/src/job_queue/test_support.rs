//! What the tests of the job handlers share: a runner over a queue fixture's
//! database, built from public parts only, and the services its handlers need.

use std::{env::var_os, sync::Arc, time::Duration};

use common::{ids::JobId, time::UtcInstant};
use host::image_privacy::UploadPreparer;
use storage::{
    MediaManager,
    test_support::{TestEnv, job_queue::Fixture, run_confirmed},
};

use super::{JobRunner, JobRunnerGuard, Registration};
use crate::media_ownership::LiveMediaReferenceOwnershipResolver;

/// Starts a runner of `registrations` over `jobs`, as of `clock`, that polls
/// as often as it can.
pub(super) fn start(
    jobs: &Fixture,
    registrations: Vec<Registration>,
    clock: fn() -> UtcInstant,
) -> JobRunnerGuard {
    let (_, queue, _) = jobs.env.job_queue_parts();
    let runner = JobRunner::new(queue, jobs.env.write_scope(), clock, registrations);
    let runner = runner.expect("runner");
    runner.start(Duration::from_millis(1)).expect("start")
}

/// A media manager over `env`'s database and storage path.
pub(super) fn media_manager(env: &TestEnv) -> MediaManager {
    let preparer = var_os("JAUNDER_TEST_EXECUTABLE").expect("test launcher supplies Jaunder");
    env.media_manager(
        Arc::new(env.media_content_locks()),
        env.base.instance_id().clone(),
        Arc::new(LiveMediaReferenceOwnershipResolver::new()),
        UploadPreparer::new(preparer.into()),
    )
}

/// Redrives the dead letters `ids` now, as an operator would.
pub(super) async fn redrive(env: &TestEnv, ids: Vec<JobId>) {
    let (_, _, queue) = env.job_queue_parts();
    run_confirmed(&env.write_scope(), "redrive", move |transaction| {
        Box::pin(async move {
            queue
                .redrive(transaction, &ids, None, UtcInstant::now())
                .await
        })
    })
    .await;
}
