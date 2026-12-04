//! The durable background job queue and the vocabulary its producers and runner
//! share.
//!
//! A job is a [`Job`] value stored as JSON under its kind and payload version. A
//! row is `pending`, `claimed` or `dead`; a finished job is deleted. Every write
//! joins the caller's [`WriteTransaction`], and the caller passes the time.
//!
//! - **Fence.** A claim is the row id plus the row's claim count, which every
//!   claim raises and nothing lowers. Settling a job whose claim has been
//!   replaced returns [`JobError::ClaimLost`] and changes nothing.
//! - **Key.** A kind has at most one pending and one dead job per key, which
//!   partial unique indexes enforce, and runs at most one job per key at a time.
//!   Jobs without a key are independent.
//! - **Attempts** are counted when a job is claimed, so one that kills the
//!   process exhausts its budget.
//! - **Kind and version.** A claim touches only the kinds and payload versions it
//!   names. Other jobs stay as they are, expired or not, with one exception: a
//!   lapsed job of another version of a named kind is deleted when a newer one
//!   with its key is pending.
//!
//! **One job of a key at a time.** No lock guards a key. A job becomes claimed
//! only from pending, and a pending job is neither claimed nor buried while a job
//! with its key is claimed. On `PostgreSQL` an enqueue that meets the pending row
//! a claim is taking waits for that claim to end, because the unique index's
//! check waits for the row's updater. So a claim that sees the newer pending job
//! also sees the claimed one. Only a lapsed claim lets two attempts overlap, and
//! the fence stops the older one settling.
//!
//! **Changing status.** A claim and a burial update the row in place. A burial
//! holds its row, deletes the key's dead letter, then makes the row dead; no
//! other burial of that key can be under way, so it meets no other dead letter.
//! A retry deletes its row and inserts it again as pending, and a redrive inserts
//! a pending copy, each `ON CONFLICT`: meeting a pending job of its key, it waits
//! for that job's writer and then gives way instead of failing the caller's
//! transaction.
//!
//! **Waiting**, on `PostgreSQL`, cannot form a cycle among the queue's own
//! operations. A claim, a redrive's take of its dead letters and a prune pass
//! over held rows. An enqueue or a redrive waits only for pending places, which
//! both take in (kind, key) byte order. Settling waits for the claimed row
//! before anything else; a burial then waits only for its key's dead letter. A
//! transaction that calls several operations must keep to the same order.
//!
//! A payload or key can name a person or carry a secret, and so can a failure's
//! diagnostic, which may quote either or a remote reply. None of them is ever
//! traced, and their types redact `Debug`.

use std::{collections::BTreeMap, fmt, str::FromStr, time::Duration};

use async_trait::async_trait;
use common::{
    ids::JobId,
    pagination::{PageSize, RowLimit},
    time::UtcInstant,
};
use serde::{Serialize, de::DeserializeOwned};
use sqlx::{Database, Encode, Executor, FromRow, Pool, QueryBuilder, Type};
use thiserror::Error;

use crate::{
    WriteTransaction,
    backend::Backend,
    helpers,
    sql::{Exists, QueryBuilderStorageExt, SET_OPERATION_BIND_BATCH},
};

/// Work that can be stored and run later.
pub trait Job: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// The stored name of this kind of work. It must not be blank.
    const KIND: &'static str;
    /// The stored payload's shape. A change that old payloads do not decode
    /// under needs a new version.
    const VERSION: u16;
}

/// The stored name of a kind of job. It is open text: a database can hold kinds
/// that this build does not know.
#[derive(Clone, Debug, PartialEq, Eq, Hash, macros::StrNewtype)]
pub struct JobKind(String);

/// Error returned when a job kind is blank.
#[derive(Debug, Error)]
#[error("job kind must not be blank")]
pub struct InvalidJobKind;

impl FromStr for JobKind {
    type Err = InvalidJobKind;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.trim().is_empty() {
            return Err(InvalidJobKind);
        }
        Ok(Self(value.to_owned()))
    }
}

impl JobKind {
    /// The kind of `J`.
    #[must_use]
    pub fn of<J: Job>() -> Self {
        const { assert!(!J::KIND.trim_ascii().is_empty(), "job kind is blank") }
        Self(J::KIND.to_owned())
    }
}

/// The shape of a stored payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, macros::NumNewtype)]
#[num_newtype(
    inner = i32,
    min = 0,
    error = "job payload version must be a non-negative integer"
)]
pub struct JobVersion(i32);

impl JobVersion {
    /// The payload version of `J`.
    #[must_use]
    pub fn of<J: Job>() -> Self {
        Self(i32::from(J::VERSION))
    }
}

/// How many times a job has been started, or may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, macros::NumNewtype)]
#[num_newtype(
    inner = i32,
    min = 0,
    error = "job attempts must be a non-negative integer"
)]
pub struct JobAttempts(i32);

