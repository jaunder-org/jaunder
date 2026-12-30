use sqlx::Postgres;

use crate::job_queue::JobDialect;

impl JobDialect for Postgres {
    const SKIP_LOCKED: &'static str = " FOR UPDATE SKIP LOCKED";
    // The "C" collation compares bytes, as an enqueue orders its keys.
    const KEY_ORDER: &'static str = "kind COLLATE \"C\", job_key COLLATE \"C\"";
}

/// The queue's rules between two live transactions, under `READ COMMITTED`.
/// Each test holds one transaction open at a known point, runs another, and
/// asserts from the database's own lock waits whether the second waits for the
/// first or passes it by, before ending the first. Any database error fails these
/// tests, so none of them lets a unique violation or a deadlock out.
#[cfg(test)]
mod tests {
    use std::{fmt::Debug, sync::Arc};

    use common::{ids::JobId, time::UtcInstant};
    use rstest::*;
    use rstest_reuse::*;
    use tokio::{sync::oneshot, task::JoinHandle};

    use crate::{
        WriteScopeError,
        job_queue::{
            Claimed, ClaimedJob, FailureClass, JobError, JobRedriveError, NewJob, Requeued,
        },
        sql::RowCount,
        test_support::{
            Backend, confirmed,
            job_queue::{
                Fixture, Letter, Operation, Parcel, Spent, assert_lost, assert_refused, at,
                dead_recipient, lapsed, letter, recipient,
            },
            job_selection, postgres_only,
        },
        write_scope::postgres_connection,
    };

    type Outcome<T, E> = Result<T, WriteScopeError<E>>;

    /// A transaction that has done its work and has not ended.
    struct Held<T, E> {
        end: oneshot::Sender<()>,
        task: JoinHandle<Outcome<T, E>>,
    }

    impl<T: Debug, E: Debug> Held<T, E> {
        async fn commit(self) -> T {
            self.end.send(()).unwrap();
            self.task.await.unwrap().unwrap()
        }

        async fn roll_back(self) {
            self.task.abort();
            assert!(self.task.await.unwrap_err().is_cancelled());
        }
    }

    /// How a claimed job's attempt settles.
    #[derive(Clone, Copy, Debug)]
    enum Settle {
        Complete,
        Retry,
        DeadLetter,
    }

    /// Which of a pending place's columns sorts, by default, other than by
    /// its bytes.
    #[derive(Clone, Copy, Debug)]
    enum Collated {
        Neither,
        Keys,
        Kinds,
    }

    impl Fixture {
        /// Does `operation` in a transaction and leaves it open.
        async fn hold<T, E>(&self, operation: Operation<T, E>) -> Held<T, E>
        where
            T: Send + 'static,
            E: Debug + Send + 'static,
        {
            let (worked, work) = oneshot::channel();
            let (end, ended) = oneshot::channel::<()>();
            let scope = self.env.write_scope();
            let task = tokio::spawn(async move {
                scope
                    .run(move |transaction| {
                        Box::pin(async move {
                            let value = operation(transaction).await?;
                            worked.send(()).unwrap();
                            ended.await.unwrap();
                            Ok(value)
                        })
                    })
                    .await
                    .map(confirmed)
            });
            work.await.unwrap();
            Held { end, task }
        }

        fn start<T, E>(&self, operation: Operation<T, E>) -> JoinHandle<Outcome<T, E>>
        where
            T: Send + 'static,
            E: Send + 'static,
        {
            let scope = self.env.write_scope();
            tokio::spawn(async move { scope.run(operation).await.map(confirmed) })
        }

        /// Starts `operation` and returns once the database has it waiting for
        /// another transaction, making `blocked` transactions that wait.
        async fn block<T, E>(
            &self,
            operation: Operation<T, E>,
            blocked: u64,
        ) -> JoinHandle<Outcome<T, E>>
        where
            T: Send + 'static,
            E: Send + 'static,
        {
            let task = self.start(operation);
            while self.blocked().await < blocked {
                assert!(!task.is_finished(), "it did not wait");
                tokio::task::yield_now().await;
            }
            task
        }

        /// Runs `operation` to its end, failing if the database ever has it
        /// waiting for another transaction. Transactions already waiting are
        /// left as they are.
        async fn pass<T, E>(&self, operation: Operation<T, E>) -> Outcome<T, E>
        where
            T: Send + 'static,
            E: Send + 'static,
        {
            let waiting = self.blocked().await;
            let task = self.start(operation);
            while !task.is_finished() {
                assert_eq!(self.blocked().await, waiting, "it waited");
                tokio::task::yield_now().await;
            }
            task.await.unwrap()
        }

