//! The job queue's SQL, shared by both backends. The rules it keeps are in the
//! [parent module](super).

use std::{collections::BTreeMap, slice::from_ref, time::Duration};

use async_trait::async_trait;
use common::{
    ids::JobId,
    pagination::{PageSize, RowLimit},
    time::UtcInstant,
};
use sqlx::{Database, Encode, Executor, FromRow, Pool, QueryBuilder, Type};

use super::{
    Claimed, ClaimedJob, DeadJob, DeadLetter, DeadLetterCursor, DeadLetterPage, DeadLetterQueue,
    Failure, FailureClass, JobAttempts, JobClaims, JobDiagnostic, JobError, JobKind, JobQueue,
    JobRedriveError, JobRedriveRejected, JobVersion, NewJob, Requeued, RunnerQueue, Selection,
    StoredFailureClass, StoredJobKey, StoredJobPayload,
};
use crate::{
    WriteTransaction,
    backend::Backend,
    feed_jobs::{self, FeedDeadLetter},
    helpers,
    sql::{Exists, QueryBuilderStorageExt, SET_OPERATION_BIND_BATCH},
};

/// The clauses that [`JobStore`]'s SQL spells differently per backend.
pub(crate) trait JobDialect: Backend {
    /// Ends a row selection so that it locks what it selects and passes over
    /// rows that another transaction holds.
    const SKIP_LOCKED: &'static str;
    /// Orders rows by kind and key as bytes, the order in which an enqueue
    /// takes pending places.
    const KEY_ORDER: &'static str;
}

/// Generic [`JobQueue`], [`RunnerQueue`] and [`DeadLetterQueue`] backed by any
/// [`JobDialect`] database.
pub(crate) struct JobStore<DB: Database> {
    pool: Pool<DB>,
}

impl<DB: Database> JobStore<DB> {
    pub(crate) fn new(pool: Pool<DB>) -> Self {
        Self { pool }
    }
}

/// One claimed row, as [`RunnerQueue::claim`] reads it.
#[derive(Debug, FromRow)]
pub(crate) struct ClaimedRow {
    id: JobId,
    claims: JobClaims,
    kind: JobKind,
    payload_version: JobVersion,
    payload: StoredJobPayload,
    job_key: Option<StoredJobKey>,
    attempts: JobAttempts,
    expires_at: Option<UtcInstant>,
    created_at: UtcInstant,
}

/// A stored dead letter, whose failure class may be unknown.
#[derive(FromRow)]
pub(crate) struct DeadLetterRow {
    id: JobId,
    kind: JobKind,
    job_key: Option<StoredJobKey>,
    attempts: JobAttempts,
    terminal_at: UtcInstant,
    failure: Option<StoredFailureClass>,
    diagnostic: Option<JobDiagnostic>,
}

impl From<DeadLetterRow> for DeadLetter {
    fn from(row: DeadLetterRow) -> Self {
        Self {
            id: row.id,
            kind: row.kind,
            attempts: row.attempts,
            terminal_at: row.terminal_at,
            // One unreadable diagnostic must not hide the rest (ADR-0122).
            failure: row.failure.and_then(|class| class.0.parse().ok()),
            diagnostic: row.diagnostic,
        }
    }
}

impl From<DeadLetterRow> for FeedDeadLetter {
    fn from(mut row: DeadLetterRow) -> Self {
        // A key that is not a feed path must not hide the rest (ADR-0122).
        let feed_path = row.job_key.take().and_then(|key| key.0.parse().ok());
        Self {
            letter: row.into(),
            feed_path,
        }
    }
}

/// A stored attempt count as the nearest [`JobAttempts`], so that one out of range
/// cannot fail the read of other rows (ADR-0122).
const ATTEMPTS: &str = "CASE WHEN attempts < 0 THEN 0 \
     WHEN attempts > 2147483647 THEN 2147483647 ELSE attempts END AS attempts";

const REPLACE_PENDING: &str = " ON CONFLICT (kind, job_key) WHERE status = 'pending' \
     DO UPDATE SET payload_version = excluded.payload_version, payload = excluded.payload, \
     expires_at = excluded.expires_at, attempts = 0, failure = NULL, diagnostic = NULL";

/// A job returning to pending, or redriven, gives way to a pending job of its key.
const GIVE_WAY_TO_PENDING: &str =
    " ON CONFLICT (kind, job_key) WHERE status = 'pending' DO NOTHING RETURNING id";

/// How many rows one claim may bury, or delete as superseded, under each rule.
const CLAIM_SWEEP: RowLimit = RowLimit::at_most(100);

/// The instants a claim compares rows with.
#[derive(Clone, Copy)]
struct ClaimTime {
    now: UtcInstant,
    lapsed_before: UtcInstant,
}

impl ClaimTime {
    fn new(lease: Duration, now: UtcInstant) -> Self {
        Self {
            now,
            lapsed_before: now.checked_sub(lease).unwrap_or(UtcInstant::MIN),
        }
    }
}

/// A condition on one `job_queue` row of a selected kind. [`RunnerQueue::has_work`] and
/// [`RunnerQueue::claim`] are built from the same conditions, so they agree.
#[derive(Clone, Copy)]
enum Condition {
    /// It is lapsed and expired.
    LapsedExpired,
    /// It is lapsed, out of attempts, and not expired.
    LapsedExhausted,
    /// It is lapsed, and newer work replaces it. If its version is handled, it
    /// could run again.
    LapsedAndSuperseded,
    /// It is pending and expired, and no job with its key is claimed.
    PendingExpired,
    /// It is pending, out of attempts and not expired, and no job with its key
    /// is claimed.
    PendingExhausted,
    /// It is a retriable job, and expired.
    DeadExpired,
    /// It is pending, may run now, and no job with its key is claimed.
    Due,
    /// It may be claimed.
    Claimable,
}

/// Whether a job of the same kind and key has a given status.
fn same_key(status: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM job_queue other WHERE other.kind = job_queue.kind \
         AND other.job_key = job_queue.job_key AND other.status = '{status}')"
    )
}

