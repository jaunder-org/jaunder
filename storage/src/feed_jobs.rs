//! The jobs that keep syndication feeds current and announce them to a `WebSub`
//! hub, as producers enqueue them.
//!
//! A feed is regenerated, then published. Each job is keyed by its feed path, so
//! a feed has at most one pending job of each kind: a newer enqueue replaces it.
//! A feed path is public, so unlike other keys it is shown to operators.

use common::time::UtcInstant;
use host::feed::FeedPath;
use serde::{Deserialize, Serialize};

use crate::{
    WriteTransaction,
    job_queue::{DeadLetter, Job, JobError, JobKind, JobQueue, NewJob},
};

/// Renders a feed and caches it.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedRegeneration {
    pub path: FeedPath,
}

impl Job for FeedRegeneration {
    const KIND: &'static str = "feed.regenerate";
    const VERSION: u16 = 1;

    fn secrets(&self) -> Vec<&str> {
        Vec::new()
    }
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

    fn secrets(&self) -> Vec<&str> {
        Vec::new()
    }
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

/// The kinds of feed job: regeneration, then publication.
#[must_use]
pub fn kinds() -> [JobKind; 2] {
    [
        JobKind::of::<FeedRegeneration>(),
        JobKind::of::<FeedPublication>(),
    ]
}

/// What an operator sees of a dead feed job: what any dead letter shows, and the
/// feed path the job is keyed by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedDeadLetter {
    pub letter: DeadLetter,
    /// Absent when the stored key is not a feed path.
    pub feed_path: Option<FeedPath>,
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

    use common::{ids::JobId, pagination::PageSize};
    use rstest::*;
    use rstest_reuse::*;

