//! Writes the status transitions feed publication decides on.

use std::{sync::Arc, time::Duration};

use application::feed_publication;
use common::time::UtcInstant;
use storage::{FeedEventStorage, WriteScope};

use super::continuation::{report_storage, require_confirmed_mutation};

pub(super) struct FeedStatusWriter {
    feed_events: Arc<dyn FeedEventStorage>,
    write_scope: Arc<WriteScope>,
}

impl FeedStatusWriter {
    pub(super) fn new(
        feed_events: Arc<dyn FeedEventStorage>,
        write_scope: Arc<WriteScope>,
    ) -> Self {
        Self {
            feed_events,
            write_scope,
        }
    }

    /// Writes one transition in its own short transaction. A failure, including
    /// an indeterminate commit, is reported and leaves the rows to their lease.
    pub(super) async fn write(
        &self,
        transition: feed_publication::Transition,
    ) -> Result<(), feed_publication::Failed> {
        let context = failure_context(&transition);
        let terminal = terminal_outcome(&transition);
        match self.run(transition).await {
            Ok(()) => {
                if let Some((phase, outcome)) = terminal {
                    tracing::info!(message = "feed.event.terminal", phase, outcome);
                }
                Ok(())
            }
            Err(error) => {
                report_storage(context, error.as_ref());
                Err(feed_publication::Failed)
            }
        }
    }

    async fn run(&self, transition: feed_publication::Transition) -> anyhow::Result<()> {
        let events = Arc::clone(&self.feed_events);
        let now = UtcInstant::now();
        let outcome = self
            .write_scope
            .run(move |tx| {
                Box::pin(async move {
                    match transition {
                        feed_publication::Transition::Regenerated(ids) => {
                            events.mark_regenerated(tx, &ids).await
                        }
                        feed_publication::Transition::Pinged(ids) => {
                            events.mark_pinged(tx, &ids, now).await
                        }
                        feed_publication::Transition::RetryRegeneration {
                            ids,
                            diagnostic,
                            delay,
                        } => {
                            let next = deadline(now, delay);
                            events.retry_regeneration(tx, &ids, &diagnostic, next).await
                        }
                        feed_publication::Transition::RetryPublication {
                            ids,
                            diagnostic,
                            delay,
                        } => {
                            let next = deadline(now, delay);
                            events.retry_publication(tx, &ids, &diagnostic, next).await
                        }
                        feed_publication::Transition::DeadLetterRegeneration {
                            ids,
                            diagnostic,
                        } => {
                            events
                                .dead_letter_regeneration(tx, &ids, &diagnostic, now)
                                .await
                        }
                        feed_publication::Transition::DeadLetterPublication { ids, diagnostic } => {
                            events
                                .dead_letter_publication(tx, &ids, &diagnostic, now)
                                .await
                        }
                        feed_publication::Transition::RestartRegeneration(ids) => {
                            events.restart_regeneration(tx, &ids, now).await
                        }
                        feed_publication::Transition::ResetRegeneration(ids) => {
                            events.reset_regeneration(tx, &ids, now).await
                        }
                    }
                })
            })
            .await?;
        require_confirmed_mutation(outcome, "feed-event status")
    }
}

/// Retry delays are positive: at Jiff's upper boundary, preserve the "not before
/// now" contract by saturating at the last representable instant.
fn deadline(now: UtcInstant, delay: Duration) -> UtcInstant {
    now.checked_add(delay).unwrap_or(UtcInstant::MAX)
}

fn failure_context(transition: &feed_publication::Transition) -> &'static str {
    match transition {
        feed_publication::Transition::Regenerated(_) => "server.feed.status_write.regenerated",
        feed_publication::Transition::Pinged(_) => "server.feed.status_write.publication_complete",
        feed_publication::Transition::RetryRegeneration { .. } => {
            "server.feed.status_write.regeneration_retry"
        }
        feed_publication::Transition::RetryPublication { .. } => {
            "server.feed.status_write.publication_retry"
        }
        feed_publication::Transition::DeadLetterRegeneration { .. } => {
            "server.feed.status_write.regeneration_dead_letter"
        }
        feed_publication::Transition::DeadLetterPublication { .. } => {
            "server.feed.status_write.publication_dead_letter"
        }
        feed_publication::Transition::RestartRegeneration(_) => {
            "server.feed.status_write.stale_generation"
        }
        feed_publication::Transition::ResetRegeneration(_) => {
            "server.feed.status_write.missing_cache"
        }
    }
}

