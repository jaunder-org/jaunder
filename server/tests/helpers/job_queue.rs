//! What a producer left in the job queue.

use std::time::Duration;

use common::time::UtcInstant;
use storage::{
    feed_jobs::FeedRegeneration,
    job_queue::Job,
    test_support::{TestEnv, job_selection, pending_keys, run_confirmed},
};

/// Takes every job of type `J` that is due.
pub async fn enqueued<J: Job>(env: &TestEnv) -> Vec<J> {
    let queue = env.job_queue();
    let claimed = run_confirmed(&env.write_scope(), "claim jobs", move |transaction| {
        Box::pin(async move {
            queue
                .claim(
                    transaction,
                    &[job_selection::<J>()],
                    100,
                    Duration::from_hours(1),
                    UtcInstant::now(),
                )
                .await
        })
    })
    .await;
    claimed
        .iter()
        .map(|job| job.decode().expect("a payload of its kind"))
        .collect()
}

/// Requires the queue to be empty.
pub async fn assert_nothing_enqueued(env: &TestEnv) {
    let jobs = env.base.pool().scalar_i64("SELECT COUNT(*) FROM job_queue");
    assert_eq!(jobs.await.expect("count jobs"), 0);
}

/// Takes the feeds whose regeneration is pending, in path order, and empties the
/// queue of them, so that a test can see what its next mutation enqueues.
pub async fn take_feed_regenerations(env: &TestEnv) -> Vec<String> {
    let paths = pending_keys::<FeedRegeneration>(env).await;
    env.execute_raw_sql("DELETE FROM job_queue WHERE kind = 'feed.regenerate'")
        .await;
    paths
}