    use super::*;
    use crate::{
        WriteScopeError,
        job_queue::{
            DeadLetterCursor, DeadLetterPage, Failure, FailureClass, JobAttempts, JobDiagnostic,
            JobRedriveError, MockJobQueue,
        },
        mail_jobs::VerificationMail,
        test_support::{
            Backend, backends, bury, confirmed, fp,
            job_queue::{Fixture, Letter, at, letter},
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
            .jobs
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

    async fn bury_one<J: Job>(
        fixture: &Fixture,
        job: NewJob,
        failure: Failure,
        seconds: u64,
    ) -> JobId {
        let (queue, scope) = (Arc::clone(&fixture.queue), fixture.env.write_scope());
        bury::<J>(queue, &scope, vec![job], failure, at(seconds)).await[0]
    }

    async fn page(
        fixture: &Fixture,
        cursor: Option<DeadLetterCursor>,
        size: u32,
    ) -> DeadLetterPage<FeedDeadLetter> {
        fixture
            .queue
            .feed_dead_letters(cursor, PageSize::clamped(size))
            .await
            .unwrap()
    }

    fn shown(page: &DeadLetterPage<FeedDeadLetter>) -> Vec<(JobId, JobKind, Option<FeedPath>)> {
        page.jobs
            .iter()
            .map(|dead| {
                let letter = &dead.letter;
                (letter.id, letter.kind.clone(), dead.feed_path.clone())
            })
            .collect()
    }

    #[apply(backends)]
    #[tokio::test]
    async fn feed_dead_letters_show_their_path_and_kind_newest_first(#[case] backend: Backend) {
        let fixture = Fixture::new(backend).await;
        let regeneration = FeedRegeneration { path: fp(SITE) }.new_job();
        let render = FailureClass::Rejected.diagnosed("render failed");
        let regenerated = bury_one::<FeedRegeneration>(&fixture, regeneration, render, 10).await;
        let publication = FeedPublication { path: fp(ALICE) }.new_job();
        let gone = FailureClass::Rejected.diagnosed("410 gone");
        let published = bury_one::<FeedPublication>(&fixture, publication, gone, 20).await;
        // Another kind's key is never decoded or shown here.
        let secret = letter("secret").keyed("/secret.rss");
        bury_one::<Letter>(&fixture, secret, FailureClass::Rejected.into(), 30).await;

        let both = page(&fixture, None, 10).await;
        let [regenerate, publish] = kinds();
        assert_eq!(
            shown(&both),
            [
                (published, publish, Some(fp(ALICE))),
                (regenerated, regenerate, Some(fp(SITE))),
            ]
        );
        assert_eq!(both.next_cursor, None);
        let dead = &both.jobs[0].letter;
        assert_eq!(
            (dead.attempts, dead.terminal_at, dead.failure),
            (
                JobAttempts::saturating(1),
                at(20),
                Some(FailureClass::Rejected)
            )
        );
        let diagnostic = dead.diagnostic.as_ref().map(JobDiagnostic::as_str);
        assert_eq!(diagnostic, Some("410 gone"));

        let first = page(&fixture, None, 1).await;
        assert_eq!(shown(&first)[0].0, published);
        let rest = page(&fixture, first.next_cursor, 1).await;
        assert_eq!(shown(&rest)[0].0, regenerated);
        assert_eq!(rest.next_cursor, None);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_feed_dead_letter_whose_key_is_not_a_feed_path_is_still_listed(
        #[case] backend: Backend,
    ) {
        let fixture = Fixture::new(backend).await;
        let failure = FailureClass::Rejected.into();
        let bad = FeedRegeneration { path: fp(SITE) }.new_job();
        let bad = bury_one::<FeedRegeneration>(&fixture, bad, failure, 10).await;
        let good = FeedRegeneration { path: fp(ALICE) }.new_job();
        let failure = FailureClass::Rejected.into();
        let good = bury_one::<FeedRegeneration>(&fixture, good, failure, 20).await;
        fixture
            .env
            .execute_raw_sql(
                "UPDATE job_queue SET job_key = 'not a feed path' WHERE job_key = '/feed.rss'",
            )
            .await;

        let [regenerate, _] = kinds();
        assert_eq!(
            shown(&page(&fixture, None, 10).await),
            [
                (good, regenerate.clone(), Some(fp(ALICE))),
                (bad, regenerate, None),
            ]
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_feed_redrive_refuses_a_mail_jobs_id(#[case] backend: Backend) {
        let fixture = Fixture::new(backend).await;
        let failure = FailureClass::Rejected.into();
        let feed = FeedRegeneration { path: fp(SITE) }.new_job();
        let feed = bury_one::<FeedRegeneration>(&fixture, feed, failure, 10).await;
        let mail = VerificationMail {
            user_id: 1.into(),
            address: "ada@example.test".parse().unwrap(),
        };
        let mail = mail.new_job(at(10)).unwrap();
        let mail =
            bury_one::<VerificationMail>(&fixture, mail, FailureClass::Rejected.into(), 10).await;

        let redrive = async |ids: Vec<JobId>| {
            let queue = Arc::clone(&fixture.queue);
            fixture
                .env
                .write_scope()
                .run(move |transaction| {
                    Box::pin(async move {
                        let kinds = kinds();
                        queue.redrive(transaction, &ids, Some(&kinds), at(11)).await
                    })
                })
                .await
                .map(confirmed)
        };
        for refused in [vec![mail], vec![feed, mail]] {
            assert!(
                matches!(
                    redrive(refused).await,
                    Err(WriteScopeError::Operation(JobRedriveError::Rejected(_)))
                ),
                "a mail job is not a feed job"
            );
        }
        assert_eq!(fixture.dead().await.len(), 2, "nothing was redriven");
        redrive(vec![feed]).await.unwrap();
        assert_eq!(fixture.dead().await.len(), 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_failed_feed_dead_letter_read_is_the_database_error(#[case] backend: Backend) {
        let fixture = Fixture::new(backend).await;
        fixture.env.execute_raw_sql("DROP TABLE job_queue").await;
        let read = fixture
            .queue
            .feed_dead_letters(None, PageSize::default())
            .await;
        assert!(matches!(read, Err(JobError::Db(_))), "{read:?}");
    }
}
