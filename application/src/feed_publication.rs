//! What happens to one claimed group of feed events for one Syndication Feed.
//!
//! A group may mix rows still to be regenerated with rows whose feed is cached
//! and only needs announcing. One regenerated feed serves them all
//! (ADR-0137); the publisher gate and generation fence are ADR-0173's.

use std::{collections::BTreeMap, time::Duration};

use common::ids::FeedEventId;
use crux_core::{capability::Operation, command::CommandContext};

use crate::{Effect, Event};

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

/// The claimed rows for one feed.
pub struct Group {
    pub rows: Vec<Row>,
}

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

/// A step the shell could not perform. The shell has reported the cause, which
/// is not carried: a persisted diagnostic never holds a raw storage error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failed;

/// What the publisher snapshot says about announcing this feed.
#[derive(Clone, Copy, Debug)]
pub struct Publisher {
    pub has_hub: bool,
    pub has_base_url: bool,
}

/// Reads one coherent publisher snapshot, which the shell keeps.
#[derive(Debug, PartialEq, Eq)]
pub struct ReadPublisher;

impl Operation for ReadPublisher {
    type Output = Result<Publisher, Failed>;
}

#[derive(Clone, Copy, Debug)]
pub enum CachedFeed {
    Present,
    Missing,
}

/// Checks that the feed a publication-only group would announce is cached.
#[derive(Debug, PartialEq, Eq)]
pub struct ReadCachedFeed;

impl Operation for ReadCachedFeed {
    type Output = Result<CachedFeed, Failed>;
}

/// Renders the feed from the snapshot; the shell keeps the rendered row. A
/// failure carries its diagnostic.
#[derive(Debug, PartialEq, Eq)]
pub struct RenderFeed;

impl Operation for RenderFeed {
    type Output = Result<(), String>;
}

/// Takes the publisher gate, which the shell holds until the group ends.
#[derive(Debug, PartialEq, Eq)]
pub struct AcquireGate;

impl Operation for AcquireGate {
    type Output = Result<(), Failed>;
}

/// Whether the snapshot's generation is still the publisher's.
#[derive(Clone, Copy, Debug)]
pub enum Fence {
    Current,
    Stale,
}

/// Commits the rendered row if the snapshot's generation is current.
#[derive(Debug, PartialEq, Eq)]
pub struct CommitCache;

impl Operation for CommitCache {
    type Output = Result<Fence, Failed>;
}

/// Checks the snapshot's generation without writing.
#[derive(Debug, PartialEq, Eq)]
pub struct CheckGeneration;

impl Operation for CheckGeneration {
    type Output = Result<Fence, Failed>;
}

/// Why a hub did not accept a ping.
#[derive(Debug)]
pub enum PingError {
    Terminal {
        reason: String,
    },
    Retryable {
        reason: String,
        retry_after: Option<Duration>,
    },
}

/// Sends the `WebSub` Publish Ping for the feed.
#[derive(Debug, PartialEq, Eq)]
pub struct Ping;

impl Operation for Ping {
    type Output = Result<(), PingError>;
}

/// A status transition for claimed rows. Delays are relative: the shell owns
/// the clock.
#[derive(Debug, PartialEq, Eq)]
pub enum Status {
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

/// Writes one status transition.
#[derive(Debug, PartialEq, Eq)]
pub struct WriteStatus(pub Status);

impl Operation for WriteStatus {
    type Output = Result<(), Failed>;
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

/// Counts one decision.
#[derive(Debug, PartialEq, Eq)]
pub struct Record(pub Metric);

impl Operation for Record {
    type Output = ();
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

    fn retry(self, ids: Vec<FeedEventId>, diagnostic: String, delay: Duration) -> Status {
        match self {
            Self::Regeneration => Status::RetryRegeneration {
                ids,
                diagnostic,
                delay,
            },
            Self::Publication { .. } => Status::RetryPublication {
                ids,
                diagnostic,
                delay,
            },
        }
    }

