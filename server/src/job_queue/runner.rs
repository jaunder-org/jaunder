//! Claims jobs and carries them through their handlers. Only the runner holds
//! handlers.
//!
//! One scheduled worker polls for work. Each claimed job then runs in a task of
//! its own, so a slow job delays neither the poll nor another job. A handler that
//! panics or overruns fails its attempt and nothing else.

use std::{collections::HashMap, panic::AssertUnwindSafe, sync::Arc, time::Duration};

use common::{mutation::MutationOutcome, time::UtcInstant};
use futures_util::FutureExt;
use host::error::{self, ErrorClass, ErrorKind, SwallowedSource};
use storage::{
    WriteScope, WriteScopeError,
    job_queue::{
        ClaimedJob, Failure, FailureClass, JobError, JobKind, JobVersion, Requeued, RunnerQueue,
        Selection,
    },
};
use tokio::time::{self, Instant};
use tokio_util::task::TaskTracker;

use super::handler::{Backoffs, ErasedHandler, Handler};
use crate::scheduled_worker::{self, ScheduledWorkerGuard};

/// How often a server that is not capturing its output looks for work.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// How long a claim holds. A job still claimed after this is taken to have been
/// abandoned.
pub(crate) const LEASE: Duration = Duration::from_mins(5);

/// How long one `perform` may take. It is shorter than the lease, so that a job is
/// not claimed again while it is still being performed.
const DEADLINE: Duration = Duration::from_mins(2);

/// How many jobs may run at once.
const CONCURRENCY: usize = 4;

/// The handler of one kind.
pub struct Registration {
    name: JobKind,
    kind: Kind,
}

impl Registration {
    #[must_use]
    pub fn new<H: Handler>(handler: Arc<H>) -> Self {
        Self {
            name: JobKind::of::<H::Job>(),
            kind: Kind {
                version: JobVersion::of::<H::Job>(),
                schedule: H::SCHEDULE,
                handler,
            },
        }
    }
}

struct Kind {
    version: JobVersion,
    schedule: Backoffs,
    handler: Arc<dyn ErasedHandler>,
}

/// Claims jobs of the registered kinds and runs them.
pub struct JobRunner {
    queue: Arc<dyn RunnerQueue>,
    write_scope: WriteScope,
    clock: fn() -> UtcInstant,
    kinds: HashMap<JobKind, Kind>,
    /// [`DEADLINE`], unless a test needs another.
    deadline: Duration,
    /// The jobs in flight.
    in_flight: TaskTracker,
}

impl JobRunner {
    /// A runner of the registered kinds.
    ///
    /// # Errors
    ///
    /// Returns an error if a kind has two handlers.
    pub fn new(
        queue: Arc<dyn RunnerQueue>,
        write_scope: WriteScope,
        clock: fn() -> UtcInstant,
        registrations: Vec<Registration>,
    ) -> anyhow::Result<Self> {
        let mut kinds = HashMap::new();
        for Registration { name, kind } in registrations {
            anyhow::ensure!(
                !kinds.contains_key(&name),
                "job kind {name} already has a handler"
            );
            kinds.insert(name, kind);
        }
        Ok(Self {
            queue,
            write_scope,
            clock,
            kinds,
            deadline: DEADLINE,
            in_flight: TaskTracker::new(),
        })
    }

    /// Starts polling for work at the cadence selected by the composition root.
    /// The first poll comes one interval after start.
    ///
    /// # Errors
    ///
    /// Returns an error if the interval is zero.
    pub fn start(self, interval: Duration) -> anyhow::Result<JobRunnerGuard> {
        anyhow::ensure!(!interval.is_zero(), "job runner interval must be non-zero");
        let runner = Arc::new(self);
        let polling = Arc::clone(&runner);
        let poll = ScheduledWorkerGuard::spawn(
            "server.job_queue.run",
            scheduled_worker::every(Instant::now() + interval, interval),
            move || {
                let runner = Arc::clone(&polling);
                async move { runner.tick().await }
            },
        );
        Ok(JobRunnerGuard { poll, runner })
    }

    /// Claims what is due and starts it.
    async fn tick(self: &Arc<Self>) {
        let Ok(claimed) = self.claim().await else {
            report(
                ErrorKind::Storage,
                ErrorClass::Transient,
                "server.job_queue.claim",
            );
            return;
        };
        for job in claimed {
            let runner = Arc::clone(self);
            self.in_flight.spawn(async move { runner.run(job).await });
        }
    }

    /// Waits until no job is in flight.
    async fn drain(&self) {
        self.in_flight.close();
        self.in_flight.wait().await;
    }

