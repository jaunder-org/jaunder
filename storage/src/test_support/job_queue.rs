//! Job queue fixtures: the selection any test claims with, the dead letters any
//! test starts from, and the queue operations and test kinds that `storage`'s own tests share.

use super::{CloseablePool, TestEnv, run_confirmed};
use crate::sql::QueryStorageExt;
use crate::{
    WriteScope,
    job_queue::{
        ClaimedJob, DeadLetterQueue, Failure, Job, JobAttempts, JobError, JobKind, JobQueue,
        JobVersion, NewJob, Requeued, RunnerQueue, Selection,
    },
};
use common::{ids::JobId, time::UtcInstant};
use std::{sync::Arc, time::Duration};

#[cfg(any(test, feature = "test-utils"))]
pub use queue::*;

/// The whole job queue, for a test that plays producer, runner and operator at
/// once. Production code holds only the part its caller needs.
pub trait WholeJobQueue: JobQueue + RunnerQueue + DeadLetterQueue {}

impl<T: JobQueue + RunnerQueue + DeadLetterQueue + ?Sized> WholeJobQueue for T {}

/// Selects one job at a time of type `J`, each of which gets three attempts.
#[must_use]
pub fn job_selection<J: Job>() -> Selection {
    job_selection_of::<J>(1)
}

/// Selects up to `limit` jobs of type `J`, each of which gets three attempts.
#[must_use]
pub fn job_selection_of<J: Job>(limit: usize) -> Selection {
    Selection {
        kind: JobKind::of::<J>(),
        version: JobVersion::of::<J>(),
        attempt_budget: JobAttempts::saturating(3),
        limit,
    }
}

/// Leaves a dead letter of each of `jobs`, of type `J`, terminated at `now` by
/// `failure`, and returns their ids. No other job of that type may be due.
///
/// # Panics
///
/// If the database fails, or `failure` is not terminal.
pub async fn bury<J: Job>(
    queue: Arc<dyn WholeJobQueue>,
    write_scope: &WriteScope,
    jobs: Vec<NewJob>,
    failure: Failure,
    now: UtcInstant,
) -> Vec<JobId> {
    run_confirmed(write_scope, "bury jobs", move |transaction| {
        Box::pin(async move {
            let selection = [job_selection_of::<J>(jobs.len())];
            queue.enqueue_many(transaction, jobs, now).await?;
            let lease = Duration::from_mins(5);
            let claimed = queue.claim(transaction, &selection, lease, now).await?.jobs;
            for job in &claimed {
                let settled = queue
                    .fail(transaction, job, failure.clone(), now, now)
                    .await?;
                assert_eq!(
                    settled,
                    Requeued::DeadLettered,
                    "a burial's failure is terminal"
                );
            }
            Ok::<_, JobError>(claimed.iter().map(ClaimedJob::id).collect())
        })
    })
    .await
}

/// The keys of the pending jobs of type `J`, sorted: for a feed job, its feed
/// path. They are sorted here because the backends collate text differently.
///
/// # Panics
///
/// If the database fails.
pub async fn pending_keys<J: Job>(env: &TestEnv) -> Vec<String> {
    let sql = "SELECT job_key FROM job_queue WHERE kind = $1 AND status = 'pending'";
    let mut keys: Vec<String> = crate::with_closeable_pool!(env.base.pool(), pool, {
        sqlx::query_scalar(sql)
            .bind_storage(JobKind::of::<J>())
            .fetch_all(pool)
            .await
            .unwrap()
    });
    keys.sort();
    keys
}

/// Which writes to the jobs table [`fail_job_writes`] makes fail.
#[derive(Clone, Copy)]
pub enum JobWrite {
    Insert,
    Delete,
}

/// Makes every `write` to the jobs table fail, with an error that quotes a secret.
///
/// # Panics
///
/// If the trigger cannot be created.
pub async fn fail_job_writes(env: &TestEnv, write: JobWrite) {
    let event = match write {
        JobWrite::Insert => "INSERT",
        JobWrite::Delete => "DELETE",
    };
    let pool = env.base.pool();
    let fail = match pool {
        CloseablePool::Sqlite(_) => "SELECT RAISE(ABORT, 'secret payload');",
        CloseablePool::Postgres(_) => "RAISE EXCEPTION 'secret payload';",
    };
    let statements = match pool {
        CloseablePool::Sqlite(_) => vec![format!(
            "CREATE TRIGGER fail_job_writes AFTER {event} ON job_queue BEGIN {fail} END"
        )],
        CloseablePool::Postgres(_) => vec![
            format!(
                "CREATE FUNCTION fail_job_writes() RETURNS trigger LANGUAGE plpgsql AS \
                 $$ BEGIN {fail} RETURN NULL; END $$"
            ),
            format!(
                "CREATE TRIGGER fail_job_writes AFTER {event} ON job_queue \
                 FOR EACH ROW EXECUTE FUNCTION fail_job_writes()"
            ),
        ],
    };
    for statement in statements {
        crate::with_closeable_pool!(pool, pool, {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(pool)
                .await
                .unwrap();
        });
    }
}