    fn dead_letter(self, ids: Vec<FeedEventId>, diagnostic: String) -> Status {
        match self {
            Self::Regeneration => Status::DeadLetterRegeneration { ids, diagnostic },
            Self::Publication { .. } => Status::DeadLetterPublication { ids, diagnostic },
        }
    }
}

/// Decides the whole group's work, requesting each step from the shell.
pub(crate) async fn publish(context: &CommandContext<Effect, Event>, group: Group) {
    Publication {
        context,
        rows: group.rows,
    }
    .run()
    .await;
}

struct Publication<'context> {
    context: &'context CommandContext<Effect, Event>,
    rows: Vec<Row>,
}

impl Publication<'_> {
    async fn run(&self) {
        match self.finalize().await {
            Ok(publisher) => self.announce(publisher).await,
            Err(interruption) => self.recover(interruption).await,
        }
    }

    /// Leaves the gate held and a current feed committed, or says why not.
    async fn finalize(&self) -> Result<Publisher, Interruption> {
        let regenerating = ids(self.regenerating());
        // The snapshot precedes the gate: reading it may take the gate itself.
        let publisher = self
            .context
            .request_from_shell(ReadPublisher)
            .await
            .map_err(|Failed| Interruption::RetryAll("publisher snapshot read failed"))?;
        if regenerating.is_empty() {
            self.require_cached_feed().await?;
        } else {
            self.context
                .request_from_shell(RenderFeed)
                .await
                .map_err(Interruption::RetryRegenerating)?;
        }
        self.context
            .request_from_shell(AcquireGate)
            .await
            .map_err(|Failed| Interruption::RetryAll("publisher finalization unavailable"))?;
        let fence = if regenerating.is_empty() {
            self.context
                .request_from_shell(CheckGeneration)
                .await
                .map_err(|Failed| Interruption::RetryAll("publisher generation check failed"))?
        } else {
            self.context
                .request_from_shell(CommitCache)
                .await
                .map_err(|Failed| Interruption::RetryAll("cache commit failed"))?
        };
        if matches!(fence, Fence::Stale) {
            return Err(Interruption::Stale);
        }
        if !regenerating.is_empty() {
            self.context
                .request_from_shell(WriteStatus(Status::Regenerated(regenerating)))
                .await
                .map_err(|Failed| Interruption::LeftToLease)?;
        }
        Ok(publisher)
    }

    async fn require_cached_feed(&self) -> Result<(), Interruption> {
        match self.context.request_from_shell(ReadCachedFeed).await {
            Ok(CachedFeed::Present) => Ok(()),
            Ok(CachedFeed::Missing) => Err(Interruption::CacheMissing),
            Err(Failed) => Err(Interruption::RetryAll("publication cache read failed")),
        }
    }

    async fn announce(&self, publisher: Publisher) {
        if !publisher.has_hub {
            self.record(Metric::NoHub);
            return self.write(Status::Pinged(ids(&self.rows))).await;
        }
        if !publisher.has_base_url {
            return self
                .recover(Interruption::RetryAll("site.base_url is unset"))
                .await;
        }
        match self.context.request_from_shell(Ping).await {
            Ok(()) => {
                self.record(Metric::PingSucceeded);
                self.write(Status::Pinged(ids(&self.rows))).await;
            }
            Err(PingError::Terminal { reason }) => {
                self.record(Metric::PingTerminal);
                self.write(Status::DeadLetterPublication {
                    ids: ids(&self.rows),
                    diagnostic: reason,
                })
                .await;
            }
            Err(PingError::Retryable {
                reason,
                retry_after,
            }) => {
                self.retry(&self.rows, Budget::Publication { retry_after }, &reason)
                    .await;
            }
        }
    }

    async fn recover(&self, interruption: Interruption) {
        match interruption {
            Interruption::RetryAll(diagnostic) => {
                self.retry(&self.rows, Budget::Regeneration, diagnostic)
                    .await;
            }
            Interruption::RetryRegenerating(diagnostic) => {
                self.retry(self.regenerating(), Budget::Regeneration, &diagnostic)
                    .await;
            }
            Interruption::Stale => {
                self.write(Status::RestartRegeneration(ids(&self.rows)))
                    .await;
            }
            Interruption::CacheMissing => {
                self.write(Status::ResetRegeneration(ids(&self.rows))).await;
            }
            Interruption::LeftToLease => {}
        }
    }

