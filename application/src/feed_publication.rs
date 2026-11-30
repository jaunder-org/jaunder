//! What happens to one claimed group of feed events for one Syndication Feed.
//!
//! A group may mix rows still to be regenerated with rows whose feed is cached
//! and only needs announcing. One regenerated feed serves them all
//! (ADR-0137); the publisher gate and generation fence are ADR-0173's.

use std::{collections::BTreeMap, future::Future, time::Duration};

use common::ids::FeedEventId;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const REGENERATION_BACKOFFS: &[u64] = &[
    MINUTE,
    5 * MINUTE,
    30 * MINUTE,
    2 * HOUR,
    2 * HOUR,
    2 * HOUR,
];
const PUBLICATION_BACKOFFS: &[u64] = &[
    MINUTE,
    5 * MINUTE,
    30 * MINUTE,
    2 * HOUR,
    4 * HOUR,
    8 * HOUR,
    12 * HOUR,
    24 * HOUR,
    24 * HOUR,
];
/// The longest delay a hub may ask for.
const MAX_RETRY_AFTER: Duration = Duration::from_hours(24);

/// One claimed feed event.
#[derive(Clone, Copy, Debug)]
pub struct Row {
    pub id: FeedEventId,
    pub phase: Phase,
    pub regeneration_attempts: i32,
    pub publication_attempts: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Regeneration,
    Publication,
}

/// An operation that could not be performed. It has reported the cause, which
/// is not carried, so the diagnostic persisted for it is fixed text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failed;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CachedFeed {
    Present,
    Missing,
}

/// Whether the snapshot's generation is still the publisher's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fence {
    Current,
    Stale,
}

/// Where a snapshot says to announce the feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Announcement<Target> {
    NoHub,
    /// A hub is set, but the feed has no public URL to announce.
    NoBaseUrl,
    To(Target),
}

/// Why a hub did not accept a ping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PingError {
    Terminal {
        reason: String,
    },
    Retryable {
        reason: String,
        retry_after: Option<Duration>,
    },
}

/// A status transition for claimed rows. Delays are relative: the clock
/// belongs to whatever performs the write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transition {
    Regenerated(Vec<FeedEventId>),
    Pinged(Vec<FeedEventId>),
    RetryRegeneration {
        ids: Vec<FeedEventId>,
        diagnostic: String,
        delay: Duration,
    },
    RetryPublication {
        ids: Vec<FeedEventId>,
        diagnostic: String,
        delay: Duration,
    },
    DeadLetterRegeneration {
        ids: Vec<FeedEventId>,
        diagnostic: String,
    },
    DeadLetterPublication {
        ids: Vec<FeedEventId>,
        diagnostic: String,
    },
    /// The publisher changed under the attempt; no retry is charged.
    RestartRegeneration(Vec<FeedEventId>),
    /// The cached feed is gone; the regeneration budget starts over.
    ResetRegeneration(Vec<FeedEventId>),
}

/// A decision worth counting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    RegenerationRetried,
    RegenerationExhausted,
    NoHub,
    PingSucceeded,
    PingTerminal,
    PingRetried,
    PingExhausted,
}

/// Everything a group's decisions need done. What one step returns and another
/// needs is passed as a value, so a commit, check or ping without the gate does
/// not compile. The order of steps is otherwise this module's to keep.
pub trait Operations: Sync {
    /// One coherent reading of the publisher's configuration and generation.
    type Snapshot: Send + Sync;
    /// A rendered feed, not yet committed.
    type Feed: Send;
    /// The held publisher gate. Dropping it releases the gate.
    type Gate: Send + Sync;
    /// Where a ping goes and what it announces.
    type Target: Send + Sync;

    /// May take the publisher gate itself, so never call it while holding one.
    fn read_publisher(&self) -> impl Future<Output = Result<Self::Snapshot, Failed>> + Send;

    /// Checks that the feed a publication-only group would announce is cached.
    fn read_cached_feed(&self) -> impl Future<Output = Result<CachedFeed, Failed>> + Send;

    /// A failure carries its diagnostic.
    fn render(
        &self,
        snapshot: &Self::Snapshot,
    ) -> impl Future<Output = Result<Self::Feed, String>> + Send;

    fn acquire_gate(&self) -> impl Future<Output = Result<Self::Gate, Failed>> + Send;

    /// Commits the feed if the snapshot's generation is current.
    fn commit_cache(
        &self,
        gate: &Self::Gate,
        snapshot: &Self::Snapshot,
        feed: Self::Feed,
    ) -> impl Future<Output = Result<Fence, Failed>> + Send;