/// The phase and outcome of a transition that ends its rows' work.
type Terminal = (&'static str, &'static str);

fn terminal_outcome(transition: &feed_publication::Transition) -> Option<Terminal> {
    match transition {
        feed_publication::Transition::Pinged(_) => Some(("publication", "completed")),
        feed_publication::Transition::DeadLetterRegeneration { .. } => {
            Some(("regeneration", "exhausted"))
        }
        feed_publication::Transition::DeadLetterPublication { .. } => {
            Some(("publication", "exhausted"))
        }
        feed_publication::Transition::Regenerated(_)
        | feed_publication::Transition::RetryRegeneration { .. }
        | feed_publication::Transition::RetryPublication { .. }
        | feed_publication::Transition::RestartRegeneration(_)
        | feed_publication::Transition::ResetRegeneration(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        feed::test_support::assert_context_once,
        test_support::{trace_capture, trace_text},
    };
    use common::ids::FeedEventId;
    use sqlx::Error as SqlxError;
    use storage::{
        FeedEventError, MockFeedEventStorage,
        test_support::{mock_write_scope, mock_write_scope_with_commit_acknowledgement_loss},
    };

    const DELAY: Duration = Duration::from_secs(3);

    fn ids() -> Vec<FeedEventId> {
        vec![FeedEventId::from(1), FeedEventId::from(2)]
    }

    /// Every transition, the context its failure reports, and its terminal event.
    fn transitions() -> Vec<(feed_publication::Transition, &'static str, Option<Terminal>)> {
        let diagnostic = || "private failure detail".to_owned();
        vec![
            (
                feed_publication::Transition::Regenerated(ids()),
                "server.feed.status_write.regenerated",
                None,
            ),
            (
                feed_publication::Transition::Pinged(ids()),
                "server.feed.status_write.publication_complete",
                Some(("publication", "completed")),
            ),
            (
                feed_publication::Transition::RetryRegeneration {
                    ids: ids(),
                    diagnostic: diagnostic(),
                    delay: DELAY,
                },
                "server.feed.status_write.regeneration_retry",
                None,
            ),
            (
                feed_publication::Transition::RetryPublication {
                    ids: ids(),
                    diagnostic: diagnostic(),
                    delay: DELAY,
                },
                "server.feed.status_write.publication_retry",
                None,
            ),
            (
                feed_publication::Transition::DeadLetterRegeneration {
                    ids: ids(),
                    diagnostic: diagnostic(),
                },
                "server.feed.status_write.regeneration_dead_letter",
                Some(("regeneration", "exhausted")),
            ),
            (
                feed_publication::Transition::DeadLetterPublication {
                    ids: ids(),
                    diagnostic: diagnostic(),
                },
                "server.feed.status_write.publication_dead_letter",
                Some(("publication", "exhausted")),
            ),
            (
                feed_publication::Transition::RestartRegeneration(ids()),
                "server.feed.status_write.stale_generation",
                None,
            ),
            (
                feed_publication::Transition::ResetRegeneration(ids()),
                "server.feed.status_write.missing_cache",
                None,
            ),
        ]
    }

    /// Storage that accepts or refuses each transition exactly once, checking
    /// the rows, diagnostic and deadline it is given.
    fn events(refuse: bool) -> MockFeedEventStorage {
        let before = UtcInstant::now();
        let result = move || {
            if refuse {
                Err(FeedEventError::Db(SqlxError::PoolClosed))
            } else {
                Ok(())
            }
        };
        let check = |given: &[FeedEventId], diagnostic: &str| {
            assert_eq!(given, ids());
            assert_eq!(diagnostic, "private failure detail");
        };
        let check_deadline = move |next: UtcInstant| {
            assert!(next >= before.checked_add(DELAY).expect("representable"));
            let latest = UtcInstant::now().checked_add(DELAY).expect("representable");
            assert!(next <= latest);
        };
        let mut events = MockFeedEventStorage::new();
        events
            .expect_mark_regenerated()
            .times(1)
            .returning(move |_, given| {
                assert_eq!(given, ids());
                result()
            });
        events
            .expect_mark_pinged()
            .times(1)
            .returning(move |_, given, _| {
                assert_eq!(given, ids());
                result()
            });
        events
            .expect_retry_regeneration()
            .times(1)
            .returning(move |_, given, diagnostic, next| {
                check(given, diagnostic);
                check_deadline(next);
                result()
            });
        events
            .expect_retry_publication()
            .times(1)
            .returning(move |_, given, diagnostic, next| {
                check(given, diagnostic);
                check_deadline(next);
                result()
            });
        events.expect_dead_letter_regeneration().times(1).returning(
            move |_, given, diagnostic, _| {
                check(given, diagnostic);
                result()
            },
        );
        events.expect_dead_letter_publication().times(1).returning(
            move |_, given, diagnostic, _| {
                check(given, diagnostic);
                result()
            },
        );
        events
            .expect_restart_regeneration()
            .times(1)
            .returning(move |_, given, _| {
                assert_eq!(given, ids());
                result()
            });
        events
            .expect_reset_regeneration()
            .times(1)
            .returning(move |_, given, _| {
                assert_eq!(given, ids());
                result()
            });
        events
    }

    // guard:no-backend — mock store isolates each explicit transition.
    #[tokio::test]
    async fn each_transition_uses_its_own_storage_api_and_terminal_event() {
        let writer = FeedStatusWriter::new(Arc::new(events(false)), Arc::new(mock_write_scope()));
        for (transition, _, terminal) in transitions() {
            let (guard, output) = trace_capture();
            assert_eq!(writer.write(transition).await, Ok(()));
            drop(guard);
            let trace = trace_text(&output);
            assert_eq!(
                trace.matches(r#""message":"feed.event.terminal""#).count(),
                usize::from(terminal.is_some())
            );
            if let Some((phase, outcome)) = terminal {
                assert!(trace.contains(&format!(r#""phase":"{phase}""#)));
                assert!(trace.contains(&format!(r#""outcome":"{outcome}""#)));
            }
            assert!(!trace.contains("private failure detail"));
            assert!(!trace.contains("/feed"));
        }
    }

    // guard:no-backend — mock store refuses each explicit transition.
    #[tokio::test]
    async fn each_failed_transition_is_reported_once_under_its_own_context() {
        let writer = FeedStatusWriter::new(Arc::new(events(true)), Arc::new(mock_write_scope()));
        for (transition, context, _) in transitions() {
            let (guard, output) = trace_capture();
            assert_eq!(
                writer.write(transition).await,
                Err(feed_publication::Failed)
            );
            drop(guard);
            let trace = trace_text(&output);
            assert_context_once(&trace, context);
            assert!(!trace.contains("feed.event.terminal"));
        }
    }

    // guard:no-backend — the write scope loses the commit acknowledgement.
    #[tokio::test]
    async fn an_indeterminate_commit_fails_the_transition() {
        let writer = FeedStatusWriter::new(
            Arc::new(events(false)),
            Arc::new(mock_write_scope_with_commit_acknowledgement_loss()),
        );
        for (transition, context, _) in transitions() {
            let (guard, output) = trace_capture();
            assert_eq!(
                writer.write(transition).await,
                Err(feed_publication::Failed)
            );
            drop(guard);
            assert_context_once(&trace_text(&output), context);
        }
    }

    #[test]
    fn a_deadline_past_the_last_instant_saturates() {
        assert_eq!(deadline(UtcInstant::MAX, DELAY), UtcInstant::MAX);
    }
}