impl JobAttempts {
    /// `count` attempts, or the largest number that can be stored.
    #[must_use]
    pub fn saturating(count: usize) -> Self {
        Self(i32::try_from(count).unwrap_or(i32::MAX))
    }
}

/// How many times a row has been claimed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, macros::SqlxBridge)]
pub(crate) struct JobClaims(i64);

/// Where a stored job is in its life. A finished job has no row.
#[macros::text_enum(
    sqlx,
    error = InvalidJobStatus,
    message = "job status must be \"pending\", \"claimed\", or \"dead\""
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[strum(serialize_all = "snake_case")]
pub(crate) enum JobStatus {
    Pending,
    Claimed,
    Dead,
}

/// Why an attempt, or a whole job, failed. The set is closed, and the class alone
/// decides whether to retry and is all that metrics and traces carry; the text
/// of a failure belongs in its [`JobDiagnostic`].
#[macros::text_enum(
    sqlx,
    error = InvalidFailureClass,
    message = "job failure must be a known failure class"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::VariantArray)]
#[strum(serialize_all = "snake_case")]
pub enum FailureClass {
    /// The attempt ran past its deadline.
    Deadline,
    /// The handler panicked.
    Panic,
    /// The database failed.
    Storage,
    /// Something in this server failed, such as rendering what the job sends.
    Internal,
    /// The site has no base URL.
    MissingBaseUrl,
    /// A remote system failed in a way that may pass.
    Transient,
    /// A remote system refused for good.
    Rejected,
    /// The instance is not configured for this work.
    NotConfigured,
    /// The stored payload is not a value of its kind and version.
    UndecodablePayload,
    /// The job's expiry passed before it could run.
    Expired,
    /// The last attempt started and never reported how it ended.
    Exhausted,
}

impl FailureClass {
    /// A failure of this class, explained by `detail`.
    #[must_use]
    pub fn diagnosed(self, detail: impl fmt::Display) -> Failure {
        Failure {
            class: self,
            diagnostic: Some(JobDiagnostic::bounded(&detail.to_string())),
        }
    }
}

/// What an operator is told of a failure: free text that may quote a payload or
/// a remote reply, such as an SMTP reply naming its recipient. It is stored with
/// the job and never traced, logged or counted.
#[derive(Clone, PartialEq, Eq, macros::SqlxBridge)]
pub struct JobDiagnostic(String);

impl JobDiagnostic {
    /// `value`, cut to 1,024 characters with "…" in place of the rest.
    #[must_use]
    pub fn bounded(value: &str) -> Self {
        const LIMIT: usize = 1_024;
        if value.chars().count() <= LIMIT {
            return Self(value.to_owned());
        }
        let prefix: String = value.chars().take(LIMIT - 1).collect();
        Self(format!("{prefix}…"))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for JobDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("JobDiagnostic(redacted)")
    }
}

/// A failure's class and, where there is one, its diagnostic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub class: FailureClass,
    pub diagnostic: Option<JobDiagnostic>,
}

impl From<FailureClass> for Failure {
    fn from(class: FailureClass) -> Self {
        Self {
            class,
            diagnostic: None,
        }
    }
}

impl Failure {
    /// Whether another attempt would be pointless.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        match self.class {
            FailureClass::Deadline
            | FailureClass::Panic
            | FailureClass::Storage
            | FailureClass::Internal
            | FailureClass::MissingBaseUrl
            | FailureClass::Transient => false,
            FailureClass::Rejected
            | FailureClass::NotConfigured
            | FailureClass::UndecodablePayload
            | FailureClass::Expired
            | FailureClass::Exhausted => true,
        }
    }
}

/// A stored failure class, which a newer build may have added.
#[derive(macros::SqlxBridge)]
struct StoredFailureClass(String);

/// A job's stored JSON.
#[derive(Clone, macros::SqlxBridge)]
pub(crate) struct StoredJobPayload(String);

impl fmt::Debug for StoredJobPayload {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("StoredJobPayload(redacted)")
    }
}

/// What makes two jobs of one kind the same work.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, macros::SqlxBridge)]
pub(crate) struct StoredJobKey(String);

impl fmt::Debug for StoredJobKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("StoredJobKey(redacted)")
    }
}

/// A job value that has no JSON form. Serde's own error is dropped because it
/// may quote the value.
#[derive(Debug, Error)]
#[error("a job could not be encoded")]
pub struct UnencodableJob;

/// A job ready to be enqueued.
#[derive(Clone, Debug)]
pub struct NewJob {
    kind: JobKind,
    version: JobVersion,
    payload: StoredJobPayload,
    key: Option<StoredJobKey>,
    expires_at: Option<UtcInstant>,
}