    /// Checks the snapshot's generation without writing.
    fn check_generation(
        &self,
        gate: &Self::Gate,
        snapshot: &Self::Snapshot,
    ) -> impl Future<Output = Result<Fence, Failed>> + Send;

    fn announcement(&self, snapshot: &Self::Snapshot) -> Announcement<Self::Target>;

    fn ping(
        &self,
        gate: &Self::Gate,
        target: &Self::Target,
    ) -> impl Future<Output = Result<(), PingError>> + Send;

    fn write(&self, transition: Transition) -> impl Future<Output = Result<(), Failed>> + Send;

    fn record(&self, metric: Metric);
}

/// Decides the whole group's work, driving an operation for each step.
pub async fn run<O: Operations>(operations: &O, rows: &[Row]) {
    Workflow { operations, rows }.run().await;
}

/// Why a group stopped before its feed could be announced.
enum Interruption {
    RetryAll(&'static str),
    RetryRegenerating(String),
    Stale,
    CacheMissing,
    /// The rows stay claimed until their lease expires.
    LeftToLease,
}

/// What to do for one group: prepare a feed, take the gate, finalize under it, and
/// recover from whatever interrupts that.
struct Workflow<'group, O> {
    operations: &'group O,
    rows: &'group [Row],
}

impl<O: Operations> Workflow<'_, O> {
    async fn run(&self) {
        let (snapshot, feed) = match self.prepare().await {
            Ok(prepared) => prepared,
            Err(interruption) => return self.recover(interruption).await,
        };
        let Ok(gate) = self.operations.acquire_gate().await else {
            return self
                .recover(Interruption::RetryAll("publisher finalization unavailable"))
                .await;
        };
        // The gate is held until the group ends, recovery included.
        if let Err(interruption) = self.finalize(&gate, &snapshot, feed).await {
            self.recover(interruption).await;
        }
    }

    /// Reads the snapshot and renders the feed, or finds it already cached.
    async fn prepare(&self) -> Result<(O::Snapshot, Option<O::Feed>), Interruption> {
        let snapshot = self
            .operations
            .read_publisher()
            .await
            .map_err(|Failed| Interruption::RetryAll("publisher snapshot read failed"))?;
        if self.regenerating().next().is_some() {
            let feed = self
                .operations
                .render(&snapshot)
                .await
                .map_err(Interruption::RetryRegenerating)?;
            return Ok((snapshot, Some(feed)));
        }
        match self.operations.read_cached_feed().await {
            Ok(CachedFeed::Present) => Ok((snapshot, None)),
            Ok(CachedFeed::Missing) => Err(Interruption::CacheMissing),
            Err(Failed) => Err(Interruption::RetryAll("publication cache read failed")),
        }
    }

    /// Makes a current feed visible, then announces it.
    async fn finalize(
        &self,
        gate: &O::Gate,
        snapshot: &O::Snapshot,
        feed: Option<O::Feed>,
    ) -> Result<(), Interruption> {
        if let Some(feed) = feed {
            let fence = self.operations.commit_cache(gate, snapshot, feed).await;
            require_current(fence, "cache commit failed")?;
            self.operations
                .write(Transition::Regenerated(ids(self.regenerating())))
                .await
                .map_err(|Failed| Interruption::LeftToLease)?;
        } else {
            let fence = self.operations.check_generation(gate, snapshot).await;
            require_current(fence, "publisher generation check failed")?;
        }
        match self.operations.announcement(snapshot) {
            Announcement::NoHub => {
                self.operations.record(Metric::NoHub);
                self.write(Transition::Pinged(ids(self.rows))).await;
            }
            Announcement::NoBaseUrl => {
                return Err(Interruption::RetryAll("site.base_url is unset"));
            }
            Announcement::To(target) => {
                let pinged = self.operations.ping(gate, &target).await;
                self.settle(pinged).await;
            }
        }
        Ok(())
    }

    async fn settle(&self, pinged: Result<(), PingError>) {
        match pinged {
            Ok(()) => {
                self.operations.record(Metric::PingSucceeded);
                self.write(Transition::Pinged(ids(self.rows))).await;
            }
            Err(PingError::Terminal { reason }) => {
                self.operations.record(Metric::PingTerminal);
                self.write(Transition::DeadLetterPublication {
                    ids: ids(self.rows),
                    diagnostic: reason,
                })
                .await;
            }
            Err(PingError::Retryable {
                reason,
                retry_after,
            }) => {
                let budget = Budget::Publication { retry_after };
                self.retry(self.rows, budget, &reason).await;
            }
        }
    }

    async fn recover(&self, interruption: Interruption) {
        match interruption {
            Interruption::RetryAll(diagnostic) => {
                self.retry(self.rows, Budget::Regeneration, diagnostic)
                    .await;
            }
            Interruption::RetryRegenerating(diagnostic) => {
                let rows = self.regenerating();
                self.retry(rows, Budget::Regeneration, &diagnostic).await;
            }
            Interruption::Stale => {
                self.write(Transition::RestartRegeneration(ids(self.rows)))
                    .await;
            }
            Interruption::CacheMissing => {
                self.write(Transition::ResetRegeneration(ids(self.rows)))
                    .await;
            }
            Interruption::LeftToLease => {}
        }
    }

    /// Dead-letters the rows whose budget is spent and retries the rest.
    ///
    /// This and `retries` might be worth extracting and reusing: little but their
    /// types is specific to feeds.
    async fn retry<'rows>(
        &self,
        rows: impl IntoIterator<Item = &'rows Row>,
        budget: Budget,
        diagnostic: &str,
    ) {
        let Retries { spent, retried } = retries(rows, budget);
        if !spent.is_empty() {
            self.operations.record(budget.exhausted());
            self.write(budget.dead_letter(spent, diagnostic.to_owned()))
                .await;
        }
        if !retried.is_empty() {
            self.operations.record(budget.retried());
        }
        for (delay, ids) in retried {
            self.write(budget.retry(ids, diagnostic.to_owned(), delay))
                .await;
        }
    }

    /// Writes a transition whose failure changes nothing further: the operation
    /// reports it and the rows' lease recovers them.
    async fn write(&self, transition: Transition) {
        let _ = self.operations.write(transition).await;
    }

    fn regenerating(&self) -> impl Iterator<Item = &Row> {
        self.rows
            .iter()
            .filter(|row| row.phase == Phase::Regeneration)
    }
}