// Both impls restate their bounds because Rust does not imply them from
// `JobDialect` (ADR-0019).
impl<DB> JobStore<DB>
where
    DB: JobDialect,
    for<'q> &'q str: Encode<'q, DB> + Type<DB>,
    for<'q> String: Encode<'q, DB> + Type<DB>,
    for<'q> i32: Encode<'q, DB> + Type<DB>,
    for<'q> i64: Encode<'q, DB> + Type<DB>,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'q> Option<StoredJobKey>: Encode<'q, DB>,
    for<'q> Option<UtcInstant>: Encode<'q, DB>,
    for<'q> Option<FailureClass>: Encode<'q, DB>,
    for<'q> Option<JobDiagnostic>: Encode<'q, DB>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
    ClaimedRow: for<'r> FromRow<'r, DB::Row>,
    DeadJob: for<'r> FromRow<'r, DB::Row>,
    (JobId,): for<'r> FromRow<'r, DB::Row>,
{
    fn push_kind(query: &mut QueryBuilder<DB>, selection: &Selection) {
        query
            .push("kind = ")
            .push_storage_bind(selection.kind.clone())
            .push(" AND ");
    }

    /// Its version is handled, and it has a status.
    fn push_handled(query: &mut QueryBuilder<DB>, selection: &Selection, status: &str) {
        query
            .push("payload_version = ")
            .push_storage_bind(selection.version)
            .push(format!(" AND status = '{status}' AND "));
    }

    fn push_lapsed(query: &mut QueryBuilder<DB>, time: ClaimTime) {
        query
            .push("claimed_at < ")
            .push_storage_bind(time.lapsed_before);
    }

    fn push_expired(query: &mut QueryBuilder<DB>, time: ClaimTime) {
        query.push("expires_at <= ").push_storage_bind(time.now);
    }

    /// It is out of attempts, and not expired.
    fn push_exhausted(query: &mut QueryBuilder<DB>, selection: &Selection, time: ClaimTime) {
        query
            .push("attempts >= ")
            .push_storage_bind(selection.attempt_budget)
            .push(" AND (expires_at IS NULL OR expires_at > ")
            .push_storage_bind(time.now)
            .push(")");
    }

    /// It has attempts and time left.
    fn push_live(query: &mut QueryBuilder<DB>, selection: &Selection, time: ClaimTime) {
        query
            .push("(attempts < ")
            .push_storage_bind(selection.attempt_budget)
            .push(" AND (expires_at IS NULL OR expires_at > ")
            .push_storage_bind(time.now)
            .push("))");
    }

    fn push_condition(
        query: &mut QueryBuilder<DB>,
        condition: Condition,
        selection: &Selection,
        time: ClaimTime,
    ) {
        query.push("(");
        match condition {
            Condition::LapsedExpired => {
                Self::push_handled(query, selection, "claimed");
                Self::push_lapsed(query, time);
                query.push(" AND ");
                Self::push_expired(query, time);
            }
            Condition::LapsedExhausted => {
                Self::push_handled(query, selection, "claimed");
                Self::push_lapsed(query, time);
                query.push(" AND ");
                Self::push_exhausted(query, selection, time);
            }
            Condition::LapsedAndSuperseded => {
                query.push("status = 'claimed' AND ");
                Self::push_lapsed(query, time);
                query
                    .push(" AND ")
                    .push(same_key("pending"))
                    .push(" AND (payload_version <> ")
                    .push_storage_bind(selection.version)
                    .push(" OR ");
                Self::push_live(query, selection, time);
                query.push(")");
            }
            Condition::PendingExpired => {
                Self::push_handled(query, selection, "pending");
                Self::push_expired(query, time);
                query.push(" AND NOT ").push(same_key("claimed"));
            }
            Condition::PendingExhausted => {
                Self::push_handled(query, selection, "pending");
                Self::push_exhausted(query, selection, time);
                query.push(" AND NOT ").push(same_key("claimed"));
            }
            Condition::DeadExpired => {
                Self::push_handled(query, selection, "dead");
                Self::push_expired(query, time);
            }
            Condition::Due => {
                Self::push_handled(query, selection, "pending");
                query
                    .push("next_attempt_at <= ")
                    .push_storage_bind(time.now)
                    .push(" AND ");
                Self::push_live(query, selection, time);
                query.push(" AND NOT ").push(same_key("claimed"));
            }
            Condition::Claimable => {
                Self::push_condition(query, Condition::Due, selection, time);
                query.push(" OR (");
                Self::push_handled(query, selection, "claimed");
                Self::push_lapsed(query, time);
                query.push(" AND ");
                Self::push_live(query, selection, time);
                query.push(" AND NOT ").push(same_key("pending")).push(")");
            }
        }
        query.push(")");
    }

    /// It is of a selected kind and meets `condition` under that selection.
    fn push_selected(
        query: &mut QueryBuilder<DB>,
        condition: Condition,
        selections: &[Selection],
        time: ClaimTime,
    ) {
        query.push("(FALSE");
        for selection in selections {
            query.push(" OR (");
            Self::push_kind(query, selection);
            Self::push_condition(query, condition, selection, time);
            query.push(")");
        }
        query.push(")");
    }

    /// Starts a statement over at most `limit` rows that meet `condition`, the
    /// longest due first, and that no other transaction holds, named by
    /// `id IN (SELECT id FROM chosen)`.
    fn choose(
        condition: Condition,
        selections: &[Selection],
        time: ClaimTime,
        limit: RowLimit,
    ) -> QueryBuilder<DB> {
        let mut query = QueryBuilder::new("WITH chosen AS (SELECT id FROM job_queue WHERE ");
        Self::push_selected(&mut query, condition, selections, time);
        query
            .push(" ORDER BY next_attempt_at, id LIMIT ")
            .push_storage_bind(limit)
            .push(DB::SKIP_LOCKED)
            .push(") ");
        query
    }

    /// Ends a statement on the row that `job` holds.
    fn push_fence(query: &mut QueryBuilder<DB>, job: &ClaimedJob) {
        query
            .push(" WHERE id = ")
            .push_storage_bind(job.id)
            .push(" AND claims = ")
            .push_storage_bind(job.claims)
            .push(" AND status = 'claimed' RETURNING id");
    }

    /// Runs a statement that ends with [`Self::push_fence`].
    async fn fenced(
        connection: &mut DB::Connection,
        mut query: QueryBuilder<DB>,
    ) -> Result<(), JobError> {
        let held: Option<JobId> = query
            .build_query_scalar()
            .fetch_optional(&mut *connection)
            .await?;
        held.map(drop).ok_or(JobError::ClaimLost)
    }

    /// Deletes the row that `job` holds.
    async fn take_claimed(
        connection: &mut DB::Connection,
        job: &ClaimedJob,
    ) -> Result<(), JobError> {
        let mut query = QueryBuilder::new("DELETE FROM job_queue");
        Self::push_fence(&mut query, job);
        Self::fenced(connection, query).await
    }

    /// Makes `ids`, rows this transaction holds and has given a failure and a
    /// terminal time, dead. Their keys' dead letters go first, as a key keeps
    /// one. No other burial of these keys can be under way, so the update meets
    /// no dead letter; holding the rows first means that whoever holds one of
    /// these dead letters is not waiting for this transaction.
    async fn bury(connection: &mut DB::Connection, ids: &[JobId]) -> Result<(), sqlx::Error> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut query = QueryBuilder::<DB>::new(
            "DELETE FROM job_queue WHERE status = 'dead' AND EXISTS (SELECT 1 FROM job_queue dying \
             WHERE dying.kind = job_queue.kind AND dying.job_key = job_queue.job_key AND dying.id IN (",
        );
        push_ids(&mut query, ids);
        query.push("))");
        query.build().execute(&mut *connection).await?;
        let mut query = QueryBuilder::<DB>::new(
            "UPDATE job_queue SET status = 'dead', claimed_at = NULL WHERE id IN (",
        );
        push_ids(&mut query, ids);
        query.push(")");
        query.build().execute(&mut *connection).await?;
        Ok(())
    }

    /// Deletes what `condition` chooses, as dead, and returns it.
    async fn kill_chosen(
        connection: &mut DB::Connection,
        condition: Condition,
        selections: &[Selection],
        time: ClaimTime,
    ) -> Result<Vec<DeadJob>, sqlx::Error> {
        let mut query = Self::choose(condition, selections, time, CLAIM_SWEEP);
        query
            .push(
                "DELETE FROM job_queue WHERE id IN (SELECT id FROM chosen) \
                 RETURNING kind, payload_version, payload, diagnostic, ",
            )
            .push(ATTEMPTS);
        query.build_query_as().fetch_all(&mut *connection).await
    }

    /// Buries what `condition` chooses as exhausted.
    async fn bury_chosen(
        connection: &mut DB::Connection,
        condition: Condition,
        selections: &[Selection],
        time: ClaimTime,
    ) -> Result<(), sqlx::Error> {
        let mut query = Self::choose(condition, selections, time, CLAIM_SWEEP);
        query
            .push("UPDATE job_queue SET failure = ")
            .push_storage_bind(Some(FailureClass::Exhausted))
            .push(", terminal_at = ")
            .push_storage_bind(time.now)
            .push(" WHERE id IN (SELECT id FROM chosen) RETURNING id");
        let ids: Vec<JobId> = query
            .build_query_scalar()
            .fetch_all(&mut *connection)
            .await?;
        Self::bury(connection, &ids).await
    }

    /// Buries the row that `job` holds.
    async fn bury_claimed(
        connection: &mut DB::Connection,
        job: &ClaimedJob,
        failure: Failure,
        now: UtcInstant,
    ) -> Result<(), JobError> {
        let mut query = QueryBuilder::new("UPDATE job_queue SET failure = ");
        query
            .push_storage_bind(Some(failure.class))
            .push(", diagnostic = ")
            .push_storage_bind(failure.diagnostic)
            .push(", terminal_at = ")
            .push_storage_bind(now);
        Self::push_fence(&mut query, job);
        Self::fenced(&mut *connection, query).await?;
        Self::bury(connection, &[job.id]).await?;
        Ok(())
    }
}

#[async_trait]
impl<DB> JobQueue for JobStore<DB>
where
    DB: JobDialect,
    for<'q> String: Encode<'q, DB> + Type<DB>,
    for<'q> i32: Encode<'q, DB> + Type<DB>,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'q> Option<StoredJobKey>: Encode<'q, DB>,
    for<'q> Option<UtcInstant>: Encode<'q, DB>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
{
    #[tracing::instrument(
        name = "storage.job_queue.enqueue_many",
        skip_all,
        fields(db.system = DB::DB_SYSTEM, count = jobs.len())
    )]
    async fn enqueue_many(
        &self,
        transaction: &mut WriteTransaction,
        jobs: Vec<NewJob>,
        now: UtcInstant,
    ) -> Result<(), JobError> {
        let connection = DB::write_connection(transaction)?;
        insert_jobs::<DB>(connection, jobs, now).await?;
        Ok(())
    }
}

/// Enqueues `jobs`, due at `now`, on a connection whose transaction the caller
/// owns. [`JobQueue::enqueue_many`] and the offline code migrations, which hold
/// a bare connection rather than a [`WriteTransaction`], share it.
pub(crate) async fn insert_jobs<DB>(
    connection: &mut DB::Connection,
    jobs: Vec<NewJob>,
    now: UtcInstant,
) -> sqlx::Result<()>
where
    DB: JobDialect,
    for<'q> String: Encode<'q, DB> + Type<DB>,
    for<'q> i32: Encode<'q, DB> + Type<DB>,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'q> Option<StoredJobKey>: Encode<'q, DB>,
    for<'q> Option<UtcInstant>: Encode<'q, DB>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
{
    // One statement may not touch a row twice, so the later of two jobs with
    // one key is kept. Keyed jobs go in (kind, key) order, so that two batches
    // sharing keys do not each wait for the other.
    let mut unkeyed = Vec::new();
    let mut keyed = BTreeMap::new();
    for job in jobs {
        match job.key.clone() {
            Some(key) => {
                keyed.insert((job.kind.clone(), key), job);
            }
            None => unkeyed.push(job),
        }
    }
    let jobs: Vec<NewJob> = keyed.into_values().chain(unkeyed).collect();
    for jobs in jobs.chunks(SET_OPERATION_BIND_BATCH) {
        let mut query = QueryBuilder::<DB>::new(
            "INSERT INTO job_queue (kind, payload_version, payload, job_key, expires_at, \
             next_attempt_at, created_at) ",
        );
        query.push_values(jobs, |mut row, job| {
            row.push_storage_bind(job.kind.clone())
                .push_storage_bind(job.version)
                .push_storage_bind(job.payload.clone())
                .push_storage_bind(job.key.clone())
                .push_storage_bind(job.expires_at)
                .push_storage_bind(now)
                .push_storage_bind(now);
        });
        query.push(REPLACE_PENDING);
        query.build().execute(&mut *connection).await?;
    }
    Ok(())
}