impl NewJob {
    /// Encodes `job`, with no key and no expiry.
    ///
    /// # Errors
    ///
    /// Returns [`UnencodableJob`] when `job` has no JSON form.
    pub fn new<J: Job>(job: &J) -> Result<Self, UnencodableJob> {
        let payload = serde_json::to_string(job).map_err(|_| UnencodableJob)?;
        Ok(Self {
            kind: JobKind::of::<J>(),
            version: JobVersion::of::<J>(),
            payload: StoredJobPayload(payload),
            key: None,
            expires_at: None,
        })
    }

    /// Makes this job the same work as any other of its kind with `key`.
    #[must_use]
    pub fn keyed(mut self, key: impl fmt::Display) -> Self {
        self.key = Some(StoredJobKey(key.to_string()));
        self
    }

    /// Stops this job from running at or after `expires_at`.
    #[must_use]
    pub fn expiring_at(mut self, expires_at: UtcInstant) -> Self {
        self.expires_at = Some(expires_at);
        self
    }

    #[cfg(test)]
    pub(crate) fn key_and_expiry(&self) -> (Option<String>, Option<UtcInstant>) {
        let key = self.key.as_ref().map(|StoredJobKey(key)| key.clone());
        (key, self.expires_at)
    }
}

/// What a runner can take of one kind.
#[derive(Clone, Debug)]
pub struct Selection {
    pub kind: JobKind,
    /// The one payload version handled.
    pub version: JobVersion,
    /// How many attempts a job of this kind gets.
    pub attempt_budget: JobAttempts,
}

/// One claimed job, with the claim that fences it. It carries the whole row,
/// which nothing changes while the claim holds, so that a retry can store it
/// again.
#[derive(Clone, Debug)]
pub struct ClaimedJob {
    id: JobId,
    claims: JobClaims,
    kind: JobKind,
    version: JobVersion,
    payload: StoredJobPayload,
    key: Option<StoredJobKey>,
    attempt: JobAttempts,
    attempt_budget: JobAttempts,
    expires_at: Option<UtcInstant>,
    created_at: UtcInstant,
}

impl ClaimedJob {
    #[must_use]
    pub fn id(&self) -> JobId {
        self.id
    }

    #[must_use]
    pub fn kind(&self) -> &JobKind {
        &self.kind
    }

    /// Which attempt this is, from one.
    #[must_use]
    pub fn attempt(&self) -> JobAttempts {
        self.attempt
    }

    /// Reads the payload as a `J`.
    ///
    /// # Errors
    ///
    /// Returns a terminal failure when the payload is not a `J`, diagnosed by
    /// serde's error, which may quote the payload.
    pub fn decode<J: Job>(&self) -> Result<J, Failure> {
        serde_json::from_str(&self.payload.0)
            .map_err(|error| FailureClass::UndecodablePayload.diagnosed(error))
    }

    /// Whether another attempt at `next_attempt_at` is out of the question.
    fn is_spent_by(&self, next_attempt_at: UtcInstant) -> bool {
        self.attempt >= self.attempt_budget
            || self
                .expires_at
                .is_some_and(|expiry| expiry <= next_attempt_at)
    }
}

/// Where an unfinished job went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Requeued {
    /// It waits for another attempt.
    Pending,
    /// A newer job with its key is pending, and has taken on the later wait.
    Superseded,
    /// It cannot run again.
    DeadLettered,
}

/// Failure of a queue operation.
#[derive(Debug, Error)]
pub enum JobError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    /// The claim has been replaced or settled, and nothing was changed.
    #[error("the job's claim is no longer held")]
    ClaimLost,
}

/// Failure while atomically redriving an exact operator selection.
#[derive(Debug, Error)]
pub enum JobRedriveError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Rejected(#[from] JobRedriveRejected),
}

/// Exact-ID redrive rejected.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error(
    "one or more jobs are absent, expired, not dead-lettered, or have newer work under the same key"
)]
pub struct JobRedriveRejected;

/// Stable keyset position for newest-first dead-letter inspection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeadLetterCursor {
    pub terminal_at: UtcInstant,
    pub id: JobId,
}

/// What an operator sees of one dead job: neither its payload nor its key, but
/// its failure's diagnostic, which may quote either.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeadLetter {
    pub id: JobId,
    pub kind: JobKind,
    pub attempts: JobAttempts,
    pub terminal_at: UtcInstant,
    /// Absent when this build does not know the stored class.
    pub failure: Option<FailureClass>,
    pub diagnostic: Option<JobDiagnostic>,
}

/// A bounded dead-letter page and the cursor for its successor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeadLetterPage {
    pub jobs: Vec<DeadLetter>,
    pub next_cursor: Option<DeadLetterCursor>,
}