fn require_current(
    fence: Result<Fence, Failed>,
    diagnostic: &'static str,
) -> Result<(), Interruption> {
    match fence {
        Ok(Fence::Current) => Ok(()),
        Ok(Fence::Stale) => Err(Interruption::Stale),
        Err(Failed) => Err(Interruption::RetryAll(diagnostic)),
    }
}

fn ids<'rows>(rows: impl IntoIterator<Item = &'rows Row>) -> Vec<FeedEventId> {
    rows.into_iter().map(|row| row.id).collect()
}

/// Which attempt budget a retry is charged to.
#[derive(Clone, Copy)]
enum Budget {
    Regeneration,
    Publication { retry_after: Option<Duration> },
}

impl Budget {
    fn attempts(self, row: Row) -> i32 {
        match self {
            Self::Regeneration => row.regeneration_attempts,
            Self::Publication { .. } => row.publication_attempts,
        }
    }

    /// The delay before the next attempt, or `None` once the budget is spent.
    /// A hub's requested delay never revives a spent budget.
    fn delay(self, attempt: usize) -> Option<Duration> {
        let (backoffs, requested) = match self {
            Self::Regeneration => (REGENERATION_BACKOFFS, None),
            Self::Publication { retry_after } => (PUBLICATION_BACKOFFS, retry_after),
        };
        let backoff = Duration::from_secs(*backoffs.get(attempt)?);
        Some(requested.map_or(backoff, |delay| delay.min(MAX_RETRY_AFTER)))
    }

    fn retried(self) -> Metric {
        match self {
            Self::Regeneration => Metric::RegenerationRetried,
            Self::Publication { .. } => Metric::PingRetried,
        }
    }

    fn exhausted(self) -> Metric {
        match self {
            Self::Regeneration => Metric::RegenerationExhausted,
            Self::Publication { .. } => Metric::PingExhausted,
        }
    }

    fn retry(self, ids: Vec<FeedEventId>, diagnostic: String, delay: Duration) -> Transition {
        match self {
            Self::Regeneration => Transition::RetryRegeneration {
                ids,
                diagnostic,
                delay,
            },
            Self::Publication { .. } => Transition::RetryPublication {
                ids,
                diagnostic,
                delay,
            },
        }
    }

    fn dead_letter(self, ids: Vec<FeedEventId>, diagnostic: String) -> Transition {
        match self {
            Self::Regeneration => Transition::DeadLetterRegeneration { ids, diagnostic },
            Self::Publication { .. } => Transition::DeadLetterPublication { ids, diagnostic },
        }
    }
}