    /// Dead-letters the rows whose budget is spent and retries the rest, one
    /// write per attempt count.
    async fn retry<'rows>(
        &self,
        rows: impl IntoIterator<Item = &'rows Row>,
        budget: Budget,
        diagnostic: &str,
    ) {
        let mut retries = BTreeMap::<usize, (Duration, Vec<FeedEventId>)>::new();
        let mut exhausted = Vec::new();
        for row in rows {
            let attempt = usize::try_from(budget.attempts(*row)).unwrap_or(usize::MAX);
            match budget.delay(attempt) {
                Some(delay) => {
                    let (_, ids) = retries.entry(attempt).or_insert((delay, Vec::new()));
                    ids.push(row.id);
                }
                None => exhausted.push(row.id),
            }
        }
        if !exhausted.is_empty() {
            self.record(budget.exhausted());
            self.write(budget.dead_letter(exhausted, diagnostic.to_owned()))
                .await;
        }
        if retries.is_empty() {
            return;
        }
        self.record(budget.retried());
        for (delay, ids) in retries.into_values() {
            self.write(budget.retry(ids, diagnostic.to_owned(), delay))
                .await;
        }
    }

    fn regenerating(&self) -> impl Iterator<Item = &Row> {
        self.rows
            .iter()
            .filter(|row| row.phase == Phase::Regeneration)
    }

    /// Writes a status whose failure changes nothing further: the shell reports
    /// it and the rows' lease recovers them.
    async fn write(&self, status: Status) {
        let _ = self.context.request_from_shell(WriteStatus(status)).await;
    }

    fn record(&self, metric: Metric) {
        self.context.notify_shell(Record(metric));
    }
}