/// The durable queue as a producer sees it. A caller must roll back its
/// transaction on any error.
///
/// The queue is split by caller: producers enqueue here, the runner claims and
/// settles through [`RunnerQueue`], and operators and maintenance tend dead
/// letters through [`DeadLetterQueue`]. One store implements all three.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
#[async_trait]
pub trait JobQueue: Send + Sync {
    /// Makes `jobs` pending and due at `now`. A pending job with the same kind
    /// and key is replaced in place: it keeps its wait and gets a fresh payload,
    /// expiry and attempt count. Of two such jobs in one call the later wins.
    async fn enqueue_many(
        &self,
        transaction: &mut WriteTransaction,
        jobs: Vec<NewJob>,
        now: UtcInstant,
    ) -> Result<(), JobError>;
}

/// The durable queue as the runner sees it: claiming jobs and settling them. A
/// caller must roll back its transaction on any error.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
#[async_trait]
pub trait RunnerQueue: Send + Sync {
    /// Whether [`claim`](Self::claim) with the same arguments, and room for a
    /// job, has anything to do.
    async fn has_work(
        &self,
        selections: &[Selection],
        lease: Duration,
        now: UtcInstant,
    ) -> Result<bool, JobError>;

    /// Claims up to `free` jobs, due or with a claim older than `lease`, the
    /// longest due first whatever their kind. Jobs that have expired or used
    /// their attempts become dead letters. A lapsed job, of whatever payload
    /// version, is deleted when a newer one with its key is pending. A pending
    /// job waits, neither claimed nor buried, while one with its key is
    /// claimed. With no room, it does nothing.
    async fn claim(
        &self,
        transaction: &mut WriteTransaction,
        selections: &[Selection],
        free: usize,
        lease: Duration,
        now: UtcInstant,
    ) -> Result<Vec<ClaimedJob>, JobError>;

    /// Deletes a finished job.
    async fn complete(
        &self,
        transaction: &mut WriteTransaction,
        job: &ClaimedJob,
    ) -> Result<(), JobError>;

    /// Returns a failed job to wait until `next_attempt_at`. It becomes a dead
    /// letter, keeping `failure`, if its attempts are used up or it would have
    /// expired by then.
    async fn retry(
        &self,
        transaction: &mut WriteTransaction,
        job: &ClaimedJob,
        failure: Failure,
        next_attempt_at: UtcInstant,
        now: UtcInstant,
    ) -> Result<Requeued, JobError>;

    /// Gives up on a job. A keyed dead letter replaces the one before it for
    /// its kind and key.
    async fn dead_letter(
        &self,
        transaction: &mut WriteTransaction,
        job: &ClaimedJob,
        failure: Failure,
        now: UtcInstant,
    ) -> Result<(), JobError>;
}

/// The durable queue's dead letters, as operators and maintenance tend them. A
/// caller must roll back its transaction on any error.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
#[async_trait]
pub trait DeadLetterQueue: Send + Sync {
    /// Replaces exact dead letters by new jobs, pending and due at `now`, or none
    /// of them. Each must be a retained, unexpired dead letter whose key has no
    /// pending or claimed job.
    async fn redrive(
        &self,
        transaction: &mut WriteTransaction,
        ids: &[JobId],
        now: UtcInstant,
    ) -> Result<(), JobRedriveError>;

    /// Deletes the dead letters past retention and returns how many it deleted.
    /// One that another transaction holds is left for a later prune.
    async fn prune(
        &self,
        transaction: &mut WriteTransaction,
        now: UtcInstant,
    ) -> Result<u64, JobError>;

    /// Lists dead letters, newest first.
    async fn dead_letters(
        &self,
        kind: Option<JobKind>,
        cursor: Option<DeadLetterCursor>,
        page_size: PageSize,
    ) -> Result<DeadLetterPage, JobError>;
}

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

/// A condition on one `jobs` row of a selected kind. [`RunnerQueue::has_work`] and
/// [`RunnerQueue::claim`] are built from the same conditions, so they agree.
#[derive(Clone, Copy)]
enum Condition {
    /// It is lapsed, and expired or out of attempts.
    LapsedForGood,
    /// It is lapsed, and newer work replaces it. If its version is handled, it
    /// could run again.
    LapsedAndSuperseded,
    /// It is pending, expired or out of attempts, and no job with its key is
    /// claimed.
    PendingForGood,
    /// It is pending, may run now, and no job with its key is claimed.
    Due,
    /// It may be claimed.
    Claimable,
}