#[async_trait]
impl<DB> RunnerQueue for JobStore<DB>
where
    DB: JobDialect,
    for<'q> &'q str: Encode<'q, DB> + Type<DB>,
    for<'q> String: Encode<'q, DB> + Type<DB>,
    for<'q> i32: Encode<'q, DB> + Type<DB>,
    for<'q> i64: Encode<'q, DB> + Type<DB>,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'q> Option<StoredJobKey>: Encode<'q, DB>,
    for<'q> Option<UtcInstant>: Encode<'q, DB>,
    for<'q> Option<FailureClass>: Encode<'q, DB>,
    for<'q> Option<JobDiagnostic>: Encode<'q, DB>,
    for<'c> &'c Pool<DB>: Executor<'c, Database = DB>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
    ClaimedRow: for<'r> FromRow<'r, DB::Row>,
    DeadJob: for<'r> FromRow<'r, DB::Row>,
    (JobId,): for<'r> FromRow<'r, DB::Row>,
    (Exists,): for<'r> FromRow<'r, DB::Row>,
{
    #[tracing::instrument(
        name = "storage.job_queue.has_work",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn has_work(
        &self,
        selections: &[Selection],
        lease: Duration,
        now: UtcInstant,
    ) -> Result<bool, JobError> {
        let time = ClaimTime::new(lease, now);
        let mut query =
            QueryBuilder::<DB>::new("SELECT EXISTS (SELECT 1 FROM job_queue WHERE FALSE");
        for condition in [
            Condition::LapsedExpired,
            Condition::LapsedExhausted,
            Condition::LapsedAndSuperseded,
            Condition::PendingExpired,
            Condition::PendingExhausted,
            Condition::DeadExpired,
            Condition::Claimable,
        ] {
            query.push(" OR ");
            Self::push_selected(&mut query, condition, selections, time);
        }
        query.push(")");
        let exists: Exists = query.build_query_scalar().fetch_one(&self.pool).await?;
        Ok(exists.into_bool())
    }

    #[tracing::instrument(
        name = "storage.job_queue.claim",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn claim(
        &self,
        transaction: &mut WriteTransaction,
        selections: &[Selection],
        lease: Duration,
        now: UtcInstant,
    ) -> Result<Claimed, JobError> {
        if selections.is_empty() {
            return Ok(Claimed::default());
        }
        let connection = DB::write_connection(transaction)?;
        let time = ClaimTime::new(lease, now);
        // A lapsed job is settled before the pending job of its key is judged,
        // which then may be killed, buried or claimed in its place.
        let mut dead =
            Self::kill_chosen(connection, Condition::LapsedExpired, selections, time).await?;
        Self::bury_chosen(connection, Condition::LapsedExhausted, selections, time).await?;
        let mut query = Self::choose(
            Condition::LapsedAndSuperseded,
            selections,
            time,
            CLAIM_SWEEP,
        );
        query.push("DELETE FROM job_queue WHERE id IN (SELECT id FROM chosen)");
        query.build().execute(&mut *connection).await?;
        dead.extend(
            Self::kill_chosen(connection, Condition::PendingExpired, selections, time).await?,
        );
        Self::bury_chosen(connection, Condition::PendingExhausted, selections, time).await?;
        // A burial waits for its key's retriable job, so the retriable jobs this
        // claim holds are taken only once nothing that follows can wait.
        dead.extend(Self::kill_chosen(connection, Condition::DeadExpired, selections, time).await?);

        // One statement per kind, so that each takes only its own limit. The
        // kinds share no row or key, so none waits for another's.
        let mut jobs = Vec::new();
        for selection in selections.iter().filter(|selection| selection.limit > 0) {
            let limit = RowLimit::at_most(i64::try_from(selection.limit).unwrap_or(i64::MAX));
            let mut query = Self::choose(Condition::Claimable, from_ref(selection), time, limit);
            query
                .push("UPDATE job_queue SET status = 'claimed', claims = claims + 1, ")
                .push("attempts = attempts + 1, claimed_at = ")
                .push_storage_bind(time.now)
                .push(
                    " WHERE id IN (SELECT id FROM chosen) RETURNING id, claims, kind, \
                     payload_version, payload, job_key, expires_at, created_at, ",
                )
                .push(ATTEMPTS);
            let rows: Vec<ClaimedRow> = query.build_query_as().fetch_all(&mut *connection).await?;
            jobs.extend(rows.into_iter().map(|row| ClaimedJob {
                id: row.id,
                claims: row.claims,
                kind: row.kind,
                version: row.payload_version,
                payload: row.payload,
                key: row.job_key,
                attempt: row.attempts,
                attempt_budget: selection.attempt_budget,
                expires_at: row.expires_at,
                created_at: row.created_at,
            }));
        }
        Ok(Claimed { jobs, dead })
    }

    #[tracing::instrument(
        name = "storage.job_queue.complete",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn complete(
        &self,
        transaction: &mut WriteTransaction,
        job: &ClaimedJob,
    ) -> Result<(), JobError> {
        let connection = DB::write_connection(transaction)?;
        Self::take_claimed(connection, job).await
    }

    #[tracing::instrument(
        name = "storage.job_queue.fail",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn fail(
        &self,
        transaction: &mut WriteTransaction,
        job: &ClaimedJob,
        failure: Failure,
        next_attempt_at: UtcInstant,
        now: UtcInstant,
    ) -> Result<Requeued, JobError> {
        let connection = DB::write_connection(transaction)?;
        let expired = job.has_expired_by(now);
        if expired || failure.unfulfillable {
            // A dead job takes no retriable place, so the key's older
            // retriable job stays as it is.
            Self::take_claimed(connection, job).await?;
            let class = if expired {
                FailureClass::Expired
            } else {
                failure.class
            };
            return Ok(Requeued::Dead(class));
        }
        if failure.is_terminal() || job.is_spent_by(next_attempt_at) {
            Self::bury_claimed(connection, job, failure, now).await?;
            return Ok(Requeued::DeadLettered);
        }
        // A claimed row cannot simply become pending: a pending job of its key,
        // perhaps not yet committed, would fail the update. Stored again under
        // its id, it waits for that job and gives way to it.
        Self::take_claimed(&mut *connection, job).await?;
        let mut query = QueryBuilder::<DB>::new(
            "INSERT INTO job_queue (id, kind, payload_version, payload, job_key, attempts, claims, \
             next_attempt_at, expires_at, failure, diagnostic, created_at) VALUES (",
        );
        query
            .separated(", ")
            .push_storage_bind(job.id)
            .push_storage_bind(job.kind.clone())
            .push_storage_bind(job.version)
            .push_storage_bind(job.payload.clone())
            .push_storage_bind(job.key.clone())
            .push_storage_bind(job.attempt)
            .push_storage_bind(job.claims)
            .push_storage_bind(next_attempt_at)
            .push_storage_bind(job.expires_at)
            .push_storage_bind(Some(failure.class))
            .push_storage_bind(failure.diagnostic)
            .push_storage_bind(job.created_at);
        query.push(")").push(GIVE_WAY_TO_PENDING);
        let stored: Option<JobId> = query
            .build_query_scalar()
            .fetch_optional(&mut *connection)
            .await?;
        if stored.is_some() {
            return Ok(Requeued::Pending);
        }
        let mut query = QueryBuilder::<DB>::new(
            "UPDATE job_queue SET next_attempt_at = CASE WHEN next_attempt_at < ",
        );
        query
            .push_storage_bind(next_attempt_at)
            .push(" THEN ")
            .push_storage_bind(next_attempt_at)
            .push(" ELSE next_attempt_at END WHERE status = 'pending' AND kind = ")
            .push_storage_bind(job.kind.clone())
            .push(" AND job_key = ")
            .push_storage_bind(job.key.clone());
        query.build().execute(&mut *connection).await?;
        Ok(Requeued::Superseded)
    }
}