        async fn blocked(&self) -> u64 {
            sqlx::query_scalar::<_, RowCount>(
                "SELECT COUNT(*) FROM pg_stat_activity WHERE datname = current_database() \
                 AND cardinality(pg_blocking_pids(pid)) > 0",
            )
            .fetch_one(self.env.base.pool().postgres())
            .await
            .unwrap()
            .into_u64()
        }

        fn claiming_letters(&self, now: UtcInstant) -> Operation<Vec<ClaimedJob>, JobError> {
            claimed_jobs(self.claiming(vec![job_selection::<Letter>()], 10, now))
        }

        /// Claims letters without waiting for anyone.
        async fn pass_claiming_letters(&self, now: UtcInstant) -> Vec<ClaimedJob> {
            self.pass(self.claiming_letters(now)).await.unwrap()
        }

        fn settling(
            &self,
            settle: Settle,
            job: &ClaimedJob,
            now: UtcInstant,
        ) -> Operation<(), JobError> {
            match settle {
                Settle::Complete => self.completing(job),
                Settle::Retry => discarding(self.retrying(job, now, now)),
                Settle::DeadLetter => self.rejecting(job, now),
            }
        }

        /// Redrives `ids` with the planner kept from every index scan, so that
        /// the rows come in the order the statement itself asks for.
        fn redriving_by_scan(
            &self,
            ids: Vec<JobId>,
            now: UtcInstant,
        ) -> Operation<(), JobRedriveError> {
            let redriving = self.redriving(ids, now);
            Box::new(move |transaction| {
                Box::pin(async move {
                    let connection = postgres_connection(transaction)?;
                    for setting in [
                        "SET LOCAL enable_indexscan = off",
                        "SET LOCAL enable_bitmapscan = off",
                    ] {
                        sqlx::query(setting).execute(&mut *connection).await?;
                    }
                    redriving(transaction).await
                })
            })
        }

        /// Makes each deletion of a dead letter wait, once it holds the row,
        /// until the returned gate ends. A fixture of this database alone.
        async fn pause_dead_letter_deletions(&self) -> Held<(), sqlx::Error> {
            self.env
                .execute_raw_sql(
                    "CREATE FUNCTION pause_deletion() RETURNS trigger LANGUAGE plpgsql AS \
                     $$ BEGIN PERFORM pg_advisory_xact_lock(2227); RETURN NULL; END $$",
                )
                .await;
            self.env
                .execute_raw_sql(
                    "CREATE TRIGGER pause_deletion AFTER DELETE ON job_queue FOR EACH ROW \
                     WHEN (OLD.status = 'dead') EXECUTE FUNCTION pause_deletion()",
                )
                .await;
            self.hold(Box::new(|transaction| {
                Box::pin(async move {
                    sqlx::query("SELECT pg_advisory_xact_lock(2227)")
                        .execute(postgres_connection(transaction)?)
                        .await
                        .map(drop)
                })
            }))
            .await
        }

        /// Leaves a dead parcel with `key` behind.
        async fn bury_parcel(&self, key: &str) -> JobId {
            self.enqueue(vec![parcel(key)], at(0)).await;
            let claim = self.claiming(vec![job_selection::<Parcel>()], 1, at(0));
            let claimed = self.run(claim).await.unwrap().jobs;
            self.run(self.rejecting(&claimed[0], at(0))).await.unwrap();
            claimed[0].id()
        }
    }

    /// `operation`, with its value dropped.
    fn discarding<T: Send + 'static, E: Send + 'static>(
        operation: Operation<T, E>,
    ) -> Operation<(), E> {
        Box::new(move |transaction| Box::pin(async move { operation(transaction).await.map(drop) }))
    }

    /// `operation`, with only the jobs it claimed.
    fn claimed_jobs(
        operation: Operation<Claimed, JobError>,
    ) -> Operation<Vec<ClaimedJob>, JobError> {
        Box::new(move |transaction| {
            Box::pin(async move { operation(transaction).await.map(|claimed| claimed.jobs) })
        })
    }

    fn parcel(key: &str) -> NewJob {
        NewJob::new(&Parcel {}).unwrap().keyed(key)
    }

    fn recipients(jobs: &[ClaimedJob]) -> Vec<String> {
        let mut recipients: Vec<_> = jobs.iter().map(recipient).collect();
        recipients.sort();
        recipients
    }