/// Undoes [`fail_job_writes`].
pub async fn mend_job_writes(env: &TestEnv) {
    let mend = match env.base.pool() {
        CloseablePool::Sqlite(_) => "DROP TRIGGER fail_job_writes",
        CloseablePool::Postgres(_) => "DROP TRIGGER fail_job_writes ON job_queue",
    };
    env.execute_raw_sql(mend).await;
}

/// A job queue over a database of its own, and a job kind that tests share.
#[cfg(any(test, feature = "test-utils"))]
pub mod queue {
    use std::{sync::Arc, time::Duration};

    use common::{pagination::PageSize, time::UtcInstant};
    use futures_util::future::BoxFuture;
    use serde::{Deserialize, Serialize};

    use crate::{
        WriteScopeError, WriteTransaction,
        job_queue::{Claimed, DeadLetter, Job, JobError, NewJob, Selection, no_secrets},
        test_support::{Backend, TestEnv, WholeJobQueue, confirmed},
    };

    pub(crate) const LEASE: Duration = Duration::from_mins(5);

    #[derive(Serialize, Deserialize, Debug, PartialEq)]
    pub struct Letter {
        pub(crate) to: String,
    }

    impl Job for Letter {
        const KIND: &'static str = "test.letter";
        const VERSION: u16 = 2;

        const SECRETS: fn(&Self) -> Vec<&str> = no_secrets;
    }

    /// A letter to `to`.
    ///
    /// # Panics
    ///
    /// Never: a letter always has a JSON form.
    #[must_use]
    pub fn letter(to: &str) -> NewJob {
        NewJob::new(&Letter { to: to.to_owned() }).unwrap()
    }

