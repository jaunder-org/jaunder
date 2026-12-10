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
//!
//! # Where the job queue lives
//!
//! The decision is `docs/adr/0286-durable-job-queue-in-the-application-database.md`.
//!
//! In `storage`:
//!
//! - This module: the vocabulary and one trait per caller.
//! - `store`: the SQL, which `postgres/job_queue.rs` and `sqlite/job_queue.rs`
//!   specialise through [`JobDialect`], and its tests on both backends.
//! - `postgres/job_queue.rs`: also the tests of the rules between two live
//!   `PostgreSQL` transactions.
//! - `migrations/*/0055_create_job_queue.sql`: the `job_queue` table.
//! - [`StorageFactory`](crate::StorageFactory): `job_queue`, `runner_queue` and
//!   `dead_letter_queue` mint each caller's handle.
//! - `test_support::job_queue`: the fixture that `storage` and `server` tests share.
//!
//! In `server`:
//!
//! - `job_queue`: the `Handler` a kind implements, and the `JobRunner` that claims
//!   and performs jobs.
//! - `commands::lifecycle`: composes the runner in `serve`.
//! - `commands::job_queue`: `jaunder job-queue dead-letters list|redrive`.
//! - `maintenance`: prunes dead letters past retention.

mod store;

use std::{fmt, str::FromStr, time::Duration};

use async_trait::async_trait;
use common::{ids::JobId, pagination::PageSize, time::UtcInstant};
use serde::{Serialize, de::DeserializeOwned};
use thiserror::Error;

use crate::{WriteTransaction, feed_jobs::FeedDeadLetter};

pub(crate) use store::{JobDialect, JobStore, insert_jobs};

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
            retry_after: None,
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
    /// How long the remote system asked to be left alone, which the next retry
    /// waits instead of the kind's backoff. A terminal failure ignores it.
    pub retry_after: Option<Duration>,
}

impl From<FailureClass> for Failure {
    fn from(class: FailureClass) -> Self {
        Self {
            class,
            diagnostic: None,
            retry_after: None,
        }
    }
}

impl Failure {
    /// This failure, retried after `delay` rather than the kind's backoff.
    #[must_use]
    pub fn after(self, delay: Duration) -> Self {
        Self {
            retry_after: Some(delay),
            ..self
        }
    }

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
pub struct DeadLetterPage<T = DeadLetter> {
    pub jobs: Vec<T>,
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
    /// pending or claimed job, and, when `kinds` is given, of one of `kinds`.
    async fn redrive<'kinds>(
        &self,
        transaction: &mut WriteTransaction,
        ids: &[JobId],
        kinds: Option<&'kinds [JobKind]>,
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

    /// Lists the dead letters of feed regeneration and publication, newest
    /// first, each with the feed path it is keyed by. A feed path is public,
    /// unlike the key of any other kind, so only these kinds' keys are shown.
    async fn feed_dead_letters(
        &self,
        cursor: Option<DeadLetterCursor>,
        page_size: PageSize,
    ) -> Result<DeadLetterPage<FeedDeadLetter>, JobError>;

    /// How many jobs of `kinds` a claim could take at `now`: the pending jobs
    /// that are due and whose key has no claim younger than `lease`, and the
    /// claims older than `lease` that no pending job of their key replaces.
    async fn due_count(
        &self,
        kinds: &[JobKind],
        lease: Duration,
        now: UtcInstant,
    ) -> Result<u64, JobError>;
}
