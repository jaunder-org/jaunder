//! What happens to one claimed group of feed events for one Syndication Feed.

use common::ids::FeedEventId;
use crux_core::{capability::Operation, command::CommandContext};

use crate::{Effect, Event};

/// The claimed rows for one feed.
pub struct Group {
    pub rows: Vec<FeedEventId>,
}

/// A step the shell could not perform. The shell has reported the cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failed;

/// Reads one coherent publisher snapshot, which the shell keeps.
#[derive(Debug, PartialEq, Eq)]
pub struct ReadPublisher;

impl Operation for ReadPublisher {
    type Output = Result<(), Failed>;
}

/// Renders the feed from the snapshot; the shell keeps the rendered row.
#[derive(Debug, PartialEq, Eq)]
pub struct RenderFeed;

impl Operation for RenderFeed {
    type Output = Result<(), Failed>;
}

/// Takes the publisher gate, which the shell holds until the group ends
/// (ADR-0173).
#[derive(Debug, PartialEq, Eq)]
pub struct AcquireGate;

impl Operation for AcquireGate {
    type Output = Result<(), Failed>;
}

/// Commits the rendered row behind the snapshot's generation fence.
#[derive(Debug, PartialEq, Eq)]
pub struct CommitCache;

impl Operation for CommitCache {
    type Output = Result<(), Failed>;
}

/// Records that the rows' feed is regenerated.
#[derive(Debug, PartialEq, Eq)]
pub struct MarkRegenerated(pub Vec<FeedEventId>);

impl Operation for MarkRegenerated {
    type Output = Result<(), Failed>;
}

/// Sends the `WebSub` Publish Ping for the feed.
#[derive(Debug, PartialEq, Eq)]
pub struct Ping;

impl Operation for Ping {
    type Output = Result<(), Failed>;
}

/// Counts a ping outcome.
#[derive(Debug, PartialEq, Eq)]
pub struct RecordPing;

impl Operation for RecordPing {
    type Output = ();
}

/// Records that the rows are published.
#[derive(Debug, PartialEq, Eq)]
pub struct MarkPinged(pub Vec<FeedEventId>);

impl Operation for MarkPinged {
    type Output = Result<(), Failed>;
}

/// Regenerates the feed, commits it behind the gate, and announces it.
pub(crate) async fn publish(context: &CommandContext<Effect, Event>, group: Group) {
    // The snapshot comes before the gate: reading it may take the gate itself.
    let ready = context.request_from_shell(ReadPublisher).await.is_ok()
        && context.request_from_shell(RenderFeed).await.is_ok()
        && context.request_from_shell(AcquireGate).await.is_ok()
        && context.request_from_shell(CommitCache).await.is_ok()
        && context
            .request_from_shell(MarkRegenerated(group.rows.clone()))
            .await
            .is_ok();
    if ready && context.request_from_shell(Ping).await.is_ok() {
        context.notify_shell(RecordPing);
        // Publication has happened; the shell reports a failed status write.
        let _ = context.request_from_shell(MarkPinged(group.rows)).await;
    }
}

#[cfg(test)]
mod tests;