#[async_trait]
impl<DB> DeadLetterQueue for JobStore<DB>
where
    DB: JobDialect,
    for<'q> &'q str: Encode<'q, DB> + Type<DB>,
    for<'q> String: Encode<'q, DB> + Type<DB>,
    for<'q> i32: Encode<'q, DB> + Type<DB>,
    for<'q> i64: Encode<'q, DB> + Type<DB>,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'q> Option<StoredJobKey>: Encode<'q, DB>,
    for<'q> Option<UtcInstant>: Encode<'q, DB>,
    for<'q> Option<FailureClass>: Encode<'q, DB>,
    for<'q> Option<JobDiagnostic>: Encode<'q, DB>,
    for<'c> &'c Pool<DB>: Executor<'c, Database = DB>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
    DeadLetterRow: for<'r> FromRow<'r, DB::Row>,
    (JobId,): for<'r> FromRow<'r, DB::Row>,
    (i64,): for<'r> FromRow<'r, DB::Row>,
    (Exists,): for<'r> FromRow<'r, DB::Row>,
{
    #[tracing::instrument(
        name = "storage.job_queue.redrive",
        skip_all,
        fields(db.system = DB::DB_SYSTEM, count = ids.len())
    )]
    async fn redrive<'kinds>(
        &self,
        transaction: &mut WriteTransaction,
        ids: &[JobId],
        kinds: Option<&'kinds [JobKind]>,
        now: UtcInstant,
    ) -> Result<(), JobRedriveError> {
        if ids.is_empty() {
            return Err(JobRedriveRejected.into());
        }
        let connection = DB::write_connection(transaction)?;
        // The pending places come first, taken as an enqueue takes them, so
        // that no dead letter is held while this waits for one.
        let mut query = QueryBuilder::<DB>::new(
            "INSERT INTO job_queue (kind, payload_version, payload, job_key, expires_at, \
             next_attempt_at, created_at) SELECT kind, payload_version, payload, job_key, \
             expires_at, ",
        );
        query
            .push_storage_bind(now)
            .push(", ")
            .push_storage_bind(now)
            .push(" FROM job_queue WHERE status = 'dead' AND id IN (");
        push_ids(&mut query, ids);
        query.push(")");
        // A dead letter of another kind takes no pending place, so the count
        // below refuses the whole selection.
        if let Some(kinds) = kinds {
            query.push(" AND ");
            push_kinds(&mut query, kinds);
        }
        query
            .push(" ORDER BY ")
            .push(DB::KEY_ORDER)
            .push(GIVE_WAY_TO_PENDING);
        let pending: Vec<JobId> = query
            .build_query_scalar()
            .fetch_all(&mut *connection)
            .await?;
        // Refused, it takes no dead letter, so that none is held, and no burial
        // of its key kept waiting, until the caller rolls back.
        if pending.len() != ids.len() {
            return Err(JobRedriveRejected.into());
        }
        // Holding the pending places, this sees any claimed job of their keys:
        // only a pending job becomes claimed.
        let mut query =
            QueryBuilder::<DB>::new("WITH chosen AS (SELECT id FROM job_queue WHERE id IN (");
        push_ids(&mut query, ids);
        query
            .push(") AND status = 'dead' AND terminal_at > ")
            .push_storage_bind(helpers::dead_letter_cutoff(now))
            .push(" AND (expires_at IS NULL OR expires_at > ")
            .push_storage_bind(now)
            .push(") AND NOT ")
            .push(same_key("claimed"))
            .push(DB::SKIP_LOCKED)
            .push(") DELETE FROM job_queue WHERE id IN (SELECT id FROM chosen) RETURNING id");
        let taken: Vec<JobId> = query
            .build_query_scalar()
            .fetch_all(&mut *connection)
            .await?;
        if taken.len() != ids.len() {
            return Err(JobRedriveRejected.into());
        }
        Ok(())
    }

    #[tracing::instrument(
        name = "storage.job_queue.prune",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn prune(
        &self,
        transaction: &mut WriteTransaction,
        now: UtcInstant,
    ) -> Result<u64, JobError> {
        let connection = DB::write_connection(transaction)?;
        // Passing over held dead letters keeps a prune from waiting for, and
        // so deadlocking with, a burial replacing one.
        let mut query = QueryBuilder::<DB>::new(
            "WITH chosen AS (SELECT id FROM job_queue WHERE status = 'dead' AND terminal_at <= ",
        );
        query
            .push_storage_bind(helpers::dead_letter_cutoff(now))
            .push(DB::SKIP_LOCKED)
            .push(") DELETE FROM job_queue WHERE id IN (SELECT id FROM chosen) RETURNING id");
        let pruned = query
            .build_query_scalar::<JobId>()
            .fetch_all(&mut *connection)
            .await?;
        Ok(pruned.len() as u64)
    }

    #[tracing::instrument(
        name = "storage.job_queue.dead_letters",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn dead_letters(
        &self,
        kind: Option<JobKind>,
        cursor: Option<DeadLetterCursor>,
        page_size: PageSize,
    ) -> Result<DeadLetterPage, JobError> {
        let kinds = kind.as_ref().map(from_ref);
        let page = self.dead_letter_page(kinds, cursor, page_size).await?;
        Ok(page.into_page())
    }

    #[tracing::instrument(
        name = "storage.job_queue.feed_dead_letters",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn feed_dead_letters(
        &self,
        cursor: Option<DeadLetterCursor>,
        page_size: PageSize,
    ) -> Result<DeadLetterPage<FeedDeadLetter>, JobError> {
        let kinds = feed_jobs::kinds();
        let page = self
            .dead_letter_page(Some(&kinds), cursor, page_size)
            .await?;
        Ok(page.into_page())
    }

    #[tracing::instrument(
        name = "storage.job_queue.due_count",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn due_count(
        &self,
        kinds: &[JobKind],
        lease: Duration,
        now: UtcInstant,
    ) -> Result<u64, JobError> {
        let time = ClaimTime::new(lease, now);
        // What a claim could take now. A pending job waits while its key has a
        // live claim, but a claim settles a lapsed one first, so only a live
        // claim holds it back. A lapsed claim that a pending job replaces gives
        // way to it, so the two are counted once.
        let mut query = QueryBuilder::<DB>::new(
            "SELECT COUNT(*) FROM job_queue WHERE ((status = 'pending' AND next_attempt_at <= ",
        );
        query
            .push_storage_bind(time.now)
            .push(
                " AND NOT EXISTS (SELECT 1 FROM job_queue other \
                 WHERE other.kind = job_queue.kind AND other.job_key = job_queue.job_key \
                 AND other.status = 'claimed' AND other.claimed_at >= ",
            )
            .push_storage_bind(time.lapsed_before)
            .push(")) OR (status = 'claimed' AND claimed_at < ")
            .push_storage_bind(time.lapsed_before)
            .push(" AND NOT ")
            .push(same_key("pending"))
            .push(")) AND ");
        push_kinds(&mut query, kinds);
        let count: i64 = query.build_query_scalar().fetch_one(&self.pool).await?;
        Ok(count.unsigned_abs())
    }
}

impl<DB> JobStore<DB>
where
    DB: JobDialect,
    for<'q> String: Encode<'q, DB> + Type<DB>,
    for<'q> i64: Encode<'q, DB> + Type<DB>,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'c> &'c Pool<DB>: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
    DeadLetterRow: for<'r> FromRow<'r, DB::Row>,
{
    /// Reads a page of the dead letters of `kinds`, or of every kind, newest
    /// first.
    async fn dead_letter_page(
        &self,
        kinds: Option<&[JobKind]>,
        cursor: Option<DeadLetterCursor>,
        page_size: PageSize,
    ) -> Result<DeadLetterPage<DeadLetterRow>, JobError> {
        let mut query =
            QueryBuilder::<DB>::new("SELECT id, kind, job_key, terminal_at, failure, diagnostic, ");
        query
            .push(ATTEMPTS)
            .push(" FROM job_queue WHERE status = 'dead'");
        if let Some(kinds) = kinds {
            query.push(" AND ");
            push_kinds(&mut query, kinds);
        }
        if let Some(DeadLetterCursor { terminal_at, id }) = cursor {
            query
                .push(" AND (terminal_at < ")
                .push_storage_bind(terminal_at)
                .push(" OR (terminal_at = ")
                .push_storage_bind(terminal_at)
                .push(" AND id < ")
                .push_storage_bind(id)
                .push("))");
        }
        query
            .push(" ORDER BY terminal_at DESC, id DESC LIMIT ")
            .push_storage_bind(page_size.fetch_limit());
        let mut jobs: Vec<DeadLetterRow> = query.build_query_as().fetch_all(&self.pool).await?;
        let has_more = page_size.has_more(jobs.len());
        jobs.truncate(page_size.page_len());
        let next_cursor = jobs
            .last()
            .filter(|_| has_more)
            .map(|job| DeadLetterCursor {
                terminal_at: job.terminal_at,
                id: job.id,
            });
        Ok(DeadLetterPage { jobs, next_cursor })
    }
}

impl<T> DeadLetterPage<T> {
    fn into_page<U: From<T>>(self) -> DeadLetterPage<U> {
        DeadLetterPage {
            jobs: self.jobs.into_iter().map(U::from).collect(),
            next_cursor: self.next_cursor,
        }
    }
}

/// Its kind is one of `kinds`; with none, no row is.
fn push_kinds<DB>(query: &mut QueryBuilder<DB>, kinds: &[JobKind])
where
    DB: Database,
    for<'q> String: Encode<'q, DB> + Type<DB>,
{
    query.push("(FALSE");
    for kind in kinds {
        query.push(" OR kind = ").push_storage_bind(kind.clone());
    }
    query.push(")");
}

fn push_ids<DB>(query: &mut QueryBuilder<DB>, ids: &[JobId])
where
    DB: Database,
    for<'q> i64: Encode<'q, DB> + Type<DB>,
{
    let mut list = query.separated(", ");
    for id in ids {
        list.push_storage_bind(*id);
    }
}