fn ids<'rows>(rows: impl IntoIterator<Item = &'rows Row>) -> Vec<FeedEventId> {
    rows.into_iter().map(|row| row.id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Application, Progress};
    use crux_core::{App, Command};

    /// A group's workflow, with no core, shell or runtime around it.
    struct Workflow {
        command: Command<Effect, Event>,
    }

    impl Workflow {
        fn start(rows: &[Row]) -> Self {
            let group = Group {
                rows: rows.to_vec(),
            };
            let command =
                Application.update(Event::PublishFeedGroup(group), &mut Progress::Running);
            Self { command }
        }

        /// Asserts that nothing more is asked for and the group has ended.
        fn assert_finished(mut self) {
            assert!(self.command.effects().next().is_none(), "unexpected effect");
            let events: Vec<_> = self.command.events().collect();
            assert!(matches!(events[..], [Event::Finished]));
            assert!(self.command.is_done());
        }
    }

    /// Asserts the next effect is this operation, and answers it.
    macro_rules! answer {
        ($workflow:ident, $effect:ident, $operation:expr, $output:expr) => {
            let Some(Effect::$effect(mut request)) = $workflow.command.effects().next() else {
                panic!("expected {}", stringify!($effect));
            };
            assert_eq!(request.operation, $operation);
            request.resolve($output).expect("answered once");
        };
    }

    /// Asserts the next effect counts this decision.
    macro_rules! recorded {
        ($workflow:ident, $metric:expr) => {
            let Some(Effect::Record(request)) = $workflow.command.effects().next() else {
                panic!("expected a metric");
            };
            assert_eq!(request.operation, Record($metric));
        };
    }

    macro_rules! written {
        ($workflow:ident, $status:expr) => {
            answer!($workflow, WriteStatus, WriteStatus($status), Ok(()));
        };
    }

    const READY: Publisher = Publisher {
        has_hub: true,
        has_base_url: true,
    };

    fn id(value: i64) -> FeedEventId {
        FeedEventId::from(value)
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

    /// Runs a publication-only group to the point of announcing.
    fn at_announcement(rows: &[Row], publisher: Publisher) -> Workflow {
        let mut workflow = Workflow::start(rows);
        answer!(workflow, ReadPublisher, ReadPublisher, Ok(publisher));
        answer!(
            workflow,
            ReadCachedFeed,
            ReadCachedFeed,
            Ok(CachedFeed::Present)
        );
        answer!(workflow, AcquireGate, AcquireGate, Ok(()));
        answer!(
            workflow,
            CheckGeneration,
            CheckGeneration,
            Ok(Fence::Current)
        );
        workflow
    }

    /// Runs a group to its gate, with the feed rendered.
    fn at_commit(rows: &[Row]) -> Workflow {
        let mut workflow = Workflow::start(rows);
        answer!(workflow, ReadPublisher, ReadPublisher, Ok(READY));
        answer!(workflow, RenderFeed, RenderFeed, Ok(()));
        answer!(workflow, AcquireGate, AcquireGate, Ok(()));
        workflow
    }

    fn retry_regeneration(ids: &[i64], diagnostic: &str, seconds: u64) -> Status {
        Status::RetryRegeneration {
            ids: ids.iter().copied().map(id).collect(),
            diagnostic: diagnostic.to_owned(),
            delay: Duration::from_secs(seconds),
        }
    }

    fn retry_publication(ids: &[i64], seconds: u64) -> Status {
        Status::RetryPublication {
            ids: ids.iter().copied().map(id).collect(),
            diagnostic: "busy".to_owned(),
            delay: Duration::from_secs(seconds),
        }
    }

    fn dead_publication(ids: &[i64], diagnostic: &str) -> Status {
        Status::DeadLetterPublication {
            ids: ids.iter().copied().map(id).collect(),
            diagnostic: diagnostic.to_owned(),
        }
    }

    fn busy(retry_after: Option<Duration>) -> Result<(), PingError> {
        Err(PingError::Retryable {
            reason: "busy".to_owned(),
            retry_after,
        })
    }

    fn assert_regeneration_retried(mut workflow: Workflow, ids: &[i64], diagnostic: &str) {
        recorded!(workflow, Metric::RegenerationRetried);
        written!(workflow, retry_regeneration(ids, diagnostic, 60));
        workflow.assert_finished();
    }

    #[test]
    fn a_mixed_group_regenerates_once_and_announces_for_every_row() {
        let mut workflow = at_commit(&[regenerating(1), publishing(2)]);
        answer!(workflow, CommitCache, CommitCache, Ok(Fence::Current));
        written!(workflow, Status::Regenerated(vec![id(1)]));
        answer!(workflow, Ping, Ping, Ok(()));
        recorded!(workflow, Metric::PingSucceeded);
        written!(workflow, Status::Pinged(vec![id(1), id(2)]));
        workflow.assert_finished();
    }

    #[test]
    fn a_publication_only_group_checks_the_fence_without_rendering() {
        let mut workflow = at_announcement(&[publishing(1)], READY);
        answer!(workflow, Ping, Ping, Ok(()));
        recorded!(workflow, Metric::PingSucceeded);
        written!(workflow, Status::Pinged(vec![id(1)]));
        workflow.assert_finished();
    }

    #[test]
    fn a_failed_snapshot_retries_every_row() {
        let mut workflow = Workflow::start(&[regenerating(1), publishing(2)]);
        answer!(workflow, ReadPublisher, ReadPublisher, Err(Failed));
        assert_regeneration_retried(workflow, &[1, 2], "publisher snapshot read failed");
    }

    #[test]
    fn a_failed_render_retries_only_regenerating_rows() {
        let mut workflow = Workflow::start(&[publishing(1), regenerating(2)]);
        answer!(workflow, ReadPublisher, ReadPublisher, Ok(READY));
        answer!(
            workflow,
            RenderFeed,
            RenderFeed,
            Err("no posts table".to_owned())
        );
        assert_regeneration_retried(workflow, &[2], "no posts table");
    }

    #[test]
    fn a_failed_cache_read_retries_every_row() {
        let mut workflow = Workflow::start(&[publishing(1)]);
        answer!(workflow, ReadPublisher, ReadPublisher, Ok(READY));
        answer!(workflow, ReadCachedFeed, ReadCachedFeed, Err(Failed));
        assert_regeneration_retried(workflow, &[1], "publication cache read failed");
    }

    #[test]
    fn a_missing_cached_feed_resets_every_row() {
        let mut workflow = Workflow::start(&[publishing(1), publishing(2)]);
        answer!(workflow, ReadPublisher, ReadPublisher, Ok(READY));
        answer!(
            workflow,
            ReadCachedFeed,
            ReadCachedFeed,
            Ok(CachedFeed::Missing)
        );
        written!(workflow, Status::ResetRegeneration(vec![id(1), id(2)]));
        workflow.assert_finished();
    }

    #[test]
    fn an_unavailable_gate_retries_every_row() {
        let mut workflow = Workflow::start(&[regenerating(1), publishing(2)]);
        answer!(workflow, ReadPublisher, ReadPublisher, Ok(READY));
        answer!(workflow, RenderFeed, RenderFeed, Ok(()));
        answer!(workflow, AcquireGate, AcquireGate, Err(Failed));
        assert_regeneration_retried(workflow, &[1, 2], "publisher finalization unavailable");
    }

    #[test]
    fn a_failed_generation_check_retries_every_row() {
        let mut workflow = Workflow::start(&[publishing(1)]);
        answer!(workflow, ReadPublisher, ReadPublisher, Ok(READY));
        answer!(
            workflow,
            ReadCachedFeed,
            ReadCachedFeed,
            Ok(CachedFeed::Present)
        );
        answer!(workflow, AcquireGate, AcquireGate, Ok(()));
        answer!(workflow, CheckGeneration, CheckGeneration, Err(Failed));
        assert_regeneration_retried(workflow, &[1], "publisher generation check failed");
    }

    #[test]
    fn a_failed_commit_retries_every_row() {
        let mut workflow = at_commit(&[regenerating(1), publishing(2)]);
        answer!(workflow, CommitCache, CommitCache, Err(Failed));
        assert_regeneration_retried(workflow, &[1, 2], "cache commit failed");
    }

    #[test]
    fn a_stale_generation_restarts_every_row_without_a_ping() {
        let mut workflow = at_commit(&[regenerating(1), publishing(2)]);
        answer!(workflow, CommitCache, CommitCache, Ok(Fence::Stale));
        written!(workflow, Status::RestartRegeneration(vec![id(1), id(2)]));
        workflow.assert_finished();

        let mut workflow = Workflow::start(&[publishing(1)]);
        answer!(workflow, ReadPublisher, ReadPublisher, Ok(READY));
        answer!(
            workflow,
            ReadCachedFeed,
            ReadCachedFeed,
            Ok(CachedFeed::Present)
        );
        answer!(workflow, AcquireGate, AcquireGate, Ok(()));
        answer!(workflow, CheckGeneration, CheckGeneration, Ok(Fence::Stale));
        written!(workflow, Status::RestartRegeneration(vec![id(1)]));
        workflow.assert_finished();
    }

    #[test]
    fn an_unrecorded_regeneration_ends_the_group_and_leaves_it_to_its_lease() {
        let mut workflow = at_commit(&[regenerating(1)]);
        answer!(workflow, CommitCache, CommitCache, Ok(Fence::Current));
        answer!(
            workflow,
            WriteStatus,
            WriteStatus(Status::Regenerated(vec![id(1)])),
            Err(Failed)
        );
        workflow.assert_finished();
    }

    #[test]
    fn no_hub_completes_every_row_without_a_ping() {
        for has_base_url in [true, false] {
            let publisher = Publisher {
                has_hub: false,
                has_base_url,
            };
            let mut workflow = at_announcement(&[publishing(1), publishing(2)], publisher);
            recorded!(workflow, Metric::NoHub);
            written!(workflow, Status::Pinged(vec![id(1), id(2)]));
            workflow.assert_finished();
        }
    }

    #[test]
    fn a_hub_without_a_base_url_retries_regeneration() {
        let publisher = Publisher {
            has_hub: true,
            has_base_url: false,
        };
        let workflow = at_announcement(&[publishing(1)], publisher);
        assert_regeneration_retried(workflow, &[1], "site.base_url is unset");
    }

    #[test]
    fn a_terminal_ping_dead_letters_every_row() {
        let mut workflow = at_announcement(&[publishing(1), publishing(2)], READY);
        answer!(
            workflow,
            Ping,
            Ping,
            Err(PingError::Terminal {
                reason: "gone".to_owned()
            })
        );
        recorded!(workflow, Metric::PingTerminal);
        written!(workflow, dead_publication(&[1, 2], "gone"));
        workflow.assert_finished();
    }

    #[test]
    fn a_failed_final_status_write_ends_the_group() {
        let mut workflow = at_announcement(&[publishing(1)], READY);
        answer!(workflow, Ping, Ping, Ok(()));
        recorded!(workflow, Metric::PingSucceeded);
        answer!(
            workflow,
            WriteStatus,
            WriteStatus(Status::Pinged(vec![id(1)])),
            Err(Failed)
        );
        workflow.assert_finished();
    }

    #[test]
    fn each_regeneration_attempt_has_its_backoff_until_the_budget_is_spent() {
        let backoffs = [60, 300, 1800, 7200, 7200, 7200];
        for (attempts, seconds) in (0..).zip(backoffs) {
            let mut spent = regenerating(1);
            spent.regeneration_attempts = attempts;
            let mut workflow = Workflow::start(&[spent]);
            answer!(workflow, ReadPublisher, ReadPublisher, Err(Failed));
            recorded!(workflow, Metric::RegenerationRetried);
            written!(
                workflow,
                retry_regeneration(&[1], "publisher snapshot read failed", seconds)
            );
            workflow.assert_finished();
        }
        for attempts in [6, 7, i32::MAX, -1] {
            let mut spent = regenerating(1);
            spent.regeneration_attempts = attempts;
            let mut workflow = Workflow::start(&[spent]);
            answer!(workflow, ReadPublisher, ReadPublisher, Err(Failed));
            recorded!(workflow, Metric::RegenerationExhausted);
            written!(
                workflow,
                Status::DeadLetterRegeneration {
                    ids: vec![id(1)],
                    diagnostic: "publisher snapshot read failed".to_owned(),
                }
            );
            workflow.assert_finished();
        }
    }

    #[test]
    fn each_publication_attempt_has_its_backoff_until_the_budget_is_spent() {
        let backoffs = [60, 300, 1800, 7200, 14_400, 28_800, 43_200, 86_400, 86_400];
        for (attempts, seconds) in (0..).zip(backoffs) {
            let mut spent = publishing(1);
            spent.publication_attempts = attempts;
            let mut workflow = at_announcement(&[spent], READY);
            answer!(workflow, Ping, Ping, busy(None));
            recorded!(workflow, Metric::PingRetried);
            written!(workflow, retry_publication(&[1], seconds));
            workflow.assert_finished();
        }
        for attempts in [9, 10, i32::MAX, -1] {
            let mut spent = publishing(1);
            spent.publication_attempts = attempts;
            let mut workflow = at_announcement(&[spent], READY);
            answer!(workflow, Ping, Ping, busy(Some(Duration::from_secs(1))));
            recorded!(workflow, Metric::PingExhausted);
            written!(workflow, dead_publication(&[1], "busy"));
            workflow.assert_finished();
        }
    }

    #[test]
    fn a_hub_delay_replaces_the_backoff_up_to_a_day() {
        for (asked, seconds) in [(3, 3), (86_400, 86_400), (86_401, 86_400)] {
            let mut workflow = at_announcement(&[publishing(1)], READY);
            answer!(workflow, Ping, Ping, busy(Some(Duration::from_secs(asked))));
            recorded!(workflow, Metric::PingRetried);
            written!(workflow, retry_publication(&[1], seconds));
            workflow.assert_finished();
        }
    }

    #[test]
    fn mixed_regeneration_attempts_dead_letter_only_the_spent_rows() {
        let mut spent = regenerating(2);
        spent.regeneration_attempts = 6;
        let mut workflow = Workflow::start(&[regenerating(1), spent]);
        answer!(workflow, ReadPublisher, ReadPublisher, Err(Failed));
        recorded!(workflow, Metric::RegenerationExhausted);
        written!(
            workflow,
            Status::DeadLetterRegeneration {
                ids: vec![id(2)],
                diagnostic: "publisher snapshot read failed".to_owned(),
            }
        );
        assert_regeneration_retried(workflow, &[1], "publisher snapshot read failed");
    }

    #[test]
    fn mixed_attempts_dead_letter_first_then_retry_in_attempt_order() {
        let mut rows = [publishing(1), publishing(2), publishing(3), publishing(4)];
        for (row, attempts) in rows.iter_mut().zip([8, 9, 0, 7]) {
            row.publication_attempts = attempts;
        }
        let mut workflow = at_announcement(&rows, READY);
        answer!(workflow, Ping, Ping, busy(None));
        recorded!(workflow, Metric::PingExhausted);
        // A failed write stops none of the writes after it.
        answer!(
            workflow,
            WriteStatus,
            WriteStatus(dead_publication(&[2], "busy")),
            Err(Failed)
        );
        recorded!(workflow, Metric::PingRetried);
        answer!(
            workflow,
            WriteStatus,
            WriteStatus(retry_publication(&[3], 60)),
            Err(Failed)
        );
        written!(workflow, retry_publication(&[4], 86_400));
        written!(workflow, retry_publication(&[1], 86_400));
        workflow.assert_finished();
    }
}