/// Whether a job of the same kind and key has a given status.
fn same_key(status: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM jobs other WHERE other.kind = jobs.kind \
         AND other.job_key = jobs.job_key AND other.status = '{status}')"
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

    /// It is expired or out of attempts.
    fn push_over(query: &mut QueryBuilder<DB>, selection: &Selection, time: ClaimTime) {
        query
            .push("(attempts >= ")
            .push_storage_bind(selection.attempt_budget)
            .push(" OR expires_at <= ")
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
            Condition::LapsedForGood => {
                Self::push_handled(query, selection, "claimed");
                Self::push_lapsed(query, time);
                query.push(" AND ");
                Self::push_over(query, selection, time);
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
            Condition::PendingForGood => {
                Self::push_handled(query, selection, "pending");
                Self::push_over(query, selection, time);
                query.push(" AND NOT ").push(same_key("claimed"));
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
        let mut query = QueryBuilder::new("WITH chosen AS (SELECT id FROM jobs WHERE ");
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
        let mut query = QueryBuilder::new("DELETE FROM jobs");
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
            "DELETE FROM jobs WHERE status = 'dead' AND EXISTS (SELECT 1 FROM jobs dying \
             WHERE dying.kind = jobs.kind AND dying.job_key = jobs.job_key AND dying.id IN (",
        );
        push_ids(&mut query, ids);
        query.push("))");
        query.build().execute(&mut *connection).await?;
        let mut query = QueryBuilder::<DB>::new(
            "UPDATE jobs SET status = 'dead', claimed_at = NULL WHERE id IN (",
        );
        push_ids(&mut query, ids);
        query.push(")");
        query.build().execute(&mut *connection).await?;
        Ok(())
    }

    /// Buries what `condition` chooses, as expired if its expiry has passed
    /// and as exhausted if not.
    async fn bury_chosen(
        connection: &mut DB::Connection,
        condition: Condition,
        selections: &[Selection],
        time: ClaimTime,
    ) -> Result<(), sqlx::Error> {
        let mut query = Self::choose(condition, selections, time, CLAIM_SWEEP);
        query
            .push("UPDATE jobs SET failure = CASE WHEN expires_at <= ")
            .push_storage_bind(time.now)
            .push(" THEN ")
            .push_storage_bind(Some(FailureClass::Expired))
            .push(" ELSE ")
            .push_storage_bind(Some(FailureClass::Exhausted))
            .push(" END, terminal_at = ")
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
        let mut query = QueryBuilder::new("UPDATE jobs SET failure = ");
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
        name = "storage.jobs.enqueue_many",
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
        // One statement may not touch a row twice, so the later of two jobs
        // with one key is kept. Keyed jobs go in (kind, key) order, so that two
        // batches sharing keys do not each wait for the other.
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
                "INSERT INTO jobs (kind, payload_version, payload, job_key, expires_at, \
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
    (JobId,): for<'r> FromRow<'r, DB::Row>,
    (Exists,): for<'r> FromRow<'r, DB::Row>,
{
    #[tracing::instrument(
        name = "storage.jobs.has_work",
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
        let mut query = QueryBuilder::<DB>::new("SELECT EXISTS (SELECT 1 FROM jobs WHERE FALSE");
        for condition in [
            Condition::LapsedForGood,
            Condition::LapsedAndSuperseded,
            Condition::PendingForGood,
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
        name = "storage.jobs.claim",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn claim(
        &self,
        transaction: &mut WriteTransaction,
        selections: &[Selection],
        free: usize,
        lease: Duration,
        now: UtcInstant,
    ) -> Result<Vec<ClaimedJob>, JobError> {
        if free == 0 {
            return Ok(Vec::new());
        }
        let connection = DB::write_connection(transaction)?;
        let time = ClaimTime::new(lease, now);
        // A lapsed job is settled before the pending job of its key is judged,
        // which then may be buried or claimed in its place.
        Self::bury_chosen(connection, Condition::LapsedForGood, selections, time).await?;
        let mut query = Self::choose(
            Condition::LapsedAndSuperseded,
            selections,
            time,
            CLAIM_SWEEP,
        );
        query.push("DELETE FROM jobs WHERE id IN (SELECT id FROM chosen)");
        query.build().execute(&mut *connection).await?;
        Self::bury_chosen(connection, Condition::PendingForGood, selections, time).await?;

        let limit = RowLimit::at_most(i64::try_from(free).unwrap_or(i64::MAX));
        let mut query = Self::choose(Condition::Claimable, selections, time, limit);
        query
            .push("UPDATE jobs SET status = 'claimed', claims = claims + 1, ")
            .push("attempts = attempts + 1, claimed_at = ")
            .push_storage_bind(time.now)
            .push(
                " WHERE id IN (SELECT id FROM chosen) RETURNING id, claims, kind, \
                 payload_version, payload, job_key, expires_at, created_at, ",
            )
            .push(ATTEMPTS);
        let rows: Vec<ClaimedRow> = query.build_query_as().fetch_all(&mut *connection).await?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let Some(selection) = selections.iter().find(|chosen| chosen.kind == row.kind)
                else {
                    unreachable!("a claim takes only the kinds it selects")
                };
                ClaimedJob {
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
                }
            })
            .collect())
    }

    #[tracing::instrument(
        name = "storage.jobs.complete",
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
        name = "storage.jobs.retry",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn retry(
        &self,
        transaction: &mut WriteTransaction,
        job: &ClaimedJob,
        failure: Failure,
        next_attempt_at: UtcInstant,
        now: UtcInstant,
    ) -> Result<Requeued, JobError> {
        let connection = DB::write_connection(transaction)?;
        if job.is_spent_by(next_attempt_at) {
            Self::bury_claimed(connection, job, failure, now).await?;
            return Ok(Requeued::DeadLettered);
        }
        // A claimed row cannot simply become pending: a pending job of its key,
        // perhaps not yet committed, would fail the update. Stored again under
        // its id, it waits for that job and gives way to it.
        Self::take_claimed(&mut *connection, job).await?;
        let mut query = QueryBuilder::<DB>::new(
            "INSERT INTO jobs (id, kind, payload_version, payload, job_key, attempts, claims, \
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
            "UPDATE jobs SET next_attempt_at = CASE WHEN next_attempt_at < ",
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

    #[tracing::instrument(
        name = "storage.jobs.dead_letter",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn dead_letter(
        &self,
        transaction: &mut WriteTransaction,
        job: &ClaimedJob,
        failure: Failure,
        now: UtcInstant,
    ) -> Result<(), JobError> {
        let connection = DB::write_connection(transaction)?;
        Self::bury_claimed(connection, job, failure, now).await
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
    (Exists,): for<'r> FromRow<'r, DB::Row>,
{
    #[tracing::instrument(
        name = "storage.jobs.redrive",
        skip_all,
        fields(db.system = DB::DB_SYSTEM, count = ids.len())
    )]
    async fn redrive(
        &self,
        transaction: &mut WriteTransaction,
        ids: &[JobId],
        now: UtcInstant,
    ) -> Result<(), JobRedriveError> {
        if ids.is_empty() {
            return Err(JobRedriveRejected.into());
        }
        let connection = DB::write_connection(transaction)?;
        // The pending places come first, taken as an enqueue takes them, so
        // that no dead letter is held while this waits for one.
        let mut query = QueryBuilder::<DB>::new(
            "INSERT INTO jobs (kind, payload_version, payload, job_key, expires_at, \
             next_attempt_at, created_at) SELECT kind, payload_version, payload, job_key, \
             expires_at, ",
        );
        query
            .push_storage_bind(now)
            .push(", ")
            .push_storage_bind(now)
            .push(" FROM jobs WHERE status = 'dead' AND id IN (");
        push_ids(&mut query, ids);
        query
            .push(") ORDER BY ")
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
            QueryBuilder::<DB>::new("WITH chosen AS (SELECT id FROM jobs WHERE id IN (");
        push_ids(&mut query, ids);
        query
            .push(") AND status = 'dead' AND terminal_at > ")
            .push_storage_bind(helpers::dead_letter_cutoff(now))
            .push(" AND (expires_at IS NULL OR expires_at > ")
            .push_storage_bind(now)
            .push(") AND NOT ")
            .push(same_key("claimed"))
            .push(DB::SKIP_LOCKED)
            .push(") DELETE FROM jobs WHERE id IN (SELECT id FROM chosen) RETURNING id");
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
        name = "storage.jobs.prune",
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
            "WITH chosen AS (SELECT id FROM jobs WHERE status = 'dead' AND terminal_at <= ",
        );
        query
            .push_storage_bind(helpers::dead_letter_cutoff(now))
            .push(DB::SKIP_LOCKED)
            .push(") DELETE FROM jobs WHERE id IN (SELECT id FROM chosen) RETURNING id");
        let pruned = query
            .build_query_scalar::<JobId>()
            .fetch_all(&mut *connection)
            .await?;
        Ok(pruned.len() as u64)
    }

    #[tracing::instrument(
        name = "storage.jobs.dead_letters",
        skip_all,
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn dead_letters(
        &self,
        kind: Option<JobKind>,
        cursor: Option<DeadLetterCursor>,
        page_size: PageSize,
    ) -> Result<DeadLetterPage, JobError> {
        let mut query =
            QueryBuilder::<DB>::new("SELECT id, kind, terminal_at, failure, diagnostic, ");
        query
            .push(ATTEMPTS)
            .push(" FROM jobs WHERE status = 'dead'");
        if let Some(kind) = kind {
            query.push(" AND kind = ").push_storage_bind(kind);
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
        let jobs = jobs.into_iter().map(DeadLetter::from).collect();
        Ok(DeadLetterPage { jobs, next_cursor })
    }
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

#[cfg(test)]
mod tests {
    use rstest::*;
    use rstest_reuse::*;
    use serde::Deserialize;
    use strum::VariantArray;

    use super::*;
    use crate::{
        WriteScopeError,
        test_support::{
            Backend, backends, backends_matrix,
            job_queue::{
                DIAGNOSTIC, Fixture, LEASE, Letter, Parcel, assert_lost, assert_refused, at,
                lapsed, letter, recipient,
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
                        .claim(transaction, &selection, 1, LEASE, at(0))
                        .await?;
                    let failure = Failure::from(FailureClass::Rejected);
                    runner
                        .dead_letter(transaction, &claimed[0], failure, at(0))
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
            Box::pin(async move { operator.redrive(transaction, &buried, at(1)).await })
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
                jobs.dead_letter(&stale, at(0)).await.unwrap();
                jobs.redrive(vec![stale.id()], at(1)).await.unwrap();
                at(1)
            }
        };
        let current = jobs.claim_letter(now).await;

        assert_lost(&jobs.complete(&stale).await);
        assert_lost(&jobs.retry(&stale, now, now).await);
        assert_lost(&jobs.dead_letter(&stale, now).await);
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
            "SELECT COUNT(*) FROM jobs WHERE failure IS NOT NULL OR diagnostic IS NOT NULL";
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
        assert_eq!(jobs.claim(both, 9, at(0)).await.len(), 4);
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
        let unclaimed = "SELECT COUNT(*) FROM jobs WHERE status = 'dead' \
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
    ) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(vec![letter("old").keyed(1)], at(0)).await;
        let old = jobs.claim_letter(at(0)).await;
        jobs.enqueue(vec![letter("new").keyed(1).expiring_at(at(2))], at(1))
            .await;

        // Expired, it waits as any pending job of a claimed key does.
        assert!(!jobs.has_letters(at(2)).await);
        assert!(jobs.claim_letters(at(2)).await.is_empty());
        assert!(jobs.dead().await.is_empty());
        if completes {
            jobs.complete(&old).await.unwrap();
        } else {
            // A retry gives way to the newer job, expired or not.
            let requeued = jobs.retry(&old, at(60), at(2)).await.unwrap();
            assert_eq!(requeued, Requeued::Superseded);
        }

        assert!(jobs.has_letters(at(2)).await);
        assert!(jobs.claim_letters(at(2)).await.is_empty());
        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 1);
        assert_ne!(dead[0].id, old.id());
        assert_eq!(dead[0].failure, Some(FailureClass::Expired));
        assert_eq!(jobs.stored().await, 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn claim_buries_expired_jobs_whether_pending_or_lapsed(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        jobs.enqueue(
            vec![
                letter("never claimed").expiring_at(at(1)),
                letter("claimed").expiring_at(at(2)),
            ],
            at(0),
        )
        .await;
        assert_eq!(recipient(&jobs.claim_letter(at(1)).await), "claimed");
        assert_eq!(jobs.dead().await.len(), 1);

        assert!(!jobs.has_letters(at(2)).await, "the claim still holds");
        assert!(jobs.has_letters(lapsed(1)).await);
        assert!(jobs.claim_letters(lapsed(1)).await.is_empty());
        assert!(!jobs.has_letters(lapsed(1)).await);
        let buried: Vec<_> = jobs
            .dead()
            .await
            .into_iter()
            .map(|job| (job.terminal_at, job.failure))
            .collect();
        assert_eq!(
            buried,
            [
                (lapsed(1), Some(FailureClass::Expired)),
                (at(1), Some(FailureClass::Expired))
            ]
        );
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
        let expiring = |to| letter(to).keyed(1).expiring_at(at(2));
        jobs.enqueue(vec![expiring("old")], at(0)).await;
        let old = jobs.claim_letter(at(0)).await;
        jobs.enqueue(vec![expiring("new")], at(1)).await;

        assert!(jobs.claim_letters(lapsed(0)).await.is_empty());
        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 1);
        assert_ne!(dead[0].id, old.id(), "the newer job is the one kept");
        assert_eq!(jobs.stored().await, 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn jobs_that_are_not_selected_are_not_touched(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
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
        let pending = "SELECT COUNT(*) FROM jobs WHERE status = 'pending' AND claims = 0";
        assert_eq!(jobs.env.base.pool().scalar_i64(pending).await.unwrap(), 2);

        // Nor when claimed and long lapsed.
        jobs.env
            .base
            .pool()
            .execute("UPDATE jobs SET status = 'claimed', claimed_at = next_attempt_at")
            .await
            .unwrap();
        assert!(!jobs.has_letters(lapsed(0)).await);
        assert!(jobs.claim_letters(lapsed(0)).await.is_empty());
        let claimed = "SELECT COUNT(*) FROM jobs WHERE status = 'claimed' AND claims = 0";
        assert_eq!(jobs.env.base.pool().scalar_i64(claimed).await.unwrap(), 2);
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
        assert_eq!(jobs.claim(selection, 1, at(0)).await.len(), 1);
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
        #[values("due", "expired", "lapsed")] state: &str,
    ) {
        let damage = match damage {
            "failure = 'from_the_future'" => {
                "UPDATE jobs SET failure = 'from_the_future' WHERE job_key = 'bad'"
            }
            "claims = -5" => "UPDATE jobs SET claims = -5 WHERE job_key = 'bad'",
            "attempts = -5" => "UPDATE jobs SET attempts = -5 WHERE job_key = 'bad'",
            _ => "UPDATE jobs SET attempts = 2147483647 WHERE job_key = 'bad'",
        };
        let jobs = Fixture::new(backend).await;
        let mut bad = letter("bad").keyed("bad");
        if state == "expired" {
            bad = bad.expiring_at(at(1));
        }
        jobs.enqueue(vec![bad], at(0)).await;
        if state == "lapsed" {
            jobs.claim_letter(at(0)).await;
        }
        jobs.env.base.pool().execute(damage).await.unwrap();
        let parcel = NewJob::new(&Parcel {}).unwrap();
        jobs.enqueue(vec![letter("good"), parcel], at(1)).await;

        let both = vec![job_selection::<Letter>(), job_selection::<Parcel>()];
        let claimed = jobs.claim(both, 9, lapsed(0)).await;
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
                "UPDATE jobs SET failure = 'from_the_future', attempts = -5 WHERE job_key = 'bad'",
            )
            .await
            .unwrap();
        let dead = jobs.dead().await;
        assert_eq!(dead.len(), 2);
        assert_eq!(dead[0].failure, None);
        assert_eq!(dead[0].attempts, JobAttempts::saturating(0));
        assert_eq!(dead[1].failure, Some(FailureClass::Transient));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn successive_claims_bury_more_rows_than_one_claim_may(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        let sweep = u64::try_from(CLAIM_SWEEP.value()).unwrap();
        let rows = sweep + sweep / 2;
        let expiring = (0..rows).map(|_| letter("a").expiring_at(at(1))).collect();
        jobs.enqueue(expiring, at(0)).await;

        let mut buried = Vec::new();
        while jobs.has_letters(at(1)).await {
            assert!(jobs.claim_letters(at(1)).await.is_empty());
            let dead = "SELECT COUNT(*) FROM jobs WHERE status = 'dead'";
            let dead = jobs.env.base.pool().scalar_i64(dead).await.unwrap();
            buried.push(u64::try_from(dead).unwrap());
        }
        assert_eq!(buried, [sweep, rows]);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn claims_take_the_longest_due_jobs_whatever_their_kind(#[case] backend: Backend) {
        let jobs = Fixture::new(backend).await;
        // A backlog of the kind named first does not starve the other.
        jobs.enqueue(vec![NewJob::new(&Parcel {}).unwrap()], at(0))
            .await;
        let backlog = (1..=3).map(|n| letter(&n.to_string())).collect();
        jobs.enqueue(backlog, at(1)).await;
        jobs.enqueue(vec![NewJob::new(&Parcel {}).unwrap()], at(2))
            .await;
        let both = || vec![job_selection::<Letter>(), job_selection::<Parcel>()];
        let kinds = |claimed: Vec<ClaimedJob>| -> Vec<String> {
            let mut kinds: Vec<_> = claimed.iter().map(|job| job.kind().to_string()).collect();
            kinds.sort();
            kinds
        };

        assert!(jobs.claim(both(), 0, at(2)).await.is_empty());
        assert_eq!(kinds(jobs.claim(both(), 1, at(2)).await), ["test.parcel"]);
        let next = kinds(jobs.claim(both(), 3, at(2)).await);
        assert_eq!(next, ["test.letter", "test.letter", "test.letter"]);
        assert_eq!(kinds(jobs.claim(both(), 3, at(2)).await), ["test.parcel"]);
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
        jobs.dead_letter(&brief, at(10)).await.unwrap();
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
        pool.execute("DROP TABLE jobs").await.unwrap();

        let selection = job_selection::<Letter>();
        let read = jobs
            .queue
            .has_work(std::slice::from_ref(&selection), LEASE, at(0))
            .await;
        assert!(matches!(read, Err(JobError::Db(_))));
        let read = jobs
            .queue
            .dead_letters(None, None, PageSize::default())
            .await;
        assert!(matches!(read, Err(JobError::Db(_))));
        assert_db(&jobs.run(jobs.enqueuing(vec![letter("b")], at(0))).await);
        assert_db(&jobs.run(jobs.claiming(vec![selection], 1, at(0))).await);
        assert_db(&jobs.complete(&job).await);
        assert_db(&jobs.retry(&job, at(1), at(0)).await);
        assert_db(&jobs.dead_letter(&job, at(0)).await);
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
    }
}