    /// Claims what is due, up to what is left of the concurrency.
    ///
    /// A claim whose commit was not acknowledged is left to its lease, because
    /// its jobs may not be held.
    async fn claim(&self) -> Result<Vec<ClaimedJob>, WriteScopeError<JobError>> {
        let free = CONCURRENCY.saturating_sub(self.in_flight.len());
        if free == 0 {
            return Ok(Vec::new());
        }
        let now = (self.clock)();
        let selections: Vec<Selection> = self
            .kinds
            .iter()
            .map(|(kind, registered)| Selection {
                kind: kind.clone(),
                version: registered.version,
                attempt_budget: registered.schedule.attempt_budget(),
            })
            .collect();
        // Reading first keeps an idle runner off SQLite's one writer lock.
        if !self
            .queue
            .has_work(&selections, LEASE, now)
            .await
            .map_err(WriteScopeError::Operation)?
        {
            return Ok(Vec::new());
        }
        let queue = Arc::clone(&self.queue);
        let claimed = self
            .write_scope
            .run(move |transaction| {
                Box::pin(async move {
                    queue
                        .claim(transaction, &selections, free, LEASE, now)
                        .await
                })
            })
            .await?;
        Ok(match claimed {
            MutationOutcome::Confirmed(claimed) => claimed,
            MutationOutcome::CommitIndeterminate(_) => Vec::new(),
        })
    }

    /// Performs `job` within the deadline, and turns a panic into a failure.
    async fn perform(&self, kind: &Kind, job: &ClaimedJob) -> Result<(), Failure> {
        let performing = time::timeout(self.deadline, kind.handler.perform(job));
        match AssertUnwindSafe(performing).catch_unwind().await {
            Ok(Ok(performed)) => performed,
            Ok(Err(_elapsed)) => Err(FailureClass::Deadline.into()),
            Err(_panic) => {
                report(
                    ErrorKind::Internal,
                    ErrorClass::Bug,
                    "server.job_queue.perform",
                );
                Err(FailureClass::Panic.into())
            }
        }
    }

    /// Runs one claimed job to the end of its attempt.
    async fn run(&self, job: ClaimedJob) {
        let Some(kind) = self.kinds.get(job.kind()) else {
            unreachable!("only registered kinds are claimed")
        };
        let job = Arc::new(job);
        let failure = match self.perform(kind, &job).await {
            Ok(()) => match self.complete(&job).await {
                Ok(MutationOutcome::Confirmed(())) => {
                    return signal_ended(&job, "completed", None);
                }
                // Left to its lease, if it was not completed.
                Ok(MutationOutcome::CommitIndeterminate(())) => {
                    return signal_ended(&job, "indeterminate", None);
                }
                // A newer claim owns it.
                Err(JobError::ClaimLost) => {
                    return signal_ended(&job, "claim_lost", None);
                }
                Err(JobError::Db(error)) => {
                    report(
                        ErrorKind::Storage,
                        ErrorClass::Transient,
                        "server.job_queue.complete",
                    );
                    FailureClass::Storage.diagnosed(error)
                }
            },
            Err(failure) => failure,
        };
        self.give_back(kind.schedule, job, failure).await;
    }

    /// Deletes the finished job.
    async fn complete(&self, job: &Arc<ClaimedJob>) -> Result<MutationOutcome<()>, JobError> {
        let queue = Arc::clone(&self.queue);
        let job = Arc::clone(job);
        self.write_scope
            .run(move |transaction| {
                Box::pin(async move { queue.complete(transaction, &job).await })
            })
            .await
            .map_err(|error| match error {
                WriteScopeError::Operation(error) => error,
                WriteScopeError::Begin(error) => error.into(),
            })
    }

    /// Returns a failed job to the queue, after the wait its failure asked for or
    /// else its kind's backoff, or dead-letters it.
    async fn give_back(&self, schedule: Backoffs, job: Arc<ClaimedJob>, failure: Failure) {
        let now = (self.clock)();
        let class = failure.class;
        let wait = failure
            .retry_after
            .unwrap_or_else(|| schedule.after(job.attempt()));
        let next_attempt_at = now.saturating_add(wait);
        let queue = Arc::clone(&self.queue);
        let returning = Arc::clone(&job);
        let result = self
            .write_scope
            .run(move |transaction| {
                let job = returning;
                Box::pin(async move {
                    if failure.is_terminal() {
                        queue
                            .dead_letter(transaction, &job, failure, now)
                            .await
                            .map(|()| Requeued::DeadLettered)
                    } else {
                        queue
                            .retry(transaction, &job, failure, next_attempt_at, now)
                            .await
                    }
                })
            })
            .await;
        let outcome = match result {
            Ok(MutationOutcome::Confirmed(Requeued::Pending)) => "retried",
            Ok(MutationOutcome::Confirmed(Requeued::Superseded)) => "superseded",
            Ok(MutationOutcome::Confirmed(Requeued::DeadLettered)) => "dead_lettered",
            Ok(MutationOutcome::CommitIndeterminate(_)) => "indeterminate",
            Err(WriteScopeError::Operation(JobError::ClaimLost)) => "claim_lost",
            // The claim lapses and the job runs again.
            Err(_) => {
                report(
                    ErrorKind::Storage,
                    ErrorClass::Transient,
                    "server.job_queue.give_back",
                );
                return;
            }
        };
        signal_ended(&job, outcome, Some(class));
    }
}

