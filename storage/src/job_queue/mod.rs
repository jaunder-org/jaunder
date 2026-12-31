//! The durable background job queue and the vocabulary its producers and runner
//! share.
//!
//! A job is a [`Job`] value stored as JSON under its kind and payload version. A
//! row is `pending`, `claimed` or `dead`, the status of a retriable job; a
//! finished job and a dead job are deleted. Every write joins the caller's
//! [`WriteTransaction`], and the caller passes the time.
//!
//! - **Fence.** A claim is the row id plus the row's claim count, which every
//!   claim raises and nothing lowers. Settling a job whose claim has been
//!   replaced returns [`JobError::ClaimLost`] and changes nothing.
//! - **Key.** A kind has at most one pending job and one retriable job per key,
//!   which partial unique indexes enforce, and runs at most one job per key at a
//!   time. Jobs without a key are independent.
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
//! **Dead and retriable.** A job with no future value is dead and is deleted:
//! one whose expiry has passed, or whose failure is unfulfillable. A job that
//! fails for good otherwise is kept as a retriable job, which this code calls a
//! [`DeadLetter`], until an operator redrives it, its expiry passes, or prune
//! deletes it. The rename is #2325; the decision is
//! `docs/adr/drafts/dead-and-retriable-jobs.md`.
//!
//! **Changing status.** A claim and a burial update the row in place. A burial
//! holds its row, deletes the key's retriable job, then makes the row dead; no
//! other burial of that key can be under way, and a death deletes only its own
//! row and takes no retriable job's place, so a burial meets no other one.
//! A retry deletes its row and inserts it again as pending, and a redrive inserts
//! a pending copy, each `ON CONFLICT`: meeting a pending job of its key, it waits
//! for that job's writer and then gives way instead of failing the caller's
//! transaction.
//!
//! **Waiting**, on `PostgreSQL`, cannot form a cycle among the queue's own
//! operations. A claim, a redrive's take of its retriable jobs and a prune pass
//! over held rows. An enqueue or a redrive waits only for pending places, which
//! both take in (kind, key) byte order. Settling waits for the claimed row
//! before anything else; a burial then waits only for its key's retriable job,
//! and a death for nothing more. A claim's burials wait for retriable jobs too,
//! so it deletes expired retriable jobs after all of them and its deletions of
//! superseded jobs, just before it claims, which waits for nothing. A
//! transaction that calls several operations must keep to the same order.
//!
//! A payload or key can name a person or carry a secret, and so can a failure's
//! diagnostic, which may quote either or a remote reply. Their types redact
//! `Debug`. A key is never traced. A payload and a diagnostic are logged only
//! when their job dies, with every secret its kind names in [`Job::SECRETS`]
//! blanked.
//!
//! # Where the job queue lives
//!
//! The decision is `docs/adr/0286-durable-job-queue-in-the-application-database.md`.
//!
//! In `storage`:
//!
//! - This module: the vocabulary and one trait per caller.
//! - `dead_job`: what a claim returns, with the jobs its sweeps killed.
//! - `payload`: reading a stored payload back, for claimed and dead jobs alike.
//! - `secrets`: [`no_secrets`], the secrets of a kind that holds none.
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

mod dead_job;
mod payload;
mod secrets;
mod store;

use std::{fmt, str::FromStr, time::Duration};

use async_trait::async_trait;
use common::{ids::JobId, pagination::PageSize, time::UtcInstant};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::to_string;
use thiserror::Error;

use crate::{WriteTransaction, feed_jobs::FeedDeadLetter};

pub use dead_job::{Claimed, DeadJob};
pub use secrets::no_secrets;
pub(crate) use store::{JobDialect, JobStore, insert_jobs};

/// Work that can be stored and run later.
///
/// When a job dies, its payload and diagnostic are logged with every secret
/// that [`SECRETS`](Self::SECRETS) names blanked, so each kind must say what
/// secrets it holds.
pub trait Job: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// The stored name of this kind of work. It must not be blank.
    const KIND: &'static str;
    /// The stored payload's shape. A change that old payloads do not decode
    /// under needs a new version.
    const VERSION: u16;

    /// Every secret a job of this kind holds, which is blanked before the job
    /// is logged. It has no default, so that each kind must say whether it
    /// holds any; a kind that holds none names [`no_secrets`].
    const SECRETS: fn(&Self) -> Vec<&str>;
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

/// Why an attempt, or a whole job, failed. The set is closed. The class decides
/// whether to retry, unless the failure is unfulfillable, and it is all that
/// metrics and an attempt's trace carry; the text of a failure belongs in its
/// [`JobDiagnostic`].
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
            diagnostic: Some(JobDiagnostic::bounded(&detail.to_string())),
            ..self.into()
        }
    }
}