/// Which rows have spent their budget, and when the rest are tried again.
#[derive(Debug, PartialEq, Eq)]
struct Retries {
    spent: Vec<FeedEventId>,
    /// One entry per attempt count, fewest attempts first.
    retried: Vec<(Duration, Vec<FeedEventId>)>,
}

fn retries<'rows>(rows: impl IntoIterator<Item = &'rows Row>, budget: Budget) -> Retries {
    let mut retried = BTreeMap::<usize, (Duration, Vec<FeedEventId>)>::new();
    let mut spent = Vec::new();
    for row in rows {
        let attempt = usize::try_from(budget.attempts(*row)).unwrap_or(usize::MAX);
        match budget.delay(attempt) {
            Some(delay) => {
                let (_, ids) = retried.entry(attempt).or_insert((delay, Vec::new()));
                ids.push(row.id);
            }
            None => spent.push(row.id),
        }
    }
    Retries {
        spent,
        retried: retried.into_values().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        pin::pin,
        sync::{Arc, Mutex},
        task::{Context, Poll, Waker},
    };

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Call {
        ReadPublisher,
        ReadCachedFeed,
        Render,
        AcquireGate,
        CommitCache,
        CheckGeneration,
        Ping,
        Write(Transition),
        Record(Metric),
        ReleaseGate,
    }

    type Calls = Arc<Mutex<Vec<Call>>>;

    /// Answers every step with the outcome it is given, and remembers the calls.
    #[derive(Clone)]
    struct Fake {
        snapshot: Result<(), Failed>,
        cached: Result<CachedFeed, Failed>,
        rendered: Result<(), String>,
        gate: Result<(), Failed>,
        fence: Result<Fence, Failed>,
        announcement: Announcement<()>,
        pinged: Result<(), PingError>,
        refuses: fn(&Transition) -> bool,
    }

    fn none(_: &Transition) -> bool {
        false
    }

    fn every(_: &Transition) -> bool {
        true
    }

    fn all_but_regenerated(transition: &Transition) -> bool {
        !matches!(transition, Transition::Regenerated(_))
    }

    const READY: Fake = Fake {
        snapshot: Ok(()),
        cached: Ok(CachedFeed::Present),
        rendered: Ok(()),
        gate: Ok(()),
        fence: Ok(Fence::Current),
        announcement: Announcement::To(()),
        pinged: Ok(()),
        refuses: none,
    };

    impl Fake {
        /// Runs a group. Every future is ready, so one poll needs no runtime.
        fn run(self, rows: &[Row]) -> Vec<Call> {
            let operations = Recorder {
                fake: self,
                calls: Calls::default(),
            };
            let polled = pin!(run(&operations, rows)).poll(&mut Context::from_waker(Waker::noop()));
            assert_eq!(polled, Poll::Ready(()));
            operations.calls.lock().expect("calls").clone()
        }
    }

    struct Recorder {
        fake: Fake,
        calls: Calls,
    }

    impl Recorder {
        fn saw(&self, call: Call) {
            self.calls.lock().expect("calls").push(call);
        }
    }

    struct Gate(Calls);

    impl Drop for Gate {
        fn drop(&mut self) {
            self.0.lock().expect("calls").push(Call::ReleaseGate);
        }
    }

    impl Operations for Recorder {
        type Snapshot = ();
        type Feed = ();
        type Gate = Gate;
        type Target = ();

        async fn read_publisher(&self) -> Result<(), Failed> {
            self.saw(Call::ReadPublisher);
            self.fake.snapshot
        }

        async fn read_cached_feed(&self) -> Result<CachedFeed, Failed> {
            self.saw(Call::ReadCachedFeed);
            self.fake.cached
        }

        async fn render(&self, (): &()) -> Result<(), String> {
            self.saw(Call::Render);
            self.fake.rendered.clone()
        }

        async fn acquire_gate(&self) -> Result<Gate, Failed> {
            self.saw(Call::AcquireGate);
            self.fake.gate.map(|()| Gate(Arc::clone(&self.calls)))
        }

        async fn commit_cache(&self, _: &Gate, (): &(), (): ()) -> Result<Fence, Failed> {
            self.saw(Call::CommitCache);
            self.fake.fence
        }

        async fn check_generation(&self, _: &Gate, (): &()) -> Result<Fence, Failed> {
            self.saw(Call::CheckGeneration);
            self.fake.fence
        }

        fn announcement(&self, (): &()) -> Announcement<()> {
            self.fake.announcement
        }

        async fn ping(&self, _: &Gate, (): &()) -> Result<(), PingError> {
            self.saw(Call::Ping);
            self.fake.pinged.clone()
        }

        async fn write(&self, transition: Transition) -> Result<(), Failed> {
            let refused = (self.fake.refuses)(&transition);
            self.saw(Call::Write(transition));
            if refused { Err(Failed) } else { Ok(()) }
        }

        fn record(&self, metric: Metric) {
            self.saw(Call::Record(metric));
        }
    }

    fn id(value: i64) -> FeedEventId {
        FeedEventId::from(value)
    }

    fn all(values: &[i64]) -> Vec<FeedEventId> {
        values.iter().copied().map(id).collect()
    }

    fn row(value: i64, phase: Phase) -> Row {
        Row {
            id: id(value),
            phase,
            regeneration_attempts: 0,
            publication_attempts: 0,
        }
    }

    fn regenerating(value: i64) -> Row {
        row(value, Phase::Regeneration)
    }

    fn publishing(value: i64) -> Row {
        row(value, Phase::Publication)
    }

    fn mixed() -> [Row; 2] {
        [regenerating(1), publishing(2)]
    }

    /// The calls of a first retry of the regeneration budget.
    fn retried(values: &[i64], diagnostic: &str) -> [Call; 2] {
        [
            Call::Record(Metric::RegenerationRetried),
            Call::Write(Transition::RetryRegeneration {
                ids: all(values),
                diagnostic: diagnostic.to_owned(),
                delay: Duration::from_mins(1),
            }),
        ]
    }

    /// Everything a publication-only group does before its announcement is known.
    fn checked() -> Vec<Call> {
        vec![
            Call::ReadPublisher,
            Call::ReadCachedFeed,
            Call::AcquireGate,
            Call::CheckGeneration,
        ]
    }

    /// Everything a group with a feed to regenerate does up to its commit.
    fn committed() -> Vec<Call> {
        vec![
            Call::ReadPublisher,
            Call::Render,
            Call::AcquireGate,
            Call::CommitCache,
        ]
    }

    fn after(mut calls: Vec<Call>, more: impl IntoIterator<Item = Call>) -> Vec<Call> {
        calls.extend(more);
        calls
    }

    fn released(calls: Vec<Call>, more: impl IntoIterator<Item = Call>) -> Vec<Call> {
        after(after(calls, more), [Call::ReleaseGate])
    }

    #[test]
    fn a_mixed_group_regenerates_once_and_announces_for_every_row() {
        let announced = [
            Call::Write(Transition::Regenerated(all(&[1]))),
            Call::Ping,
            Call::Record(Metric::PingSucceeded),
            Call::Write(Transition::Pinged(all(&[1, 2]))),
        ];
        assert_eq!(READY.run(&mixed()), released(committed(), announced));
    }

    #[test]
    fn a_publication_only_group_checks_the_fence_without_rendering() {
        let announced = [
            Call::Ping,
            Call::Record(Metric::PingSucceeded),
            Call::Write(Transition::Pinged(all(&[1]))),
        ];
        assert_eq!(READY.run(&[publishing(1)]), released(checked(), announced));
    }

    #[test]
    fn a_failed_snapshot_retries_every_row() {
        let fake = Fake {
            snapshot: Err(Failed),
            ..READY
        };
        assert_eq!(
            fake.run(&mixed()),
            after(
                vec![Call::ReadPublisher],
                retried(&[1, 2], "publisher snapshot read failed")
            )
        );
    }

    #[test]
    fn a_failed_render_retries_only_regenerating_rows() {
        let fake = Fake {
            rendered: Err("no posts table".to_owned()),
            ..READY
        };
        assert_eq!(
            fake.run(&[publishing(1), regenerating(2)]),
            after(
                vec![Call::ReadPublisher, Call::Render],
                retried(&[2], "no posts table")
            )
        );
    }

    #[test]
    fn a_failed_cache_read_retries_every_row() {
        let fake = Fake {
            cached: Err(Failed),
            ..READY
        };
        assert_eq!(
            fake.run(&[publishing(1)]),
            after(
                vec![Call::ReadPublisher, Call::ReadCachedFeed],
                retried(&[1], "publication cache read failed")
            )
        );
    }

    #[test]
    fn a_missing_cached_feed_resets_every_row() {
        let fake = Fake {
            cached: Ok(CachedFeed::Missing),
            ..READY
        };
        assert_eq!(
            fake.run(&[publishing(1), publishing(2)]),
            [
                Call::ReadPublisher,
                Call::ReadCachedFeed,
                Call::Write(Transition::ResetRegeneration(all(&[1, 2]))),
            ]
        );
    }

    #[test]
    fn an_unavailable_gate_retries_every_row() {
        let fake = Fake {
            gate: Err(Failed),
            ..READY
        };
        assert_eq!(
            fake.run(&mixed()),
            after(
                vec![Call::ReadPublisher, Call::Render, Call::AcquireGate],
                retried(&[1, 2], "publisher finalization unavailable")
            )
        );
    }

    #[test]
    fn a_failed_fence_retries_every_row_while_holding_the_gate() {
        let fake = Fake {
            fence: Err(Failed),
            ..READY
        };
        assert_eq!(
            fake.clone().run(&mixed()),
            released(committed(), retried(&[1, 2], "cache commit failed"))
        );
        assert_eq!(
            fake.run(&[publishing(1)]),
            released(
                checked(),
                retried(&[1], "publisher generation check failed")
            )
        );
    }

    #[test]
    fn a_stale_generation_restarts_every_row_without_a_ping() {
        let fake = Fake {
            fence: Ok(Fence::Stale),
            ..READY
        };
        assert_eq!(
            fake.clone().run(&mixed()),
            released(
                committed(),
                [Call::Write(Transition::RestartRegeneration(all(&[1, 2])))]
            )
        );
        assert_eq!(
            fake.run(&[publishing(1)]),
            released(
                checked(),
                [Call::Write(Transition::RestartRegeneration(all(&[1])))]
            )
        );
    }

    #[test]
    fn an_unrecorded_regeneration_ends_the_group_and_leaves_it_to_its_lease() {
        let fake = Fake {
            refuses: every,
            ..READY
        };
        assert_eq!(
            fake.run(&[regenerating(1)]),
            released(
                committed(),
                [Call::Write(Transition::Regenerated(all(&[1])))]
            )
        );
    }

    #[test]
    fn no_hub_completes_every_row_without_a_ping() {
        let fake = Fake {
            announcement: Announcement::NoHub,
            ..READY
        };
        assert_eq!(
            fake.run(&[publishing(1), publishing(2)]),
            released(
                checked(),
                [
                    Call::Record(Metric::NoHub),
                    Call::Write(Transition::Pinged(all(&[1, 2]))),
                ]
            )
        );
    }

    #[test]
    fn a_hub_without_a_base_url_retries_regeneration() {
        let fake = Fake {
            announcement: Announcement::NoBaseUrl,
            ..READY
        };
        assert_eq!(
            fake.run(&[publishing(1)]),
            released(checked(), retried(&[1], "site.base_url is unset"))
        );
    }

    #[test]
    fn a_terminal_ping_dead_letters_every_row() {
        let fake = Fake {
            pinged: Err(PingError::Terminal {
                reason: "gone".to_owned(),
            }),
            ..READY
        };
        assert_eq!(
            fake.run(&[publishing(1), publishing(2)]),
            released(
                checked(),
                [
                    Call::Ping,
                    Call::Record(Metric::PingTerminal),
                    Call::Write(Transition::DeadLetterPublication {
                        ids: all(&[1, 2]),
                        diagnostic: "gone".to_owned(),
                    }),
                ]
            )
        );
    }

    #[test]
    fn a_failed_final_status_write_ends_the_group() {
        let fake = Fake {
            refuses: every,
            ..READY
        };
        let pinged = Call::Write(Transition::Pinged(all(&[1])));
        let restarted = Call::Write(Transition::RestartRegeneration(all(&[1])));
        let reset = Call::Write(Transition::ResetRegeneration(all(&[1])));
        assert_eq!(
            fake.clone().run(&[publishing(1)]),
            released(
                checked(),
                [
                    Call::Ping,
                    Call::Record(Metric::PingSucceeded),
                    pinged.clone()
                ]
            )
        );
        let no_hub = Fake {
            announcement: Announcement::NoHub,
            ..fake.clone()
        };
        assert_eq!(
            no_hub.run(&[publishing(1)]),
            released(checked(), [Call::Record(Metric::NoHub), pinged])
        );
        let stale = Fake {
            fence: Ok(Fence::Stale),
            ..fake.clone()
        };
        assert_eq!(
            stale.run(&[publishing(1)]),
            released(checked(), [restarted])
        );
        let missing = Fake {
            cached: Ok(CachedFeed::Missing),
            ..fake
        };
        assert_eq!(
            missing.run(&[publishing(1)]),
            [Call::ReadPublisher, Call::ReadCachedFeed, reset]
        );
    }

    fn retry_publication(values: &[i64], seconds: u64) -> Call {
        Call::Write(Transition::RetryPublication {
            ids: all(values),
            diagnostic: "busy".to_owned(),
            delay: Duration::from_secs(seconds),
        })
    }

    /// A failed status write stops none of the writes after it.
    #[test]
    fn a_retryable_ping_dead_letters_spent_rows_then_retries_the_rest_in_order() {
        let fake = Fake {
            pinged: Err(PingError::Retryable {
                reason: "busy".to_owned(),
                retry_after: Some(Duration::from_secs(3)),
            }),
            refuses: every,
            ..READY
        };
        let rows = [published(1, 8), published(2, 9), published(3, 0)];
        assert_eq!(
            fake.run(&rows),
            released(
                checked(),
                [
                    Call::Ping,
                    Call::Record(Metric::PingExhausted),
                    Call::Write(Transition::DeadLetterPublication {
                        ids: all(&[2]),
                        diagnostic: "busy".to_owned(),
                    }),
                    Call::Record(Metric::PingRetried),
                    retry_publication(&[3], 3),
                    retry_publication(&[1], 3),
                ]
            )
        );
    }

    #[test]
    fn a_spent_regeneration_budget_dead_letters_only_its_rows() {
        let fake = Fake {
            snapshot: Err(Failed),
            ..READY
        };
        let spent = [
            Call::ReadPublisher,
            Call::Record(Metric::RegenerationExhausted),
            Call::Write(Transition::DeadLetterRegeneration {
                ids: all(&[2]),
                diagnostic: "publisher snapshot read failed".to_owned(),
            }),
        ];
        assert_eq!(
            fake.run(&[regenerating(1), regenerated(2, 6)]),
            after(
                spent.to_vec(),
                retried(&[1], "publisher snapshot read failed")
            )
        );
    }

    /// A row with this many regeneration attempts. The other count is one that
    /// would be answered differently.
    fn regenerated(value: i64, attempts: i32) -> Row {
        Row {
            regeneration_attempts: attempts,
            publication_attempts: if attempts == 0 { 99 } else { 0 },
            ..regenerating(value)
        }
    }

    /// As [`regenerated`], for publication attempts.
    fn published(value: i64, attempts: i32) -> Row {
        Row {
            regeneration_attempts: if attempts == 0 { 99 } else { 0 },
            publication_attempts: attempts,
            ..publishing(value)
        }
    }

    const PUBLICATION: Budget = Budget::Publication { retry_after: None };

    fn later(retried: &[(u64, &[i64])]) -> Vec<(Duration, Vec<FeedEventId>)> {
        retried
            .iter()
            .map(|(seconds, values)| (Duration::from_secs(*seconds), all(values)))
            .collect()
    }

    fn only_spent() -> Retries {
        Retries {
            spent: all(&[1]),
            retried: vec![],
        }
    }

    fn only_retried(seconds: u64) -> Retries {
        Retries {
            spent: vec![],
            retried: later(&[(seconds, &[1])]),
        }
    }

    #[test]
    fn each_regeneration_attempt_has_its_backoff_until_the_budget_is_spent() {
        for (attempts, seconds) in (0..).zip([60, 300, 1800, 7200, 7200, 7200]) {
            let retries = retries(&[regenerated(1, attempts)], Budget::Regeneration);
            assert_eq!(retries, only_retried(seconds));
        }
        for attempts in [6, 7, i32::MAX, -1] {
            let retries = retries(&[regenerated(1, attempts)], Budget::Regeneration);
            assert_eq!(retries, only_spent());
        }
    }

    #[test]
    fn each_publication_attempt_has_its_backoff_until_the_budget_is_spent() {
        let backoffs = [60, 300, 1800, 7200, 14_400, 28_800, 43_200, 86_400, 86_400];
        for (attempts, seconds) in (0..).zip(backoffs) {
            let retries = retries(&[published(1, attempts)], PUBLICATION);
            assert_eq!(retries, only_retried(seconds));
        }
        // A hub's requested delay does not revive a spent budget.
        let asked = Budget::Publication {
            retry_after: Some(Duration::from_secs(1)),
        };
        for attempts in [9, 10, i32::MAX, -1] {
            assert_eq!(retries(&[published(1, attempts)], asked), only_spent());
        }
    }

    #[test]
    fn a_hub_delay_replaces_the_backoff_up_to_a_day() {
        for (asked, seconds) in [(3, 3), (86_400, 86_400), (86_401, 86_400)] {
            let budget = Budget::Publication {
                retry_after: Some(Duration::from_secs(asked)),
            };
            assert_eq!(retries(&[published(1, 0)], budget), only_retried(seconds));
        }
    }

    #[test]
    fn mixed_attempts_are_retried_in_attempt_order() {
        let attempts = [(1, 5), (2, 9), (3, 0), (4, 5)];
        let rows = attempts.map(|(value, attempts)| published(value, attempts));
        assert_eq!(
            retries(&rows, PUBLICATION),
            Retries {
                spent: all(&[2]),
                retried: later(&[(60, &[3]), (28_800, &[1, 4])]),
            }
        );
        let rows = attempts.map(|(value, attempts)| regenerated(value, attempts));
        assert_eq!(
            retries(&rows, Budget::Regeneration),
            Retries {
                spent: all(&[2]),
                retried: later(&[(60, &[3]), (7200, &[1, 4])]),
            }
        );
    }

    /// Replaces each fake with one per value.
    fn vary<T: Clone>(fakes: &mut Vec<Fake>, values: &[T], set: fn(&mut Fake, T)) {
        *fakes = fakes
            .iter()
            .flat_map(|fake| {
                values.iter().map(|value| {
                    let mut varied = fake.clone();
                    set(&mut varied, value.clone());
                    varied
                })
            })
            .collect();
    }

    /// Every combination of these outcomes, for each kind of group with no attempts
    /// spent.
    fn every_run() -> Vec<(Fake, Vec<Call>)> {
        let groups = [vec![regenerating(1)], vec![publishing(1)], mixed().to_vec()];
        let mut fakes = vec![READY];
        let retryable = PingError::Retryable {
            reason: "busy".to_owned(),
            retry_after: None,
        };
        let terminal = PingError::Terminal {
            reason: "gone".to_owned(),
        };
        let step = [Ok(()), Err(Failed)];
        let cached = [
            Ok(CachedFeed::Present),
            Ok(CachedFeed::Missing),
            Err(Failed),
        ];
        let fences = [Ok(Fence::Current), Ok(Fence::Stale), Err(Failed)];
        let announcements = [
            Announcement::NoHub,
            Announcement::NoBaseUrl,
            Announcement::To(()),
        ];
        let pings = [Ok(()), Err(terminal), Err(retryable)];
        vary(&mut fakes, &step, |fake, value| fake.snapshot = value);
        vary(&mut fakes, &cached, |fake, value| fake.cached = value);
        vary(
            &mut fakes,
            &[Ok(()), Err("broken".to_owned())],
            |fake, value| fake.rendered = value,
        );
        vary(&mut fakes, &step, |fake, value| fake.gate = value);
        vary(&mut fakes, &fences, |fake, value| fake.fence = value);
        vary(&mut fakes, &announcements, |fake, value| {
            fake.announcement = value;
        });
        vary(&mut fakes, &pings, |fake, value| fake.pinged = value);
        vary(
            &mut fakes,
            &[none as fn(&Transition) -> bool, every, all_but_regenerated],
            |fake, value| fake.refuses = value,
        );
        fakes
            .into_iter()
            .flat_map(|fake| {
                groups
                    .iter()
                    .map(|rows| (fake.clone(), fake.clone().run(rows)))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn no_run_breaks_the_order_the_gate_and_fence_depend_on() {
        let mut pings = 0;
        for (fake, calls) in every_run() {
            let position = |wanted: &Call| calls.iter().position(|call| call == wanted);
            let count = |wanted: &Call| calls.iter().filter(|call| *call == wanted).count();
            assert_eq!(position(&Call::ReadPublisher), Some(0), "{calls:?}");
            assert_eq!(count(&Call::ReadPublisher), 1, "{calls:?}");
            assert!(count(&Call::AcquireGate) <= 1, "{calls:?}");
            let held = position(&Call::AcquireGate).is_some() && fake.gate.is_ok();
            let released = position(&Call::ReleaseGate);
            assert_eq!(released, held.then(|| calls.len() - 1), "{calls:?}");
            if let Some(ping) = position(&Call::Ping) {
                pings += 1;
                assert_eq!(count(&Call::Ping), 1, "{calls:?}");
                let fence = position(&Call::CommitCache).or(position(&Call::CheckGeneration));
                assert!(fence.is_some_and(|fence| fence < ping), "{calls:?}");
                assert_eq!(fake.fence, Ok(Fence::Current), "{calls:?}");
            }
        }
        assert!(pings > 0, "some run pings");
    }
}