/// Signals how an attempt ended. The fields are closed sets, so none of them can
/// carry a payload, a key or a diagnostic.
fn signal_ended(job: &ClaimedJob, outcome: &'static str, failure: Option<FailureClass>) {
    let (kind, attempt) = (job.kind(), job.attempt().value());
    let failure = failure.as_ref().map(AsRef::<str>::as_ref);
    tracing::info!(
        message = "job.attempt.ended",
        %kind,
        attempt,
        outcome,
        failure,
    );
}

/// Owns a running [`JobRunner`]. Dropping it stops the claims without waiting.
pub struct JobRunnerGuard {
    poll: ScheduledWorkerGuard,
    runner: Arc<JobRunner>,
}

impl JobRunnerGuard {
    /// Admits no further poll.
    pub fn stop(&self) {
        self.poll.stop();
    }

    /// Stops the runner and waits for its jobs in flight.
    pub async fn shutdown(self) {
        // First, because a poll already admitted may still start jobs.
        self.poll.shutdown().await;
        self.runner.drain().await;
    }
}

/// Reports a failure that a job's retry or lease recovers from. The text of a
/// database error or a panic may quote a row, so it is not exported.
fn report(kind: ErrorKind, class: ErrorClass, context: &'static str) {
    error::report_swallowed(kind, class, context, SwallowedSource::Redacted);
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard};

    use async_trait::async_trait;
    use rstest::*;
    use rstest_reuse::*;
    use serde::{Deserialize, Serialize};
    use storage::{
        job_queue::{Job, JobAttempts, JobDiagnostic, MockRunnerQueue, NewJob},
        test_support::{
            Backend, backends, job_queue::Fixture, job_selection, mock_write_scope,
            write_scope_with_commit_acknowledgement_loss,
        },
    };
    use tokio::sync::Semaphore;
    use tracing::subscriber::DefaultGuard;

    use super::*;
    use crate::test_support::{trace_capture_at, trace_text};

    const NOW: &str = "2026-11-30T12:00:00Z";
    /// A greeting's schedule.
    const BACKOFFS: Backoffs = Backoffs {
        first: Duration::from_secs(30),
        rest: &[Duration::from_mins(2), Duration::from_mins(10)],
    };
    const FIRST: Duration = BACKOFFS.first;

    fn now() -> UtcInstant {
        NOW.parse().expect("fixed instant")
    }

    fn before(wait: Duration) -> UtcInstant {
        now().checked_sub(wait).expect("instant in range")
    }

    fn after(wait: Duration) -> UtcInstant {
        now().checked_add(wait).expect("instant in range")
    }

    #[derive(Serialize, Deserialize)]
    struct Greeting {
        name: String,
    }

    impl Job for Greeting {
        const KIND: &'static str = "test.greeting";
        const VERSION: u16 = 2;
    }

    /// The same kind as [`Greeting`], as another build would store it.
    #[derive(Serialize, Deserialize)]
    struct FutureGreeting {}

    impl Job for FutureGreeting {
        const KIND: &'static str = Greeting::KIND;
        const VERSION: u16 = 3;
    }

    /// A payload that is stored as a [`Greeting`] but is not one.
    #[derive(Serialize, Deserialize)]
    struct MalformedGreeting {}

    impl Job for MalformedGreeting {
        const KIND: &'static str = Greeting::KIND;
        const VERSION: u16 = Greeting::VERSION;
    }

    /// A kind that no runner here handles.
    #[derive(Serialize, Deserialize)]
    struct Stranger {}

    impl Job for Stranger {
        const KIND: &'static str = "test.stranger";
        const VERSION: u16 = 1;
    }

    /// A kind with a schedule unlike a greeting's: a long first wait, and only
    /// two attempts.
    #[derive(Serialize, Deserialize)]
    struct Parcel {}

    impl Job for Parcel {
        const KIND: &'static str = "test.parcel";
        const VERSION: u16 = 1;
    }

    /// Fails every parcel in a way that may pass.
    struct Porter;

    #[async_trait]
    impl Handler for Porter {
        type Job = Parcel;
        const SCHEDULE: Backoffs = Backoffs {
            first: Duration::from_hours(1),
            rest: &[],
        };

        async fn perform(&self, _job: &Parcel, _attempt: JobAttempts) -> Result<(), Failure> {
            Err(FailureClass::Transient.into())
        }
    }

    fn parcel() -> NewJob {
        NewJob::new(&Parcel {}).expect("encode")
    }

    type Events = Arc<Mutex<Vec<String>>>;

    /// The signal that an attempt at a greeting ended, as [`Harness::signals`]
    /// spells it.
    fn ended(attempt: u32, outcome: &str, failure: Option<&str>) -> String {
        let signal = format!("test.greeting {attempt} {outcome}");
        match failure {
            Some(failure) => format!("{signal} {failure}"),
            None => signal,
        }
    }

    /// How a [`Greeter`]'s perform ends.
    #[derive(Clone)]
    enum Step {
        Ends(Result<(), Failure>),
        Panics,
    }

    fn failing(failure: impl Into<Failure>) -> Step {
        Step::Ends(Err(failure.into()))
    }

    /// Notes what it performed, then ends as told.
    struct Greeter {
        step: Step,
        events: Events,
        /// Gains a permit when a job starts to be performed.
        started: Semaphore,
        /// Gives up a permit to let a job be performed.
        gate: Semaphore,
    }

    impl Greeter {
        fn new(step: Step) -> Arc<Self> {
            Arc::new(Self {
                step,
                events: Events::default(),
                started: Semaphore::new(0),
                gate: Semaphore::new(OPEN),
            })
        }
    }

    #[async_trait]
    impl Handler for Greeter {
        type Job = Greeting;
        const SCHEDULE: Backoffs = BACKOFFS;

        async fn perform(&self, job: &Greeting, attempt: JobAttempts) -> Result<(), Failure> {
            self.started.add_permits(1);
            self.gate.acquire().await.expect("gate").forget();
            match &self.step {
                Step::Ends(end) => end.clone()?,
                Step::Panics => panic!("secret panic text"),
            }
            let performed = format!("performed {} {attempt}", job.name);
            self.events.lock().expect("events").push(performed);
            Ok(())
        }
    }

    const OPEN: usize = 100;

    /// What a greeting's whole attempt notes.
    const PERFORMED: &str = "performed Ada 1";

    /// Its payload names Ada.
    fn greeting() -> NewJob {
        let job = Greeting {
            name: "Ada".to_owned(),
        };
        NewJob::new(&job).expect("encode")
    }

    fn keyed_greeting() -> NewJob {
        greeting().keyed("distinctive-key")
    }

    /// A runner of greetings over `jobs`.
    fn greets(jobs: &Fixture, greeter: &Arc<Greeter>) -> JobRunner {
        let (queue, scope) = (Arc::clone(&jobs.queue), jobs.env.write_scope());
        let greets = vec![Registration::new(Arc::clone(greeter))];
        JobRunner::new(queue, scope, now, greets).expect("runner")
    }

    /// A runner of greetings over a queue, which notes what its greeter did and
    /// traces, on this thread, what the runner did.
    struct Harness {
        jobs: Fixture,
        greeter: Arc<Greeter>,
        runner: Arc<JobRunner>,
        trace: Arc<Mutex<Vec<u8>>>,
        _traced: DefaultGuard,
    }

    impl Harness {
        async fn new(backend: Backend) -> Self {
            Self::scripted(backend, Step::Ends(Ok(()))).await
        }

        async fn scripted(backend: Backend, step: Step) -> Self {
            let jobs = Fixture::new(backend).await;
            let (traced, trace) = trace_capture_at(tracing::Level::TRACE);
            let greeter = Greeter::new(step);
            let runner = Arc::new(greets(&jobs, &greeter));
            Self {
                jobs,
                greeter,
                runner,
                trace,
                _traced: traced,
            }
        }

        fn runner_mut(&mut self) -> &mut JobRunner {
            Arc::get_mut(&mut self.runner).expect("unshared runner")
        }

        /// Gives the runner a write scope whose commits are never acknowledged.
        fn lose_acknowledgements(&mut self) {
            let scope = write_scope_with_commit_acknowledgement_loss(&self.jobs.env.write_scope());
            self.runner_mut().write_scope = scope;
        }

        /// Keeps jobs from being performed until [`open`](Self::open).
        fn close(&self) {
            assert_eq!(self.greeter.gate.forget_permits(OPEN), OPEN);
        }

        /// Lets `jobs` jobs be performed.
        fn open(&self, jobs: usize) {
            self.greeter.gate.add_permits(jobs);
        }

        /// Waits until `jobs` more jobs have started to be performed.
        async fn started(&self, jobs: usize) {
            let jobs = u32::try_from(jobs).expect("few jobs");
            let started = self.greeter.started.acquire_many(jobs).await;
            started.expect("started").forget();
        }

        /// Claims what is due and runs it to its end.
        async fn work(&self) {
            self.runner.tick().await;
            self.runner.drain().await;
        }

        async fn enqueue(&self, job: NewJob) {
            self.enqueue_at(job, now()).await;
        }

        async fn enqueue_at(&self, job: NewJob, instant: UtcInstant) {
            self.jobs.enqueue(vec![job], instant).await;
        }

        /// Claims the one due greeting at `instant`, as a runner of that time would.
        async fn claim_at(&self, instant: UtcInstant) {
            self.claim_kind_at::<Greeter>(instant).await;
        }

        /// Claims the one due job of `H`'s kind at `instant`, as a runner of that
        /// time would.
        async fn claim_kind_at<H: Handler>(&self, instant: UtcInstant) {
            let selection = Selection {
                attempt_budget: H::SCHEDULE.attempt_budget(),
                ..job_selection::<H::Job>()
            };
            let claimed = self.jobs.claim(vec![selection], 1, instant).await;
            assert_eq!(claimed.len(), 1);
        }

        /// Runs parcels beside the greetings.
        fn also_carry_parcels(&mut self) {
            let (queue, scope) = (Arc::clone(&self.jobs.queue), self.jobs.env.write_scope());
            let kinds = vec![
                Registration::new(Arc::clone(&self.greeter)),
                Registration::new(Arc::new(Porter)),
            ];
            *self.runner_mut() = JobRunner::new(queue, scope, now, kinds).expect("runner");
        }

        async fn enqueue_greeting(&self) {
            self.enqueue(greeting()).await;
        }

        async fn claim_one(&self) -> ClaimedJob {
            let mut jobs = self.runner.claim().await.expect("claim");
            assert_eq!(jobs.len(), 1);
            jobs.remove(0)
        }

        async fn run_one(&self) {
            self.runner.run(self.claim_one().await).await;
        }

        /// Whether a job of type `J` would be claimed at `instant`.
        async fn is_due<J: Job>(&self, instant: UtcInstant) -> bool {
            let selection = job_selection::<J>();
            self.jobs
                .queue
                .has_work(&[selection], Duration::from_hours(1), instant)
                .await
                .expect("has work")
        }

        async fn count(&self, query: &'static str) -> i64 {
            let pool = self.jobs.env.base.pool();
            pool.scalar_i64(query).await.expect("count jobs")
        }

        fn events(&self) -> MutexGuard<'_, Vec<String>> {
            self.greeter.events.lock().expect("events")
        }

        fn trace(&self) -> String {
            trace_text(&self.trace)
        }

        /// Each attempt that the runner signalled had ended, as
        /// `kind attempt outcome [failure]`.
        fn signals(&self) -> Vec<String> {
            let trace = self.trace();
            let events = trace.lines().map(|line| {
                let event: serde_json::Value = serde_json::from_str(line).expect("JSON event");
                event["fields"].clone()
            });
            events
                .filter(|fields| fields["message"] == "job.attempt.ended")
                .map(|fields| {
                    let field = |name: &str| fields[name].to_string().replace('"', "");
                    let signal = ["kind", "attempt", "outcome"].map(field).join(" ");
                    match fields["failure"].as_str() {
                        Some(failure) => format!("{signal} {failure}"),
                        None => signal,
                    }
                })
                .collect()
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_job_runs_end_to_end(#[case] backend: Backend) {
        let harness = Harness::new(backend).await;
        harness.enqueue_greeting().await;
        harness.run_one().await;

        assert_eq!(*harness.events(), [PERFORMED]);
        assert_eq!(harness.signals(), [ended(1, "completed", None)]);
        assert_eq!(harness.jobs.stored().await, 0);
        assert!(harness.runner.claim().await.expect("claim").is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_failure_retries_after_the_backoff(#[case] backend: Backend) {
        let harness = Harness::scripted(backend, failing(FailureClass::Transient)).await;
        harness.enqueue_greeting().await;
        harness.run_one().await;
        assert!(harness.events().is_empty());
        assert_eq!(harness.signals(), [ended(1, "retried", Some("transient"))]);

        assert!(!harness.is_due::<Greeting>(now()).await);
        assert!(harness.is_due::<Greeting>(after(FIRST)).await);
        assert!(harness.jobs.dead().await.is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_later_attempt_waits_its_own_backoff(#[case] backend: Backend) {
        let harness = Harness::scripted(backend, failing(FailureClass::Transient)).await;
        let earlier = before(LEASE * 2);
        harness.enqueue_at(greeting(), earlier).await;
        harness.claim_at(earlier).await;
        harness.work().await;

        let wait = BACKOFFS.after(JobAttempts::saturating(2));
        assert!(wait > FIRST);
        let just_before = wait
            .checked_sub(Duration::from_secs(1))
            .expect("a longer wait");
        assert!(!harness.is_due::<Greeting>(after(just_before)).await);
        assert!(harness.is_due::<Greeting>(after(wait)).await);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn each_kind_waits_its_own_backoff(#[case] backend: Backend) {
        let mut harness = Harness::new(backend).await;
        harness.also_carry_parcels();
        harness.enqueue(parcel()).await;
        harness.work().await;

        let first = Porter::SCHEDULE.first;
        assert!(first > FIRST);
        assert!(!harness.is_due::<Parcel>(after(FIRST)).await);
        assert!(harness.is_due::<Parcel>(after(first)).await);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn each_kind_gets_its_own_number_of_attempts(#[case] backend: Backend) {
        let mut harness = Harness::scripted(backend, failing(FailureClass::Transient)).await;
        harness.also_carry_parcels();
        let earlier = before(LEASE * 2);
        harness.enqueue_at(greeting(), earlier).await;
        harness.enqueue_at(parcel(), earlier).await;
        harness.claim_at(earlier).await;
        harness.claim_kind_at::<Porter>(earlier).await;
        // Both first claims have lapsed, so each job is now on its second attempt.
        harness.work().await;

        let mut signals = harness.signals();
        signals.sort();
        let parcel_spent = "test.parcel 2 dead_lettered transient".to_owned();
        assert_eq!(
            signals,
            [ended(2, "retried", Some("transient")), parcel_spent]
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_failure_that_asks_for_a_wait_is_retried_after_it(#[case] backend: Backend) {
        const ASKED: Duration = Duration::from_secs(5);
        let failure = Failure::from(FailureClass::Transient).after(ASKED);
        let harness = Harness::scripted(backend, failing(failure)).await;
        harness.enqueue_greeting().await;
        harness.run_one().await;

        assert!(ASKED < FIRST);
        let just_before = ASKED
            .checked_sub(Duration::from_secs(1))
            .expect("a wait of seconds");
        assert!(!harness.is_due::<Greeting>(after(just_before)).await);
        assert!(harness.is_due::<Greeting>(after(ASKED)).await);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_terminal_failure_is_dead_lettered_at_once_with_an_untraced_diagnostic(
        #[case] backend: Backend,
    ) {
        const REPLY: &str = "550 no mailbox for distinctive@example.com";
        let failure = FailureClass::Rejected.diagnosed(REPLY);
        let harness = Harness::scripted(backend, failing(failure)).await;
        harness.enqueue_greeting().await;
        harness.run_one().await;

        let signal = ended(1, "dead_lettered", Some("rejected"));
        assert_eq!(harness.signals(), [signal]);
        let trace = harness.trace();
        assert!(!trace.contains("distinctive"), "{trace}");
        let dead = harness.jobs.dead().await;
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].failure, Some(FailureClass::Rejected));
        let diagnostic = dead[0].diagnostic.as_ref().map(JobDiagnostic::as_str);
        assert_eq!(diagnostic, Some(REPLY));
        assert_eq!(dead[0].terminal_at, now());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn an_undecodable_payload_is_dead_lettered_without_running(#[case] backend: Backend) {
        let harness = Harness::new(backend).await;
        harness
            .enqueue(NewJob::new(&MalformedGreeting {}).expect("encode"))
            .await;
        harness.run_one().await;

        assert!(harness.events().is_empty());
        let signal = ended(1, "dead_lettered", Some("undecodable_payload"));
        assert_eq!(harness.signals(), [signal]);
        let dead = harness.jobs.dead().await;
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].failure, Some(FailureClass::UndecodablePayload));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn an_unregistered_kind_or_version_is_left_alone(#[case] backend: Backend) {
        let harness = Harness::new(backend).await;
        for job in [
            NewJob::new(&Stranger {}).expect("encode"),
            NewJob::new(&FutureGreeting {}).expect("encode"),
        ] {
            harness.enqueue(job).await;
        }

        assert!(harness.runner.claim().await.expect("claim").is_empty());
        assert!(harness.is_due::<Stranger>(now()).await);
        assert!(harness.is_due::<FutureGreeting>(now()).await);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_lost_claim_settles_nothing(
        #[case] backend: Backend,
        #[values(true, false)] fails: bool,
    ) {
        let step = if fails {
            failing(FailureClass::Transient)
        } else {
            Step::Ends(Ok(()))
        };
        let harness = Harness::scripted(backend, step).await;
        harness.enqueue(keyed_greeting()).await;
        let job = harness.claim_one().await;
        let pool = harness.jobs.env.base.pool();
        pool.execute("UPDATE job_queue SET claims = claims + 1")
            .await
            .expect("replace the claim");
        harness.runner.run(job).await;

        let noted: &[&str] = if fails { &[] } else { &[PERFORMED] };
        assert_eq!(*harness.events(), noted);
        let signal = ended(1, "claim_lost", fails.then_some("transient"));
        assert_eq!(harness.signals(), [signal]);
        let unsettled = "SELECT COUNT(*) FROM job_queue WHERE status = 'claimed' AND attempts = 1";
        assert_eq!(harness.count(unsettled).await, 1);
        assert_eq!(harness.jobs.stored().await, 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn an_unacknowledged_claim_is_left_to_its_lease(#[case] backend: Backend) {
        let mut harness = Harness::new(backend).await;
        harness.enqueue_greeting().await;
        harness.lose_acknowledgements();

        assert!(harness.runner.claim().await.expect("claim").is_empty());
        assert!(!harness.is_due::<Greeting>(now()).await);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_database_failure_is_reported_and_left_to_the_lease(#[case] backend: Backend) {
        let harness = Harness::new(backend).await;
        harness.enqueue_greeting().await;
        let job = harness.claim_one().await;
        harness.jobs.env.base.pool().close().await;

        harness.runner.run(job).await;
        harness.runner.tick().await;

        let trace = harness.trace();
        for context in [
            "server.job_queue.complete",
            "server.job_queue.give_back",
            "server.job_queue.claim",
        ] {
            let reported = format!(r#""error.context":"{context}""#);
            assert_eq!(trace.matches(&reported).count(), 1, "{trace}");
        }
        assert!(!trace.contains("Ada"), "{trace}");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn an_end_whose_acknowledgement_is_lost_is_left_as_it_stands(
        #[case] backend: Backend,
        #[values(true, false)] fails: bool,
    ) {
        let step = if fails {
            failing(FailureClass::Transient)
        } else {
            Step::Ends(Ok(()))
        };
        let mut harness = Harness::scripted(backend, step).await;
        harness.enqueue_greeting().await;
        let job = harness.claim_one().await;
        harness.lose_acknowledgements();
        harness.runner.run(job).await;

        let signal = ended(1, "indeterminate", fails.then_some("transient"));
        assert_eq!(harness.signals(), [signal]);
        // The retry, or the completion, stands.
        assert_eq!(harness.is_due::<Greeting>(after(FIRST)).await, fails);
        assert_eq!(harness.jobs.stored().await, i64::from(fails));
    }

    /// No time at all is enough for a perform that does not wait, and the
    /// completion, which always waits for the database, is not subject to the
    /// deadline.
    #[apply(backends)]
    #[tokio::test]
    async fn only_a_perform_that_reaches_its_deadline_is_retried(
        #[case] backend: Backend,
        #[values(true, false)] waits: bool,
    ) {
        let mut harness = Harness::new(backend).await;
        harness.runner_mut().deadline = Duration::ZERO;
        if waits {
            harness.close();
        }
        harness.enqueue_greeting().await;
        harness.work().await;

        if waits {
            assert_eq!(harness.signals(), [ended(1, "retried", Some("deadline"))]);
            assert!(harness.is_due::<Greeting>(after(FIRST)).await);
            let failed = "SELECT COUNT(*) FROM job_queue WHERE status = 'pending' \
                          AND failure = 'deadline' AND attempts = 1";
            assert_eq!(harness.count(failed).await, 1);
        } else {
            assert_eq!(harness.signals(), [ended(1, "completed", None)]);
            assert_eq!(harness.jobs.stored().await, 0);
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_panic_is_reported_without_its_text_and_retried(#[case] backend: Backend) {
        let harness = Harness::scripted(backend, Step::Panics).await;
        for panics in 1..=2 {
            harness.enqueue_greeting().await;
            harness.work().await;
            let failed = "SELECT COUNT(*) FROM job_queue WHERE status = 'pending' \
                          AND failure = 'panic' AND attempts = 1";
            assert_eq!(harness.count(failed).await, panics);
        }

        assert!(!harness.is_due::<Greeting>(now()).await);
        assert!(harness.is_due::<Greeting>(after(FIRST)).await);
        let trace = harness.trace();
        let reported = r#""error.context":"server.job_queue.perform""#;
        assert_eq!(trace.matches(reported).count(), 2, "{trace}");
        for hidden in ["secret", "Ada"] {
            assert!(!trace.contains(hidden), "{trace}");
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_job_that_keeps_crashing_the_process_exhausts_its_attempts(#[case] backend: Backend) {
        let harness = Harness::new(backend).await;
        let hour = Duration::from_hours(1);
        let crashes = u32::try_from(BACKOFFS.attempt_budget().value()).expect("budget");
        harness.enqueue_at(greeting(), before(hour * crashes)).await;
        for crash in 0..crashes {
            harness.claim_at(before(hour * (crashes - crash))).await;
        }
        harness.work().await;

        assert!(harness.events().is_empty());
        let dead = harness.jobs.dead().await;
        assert_eq!(dead[0].failure, Some(FailureClass::Exhausted));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn no_more_jobs_run_at_once_than_the_concurrency(#[case] backend: Backend) {
        let harness = Harness::new(backend).await;
        let runner = &harness.runner;
        let pending = "SELECT COUNT(*) FROM job_queue WHERE status = 'pending'";
        harness.close();
        for _ in 0..=CONCURRENCY {
            harness.enqueue_greeting().await;
        }
        runner.tick().await;
        harness.started(CONCURRENCY).await;
        let full = (CONCURRENCY, 1);
        assert_eq!((runner.in_flight.len(), harness.count(pending).await), full);

        // A full runner claims nothing.
        runner.tick().await;
        assert_eq!((runner.in_flight.len(), harness.count(pending).await), full);

        // A finished job makes room, while the others still run.
        harness.open(1);
        while runner.in_flight.len() == CONCURRENCY {
            tokio::task::yield_now().await;
        }
        runner.tick().await;
        harness.started(1).await;
        assert_eq!(runner.in_flight.len(), CONCURRENCY);

        harness.open(OPEN);
        runner.drain().await;
        assert!(!harness.is_due::<Greeting>(after(LEASE * 2)).await);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn shutdown_waits_for_jobs_in_flight(#[case] backend: Backend) {
        let harness = Harness::new(backend).await;
        harness.close();
        harness.enqueue_greeting().await;
        let guard = greets(&harness.jobs, &harness.greeter)
            .start(Duration::from_millis(1))
            .expect("start");
        harness.started(1).await;

        let events = Arc::clone(&harness.greeter.events);
        let shutdown = tokio::spawn(async move {
            guard.shutdown().await;
            events.lock().expect("events").push("shut down".to_owned());
        });
        harness.open(OPEN);
        shutdown.await.expect("shutdown");
        assert_eq!(*harness.events(), [PERFORMED, "shut down"]);
    }

    #[tokio::test]
    async fn a_poll_that_finds_no_work_opens_no_write_scope() {
        let mut queue = MockRunnerQueue::new();
        queue.expect_has_work().returning(|_, _, _| Ok(false));
        let runner =
            JobRunner::new(Arc::new(queue), mock_write_scope(), now, Vec::new()).expect("runner");
        // The mock queue would panic at a claim.
        assert!(runner.claim().await.expect("claim").is_empty());
    }

    #[test]
    fn a_runner_refuses_an_unusable_interval_or_a_second_handler() {
        let runner = |registrations| {
            JobRunner::new(
                Arc::new(MockRunnerQueue::new()),
                mock_write_scope(),
                now,
                registrations,
            )
        };
        let idle = runner(Vec::new()).expect("runner");
        assert!(idle.start(Duration::ZERO).is_err());

        let greeter = Greeter::new(Step::Ends(Ok(())));
        let greets = || Registration::new(Arc::clone(&greeter));
        let refusal = runner(vec![greets(), greets()]).err().expect("refused");
        assert_eq!(
            refusal.to_string(),
            "job kind test.greeting already has a handler"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_retried_job_gives_way_to_a_newer_one(#[case] backend: Backend) {
        let harness = Harness::scripted(backend, failing(FailureClass::Transient)).await;
        harness.enqueue(keyed_greeting()).await;
        let job = harness.claim_one().await;
        harness.enqueue(keyed_greeting()).await;
        harness.runner.run(job).await;

        let signal = ended(1, "superseded", Some("transient"));
        assert_eq!(harness.signals(), [signal]);
        assert!(harness.jobs.dead().await.is_empty());
        assert_eq!(harness.jobs.stored().await, 1);
    }

    #[test]
    fn backoffs_lengthen_until_the_budget_is_spent() {
        const LADDER: Backoffs = Backoffs {
            first: Duration::from_secs(1),
            rest: &[Duration::from_secs(2), Duration::from_secs(3)],
        };
        assert_eq!(LADDER.attempt_budget(), JobAttempts::saturating(4));
        let waits = [1, 2, 3].map(|attempt| LADDER.after(JobAttempts::saturating(attempt)));
        assert_eq!(waits, [1, 2, 3].map(Duration::from_secs));
    }

    #[test]
    fn jobs_run_four_at_once_within_a_deadline_shorter_than_the_lease() {
        let seconds = |wait: Duration| wait.as_secs();
        assert_eq!(CONCURRENCY, 4);
        assert_eq!(seconds(DEADLINE), 120);
        assert!(DEADLINE < LEASE);
    }
}