    /// One queue operation, to run in a transaction of the caller's choosing.
    pub(crate) type Operation<T, E> = Box<
        dyn for<'scope> FnOnce(&'scope mut WriteTransaction) -> BoxFuture<'scope, Result<T, E>>
            + Send,
    >;

    /// A queue over a fresh database. Each operation runs in a transaction of its
    /// own.
    pub struct Fixture {
        pub env: TestEnv,
        pub queue: Arc<dyn WholeJobQueue>,
    }

    impl Fixture {
        pub async fn new(backend: Backend) -> Self {
            let env = backend.setup().await;
            let queue = env.job_queue();
            Self { env, queue }
        }

        /// Runs `operation` in a transaction of its own.
        pub(crate) async fn run<T, E>(
            &self,
            operation: Operation<T, E>,
        ) -> Result<T, WriteScopeError<E>> {
            self.env.write_scope().run(operation).await.map(confirmed)
        }

        pub(crate) fn enqueuing(
            &self,
            jobs: Vec<NewJob>,
            now: UtcInstant,
        ) -> Operation<(), JobError> {
            let queue = Arc::clone(&self.queue);
            Box::new(move |transaction| {
                Box::pin(async move { queue.enqueue_many(transaction, jobs, now).await })
            })
        }

        /// Claims up to `limit` of each kind that `selections` select.
        pub(crate) fn claiming(
            &self,
            selections: Vec<Selection>,
            limit: usize,
            now: UtcInstant,
        ) -> Operation<Claimed, JobError> {
            let selections = selections
                .into_iter()
                .map(|selection| Selection { limit, ..selection })
                .collect();
            self.claiming_exactly(selections, now)
        }

        /// Claims up to each selection's own limit.
        pub(crate) fn claiming_exactly(
            &self,
            selections: Vec<Selection>,
            now: UtcInstant,
        ) -> Operation<Claimed, JobError> {
            let queue = Arc::clone(&self.queue);
            Box::new(move |transaction| {
                Box::pin(async move { queue.claim(transaction, &selections, LEASE, now).await })
            })
        }

        /// # Panics
        ///
        /// If the database fails.
        pub async fn enqueue(&self, jobs: Vec<NewJob>, now: UtcInstant) {
            self.run(self.enqueuing(jobs, now)).await.unwrap();
        }

        /// Claims up to `limit` of each kind that `selections` select at `now`,
        /// under a five-minute lease.
        ///
        /// # Panics
        ///
        /// If the database fails.
        pub async fn claim(
            &self,
            selections: Vec<Selection>,
            limit: usize,
            now: UtcInstant,
        ) -> Claimed {
            self.run(self.claiming(selections, limit, now))
                .await
                .unwrap()
        }

        /// The first page of dead letters, newest first.
        ///
        /// # Panics
        ///
        /// If the database fails.
        pub async fn dead(&self) -> Vec<DeadLetter> {
            self.queue
                .dead_letters(None, None, PageSize::default())
                .await
                .unwrap()
                .jobs
        }

        /// How many jobs are stored, whatever their state.
        ///
        /// # Panics
        ///
        /// If the database fails.
        pub async fn stored(&self) -> i64 {
            self.env
                .base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM job_queue")
                .await
                .unwrap()
        }
    }

    #[cfg(test)]
    pub(crate) use only_storage::*;

    /// What only `storage`'s own tests use.
    #[cfg(test)]
    mod only_storage {
        use std::{fmt, sync::Arc, time::Duration};

        use common::{ids::JobId, time::UtcInstant};
        use serde::{Deserialize, Serialize};

        use super::{Fixture, LEASE, Letter, Operation, letter};
        use crate::{
            WriteScopeError,
            job_queue::{
                ClaimedJob, DeadJob, Failure, FailureClass, Job, JobError, JobRedriveError, NewJob,
                Requeued, no_secrets,
            },
            test_support::{bury, job_selection},
        };

        #[derive(Serialize, Deserialize)]
        pub(crate) struct Parcel {}

        impl Job for Parcel {
            const KIND: &'static str = "test.parcel";
            const VERSION: u16 = 1;

            const SECRETS: fn(&Self) -> Vec<&str> = no_secrets;
        }

        /// Seconds after a fixed instant.
        pub(crate) fn at(seconds: u64) -> UtcInstant {
            "2026-11-30T12:00:00Z"
                .parse::<UtcInstant>()
                .unwrap()
                .checked_add(Duration::from_secs(seconds))
                .unwrap()
        }

        /// The instant at which a claim made at `seconds` has lapsed.
        pub(crate) fn lapsed(seconds: u64) -> UtcInstant {
            at(seconds + LEASE.as_secs() + 1)
        }

        /// What every failure in these tests says.
        pub(crate) const DIAGNOSTIC: &str = "421 try again later";

        pub(crate) fn transient() -> Failure {
            FailureClass::Transient.diagnosed(DIAGNOSTIC)
        }

        pub(crate) fn rejected() -> Failure {
            FailureClass::Rejected.diagnosed(DIAGNOSTIC)
        }

        impl Fixture {
            pub(crate) fn completing(&self, job: &ClaimedJob) -> Operation<(), JobError> {
                let (queue, job) = (Arc::clone(&self.queue), job.clone());
                Box::new(move |transaction| {
                    Box::pin(async move { queue.complete(transaction, &job).await })
                })
            }

            pub(crate) fn failing(
                &self,
                job: &ClaimedJob,
                failure: Failure,
                next_attempt_at: UtcInstant,
                now: UtcInstant,
            ) -> Operation<Requeued, JobError> {
                let (queue, job) = (Arc::clone(&self.queue), job.clone());
                Box::new(move |transaction| {
                    Box::pin(async move {
                        queue
                            .fail(transaction, &job, failure, next_attempt_at, now)
                            .await
                    })
                })
            }

            pub(crate) fn retrying(
                &self,
                job: &ClaimedJob,
                next_attempt_at: UtcInstant,
                now: UtcInstant,
            ) -> Operation<Requeued, JobError> {
                self.failing(job, transient(), next_attempt_at, now)
            }

            /// Fails `job` for good at `now`, which buries it.
            pub(crate) fn rejecting(
                &self,
                job: &ClaimedJob,
                now: UtcInstant,
            ) -> Operation<(), JobError> {
                let (queue, job) = (Arc::clone(&self.queue), job.clone());
                Box::new(move |transaction| {
                    Box::pin(async move {
                        let settled = queue.fail(transaction, &job, rejected(), now, now).await?;
                        assert_eq!(settled, Requeued::DeadLettered);
                        Ok(())
                    })
                })
            }

            pub(crate) fn redriving(
                &self,
                ids: Vec<JobId>,
                now: UtcInstant,
            ) -> Operation<(), JobRedriveError> {
                let queue = Arc::clone(&self.queue);
                Box::new(move |transaction| {
                    Box::pin(async move { queue.redrive(transaction, &ids, None, now).await })
                })
            }

            pub(crate) async fn claim_letters(&self, now: UtcInstant) -> Vec<ClaimedJob> {
                self.claim(vec![job_selection::<Letter>()], 10, now)
                    .await
                    .jobs
            }

            /// Claims letters at `now`, finding none to claim, and returns
            /// those the claim killed.
            pub(crate) async fn sweep_letters(&self, now: UtcInstant) -> Vec<DeadJob> {
                let claimed = self.claim(vec![job_selection::<Letter>()], 10, now).await;
                assert!(claimed.jobs.is_empty());
                claimed.dead
            }

            /// Uses up the attempts of every pending job, all of them or all
            /// but the last, as earlier attempts would have.
            pub(crate) async fn spend_attempts(&self, spent: Spent) {
                let sql = match spent {
                    Spent::All => "UPDATE job_queue SET attempts = 3 WHERE status = 'pending'",
                    Spent::AllButOne => {
                        "UPDATE job_queue SET attempts = 2 WHERE status = 'pending'"
                    }
                };
                self.env.base.pool().execute(sql).await.unwrap();
            }

            pub(crate) async fn claim_letter(&self, now: UtcInstant) -> ClaimedJob {
                let mut claimed = self.claim_letters(now).await;
                assert_eq!(claimed.len(), 1);
                claimed.remove(0)
            }

            pub(crate) async fn has_letters(&self, now: UtcInstant) -> bool {
                self.queue
                    .has_work(&[job_selection::<Letter>()], LEASE, now)
                    .await
                    .unwrap()
            }

            pub(crate) async fn complete(
                &self,
                job: &ClaimedJob,
            ) -> Result<(), WriteScopeError<JobError>> {
                self.run(self.completing(job)).await
            }

            pub(crate) async fn fail(
                &self,
                job: &ClaimedJob,
                failure: Failure,
                next_attempt_at: UtcInstant,
                now: UtcInstant,
            ) -> Result<Requeued, WriteScopeError<JobError>> {
                self.run(self.failing(job, failure, next_attempt_at, now))
                    .await
            }

            pub(crate) async fn retry(
                &self,
                job: &ClaimedJob,
                next_attempt_at: UtcInstant,
                now: UtcInstant,
            ) -> Result<Requeued, WriteScopeError<JobError>> {
                self.run(self.retrying(job, next_attempt_at, now)).await
            }

            pub(crate) async fn reject(
                &self,
                job: &ClaimedJob,
                now: UtcInstant,
            ) -> Result<(), WriteScopeError<JobError>> {
                self.run(self.rejecting(job, now)).await
            }

            pub(crate) async fn redrive(
                &self,
                ids: Vec<JobId>,
                now: UtcInstant,
            ) -> Result<(), WriteScopeError<JobRedriveError>> {
                self.run(self.redriving(ids, now)).await
            }

            pub(crate) fn pruning(&self, now: UtcInstant) -> Operation<u64, JobError> {
                let queue = Arc::clone(&self.queue);
                Box::new(move |transaction| {
                    Box::pin(async move { queue.prune(transaction, now).await })
                })
            }

            pub(crate) async fn prune(&self, now: UtcInstant) -> u64 {
                self.run(self.pruning(now)).await.unwrap()
            }

            /// Leaves a dead letter of each of `jobs` behind, terminated at
            /// `seconds`.
            pub(crate) async fn bury_letters(&self, jobs: Vec<NewJob>, seconds: u64) -> Vec<JobId> {
                let (queue, scope) = (Arc::clone(&self.queue), self.env.write_scope());
                bury::<Letter>(queue, &scope, jobs, rejected(), at(seconds)).await
            }

            /// Leaves a dead letter with `key` behind, terminated at `seconds`.
            pub(crate) async fn bury(&self, to: &str, key: &str, seconds: u64) -> JobId {
                self.bury_letters(vec![letter(to).keyed(key)], seconds)
                    .await[0]
            }
        }

        /// How many of a job's three attempts [`Fixture::spend_attempts`] uses.
        #[derive(Clone, Copy)]
        pub(crate) enum Spent {
            All,
            AllButOne,
        }

        pub(crate) fn recipient(job: &ClaimedJob) -> String {
            job.decode::<Letter>().unwrap().to
        }

        pub(crate) fn dead_recipient(job: &DeadJob) -> String {
            job.decode::<Letter>().unwrap().to
        }

        pub(crate) fn assert_lost<T: fmt::Debug>(result: &Result<T, WriteScopeError<JobError>>) {
            assert!(
                matches!(result, Err(WriteScopeError::Operation(JobError::ClaimLost))),
                "{result:?}"
            );
        }

        pub(crate) fn assert_refused(result: &Result<(), WriteScopeError<JobRedriveError>>) {
            use JobRedriveError::Rejected;
            assert!(
                matches!(result, Err(WriteScopeError::Operation(Rejected(_)))),
                "{result:?}"
            );
        }
    }
}