    // Enqueue and claim of one key: the enqueue's unique check waits for the
    // claim's update of the pending row, so the claim's commit comes first.

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_newer_job_waits_for_a_claim_and_is_stored_beside_it(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;

        let claim = jobs.hold(jobs.claiming_letters(at(0))).await;
        let newer = jobs
            .block(jobs.enqueuing(vec![letter("new").keyed(1)], at(1)), 1)
            .await;
        let claimed = claim.commit().await;

        newer.await.unwrap().unwrap();
        assert_eq!(recipients(&claimed), ["old"]);
        assert!(jobs.pass_claiming_letters(at(1)).await.is_empty());
        jobs.complete(&claimed[0]).await.unwrap();
        assert_eq!(recipient(&jobs.claim_letter(at(1)).await), "new");
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_claim_passes_over_a_pending_job_being_replaced(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;

        let newer = jobs
            .hold(jobs.enqueuing(vec![letter("new").keyed(1)], at(1)))
            .await;
        assert!(jobs.pass_claiming_letters(at(1)).await.is_empty());
        newer.commit().await;
        assert_eq!(recipient(&jobs.claim_letter(at(1)).await), "new");
        assert_eq!(jobs.stored().await, 1);
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_claim_does_not_see_a_job_until_its_enqueue_or_redrive_commits(
        #[case] backend: Backend,
        #[values(true, false)] redriven: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        if redriven {
            let dead = jobs.bury("job", "key", 0).await;
            let redrive = jobs.hold(jobs.redriving(vec![dead], at(1))).await;
            assert!(jobs.pass_claiming_letters(at(1)).await.is_empty());
            redrive.commit().await;
        } else {
            let enqueue = jobs
                .hold(jobs.enqueuing(vec![letter("job").keyed("key")], at(1)))
                .await;
            assert!(jobs.pass_claiming_letters(at(1)).await.is_empty());
            enqueue.commit().await;
        }
        assert_eq!(recipient(&jobs.claim_letter(at(1)).await), "job");
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_batch_waits_for_a_claim_that_holds_its_keys(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let letters = |to| ["b", "a"].map(|key| letter(to).keyed(key)).to_vec();
        jobs.enqueue(letters("old"), at(0)).await;

        let claim = jobs.hold(jobs.claiming_letters(at(0))).await;
        let batch = jobs.block(jobs.enqueuing(letters("new"), at(1)), 1).await;
        assert_eq!(recipients(&claim.commit().await), ["old", "old"]);

        batch.await.unwrap().unwrap();
        assert_eq!(jobs.stored().await, 4);
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_claim_does_not_wait_for_a_batch_that_holds_some_of_its_keys(
        #[case] backend: Backend,
    ) {
        let jobs = Fixture::new(backend).await;
        let letters =
            |to: &str| ["c", "b", "a"].map(|key| letter(&format!("{to} {key}")).keyed(key));
        jobs.enqueue(letters("old").to_vec(), at(0)).await;
        let holder = jobs
            .hold(jobs.enqueuing(vec![letter("held").keyed("b")], at(1)))
            .await;
        let batch = jobs
            .block(jobs.enqueuing(letters("new").to_vec(), at(1)), 1)
            .await;

        let claimed = jobs.pass_claiming_letters(at(1)).await;
        assert_eq!(recipients(&claimed), ["old c"]);
        holder.commit().await;
        batch.await.unwrap().unwrap();
        let claimed = jobs.claim_letters(at(1)).await;
        assert_eq!(recipients(&claimed), ["new a", "new b"]);
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn batches_sharing_keys_do_not_deadlock(
        #[case] backend: Backend,
        #[values(true, false)] pending: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        let letters = |to, keys: [&str; 2]| keys.map(|key| letter(to).keyed(key)).to_vec();
        if pending {
            jobs.enqueue(letters("old", ["a", "b"]), at(0)).await;
        }
        let holder = jobs
            .hold(jobs.enqueuing(vec![letter("held").keyed("b")], at(1)))
            .await;
        // It takes "a", whichever order it is given, and waits for "b".
        let first = jobs
            .block(jobs.enqueuing(letters("first", ["b", "a"]), at(2)), 1)
            .await;
        let second = jobs
            .block(jobs.enqueuing(letters("second", ["a", "b"]), at(3)), 2)
            .await;
        holder.commit().await;

        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        let claimed = jobs.claim_letters(at(3)).await;
        assert_eq!(recipients(&claimed), ["second", "second"]);
    }

    // Two claims: each passes over what the other holds, and a claim's own
    // conditions are rechecked against a row that changed under it.

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn two_claims_of_one_waiting_job_start_it_once(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("only").keyed(1)], at(0)).await;

        let first = jobs.hold(jobs.claiming_letters(at(0))).await;
        assert!(jobs.pass_claiming_letters(at(0)).await.is_empty());
        assert_eq!(recipients(&first.commit().await), ["only"]);
        assert!(jobs.pass_claiming_letters(at(0)).await.is_empty());
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn two_claims_at_once_share_out_the_jobs(
        #[case] backend: Backend,
        #[values(true, false)] have_lapsed: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(
            vec![letter("a").keyed(1), letter("b").keyed(2), letter("c")],
            at(0),
        )
        .await;
        if have_lapsed {
            assert_eq!(jobs.claim_letters(at(0)).await.len(), 3);
        }

        let first = jobs
            .hold(claimed_jobs(jobs.claiming(
                vec![job_selection::<Letter>()],
                2,
                lapsed(0),
            )))
            .await;
        let second = jobs.pass_claiming_letters(lapsed(0)).await;
        let mut claimed = first.commit().await;
        assert_eq!((claimed.len(), second.len()), (2, 1));
        claimed.extend(second);
        assert_eq!(recipients(&claimed), ["a", "b", "c"]);
        assert!(jobs.claim_letters(lapsed(0)).await.is_empty());
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_claim_passes_over_a_lapsed_key_another_claim_is_taking_over(
        #[case] backend: Backend,
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        jobs.claim_letter(at(0)).await;
        jobs.enqueue(vec![letter("new").keyed(1)], at(1)).await;

        let first = jobs.hold(jobs.claiming_letters(lapsed(0))).await;
        assert!(jobs.pass_claiming_letters(lapsed(0)).await.is_empty());
        assert_eq!(recipients(&first.commit().await), ["new"]);
        assert!(jobs.claim_letters(lapsed(0)).await.is_empty());
        assert_eq!(jobs.stored().await, 1);
    }

    // A claim and the job of its key settling: until the settling commits, the
    // key's job is still claimed, so the claim leaves the pending job be.

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_claim_passes_over_a_pending_job_whose_claimed_one_is_completing(
        #[case] backend: Backend,
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        let old = jobs.claim_letter(at(0)).await;
        jobs.enqueue(vec![letter("new").keyed(1)], at(1)).await;

        let completing = jobs.hold(jobs.completing(&old)).await;
        assert!(jobs.pass_claiming_letters(at(1)).await.is_empty());
        completing.commit().await;
        assert_eq!(recipient(&jobs.claim_letter(at(1)).await), "new");
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_claim_passes_over_a_pending_job_whose_claimed_one_is_returning(
        #[case] backend: Backend,
        #[values(true, false)] has_lapsed: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        let old = jobs.claim_letter(at(0)).await;
        jobs.enqueue(vec![letter("new").keyed(1)], at(1)).await;
        let now = if has_lapsed { lapsed(0) } else { at(3) };
        let due = lapsed(60);

        let returning = jobs.hold(jobs.retrying(&old, due, at(2))).await;
        assert!(jobs.pass_claiming_letters(now).await.is_empty());
        assert_eq!(returning.commit().await, Requeued::Superseded);

        assert!(jobs.claim_letters(now).await.is_empty());
        assert_eq!(recipient(&jobs.claim_letter(due).await), "new");
        assert_eq!(jobs.stored().await, 1);
    }

    // A lapsed claim: the only way two attempts of a key overlap. The claim
    // that takes the key over holds the old row, or its newer pending one, so
    // the old attempt waits for it and then finds its fence gone.

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_claim_that_takes_over_a_lapsed_key_stops_the_old_attempt_settling(
        #[case] backend: Backend,
        #[values(true, false)] superseded: bool,
        #[values(Settle::Complete, Settle::Retry, Settle::DeadLetter)] settle: Settle,
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        let old = jobs.claim_letter(at(0)).await;
        if superseded {
            jobs.enqueue(vec![letter("new").keyed(1)], at(1)).await;
        }

        let claim = jobs.hold(jobs.claiming_letters(lapsed(0))).await;
        let settling = jobs.block(jobs.settling(settle, &old, at(60)), 1).await;
        let claimed = claim.commit().await;

        assert_lost(&settling.await.unwrap());
        let survivor = if superseded { "new" } else { "old" };
        assert_eq!(recipients(&claimed), [survivor]);
        assert_eq!(jobs.stored().await, 1);
        assert!(jobs.dead().await.is_empty());
        jobs.complete(&claimed[0]).await.unwrap();
    }

    // A retry and a newer enqueue of its key: whichever writes the pending
    // place first, the other waits for it, and the newer job is the one kept.

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_job_returning_to_an_uncommitted_newer_one_waits_for_it(
        #[case] backend: Backend,
        #[values(true, false)] commits: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        let old = jobs.claim_letter(at(0)).await;

        let newer = jobs
            .hold(jobs.enqueuing(vec![letter("new").keyed(1)], at(1)))
            .await;
        let returning = jobs.block(jobs.retrying(&old, at(60), at(2)), 1).await;
        let (requeued, survivor) = if commits {
            newer.commit().await;
            (Requeued::Superseded, "new")
        } else {
            newer.roll_back().await;
            (Requeued::Pending, "old")
        };

        assert_eq!(returning.await.unwrap().unwrap(), requeued);
        assert_eq!(jobs.stored().await, 1);
        assert!(!jobs.has_letters(at(59)).await);
        assert_eq!(recipient(&jobs.claim_letter(at(60)).await), survivor);
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_newer_job_waits_for_one_returning_and_keeps_its_wait(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        let old = jobs.claim_letter(at(0)).await;

        let returning = jobs.hold(jobs.retrying(&old, at(60), at(2))).await;
        let newer = jobs
            .block(jobs.enqueuing(vec![letter("new").keyed(1)], at(1)), 1)
            .await;
        assert_eq!(returning.commit().await, Requeued::Pending);

        newer.await.unwrap().unwrap();
        assert_eq!(jobs.stored().await, 1);
        assert!(!jobs.has_letters(at(59)).await);
        assert_eq!(recipient(&jobs.claim_letter(at(60)).await), "new");
    }

    // Burials of one key: a pending job is not judged while its key's job is
    // claimed, so a second burial of the key never starts while one is under
    // way, and the dead letter is never written twice at once.

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_pending_job_is_not_buried_while_its_key_is_being_buried(
        #[case] backend: Backend,
        #[values(true, false)] by_the_runner: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        jobs.spend_attempts(Spent::AllButOne).await;
        let old = jobs.claim_letter(at(0)).await;
        // Not yet due when the old job is buried, the newer job is not claimed
        // in its place.
        jobs.enqueue(vec![letter("new").keyed(1)], lapsed(1)).await;

        let burying = if by_the_runner {
            jobs.rejecting(&old, lapsed(0))
        } else {
            discarding(jobs.claiming_letters(lapsed(0)))
        };
        let burial = jobs.hold(burying).await;
        // Out of attempts only once the old job is being buried, the newer job
        // is left alone there, and free of any lock when a later claim judges
        // it.
        jobs.spend_attempts(Spent::All).await;
        assert!(jobs.pass_claiming_letters(lapsed(2)).await.is_empty());
        burial.commit().await;
        assert_eq!(jobs.dead().await[0].id, old.id());
        assert_eq!(jobs.stored().await, 2, "the newer job is still pending");

        assert!(jobs.claim_letters(lapsed(2)).await.is_empty());
        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 1);
        assert_ne!(dead[0].id, old.id(), "the newer job is the one kept");
        assert_eq!(dead[0].failure, Some(FailureClass::Exhausted));
        assert_eq!(jobs.stored().await, 1);
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_claim_passes_over_a_lapsed_job_its_runner_is_burying(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.bury("dead", "key", 0).await;
        jobs.enqueue(vec![letter("old").keyed("key")], at(1)).await;
        jobs.spend_attempts(Spent::AllButOne).await;
        let old = jobs.claim_letter(at(1)).await;

        // The runner stops once it holds the key's dead letter. Had it not
        // held its row first, the claim would take that row to bury it, and
        // wait for the dead letter while the runner waited for the row.
        let gate = jobs.pause_dead_letter_deletions().await;
        let burial = jobs.block(jobs.rejecting(&old, lapsed(1)), 1).await;
        assert!(jobs.pass_claiming_letters(lapsed(1)).await.is_empty());
        gate.commit().await;
        burial.await.unwrap().unwrap();

        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].id, old.id());
        assert_eq!(dead[0].failure, Some(FailureClass::Rejected));
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_redrive_passes_over_a_dead_letter_being_replaced(
        #[case] backend: Backend,
        #[values(true, false)] by_the_runner: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        let dead = jobs.bury("dead", "key", 0).await;
        jobs.enqueue(vec![letter("new").keyed("key")], at(1)).await;
        jobs.spend_attempts(Spent::AllButOne).await;
        let new = jobs.claim_letter(at(1)).await;

        let redriving = || jobs.redriving(vec![dead], at(2));
        if by_the_runner {
            let burial = jobs.hold(jobs.rejecting(&new, at(2))).await;
            assert_refused(&jobs.pass(redriving()).await);
            burial.commit().await;
        } else {
            let burial = jobs.hold(jobs.claiming_letters(lapsed(1))).await;
            assert_refused(&jobs.pass(redriving()).await);
            assert!(burial.commit().await.is_empty());
        }

        let letters = jobs.dead().await;
        assert_eq!(letters.len(), 1);
        assert_eq!(letters[0].id, new.id());
        assert_eq!(jobs.stored().await, 1);
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_prune_passes_over_a_dead_letter_being_replaced(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.bury("dead", "key", 0).await;
        jobs.bury("other", "other", 0).await;
        jobs.enqueue(vec![letter("new").keyed("key")], at(1)).await;
        let new = jobs.claim_letter(at(1)).await;

        let burial = jobs.hold(jobs.rejecting(&new, at(2))).await;
        let past_retention = at(1 + 168 * 3_600);
        assert_eq!(jobs.pass(jobs.pruning(past_retention)).await.unwrap(), 1);
        burial.commit().await;

        let letters = jobs.dead().await;
        assert_eq!(letters.len(), 1);
        assert_eq!(letters[0].id, new.id());
    }

    // A redrive and the work of its key: it takes the pending place first, as
    // an enqueue would, and only then its dead letter.

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_redrive_waits_for_an_uncommitted_newer_job_and_is_refused(
        #[case] backend: Backend,
        #[values(true, false)] commits: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        let dead = jobs.bury("dead", "key", 0).await;

        let newer = jobs
            .hold(jobs.enqueuing(vec![letter("new").keyed("key")], at(1)))
            .await;
        let redrive = jobs.block(jobs.redriving(vec![dead], at(1)), 1).await;
        if commits {
            newer.commit().await;
            assert_refused(&redrive.await.unwrap());
            assert_eq!(jobs.dead().await.len(), 1);
            assert_eq!(recipient(&jobs.claim_letter(at(1)).await), "new");
        } else {
            newer.roll_back().await;
            redrive.await.unwrap().unwrap();
            assert!(jobs.dead().await.is_empty());
            assert_eq!(recipient(&jobs.claim_letter(at(1)).await), "dead");
        }
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_newer_job_waits_for_a_redrive_and_replaces_it(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let dead = jobs.bury("dead", "key", 0).await;

        let redrive = jobs.hold(jobs.redriving(vec![dead], at(1))).await;
        let newer = jobs
            .block(jobs.enqueuing(vec![letter("new").keyed("key")], at(2)), 1)
            .await;
        redrive.commit().await;

        newer.await.unwrap().unwrap();
        assert_eq!(jobs.stored().await, 1);
        assert_eq!(recipient(&jobs.claim_letter(at(2)).await), "new");
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_redrive_waits_for_a_claim_of_its_key_and_is_refused(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let dead = jobs.bury("dead", "key", 0).await;
        jobs.enqueue(vec![letter("new").keyed("key")], at(1)).await;

        let claim = jobs.hold(jobs.claiming_letters(at(1))).await;
        let redrive = jobs.block(jobs.redriving(vec![dead], at(1)), 1).await;
        let claimed = claim.commit().await;

        assert_refused(&redrive.await.unwrap());
        assert_eq!(recipients(&claimed), ["new"]);
        assert_eq!(jobs.dead().await[0].id, dead);
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_redrive_sees_a_job_claimed_after_it_began(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let first = jobs.bury("first", "a", 0).await;
        let second = jobs.bury("second", "b", 0).await;
        let newer = jobs
            .hold(jobs.enqueuing(vec![letter("first's").keyed("a")], at(1)))
            .await;
        let redrive = jobs
            .block(jobs.redriving(vec![first, second], at(1)), 1)
            .await;
        jobs.enqueue(vec![letter("second's").keyed("b")], at(1))
            .await;
        assert_eq!(recipients(&jobs.claim_letters(at(1)).await), ["second's"]);
        newer.roll_back().await;

        assert_refused(&redrive.await.unwrap());
        assert_eq!(jobs.dead().await.len(), 2);
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn of_two_redrives_of_the_same_jobs_one_is_refused(
        #[case] backend: Backend,
        #[values(true, false)] keyed: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        let letters = if keyed {
            vec![letter("a").keyed("a"), letter("b").keyed("b")]
        } else {
            vec![letter("a"), letter("b")]
        };
        let dead = jobs.bury_letters(letters, 0).await;
        let reversed = dead.iter().rev().copied().collect();

        let first = jobs.hold(jobs.redriving(dead, at(1))).await;
        if keyed {
            let second = jobs.block(jobs.redriving(reversed, at(1)), 1).await;
            first.commit().await;
            assert_refused(&second.await.unwrap());
        } else {
            // Sharing no pending place, the second meets the first only at the
            // dead letters, and passes over them.
            assert_refused(&jobs.pass(jobs.redriving(reversed, at(1))).await);
            first.commit().await;
        }
        assert_eq!(recipients(&jobs.claim_letters(at(1)).await), ["a", "b"]);
        assert_eq!(jobs.stored().await, 2);
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_redrive_passes_over_a_dead_letter_being_pruned(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let dead = jobs.bury("dead", "key", 0).await;

        // A prune whose clock runs ahead takes a letter that the redrive's
        // clock still keeps, and no claimed job of the key stops the redrive.
        let prune = jobs.hold(jobs.pruning(at(168 * 3_600))).await;
        assert_refused(&jobs.pass(jobs.redriving(vec![dead], at(1))).await);
        assert_eq!(prune.commit().await, 1);
        assert!(jobs.dead().await.is_empty());
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_burial_does_not_wait_for_a_redrive_refused_for_a_pending_job(
        #[case] backend: Backend,
    ) {
        let jobs = Fixture::new(backend).await;
        let dead = jobs.bury("dead", "key", 0).await;
        jobs.enqueue(vec![letter("new").keyed("key")], at(1)).await;
        jobs.spend_attempts(Spent::All).await;

        // Its transaction stays open after the refusal.
        let queue = Arc::clone(&jobs.queue);
        let redrive = jobs
            .hold::<_, JobError>(Box::new(move |transaction| {
                Box::pin(async move { Ok(queue.redrive(transaction, &[dead], None, at(1)).await) })
            }))
            .await;
        // The exhausted pending job is buried, replacing the key's retriable job.
        assert!(jobs.pass_claiming_letters(at(2)).await.is_empty());
        let refused = redrive.commit().await;
        assert_refused(&refused.map_err(WriteScopeError::Operation));

        let letters = jobs.dead().await;
        assert_eq!(letters.len(), 1);
        assert_ne!(letters[0].id, dead);
        assert_eq!(jobs.stored().await, 1);
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_redrive_and_a_claim_that_buries_do_not_deadlock(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let dead = vec![
            jobs.bury("first", "a", 0).await,
            jobs.bury("second", "b", 0).await,
            jobs.bury_parcel("b").await,
        ];
        // The redrive waits for its first key while its others gain newer jobs.
        let newer = jobs
            .hold(jobs.enqueuing(vec![letter("first's").keyed("a")], at(1)))
            .await;
        let redrive = jobs.block(jobs.redriving(dead, at(1)), 1).await;
        jobs.enqueue(vec![parcel("b")], at(1)).await;
        jobs.spend_attempts(Spent::All).await;
        jobs.enqueue(vec![letter("second's").keyed("b")], at(1))
            .await;
        // It claims the second key's job and buries the parcel, replacing a dead
        // letter that the redrive has not reached.
        let selections = vec![job_selection::<Letter>(), job_selection::<Parcel>()];
        let claimed = jobs.pass(jobs.claiming(selections, 20, at(1))).await;
        newer.commit().await;

        assert_eq!(recipients(&claimed.unwrap().jobs), ["second's"]);
        assert_refused(&redrive.await.unwrap());
    }

    // A claim's deletion of expired retriable jobs: it passes over those another
    // transaction holds, and comes after everything in the claim that can wait.

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_claim_passes_over_an_expired_dead_letter_being_redriven(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let expiring = letter("dead").keyed("key").expiring_at(at(2));
        let dead = jobs.bury_letters(vec![expiring], 0).await;

        // A redrive whose clock runs behind takes a letter the claim's clock
        // finds expired.
        let redrive = jobs.hold(jobs.redriving(dead, at(1))).await;
        let claim = jobs.claiming(vec![job_selection::<Letter>()], 10, at(2));
        let claimed = jobs.pass(claim).await.unwrap();
        assert!(claimed.jobs.is_empty());
        assert!(claimed.dead.is_empty());
        redrive.commit().await;

        // The redriven copy keeps its expiry.
        let killed = jobs.sweep_letters(at(2)).await;
        assert_eq!(killed.len(), 1);
        assert_eq!(dead_recipient(&killed[0]), "dead");
        assert_eq!(jobs.stored().await, 0);
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_redrive_and_a_claim_that_kills_do_not_deadlock(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let expiring = |key| letter(key).keyed(key).expiring_at(at(5));
        let dead = jobs
            .bury_letters(vec![expiring("b"), expiring("c")], 0)
            .await;
        // The redrive holds the pending place of "b" while it waits for "c".
        let newer = jobs
            .hold(jobs.enqueuing(vec![letter("c's").keyed("c")], at(1)))
            .await;
        let redrive = jobs.block(jobs.redriving(dead, at(1)), 1).await;

        // It kills both retriable jobs, neither of which the redrive has taken.
        let claim = jobs.claiming(vec![job_selection::<Letter>()], 10, at(5));
        let claimed = jobs.pass(claim).await.unwrap();
        let mut killed: Vec<_> = claimed.dead.iter().map(dead_recipient).collect();
        killed.sort();
        assert_eq!(killed, ["b", "c"]);
        newer.commit().await;

        assert_refused(&redrive.await.unwrap());
        assert!(jobs.dead().await.is_empty());
        assert_eq!(recipient(&jobs.claim_letter(at(5)).await), "c's");
    }

    #[apply(postgres_only)]
    // reason: SQLite has one writer, so its write transactions never overlap.
    #[tokio::test]
    async fn a_redrive_and_a_batch_take_pending_places_in_one_order(
        #[case] backend: Backend,
        #[values(Collated::Neither, Collated::Keys, Collated::Kinds)] collated: Collated,
    ) {
        let jobs = Fixture::new(backend).await;
        let alter = match collated {
            Collated::Neither => None,
            Collated::Keys => {
                Some("ALTER TABLE job_queue ALTER COLUMN job_key TYPE TEXT COLLATE p_l")
            }
            Collated::Kinds => {
                Some("ALTER TABLE job_queue ALTER COLUMN kind TYPE TEXT COLLATE p_l")
            }
        };
        if let Some(alter) = alter {
            // Sorts "p" before "l", unlike their bytes.
            jobs.env
                .execute_raw_sql(
                    "CREATE COLLATION p_l (provider = icu, locale = 'und', rules = '&p < l')",
                )
                .await;
            jobs.env.execute_raw_sql(alter).await;
        }
        // Its dead letters, oldest first; the place another transaction holds;
        // and the batch's places. Taken in any order but the batch's, the
        // redrive holds the batch's later place while it waits for the held
        // one, then waits for the batch's earlier place, which the batch holds.
        let keyed = |key| letter("new").keyed(key);
        let (dead, held, batch) = match collated {
            // Read in the order they were written, as no index orders them.
            Collated::Neither => (
                vec![
                    jobs.bury("b", "b", 0).await,
                    jobs.bury("c", "c", 0).await,
                    jobs.bury("a", "a", 0).await,
                ],
                keyed("c"),
                vec![keyed("a"), keyed("b")],
            ),
            Collated::Keys => (
                vec![
                    jobs.bury("p", "p", 0).await,
                    jobs.bury("pz", "pz", 0).await,
                    jobs.bury("l", "l", 0).await,
                ],
                keyed("pz"),
                vec![keyed("p"), keyed("l")],
            ),
            // "test.parcel" before "test.letter".
            Collated::Kinds => (
                vec![
                    jobs.bury("p", "p", 0).await,
                    jobs.bury_parcel("p").await,
                    jobs.bury_parcel("pz").await,
                ],
                parcel("pz"),
                vec![keyed("p"), parcel("p")],
            ),
        };

        let holder = jobs.hold(jobs.enqueuing(vec![held], at(1))).await;
        let redrive = jobs.block(jobs.redriving_by_scan(dead, at(1)), 1).await;
        let batch = jobs.block(jobs.enqueuing(batch, at(1)), 2).await;
        holder.commit().await;

        assert_refused(&redrive.await.unwrap());
        batch.await.unwrap().unwrap();
        assert_eq!(jobs.dead().await.len(), 3);
    }
}