/// What an operator is told of a failure: free text that may quote a payload or
/// a remote reply, such as an SMTP reply naming its recipient. It is stored with
/// the job and never counted. Only the log event of a dead job carries it, with
/// the job's [secrets](Job::SECRETS) blanked.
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
    /// Whether nothing could ever come of the job, so that it is deleted
    /// rather than kept for an operator to redrive.
    unfulfillable: bool,
}

impl From<FailureClass> for Failure {
    fn from(class: FailureClass) -> Self {
        Self {
            class,
            diagnostic: None,
            retry_after: None,
            unfulfillable: false,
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

    /// This failure, declared to leave its job with no future value: it is
    /// terminal whatever its class, and its job dies rather than waiting to
    /// be redriven.
    #[must_use]
    pub fn unfulfillable(self) -> Self {
        Self {
            unfulfillable: true,
            ..self
        }
    }

    /// Whether another attempt would be pointless.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        if self.unfulfillable {
            return true;
        }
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
        let payload = to_string(job).map_err(|_| UnencodableJob)?;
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
    /// How many jobs of this kind a claim may take: the kind's free slots.
    pub limit: usize,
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
        self.payload.decode()
    }

    /// Whether another attempt at `next_attempt_at` is out of the question.
    fn is_spent_by(&self, next_attempt_at: UtcInstant) -> bool {
        self.attempt >= self.attempt_budget || self.has_expired_by(next_attempt_at)
    }

    /// Whether the job's expiry has passed at `instant`.
    fn has_expired_by(&self, instant: UtcInstant) -> bool {
        self.expires_at.is_some_and(|expiry| expiry <= instant)
    }
}

/// Where an unfinished job went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Requeued {
    /// It waits for another attempt.
    Pending,
    /// A newer job with its key is pending, and has taken on the later wait.
    Superseded,
    /// It cannot run again, and is kept as retriable for an operator to
    /// redrive.
    DeadLettered,
    /// It had no future value and was deleted. The class is what killed it:
    /// [`FailureClass::Expired`] when its expiry had passed, otherwise the
    /// failure's own.
    Dead(FailureClass),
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

/// What an operator sees of one retriable job: neither its
/// payload nor its key, but its failure's diagnostic, which may quote either. A
/// dead job has no row, so it is never listed.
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
#[async_trait]
pub trait RunnerQueue: Send + Sync {
    /// Whether [`claim`](Self::claim) with the same arguments has anything to
    /// do. A caller passes only the kinds it has room for.
    async fn has_work(
        &self,
        selections: &[Selection],
        lease: Duration,
        now: UtcInstant,
    ) -> Result<bool, JobError>;

    /// Claims up to each selection's limit of its kind's jobs, due or with a
    /// claim older than `lease`, the longest due first within the kind, so that
    /// no kind's backlog takes another's room. Pending and lapsed jobs, and
    /// retriable jobs, whose expiry has passed are dead: they are deleted and
    /// returned in [`Claimed::dead`]. Pending and lapsed jobs that have used
    /// their attempts become retriable. A lapsed job, of whatever payload
    /// version, is deleted when a newer one with its key is pending. A pending
    /// job waits, neither claimed nor judged, while one with its key is
    /// claimed. A selection with a limit of 0 claims nothing; with no
    /// selections, it does nothing.
    async fn claim(
        &self,
        transaction: &mut WriteTransaction,
        selections: &[Selection],
        lease: Duration,
        now: UtcInstant,
    ) -> Result<Claimed, JobError>;

    /// Deletes a finished job.
    async fn complete(
        &self,
        transaction: &mut WriteTransaction,
        job: &ClaimedJob,
    ) -> Result<(), JobError>;

    /// Settles a failed job. It is dead, and deleted, if the failure is
    /// unfulfillable or its expiry has passed by `now`; the key's retriable job
    /// stays as it is. Otherwise it becomes retriable, keeping `failure`, if
    /// the failure is terminal, its attempts are used up, or it would have
    /// expired by `next_attempt_at`; a keyed retriable job replaces the one
    /// before it for its kind and key. Otherwise it waits until
    /// `next_attempt_at`.
    async fn fail(
        &self,
        transaction: &mut WriteTransaction,
        job: &ClaimedJob,
        failure: Failure,
        next_attempt_at: UtcInstant,
        now: UtcInstant,
    ) -> Result<Requeued, JobError>;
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