/// The queue's rules, one operation at a time, on both backends.
#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rstest::*;
    use rstest_reuse::*;
    use serde::Deserialize;
    use strum::VariantArray;

    use super::{super::*, *};
    use crate::{
        WriteScopeError,
        test_support::{
            Backend, backends, backends_matrix, bury,
            job_queue::{
                DIAGNOSTIC, Fixture, LEASE, Letter, Parcel, Spent, assert_lost, assert_refused, at,
                dead_recipient, lapsed, letter, recipient, rejected, transient,
            },
            job_selection,
        },
    };

    const SECRET: &str = "ada@example.test";

    /// The same kind as [`Letter`], at a version the tests do not select.
    #[derive(Serialize, Deserialize)]
    struct NextLetter {}

    impl Job for NextLetter {
        const KIND: &'static str = Letter::KIND;
        const VERSION: u16 = 3;

        const SECRETS: fn(&Self) -> Vec<&str> = no_secrets;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_due_job_is_claimed_once_and_deleted_when_complete(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        assert!(!jobs.has_letters(at(0)).await);
        jobs.enqueue(vec![letter(SECRET)], at(0)).await;
        assert!(jobs.has_letters(at(0)).await);

        let job = jobs.claim_letter(at(0)).await;
        assert_eq!(recipient(&job), SECRET);
        assert_eq!(*job.kind(), JobKind::of::<Letter>());
        assert_eq!(job.attempt(), JobAttempts::saturating(1));
        assert!(!jobs.has_letters(at(1)).await);
        assert!(jobs.claim_letters(at(1)).await.is_empty());

        jobs.complete(&job).await.unwrap();
        assert_eq!(jobs.stored().await, 0);
    }

    /// Producers, the runner and operators each receive their own handle from
    /// the factory, and all three act on one queue.
    #[apply(backends)]
    #[tokio::test]
    async fn the_factorys_three_handles_share_one_queue(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let (producer, runner, operator) = jobs.env.job_queue_parts();
        let selection = vec![job_selection::<Letter>()];
        jobs.run(Box::new(move |transaction| {
            Box::pin(async move {
                producer
                    .enqueue_many(transaction, vec![letter(SECRET)], at(0))
                    .await
            })
        }))
        .await
        .unwrap();
        assert!(runner.has_work(&selection, LEASE, at(0)).await.unwrap());

        let buried = jobs
            .run(Box::new(move |transaction| {
                Box::pin(async move {
                    let claimed = runner
                        .claim(transaction, &selection, LEASE, at(0))
                        .await?
                        .jobs;
                    let failure = Failure::from(FailureClass::Rejected);
                    runner
                        .fail(transaction, &claimed[0], failure, at(0), at(0))
                        .await?;
                    Ok::<_, JobError>(vec![claimed[0].id()])
                })
            }))
            .await
            .unwrap();
        let page = operator.dead_letters(None, None, PageSize::default()).await;
        let dead: Vec<JobId> = page.unwrap().jobs.iter().map(|job| job.id).collect();
        assert_eq!(dead, buried);

        jobs.run(Box::new(move |transaction| {
            Box::pin(async move { operator.redrive(transaction, &buried, None, at(1)).await })
        }))
        .await
        .unwrap();
        assert_eq!(recipient(&jobs.claim_letter(at(1)).await), SECRET);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn an_empty_enqueue_and_an_empty_redrive_do_nothing(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(Vec::new(), at(0)).await;
        assert_refused(&jobs.redrive(Vec::new(), at(0)).await);
        assert_eq!(jobs.stored().await, 0);
        assert!(!jobs.queue.has_work(&[], LEASE, at(0)).await.unwrap());
    }

    /// How a claimed job comes to be claimed again: its claim lapsed, a newer
    /// job with its key replaced it, or it was redriven.
    #[derive(Clone, Copy)]
    enum Reclaimed {
        Lapsed,
        Replaced,
        Redriven,
    }

    #[apply(backends_matrix)]
    #[case::lapsed(Reclaimed::Lapsed)]
    #[case::replaced(Reclaimed::Replaced)]
    #[case::redriven(Reclaimed::Redriven)]
    #[tokio::test]
    async fn a_claim_whose_job_is_claimed_again_settles_nothing(
        backend: Backend,
        #[case] reclaimed: Reclaimed,
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        let stale = jobs.claim_letter(at(0)).await;
        let now = match reclaimed {
            Reclaimed::Lapsed => {
                assert!(jobs.claim_letters(at(LEASE.as_secs())).await.is_empty());
                lapsed(0)
            }
            Reclaimed::Replaced => {
                jobs.retry(&stale, at(1), at(0)).await.unwrap();
                jobs.enqueue(vec![letter("new").keyed(1)], at(1)).await;
                at(1)
            }
            Reclaimed::Redriven => {
                jobs.reject(&stale, at(0)).await.unwrap();
                jobs.redrive(vec![stale.id()], at(1)).await.unwrap();
                at(1)
            }
        };
        let current = jobs.claim_letter(now).await;

        assert_lost(&jobs.complete(&stale).await);
        assert_lost(&jobs.retry(&stale, now, now).await);
        assert_lost(&jobs.reject(&stale, now).await);
        jobs.complete(&current).await.unwrap();
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_newer_pending_job_replaces_one_with_its_key_and_keeps_its_wait(
        #[case] backend: Backend,
    ) {
        let jobs = Fixture::new(backend).await;
        let new = letter("new").keyed(1).expiring_at(at(61));
        jobs.enqueue(vec![letter("old").keyed(1), new], at(0)).await;
        let job = jobs.claim_letter(at(0)).await;
        assert_eq!(recipient(&job), "new", "the later of one batch wins");
        assert_eq!(
            jobs.retry(&job, at(60), at(1)).await.unwrap(),
            Requeued::Pending
        );
        let failed =
            "SELECT COUNT(*) FROM job_queue WHERE failure IS NOT NULL OR diagnostic IS NOT NULL";
        let pool = jobs.env.base.pool();
        assert_eq!(pool.scalar_i64(failed).await.unwrap(), 1);

        jobs.enqueue(vec![letter("newest").keyed(1)], at(2)).await;
        assert_eq!(pool.scalar_i64(failed).await.unwrap(), 0, "a fresh start");
        assert!(!jobs.has_letters(at(59)).await);
        assert!(jobs.has_letters(at(60)).await);
        // It does not inherit the replaced job's expiry.
        let job = jobs.claim_letter(at(61)).await;
        assert_eq!(recipient(&job), "newest");
        assert_eq!(job.attempt(), JobAttempts::saturating(1));
        assert_eq!(jobs.stored().await, 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn jobs_without_a_key_and_jobs_of_two_kinds_are_independent(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let parcel = NewJob::new(&Parcel {}).unwrap().keyed(1);
        jobs.enqueue(
            vec![letter("a"), letter("a"), letter("b").keyed(1), parcel],
            at(0),
        )
        .await;
        let both = vec![job_selection::<Parcel>(), job_selection::<Letter>()];
        assert_eq!(jobs.claim(both, 9, at(0)).await.jobs.len(), 4);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_pending_job_waits_while_one_with_its_key_is_claimed(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("first").keyed(1)], at(0)).await;
        let first = jobs.claim_letter(at(0)).await;
        jobs.enqueue(vec![letter("second").keyed(1)], at(1)).await;
        assert!(!jobs.has_letters(at(1)).await);
        assert!(jobs.claim_letters(at(1)).await.is_empty());

        jobs.complete(&first).await.unwrap();
        assert!(jobs.has_letters(at(1)).await);
        assert_eq!(recipient(&jobs.claim_letter(at(1)).await), "second");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_job_returning_to_a_newer_pending_one_is_deleted_and_leaves_the_later_wait(
        #[case] backend: Backend,
        #[values(60, 5)] returning_at: u64,
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        let old = jobs.claim_letter(at(0)).await;
        jobs.enqueue(vec![letter("new").keyed(1)], at(30)).await;

        let returned = jobs.retry(&old, at(returning_at), at(31)).await;
        assert_eq!(returned.unwrap(), Requeued::Superseded);
        assert_eq!(jobs.stored().await, 1);
        let due = returning_at.max(30);
        assert!(!jobs.has_letters(at(due - 1)).await);
        assert_eq!(recipient(&jobs.claim_letter(at(due)).await), "new");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn retry_gives_up_when_attempts_or_time_run_out(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("a")], at(0)).await;
        for attempt in 1..=2 {
            let job = jobs.claim_letter(at(attempt)).await;
            assert_eq!(
                jobs.retry(&job, at(attempt + 1), at(attempt))
                    .await
                    .unwrap(),
                Requeued::Pending
            );
        }
        let last = jobs.claim_letter(at(3)).await;
        assert_eq!(
            jobs.retry(&last, at(4), at(3)).await.unwrap(),
            Requeued::DeadLettered
        );
        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].id, last.id());
        assert_eq!(dead[0].kind, JobKind::of::<Letter>());
        assert_eq!(dead[0].attempts, JobAttempts::saturating(3));
        assert_eq!(dead[0].terminal_at, at(3));
        assert_eq!(dead[0].failure, Some(FailureClass::Transient));
        let diagnostic = dead[0].diagnostic.as_ref().map(JobDiagnostic::as_str);
        assert_eq!(diagnostic, Some(DIAGNOSTIC));
        // A dead job is not claimed, though it keeps its claim count.
        let unclaimed = "SELECT COUNT(*) FROM job_queue WHERE status = 'dead' \
             AND claimed_at IS NULL AND claims = 3";
        let pool = jobs.env.base.pool();
        assert_eq!(pool.scalar_i64(unclaimed).await.unwrap(), 1);

        // A newer pending job does not stop an older one from being buried.
        jobs.enqueue(vec![letter("b").keyed(1).expiring_at(at(20))], at(10))
            .await;
        let expiring = jobs.claim_letter(at(10)).await;
        jobs.enqueue(vec![letter("c").keyed(1)], at(11)).await;
        assert_eq!(
            jobs.retry(&expiring, at(20), at(11)).await.unwrap(),
            Requeued::DeadLettered
        );
        assert_eq!(jobs.dead().await[0].id, expiring.id());
        assert_eq!(recipient(&jobs.claim_letter(at(11)).await), "c");
    }

    /// A terminal failure buries its job on the first attempt, and before a
    /// newer pending job of its key could supersede it.
    #[apply(backends)]
    #[tokio::test]
    async fn a_terminal_failure_is_buried_at_once(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        let old = jobs.claim_letter(at(0)).await;
        jobs.enqueue(vec![letter("new").keyed(1)], at(1)).await;

        let queue = Arc::clone(&jobs.queue);
        let failing = old.clone();
        let settled = jobs
            .run(Box::new(move |transaction| {
                Box::pin(async move {
                    queue
                        .fail(transaction, &failing, rejected(), at(60), at(2))
                        .await
                })
            }))
            .await
            .unwrap();
        assert_eq!(settled, Requeued::DeadLettered);
        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].id, old.id());
        assert_eq!(dead[0].attempts, JobAttempts::saturating(1));
        assert_eq!(dead[0].terminal_at, at(2));
        assert_eq!(dead[0].failure, Some(FailureClass::Rejected));
        let diagnostic = dead[0].diagnostic.as_ref().map(JobDiagnostic::as_str);
        assert_eq!(diagnostic, Some(DIAGNOSTIC));
        assert_eq!(recipient(&jobs.claim_letter(at(2)).await), "new");
    }

    /// An unfulfillable failure kills its job, whatever its class, and leaves
    /// the key's older retriable job as it was.
    #[apply(backends)]
    #[tokio::test]
    async fn an_unfulfillable_failure_deletes_its_job(
        #[case] backend: Backend,
        #[values(FailureClass::Rejected, FailureClass::Transient)] class: FailureClass,
    ) {
        let jobs = Fixture::new(backend).await;
        let older = jobs.bury("older", "key", 0).await;
        jobs.enqueue(vec![letter("doomed").keyed("key")], at(1))
            .await;
        let doomed = jobs.claim_letter(at(1)).await;

        let failure = class.diagnosed(DIAGNOSTIC).unfulfillable();
        assert!(failure.is_terminal());
        let settled = jobs.fail(&doomed, failure, at(60), at(2)).await;
        assert_eq!(settled.unwrap(), Requeued::Dead(class));
        let dead: Vec<JobId> = jobs.dead().await.iter().map(|job| job.id).collect();
        assert_eq!(dead, [older]);
        assert_eq!(jobs.stored().await, 1);
        assert!(!jobs.has_letters(at(2)).await);
    }

    /// A failure settled at or after its job's expiry kills the job as
    /// expired, whatever the failure was.
    #[apply(backends)]
    #[tokio::test]
    async fn a_failure_at_or_after_its_expiry_deletes_its_job_as_expired(
        #[case] backend: Backend,
        #[values(5, 6)] settled_at: u64,
        #[values(true, false)] terminal: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        let older = jobs.bury("older", "key", 0).await;
        let expiring = letter("late").keyed("key").expiring_at(at(5));
        jobs.enqueue(vec![expiring], at(1)).await;
        let late = jobs.claim_letter(at(1)).await;

        let failure = if terminal { rejected() } else { transient() };
        let settled = jobs.fail(&late, failure, at(60), at(settled_at)).await;
        assert_eq!(settled.unwrap(), Requeued::Dead(FailureClass::Expired));
        let dead: Vec<JobId> = jobs.dead().await.iter().map(|job| job.id).collect();
        assert_eq!(dead, [older]);
        assert_eq!(jobs.stored().await, 1);
        assert!(!jobs.has_letters(at(settled_at)).await);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_dead_letter_replaces_the_one_before_it_with_its_key(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.bury("first", "key", 10).await;
        let second = jobs.bury("second", "key", 20).await;
        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 1);
        assert_eq!((dead[0].id, dead[0].terminal_at), (second, at(20)));

        // The later burial wins, whatever time its caller gave.
        let late = jobs.bury("late", "key", 5).await;
        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 1);
        assert_eq!((dead[0].id, dead[0].terminal_at), (late, at(5)));

        jobs.bury("another", "other key", 5).await;
        assert_eq!(jobs.dead().await.len(), 2);
    }

    #[apply(backends_matrix)]
    #[tokio::test]
    async fn a_pending_job_is_judged_only_once_its_key_is_free(
        backend: Backend,
        #[values(true, false)] completes: bool,
        #[values(true, false)] expires: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        let old = jobs.claim_letter(at(0)).await;
        let mut new = letter("new").keyed(1);
        if expires {
            new = new.expiring_at(at(2));
        }
        jobs.enqueue(vec![new], at(1)).await;
        if !expires {
            jobs.spend_attempts(Spent::All).await;
        }

        // Expired or out of attempts, it waits as any pending job of a claimed
        // key does.
        assert!(!jobs.has_letters(at(2)).await);
        assert!(jobs.sweep_letters(at(2)).await.is_empty());
        assert!(jobs.dead().await.is_empty());
        if completes {
            jobs.complete(&old).await.unwrap();
        } else {
            // A retry gives way to the newer job, whatever its state.
            let requeued = jobs.retry(&old, at(60), at(2)).await.unwrap();
            assert_eq!(requeued, Requeued::Superseded);
        }

        assert!(jobs.has_letters(at(2)).await);
        let killed = jobs.sweep_letters(at(2)).await;
        let dead = jobs.dead().await;
        if expires {
            let killed: Vec<_> = killed.iter().map(dead_recipient).collect();
            assert_eq!(killed, ["new"]);
            assert!(dead.is_empty());
            assert_eq!(jobs.stored().await, 0);
        } else {
            assert!(killed.is_empty());
            assert_eq!(dead.len(), 1);
            assert_ne!(dead[0].id, old.id());
            assert_eq!(dead[0].failure, Some(FailureClass::Exhausted));
            assert_eq!(jobs.stored().await, 1);
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn claim_buries_exhausted_jobs_whether_pending_or_lapsed(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("claimed")], at(0)).await;
        jobs.spend_attempts(Spent::AllButOne).await;
        let last = jobs.claim_letter(at(0)).await;
        assert_eq!(last.attempt(), JobAttempts::saturating(3));
        jobs.enqueue(vec![letter("never claimed")], at(0)).await;
        jobs.spend_attempts(Spent::All).await;
        assert!(jobs.sweep_letters(at(1)).await.is_empty());
        assert_eq!(jobs.dead().await.len(), 1);

        assert!(!jobs.has_letters(at(2)).await, "the claim still holds");
        assert!(jobs.has_letters(lapsed(0)).await);
        assert!(jobs.sweep_letters(lapsed(0)).await.is_empty());
        assert!(!jobs.has_letters(lapsed(0)).await);
        let buried: Vec<_> = jobs
            .dead()
            .await
            .into_iter()
            .map(|job| (job.terminal_at, job.failure))
            .collect();
        assert_eq!(
            buried,
            [
                (lapsed(0), Some(FailureClass::Exhausted)),
                (at(1), Some(FailureClass::Exhausted))
            ]
        );
    }

    /// A claim kills the pending and lapsed jobs whose expiry has passed, and
    /// returns each as it was stored. The key's older retriable job stays.
    #[apply(backends)]
    #[tokio::test]
    async fn claim_kills_expired_jobs_whether_pending_or_lapsed(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let older = jobs.bury("older", "key", 0).await;
        jobs.enqueue(vec![letter("claimed").expiring_at(at(3))], at(0))
            .await;
        let first = jobs.claim_letter(at(0)).await;
        jobs.retry(&first, at(1), at(0)).await.unwrap();
        let never_claimed = letter("never claimed").keyed("key").expiring_at(at(1));
        jobs.enqueue(vec![never_claimed], at(0)).await;

        assert!(jobs.has_letters(at(1)).await);
        let claimed = jobs.claim(vec![job_selection::<Letter>()], 10, at(1)).await;
        let recipients: Vec<_> = claimed.jobs.iter().map(recipient).collect();
        assert_eq!(recipients, ["claimed"]);
        let killed = &claimed.dead;
        assert_eq!(killed.len(), 1);
        assert_eq!(dead_recipient(&killed[0]), "never claimed");
        assert_eq!(*killed[0].kind(), JobKind::of::<Letter>());
        assert_eq!(killed[0].version(), JobVersion::of::<Letter>());
        assert_eq!(killed[0].attempts(), JobAttempts::saturating(0));
        assert_eq!(killed[0].failure(), FailureClass::Expired);
        assert!(killed[0].diagnostic().is_none());

        assert!(!jobs.has_letters(at(2)).await, "the claim still holds");
        assert!(jobs.has_letters(lapsed(1)).await);
        let killed = jobs.sweep_letters(lapsed(1)).await;
        assert!(!jobs.has_letters(lapsed(1)).await);
        assert_eq!(killed.len(), 1);
        assert_eq!(dead_recipient(&killed[0]), "claimed");
        assert_eq!(killed[0].attempts(), JobAttempts::saturating(2));
        let diagnostic = killed[0].diagnostic().map(JobDiagnostic::as_str);
        assert_eq!(diagnostic, Some(DIAGNOSTIC));
        let dead: Vec<JobId> = jobs.dead().await.iter().map(|job| job.id).collect();
        assert_eq!(dead, [older]);
        assert_eq!(jobs.stored().await, 1);
    }

    /// A job that fails for good before its expiry is kept, with its failure,
    /// and can be redriven until that expiry passes. Then a claim kills it.
    #[apply(backends)]
    #[tokio::test]
    async fn a_dead_letter_is_kept_until_its_expiry_and_then_killed(
        #[case] backend: Backend,
        #[values(true, false)] terminal: bool,
    ) {
        let jobs = Fixture::new(backend).await;
        let expiring = |to: &str| letter(to).keyed(to).expiring_at(at(20));
        jobs.enqueue(vec![expiring("redriven"), expiring("expiring")], at(10))
            .await;
        let mut redriven = Vec::new();
        for job in jobs.claim_letters(at(10)).await {
            let settled = if terminal {
                jobs.fail(&job, rejected(), at(11), at(11)).await
            } else {
                // Its next attempt would come too late.
                jobs.retry(&job, at(20), at(11)).await
            };
            assert_eq!(settled.unwrap(), Requeued::DeadLettered);
            if recipient(&job) == "redriven" {
                redriven.push(job.id());
            }
        }
        let class = if terminal {
            FailureClass::Rejected
        } else {
            FailureClass::Transient
        };
        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 2);
        for letter in &dead {
            assert_eq!(letter.failure, Some(class));
            let diagnostic = letter.diagnostic.as_ref().map(JobDiagnostic::as_str);
            assert_eq!(diagnostic, Some(DIAGNOSTIC));
        }
        assert!(!jobs.has_letters(at(19)).await);

        jobs.redrive(redriven, at(19)).await.unwrap();
        let job = jobs.claim_letter(at(19)).await;
        assert_eq!(recipient(&job), "redriven");
        jobs.complete(&job).await.unwrap();

        assert!(jobs.has_letters(at(20)).await);
        let killed = jobs.sweep_letters(at(20)).await;
        assert!(!jobs.has_letters(at(20)).await);
        assert_eq!(killed.len(), 1);
        assert_eq!(dead_recipient(&killed[0]), "expiring");
        assert_eq!(killed[0].failure(), FailureClass::Expired);
        assert_eq!(killed[0].attempts(), JobAttempts::saturating(1));
        let diagnostic = killed[0].diagnostic().map(JobDiagnostic::as_str);
        assert_eq!(diagnostic, Some(DIAGNOSTIC));
        assert!(jobs.dead().await.is_empty());
        assert_eq!(jobs.stored().await, 0);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_lapsed_job_gives_way_to_a_newer_pending_one(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        let old = jobs.claim_letter(at(0)).await;
        jobs.enqueue(vec![letter("new").keyed(1)], at(1)).await;

        assert!(jobs.has_letters(lapsed(0)).await);
        assert_eq!(recipient(&jobs.claim_letter(lapsed(0)).await), "new");
        assert_eq!(jobs.stored().await, 1);
        assert_lost(&jobs.complete(&old).await);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn one_claim_can_bury_both_a_lapsed_and_a_pending_job_of_one_key(
        #[case] backend: Backend,
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        jobs.spend_attempts(Spent::AllButOne).await;
        let old = jobs.claim_letter(at(0)).await;
        jobs.enqueue(vec![letter("new").keyed(1)], at(1)).await;
        jobs.spend_attempts(Spent::All).await;

        assert!(jobs.sweep_letters(lapsed(0)).await.is_empty());
        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 1);
        assert_ne!(dead[0].id, old.id(), "the newer job is the one kept");
        assert_eq!(jobs.stored().await, 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn jobs_that_are_not_selected_are_not_touched(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let (queue, scope) = (Arc::clone(&jobs.queue), jobs.env.write_scope());
        let next = NewJob::new(&NextLetter {}).unwrap().expiring_at(at(1));
        bury::<NextLetter>(Arc::clone(&queue), &scope, vec![next], rejected(), at(0)).await;
        let parcel = NewJob::new(&Parcel {}).unwrap().expiring_at(at(1));
        bury::<Parcel>(queue, &scope, vec![parcel], rejected(), at(0)).await;
        jobs.enqueue(
            vec![
                NewJob::new(&NextLetter {}).unwrap().expiring_at(at(1)),
                NewJob::new(&Parcel {}).unwrap().expiring_at(at(1)),
            ],
            at(0),
        )
        .await;
        assert!(!jobs.has_letters(lapsed(0)).await);
        assert!(jobs.claim_letters(lapsed(0)).await.is_empty());
        let pending = "SELECT COUNT(*) FROM job_queue WHERE status = 'pending' AND claims = 0";
        assert_eq!(jobs.env.base.pool().scalar_i64(pending).await.unwrap(), 2);

        // Nor when claimed and long lapsed.
        jobs.env
            .base
            .pool()
            .execute(
                "UPDATE job_queue SET status = 'claimed', claimed_at = next_attempt_at \
                 WHERE status = 'pending'",
            )
            .await
            .unwrap();
        assert!(!jobs.has_letters(lapsed(0)).await);
        assert!(jobs.claim_letters(lapsed(0)).await.is_empty());
        let claimed = "SELECT COUNT(*) FROM job_queue WHERE status = 'claimed' AND claims = 0";
        assert_eq!(jobs.env.base.pool().scalar_i64(claimed).await.unwrap(), 2);
        // Nor when they are expired retriable jobs.
        let dead = "SELECT COUNT(*) FROM job_queue WHERE status = 'dead'";
        assert_eq!(jobs.env.base.pool().scalar_i64(dead).await.unwrap(), 2);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_claim_of_another_version_blocks_a_newer_job_only_until_it_lapses(
        #[case] backend: Backend,
    ) {
        let jobs = Fixture::new(backend).await;
        let other = NewJob::new(&NextLetter {}).unwrap().keyed(1);
        jobs.enqueue(vec![other], at(0)).await;
        let selection = vec![job_selection::<NextLetter>()];
        assert_eq!(jobs.claim(selection, 1, at(0)).await.jobs.len(), 1);
        jobs.enqueue(vec![letter("new").keyed(1)], at(1)).await;
        assert!(!jobs.has_letters(at(1)).await);
        assert!(jobs.claim_letters(at(1)).await.is_empty());

        assert!(jobs.has_letters(lapsed(0)).await);
        assert_eq!(recipient(&jobs.claim_letter(lapsed(0)).await), "new");
        assert!(!jobs.has_letters(lapsed(0)).await);
        assert_eq!(jobs.stored().await, 1);
    }

    #[apply(backends_matrix)]
    #[case::newer_class("failure = 'from_the_future'")]
    #[case::too_few_attempts("attempts = -5")]
    #[case::negative_claims("claims = -5")]
    #[case::too_many_attempts("attempts = 2147483647")]
    #[tokio::test]
    async fn one_row_this_build_cannot_read_does_not_stop_the_rest(
        backend: Backend,
        #[case] damage: &'static str,
        #[values("due", "expired", "exhausted", "lapsed")] state: &str,
    ) {
        let damage = match damage {
            "failure = 'from_the_future'" => {
                "UPDATE job_queue SET failure = 'from_the_future' WHERE job_key = 'bad'"
            }
            "claims = -5" => "UPDATE job_queue SET claims = -5 WHERE job_key = 'bad'",
            "attempts = -5" => "UPDATE job_queue SET attempts = -5 WHERE job_key = 'bad'",
            _ => "UPDATE job_queue SET attempts = 2147483647 WHERE job_key = 'bad'",
        };
        let jobs = Fixture::new(backend).await;
        let mut bad = letter("bad").keyed("bad");
        if state == "expired" {
            bad = bad.expiring_at(at(1));
        }
        jobs.enqueue(vec![bad], at(0)).await;
        if state == "exhausted" {
            jobs.spend_attempts(Spent::All).await;
        }
        if state == "lapsed" {
            jobs.claim_letter(at(0)).await;
        }
        jobs.env.base.pool().execute(damage).await.unwrap();
        let parcel = NewJob::new(&Parcel {}).unwrap();
        jobs.enqueue(vec![letter("good"), parcel], at(1)).await;

        let both = vec![job_selection::<Letter>(), job_selection::<Parcel>()];
        let claimed = jobs.claim(both, 9, lapsed(0)).await.jobs;
        let letters: Vec<_> = claimed
            .iter()
            .filter(|job| *job.kind() == JobKind::of::<Letter>())
            .collect();
        assert!(letters.iter().any(|job| recipient(job) == "good"));
        assert_eq!(claimed.len() - letters.len(), 1, "the parcel");
        for job in letters {
            jobs.retry(job, lapsed(9), lapsed(0)).await.unwrap();
        }
        jobs.dead().await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_dead_letter_this_build_cannot_read_is_still_listed(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.bury("good", "good", 10).await;
        jobs.bury("bad", "bad", 20).await;
        jobs.env
            .base
            .pool()
            .execute(
                "UPDATE job_queue SET failure = 'from_the_future', attempts = -5 WHERE job_key = 'bad'",
            )
            .await
            .unwrap();
        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 2);
        assert_eq!(dead[0].failure, None);
        assert_eq!(dead[0].attempts, JobAttempts::saturating(0));
        assert_eq!(dead[1].failure, Some(FailureClass::Rejected));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn successive_claims_bury_more_rows_than_one_claim_may(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let sweep = u64::try_from(CLAIM_SWEEP.value()).unwrap();
        let rows = sweep + sweep / 2;
        jobs.enqueue((0..rows).map(|_| letter("a")).collect(), at(0))
            .await;
        jobs.spend_attempts(Spent::All).await;

        let mut buried = Vec::new();
        while jobs.has_letters(at(1)).await {
            assert!(jobs.sweep_letters(at(1)).await.is_empty());
            let dead = "SELECT COUNT(*) FROM job_queue WHERE status = 'dead'";
            let dead = jobs.env.base.pool().scalar_i64(dead).await.unwrap();
            buried.push(u64::try_from(dead).unwrap());
        }
        assert_eq!(buried, [sweep, rows]);
    }

    /// Where a claim finds the expired jobs it kills.
    #[derive(Clone, Copy, Debug)]
    enum Expired {
        Pending,
        Lapsed,
        DeadLetter,
    }

    #[apply(backends_matrix)]
    #[tokio::test]
    async fn successive_claims_kill_more_rows_than_one_claim_may(
        backend: Backend,
        #[values(Expired::Pending, Expired::Lapsed, Expired::DeadLetter)] expired: Expired,
    ) {
        let jobs = Fixture::new(backend).await;
        let sweep = usize::try_from(CLAIM_SWEEP.value()).unwrap();
        let rows = sweep + sweep / 2;
        let expiring = (0..rows).map(|_| letter("a").expiring_at(at(10))).collect();
        match expired {
            Expired::Pending => jobs.enqueue(expiring, at(0)).await,
            Expired::Lapsed => {
                jobs.enqueue(expiring, at(0)).await;
                let selection = vec![job_selection::<Letter>()];
                assert_eq!(jobs.claim(selection, rows, at(0)).await.jobs.len(), rows);
            }
            Expired::DeadLetter => {
                jobs.bury_letters(expiring, 0).await;
            }
        }

        let mut killed = Vec::new();
        while jobs.has_letters(lapsed(10)).await {
            killed.push(jobs.sweep_letters(lapsed(10)).await.len());
        }
        assert_eq!(killed, [sweep, rows - sweep]);
        assert_eq!(jobs.stored().await, 0);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn each_kind_claims_up_to_its_own_limit_the_longest_due_first(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        // A backlog of letters, older than the one parcel, does not hold it up.
        let backlog = (1..=4).map(|n| letter(&n.to_string())).collect();
        jobs.enqueue(backlog, at(0)).await;
        jobs.enqueue(vec![letter("newest")], at(1)).await;
        jobs.enqueue(vec![NewJob::new(&Parcel {}).unwrap()], at(2))
            .await;
        let limited = |letters, parcels| {
            vec![
                Selection {
                    limit: letters,
                    ..job_selection::<Letter>()
                },
                Selection {
                    limit: parcels,
                    ..job_selection::<Parcel>()
                },
            ]
        };
        let claiming = |letters, parcels| {
            let selections = limited(letters, parcels);
            jobs.run(jobs.claiming_exactly(selections, at(2)))
        };

        let claimed = claiming(2, 1).await.unwrap().jobs;
        let parcels = claimed
            .iter()
            .filter(|job| *job.kind() == JobKind::of::<Parcel>());
        assert_eq!(parcels.count(), 1);
        let letters: Vec<_> = claimed
            .iter()
            .filter(|job| *job.kind() == JobKind::of::<Letter>())
            .map(recipient)
            .collect();
        assert_eq!(letters.len(), 2);
        assert!(!letters.contains(&"newest".to_owned()), "{letters:?}");

        // A kind with no room claims none of its backlog.
        assert!(claiming(0, 1).await.unwrap().jobs.is_empty());
        assert_eq!(claiming(9, 0).await.unwrap().jobs.len(), 3);
        assert!(jobs.claim(Vec::new(), 9, at(2)).await.jobs.is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn redrive_makes_dead_letters_due_with_fresh_attempts(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let first = jobs.bury("first", "b", 10).await;
        let second = jobs.bury("second", "a", 20).await;
        jobs.redrive(vec![first, second], at(30)).await.unwrap();

        assert!(jobs.dead().await.is_empty());
        assert!(!jobs.has_letters(at(29)).await);
        let claimed = jobs.claim_letters(at(30)).await;
        assert_eq!(claimed.len(), 2);
        for job in claimed {
            assert_eq!(job.attempt(), JobAttempts::saturating(1));
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn redrive_refuses_the_whole_selection_when_any_job_cannot_be_redriven(
        #[case] backend: Backend,
    ) {
        let jobs = Fixture::new(backend).await;
        let good = jobs.bury("good", "good", 10).await;
        let busy = jobs.bury("busy", "busy", 10).await;
        jobs.enqueue(
            vec![letter("brief").keyed("brief").expiring_at(at(20))],
            at(10),
        )
        .await;
        let brief = jobs.claim_letter(at(10)).await;
        jobs.reject(&brief, at(10)).await.unwrap();
        let before = jobs.dead().await;

        // Absent, and expired.
        assert_refused(&jobs.redrive(vec![good, JobId::from(9_999)], at(11)).await);
        assert_refused(&jobs.redrive(vec![good, brief.id()], at(20)).await);
        // Past retention.
        assert_refused(&jobs.redrive(vec![good], at(10 + 168 * 3_600)).await);

        // Its key is pending, then claimed.
        jobs.enqueue(vec![letter("newer").keyed("busy")], at(12))
            .await;
        assert_refused(&jobs.redrive(vec![good, busy], at(13)).await);
        let newer = jobs.claim_letter(at(13)).await;
        assert_refused(&jobs.redrive(vec![good, busy], at(14)).await);
        // Not dead.
        assert_refused(&jobs.redrive(vec![newer.id()], at(14)).await);

        assert_eq!(jobs.dead().await, before);
        jobs.complete(&newer).await.unwrap();
        jobs.redrive(vec![good, busy], at(15)).await.unwrap();
    }

    #[apply(backends)]
    #[tokio::test]
    async fn prune_deletes_dead_letters_past_retention(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        for (key, second) in [("a", 10), ("b", 11), ("c", 12), ("d", 13)] {
            jobs.bury(key, key, second).await;
        }
        jobs.enqueue(vec![letter("pending")], at(0)).await;

        let now = at(12 + 168 * 3_600);
        assert_eq!(jobs.prune(now).await, 3);
        assert_eq!(jobs.prune(now).await, 0);
        assert_eq!(jobs.dead().await.len(), 1);
        assert_eq!(jobs.stored().await, 2);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn dead_letters_are_paged_newest_first_and_filtered_by_kind(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let mut expected = Vec::new();
        for (key, second) in [("a", 10), ("b", 20), ("c", 20)] {
            expected.push(jobs.bury(key, key, second).await);
        }
        expected.reverse();

        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let page = jobs
                .queue
                .dead_letters(Some(JobKind::of::<Letter>()), cursor, PageSize::clamped(1))
                .await
                .unwrap();
            seen.extend(page.jobs.iter().map(|job| job.id));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(seen, expected);

        let parcels = jobs
            .queue
            .dead_letters(Some(JobKind::of::<Parcel>()), None, PageSize::default())
            .await
            .unwrap();
        assert!(parcels.jobs.is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn only_claimable_jobs_of_the_given_kinds_are_counted(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let parcel = NewJob::new(&Parcel {}).unwrap();
        jobs.enqueue(vec![letter("waiting"), parcel], at(0)).await;
        let waiting = jobs.claim_letter(at(0)).await;
        jobs.retry(&waiting, at(100), at(0)).await.unwrap();
        jobs.bury("dead", "dead", 1).await;
        let replaced = letter("replaced").keyed("replaced");
        jobs.enqueue(vec![letter("lapsing"), replaced], at(2)).await;
        assert_eq!(jobs.claim_letters(at(2)).await.len(), 2);
        jobs.enqueue(vec![letter("due")], at(3)).await;
        jobs.enqueue(vec![letter("later")], at(50)).await;
        let replacing = letter("replacing").keyed("replaced");
        jobs.enqueue(vec![replacing], at(60)).await;

        let count =
            async |kinds: &[JobKind], now| jobs.queue.due_count(kinds, LEASE, now).await.unwrap();
        let (letters, parcels) = (JobKind::of::<Letter>(), JobKind::of::<Parcel>());
        assert_eq!(count(from_ref(&letters), at(3)).await, 1, "claims are live");
        assert_eq!(count(&[letters.clone(), parcels.clone()], at(3)).await, 2);
        assert_eq!(count(from_ref(&parcels), at(3)).await, 1);
        // "replacing" is due but waits behind its key's live claim.
        assert_eq!(count(from_ref(&letters), at(100)).await, 3);
        // The claim that a pending job replaces is counted in that job.
        assert_eq!(count(from_ref(&letters), lapsed(2)).await, 5);
        assert_eq!(count(&[], lapsed(2)).await, 0);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn redrive_refuses_the_whole_selection_when_any_job_is_of_another_kind(
        #[case] backend: Backend,
    ) {
        let jobs = Fixture::new(backend).await;
        let letter_id = jobs.bury("letter", "letter", 10).await;
        let (queue, scope) = (Arc::clone(&jobs.queue), jobs.env.write_scope());
        let parcel = NewJob::new(&Parcel {}).unwrap().keyed("parcel");
        let failure = rejected();
        let parcel_id = bury::<Parcel>(queue, &scope, vec![parcel], failure, at(10)).await[0];
        let redrive = |ids: Vec<JobId>| {
            let queue = Arc::clone(&jobs.queue);
            jobs.run(Box::new(move |transaction| {
                Box::pin(async move {
                    let letters = [JobKind::of::<Letter>()];
                    queue
                        .redrive(transaction, &ids, Some(&letters), at(11))
                        .await
                })
            }))
        };

        assert_refused(&redrive(vec![letter_id, parcel_id]).await);
        assert_refused(&redrive(vec![parcel_id]).await);
        assert_eq!(jobs.dead().await.len(), 2);
        redrive(vec![letter_id]).await.unwrap();
        assert_eq!(jobs.dead().await.len(), 1);
    }

    fn assert_db<T: fmt::Debug>(result: &Result<T, WriteScopeError<JobError>>) {
        assert!(
            matches!(result, Err(WriteScopeError::Operation(JobError::Db(_)))),
            "{result:?}"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_database_failure_is_an_error_of_every_operation(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("a")], at(0)).await;
        let job = jobs.claim_letter(at(0)).await;
        let pool = jobs.env.base.pool();
        pool.execute("DROP TABLE job_queue").await.unwrap();

        let selection = job_selection::<Letter>();
        let read = jobs
            .queue
            .has_work(from_ref(&selection), LEASE, at(0))
            .await;
        assert!(matches!(read, Err(JobError::Db(_))));
        let read = jobs
            .queue
            .dead_letters(None, None, PageSize::default())
            .await;
        assert!(matches!(read, Err(JobError::Db(_))));
        let read = jobs
            .queue
            .due_count(&[JobKind::of::<Letter>()], LEASE, at(0))
            .await;
        assert!(matches!(read, Err(JobError::Db(_))));
        assert_db(&jobs.run(jobs.enqueuing(vec![letter("b")], at(0))).await);
        assert_db(&jobs.run(jobs.claiming(vec![selection], 1, at(0))).await);
        assert_db(&jobs.complete(&job).await);
        assert_db(&jobs.retry(&job, at(1), at(0)).await);
        assert_db(&jobs.reject(&job, at(0)).await);
        assert_db(&jobs.run(jobs.pruning(at(0))).await);
        assert!(matches!(
            jobs.redrive(vec![job.id()], at(0)).await,
            Err(WriteScopeError::Operation(JobRedriveError::Db(_)))
        ));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn debug_output_hides_payload_key_and_diagnostic(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let new = letter(SECRET).keyed(SECRET);
        assert!(!format!("{new:?}").contains(SECRET));
        jobs.enqueue(vec![new], at(0)).await;
        let job = jobs.claim_letter(at(0)).await;
        assert_eq!(recipient(&job), SECRET);
        assert!(!format!("{job:?}").contains(SECRET));

        // Serde quotes what it could not decode, for the operator only.
        let error = job.decode::<Vec<String>>().unwrap_err();
        assert_eq!(error.class, FailureClass::UndecodablePayload);
        let diagnostic = error.diagnostic.as_ref().map(JobDiagnostic::as_str);
        assert!(diagnostic.is_some_and(|text| text.contains("invalid type")));
        let failure = FailureClass::Rejected.diagnosed(format!("550 no such user {SECRET}"));
        assert!(!format!("{error:?} {failure:?}").contains("invalid type"));
        assert!(!format!("{failure:?}").contains(SECRET));
    }

    #[test]
    fn a_diagnostic_is_cut_at_a_character_boundary() {
        let value = format!("{}{}", "🦀".repeat(1_024), "tail");
        let bounded = JobDiagnostic::bounded(&value);
        assert_eq!(bounded.as_str().chars().count(), 1_024);
        assert_eq!(bounded.as_str().chars().last(), Some('…'));
        assert!(bounded.as_str().starts_with(&"🦀".repeat(1_023)));
        let short = "🦀".repeat(1_024);
        assert_eq!(JobDiagnostic::bounded(&short).as_str(), short);
    }

    impl Job for Vec<String> {
        const KIND: &'static str = "test.list";
        const VERSION: u16 = 1;

        const SECRETS: fn(&Self) -> Vec<&str> = no_secrets;
    }

    #[derive(Deserialize)]
    struct Unencodable;

    impl Serialize for Unencodable {
        fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom(SECRET))
        }
    }

    impl Job for Unencodable {
        const KIND: &'static str = "test.unencodable";
        const VERSION: u16 = 1;

        const SECRETS: fn(&Self) -> Vec<&str> = no_secrets;
    }

    #[test]
    fn a_job_that_cannot_be_encoded_is_refused_without_its_text() {
        let error = NewJob::new(&Unencodable).unwrap_err();
        assert!(!format!("{error:?} {error}").contains(SECRET));
    }

    #[test]
    fn a_job_kind_is_open_but_not_blank() {
        assert_eq!("anything.else".parse::<JobKind>().unwrap(), "anything.else");
        assert!(" \t".parse::<JobKind>().is_err());
    }

    #[test]
    fn stored_tokens_are_closed() {
        for class in FailureClass::VARIANTS {
            assert_eq!(class.as_ref().parse::<FailureClass>().unwrap(), *class);
        }
        assert!("sideways".parse::<FailureClass>().is_err());
        assert!("sideways".parse::<JobStatus>().is_err());
    }

    #[test]
    fn terminal_failures_are_those_another_attempt_cannot_fix() {
        let retried: Vec<_> = FailureClass::VARIANTS
            .iter()
            .filter(|class| !Failure::from(**class).is_terminal())
            .map(AsRef::as_ref)
            .collect();
        assert_eq!(
            retried,
            [
                "deadline",
                "panic",
                "storage",
                "internal",
                "missing_base_url",
                "transient"
            ]
        );
        let unfulfillable = FailureClass::VARIANTS
            .iter()
            .all(|class| Failure::from(*class).unfulfillable().is_terminal());
        assert!(unfulfillable, "an unfulfillable failure is terminal");
    }
}
