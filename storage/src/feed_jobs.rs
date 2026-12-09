//! The jobs that keep syndication feeds current and announce them to a `WebSub`
//! hub, as producers enqueue them.
//!
//! A feed is regenerated, then published. Each job is keyed by its feed path, so
//! a feed has at most one pending job of each kind: a newer enqueue replaces it.

use common::time::UtcInstant;
use host::feed::FeedPath;
use serde::{Deserialize, Serialize};

use crate::{
    WriteTransaction,
    job_queue::{Job, JobError, JobQueue, NewJob},
};

/// Renders a feed and caches it.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedRegeneration {
    pub path: FeedPath,
}

impl Job for FeedRegeneration {
    const KIND: &'static str = "feed.regenerate";
    const VERSION: u16 = 1;
}

impl FeedRegeneration {
    /// A feed has one such job pending.
    #[must_use]
    pub fn new_job(&self) -> NewJob {
        keyed(self, &self.path)
    }
}

/// Announces a regenerated feed to the hub.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedPublication {
    pub path: FeedPath,
}

impl Job for FeedPublication {
    const KIND: &'static str = "feed.publish";
    const VERSION: u16 = 1;
}

impl FeedPublication {
    /// A feed has one such job pending.
    #[must_use]
    pub fn new_job(&self) -> NewJob {
        keyed(self, &self.path)
    }
}

fn keyed<J: Job>(job: &J, path: &FeedPath) -> NewJob {
    let Ok(job) = NewJob::new(job) else {
        unreachable!("a feed job is a feed path, which always has a JSON form")
    };
    job.keyed(path)
}

/// Enqueues the regeneration of each of `paths` in the caller's transaction, due
/// at `now`, in one enqueue.
///
/// # Errors
///
/// Returns the queue's error, on which the caller must roll back.
pub async fn enqueue_regenerations(
    jobs: &dyn JobQueue,
    transaction: &mut WriteTransaction,
    paths: &[FeedPath],
    now: UtcInstant,
) -> Result<(), JobError> {
    let regenerations = paths
        .iter()
        .map(|path| FeedRegeneration { path: path.clone() }.new_job())
        .collect();
    jobs.enqueue_many(transaction, regenerations, now).await
}

/// The database failure behind a failed enqueue, for a producer whose own error
/// carries a database error. An enqueue holds no claim, so it has none to lose.
pub(crate) fn enqueue_failure(error: JobError) -> sqlx::Error {
    match error {
        JobError::Db(error) => error,
        JobError::ClaimLost => unreachable!("an enqueue holds no claim to lose"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rstest::*;
    use rstest_reuse::*;

    use super::*;
    use crate::{
        WriteScopeError,
        job_queue::MockJobQueue,
        test_support::{
            Backend, backends, confirmed, fp,
            job_queue::{Fixture, at},
            job_selection, mock_write_scope, run_confirmed,
        },
    };

    const SITE: &str = "/feed.rss";
    const ALICE: &str = "/~alice/feed.atom";

    #[test]
    fn feed_job_kinds_and_payloads_are_stable() {
        let regeneration = FeedRegeneration { path: fp(SITE) };
        let publication = FeedPublication { path: fp(ALICE) };
        let stored = [
            (
                FeedRegeneration::KIND,
                serde_json::to_string(&regeneration).unwrap(),
            ),
            (
                FeedPublication::KIND,
                serde_json::to_string(&publication).unwrap(),
            ),
        ];
        assert_eq!(
            stored,
            [
                ("feed.regenerate", r#"{"path":"/feed.rss"}"#.to_owned()),
                ("feed.publish", r#"{"path":"/~alice/feed.atom"}"#.to_owned()),
            ]
        );
        let decoded: FeedPublication =
            serde_json::from_str(r#"{"path":"/~alice/feed.atom"}"#).unwrap();
        assert_eq!(decoded, publication);
    }

    #[test]
    fn each_feed_job_is_keyed_by_its_path_and_never_expires() {
        let regeneration = FeedRegeneration { path: fp(SITE) }.new_job();
        assert_eq!(regeneration.key_and_expiry(), (Some(SITE.to_owned()), None));
        let publication = FeedPublication { path: fp(ALICE) }.new_job();
        assert_eq!(publication.key_and_expiry(), (Some(ALICE.to_owned()), None));
    }

    async fn enqueue(
        fixture: &Fixture,
        paths: Vec<FeedPath>,
        seconds: u64,
    ) -> Result<(), WriteScopeError<JobError>> {
        let queue = Arc::clone(&fixture.queue);
        fixture
            .env
            .write_scope()
            .run(move |transaction| {
                Box::pin(async move {
                    enqueue_regenerations(queue.as_ref(), transaction, &paths, at(seconds)).await
                })
            })
            .await
            .map(confirmed)
    }

    async fn claimed_paths<J: Job>(fixture: &Fixture, path_of: fn(J) -> FeedPath) -> Vec<String> {
        let claimed = fixture.claim(vec![job_selection::<J>()], 9, at(1)).await;
        let mut paths: Vec<String> = claimed
            .iter()
            .map(|job| path_of(job.decode::<J>().unwrap()).to_string())
            .collect();
        paths.sort();
        paths
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_feed_has_one_pending_job_of_each_kind(#[case] backend: Backend) {
        let fixture = Fixture::new(backend).await;
        enqueue(&fixture, vec![fp(SITE), fp(ALICE), fp(SITE)], 0)
            .await
            .unwrap();
        enqueue(&fixture, vec![fp(ALICE)], 1).await.unwrap();
        let regenerated = claimed_paths(&fixture, |job: FeedRegeneration| job.path).await;
        assert_eq!(regenerated, [SITE, ALICE]);

        let publication = || FeedPublication { path: fp(SITE) }.new_job();
        let regeneration = FeedRegeneration { path: fp(SITE) }.new_job();
        fixture
            .enqueue(vec![publication(), publication(), regeneration], at(1))
            .await;
        let published = claimed_paths(&fixture, |job: FeedPublication| job.path).await;
        assert_eq!(published, [SITE]);
    }

    // guard:no-backend — a mock counts the enqueues.
    #[tokio::test]
    async fn regenerations_are_enqueued_in_one_call() {
        let mut jobs = MockJobQueue::new();
        jobs.expect_enqueue_many()
            .withf(|_, jobs, now| jobs.len() == 2 && *now == at(5))
            .times(1)
            .returning(|_, _, _| Ok(()));
        let jobs: Arc<dyn JobQueue> = Arc::new(jobs);
        run_confirmed(&mock_write_scope(), "enqueue", move |transaction| {
            Box::pin(async move {
                let paths = [fp(SITE), fp(ALICE)];
                enqueue_regenerations(jobs.as_ref(), transaction, &paths, at(5)).await
            })
        })
        .await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_failed_enqueue_is_the_queue_error(#[case] backend: Backend) {
        let fixture = Fixture::new(backend).await;
        fixture.env.execute_raw_sql("DROP TABLE job_queue").await;
        let result = enqueue(&fixture, vec![fp(SITE)], 0).await;
        assert!(
            matches!(result, Err(WriteScopeError::Operation(JobError::Db(_)))),
            "{result:?}"
        );
    }
}
