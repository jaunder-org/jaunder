//! Writes the status transitions the application core decides on.

use std::{sync::Arc, time::Duration};

use application::feed_publication::{Failed, Status};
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
    pub(super) async fn write(&self, status: Status) -> Result<(), Failed> {
        let context = failure_context(&status);
        let terminal = terminal_outcome(&status);
        match self.run(status).await {
            Ok(()) => {
                if let Some((phase, outcome)) = terminal {
                    tracing::info!(message = "feed.event.terminal", phase, outcome);
                }
                Ok(())
            }
            Err(error) => {
                report_storage(context, error.as_ref());
                Err(Failed)
            }
        }
    }

    async fn run(&self, status: Status) -> anyhow::Result<()> {
        let events = Arc::clone(&self.feed_events);
        let now = UtcInstant::now();
        let outcome = self
            .write_scope
            .run(move |tx| {
                Box::pin(async move {
                    match status {
                        Status::Regenerated(ids) => events.mark_regenerated(tx, &ids).await,
                        Status::Pinged(ids) => events.mark_pinged(tx, &ids, now).await,
                        Status::RetryRegeneration {
                            ids,
                            diagnostic,
                            delay,
                        } => {
                            let next = deadline(now, delay);
                            events.retry_regeneration(tx, &ids, &diagnostic, next).await
                        }
                        Status::RetryPublication {
                            ids,
                            diagnostic,
                            delay,
                        } => {
                            let next = deadline(now, delay);
                            events.retry_publication(tx, &ids, &diagnostic, next).await
                        }
                        Status::DeadLetterRegeneration { ids, diagnostic } => {
                            events
                                .dead_letter_regeneration(tx, &ids, &diagnostic, now)
                                .await
                        }
                        Status::DeadLetterPublication { ids, diagnostic } => {
                            events
                                .dead_letter_publication(tx, &ids, &diagnostic, now)
                                .await
                        }
                        Status::RestartRegeneration(ids) => {
                            events.restart_regeneration(tx, &ids, now).await
                        }
                        Status::ResetRegeneration(ids) => {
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

fn failure_context(status: &Status) -> &'static str {
    match status {
        Status::Regenerated(_) => "server.feed.status_write.regenerated",
        Status::Pinged(_) => "server.feed.status_write.publication_complete",
        Status::RetryRegeneration { .. } => "server.feed.status_write.regeneration_retry",
        Status::RetryPublication { .. } => "server.feed.status_write.publication_retry",
        Status::DeadLetterRegeneration { .. } => {
            "server.feed.status_write.regeneration_dead_letter"
        }
        Status::DeadLetterPublication { .. } => "server.feed.status_write.publication_dead_letter",
        Status::RestartRegeneration(_) => "server.feed.status_write.stale_generation",
        Status::ResetRegeneration(_) => "server.feed.status_write.missing_cache",
    }
}

/// The phase and outcome of a transition that ends its rows' work.
type Terminal = (&'static str, &'static str);

fn terminal_outcome(status: &Status) -> Option<Terminal> {
    match status {
        Status::Pinged(_) => Some(("publication", "completed")),
        Status::DeadLetterRegeneration { .. } => Some(("regeneration", "exhausted")),
        Status::DeadLetterPublication { .. } => Some(("publication", "exhausted")),
        Status::Regenerated(_)
        | Status::RetryRegeneration { .. }
        | Status::RetryPublication { .. }
        | Status::RestartRegeneration(_)
        | Status::ResetRegeneration(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::test_support::{assert_context_once, trace_capture, trace_text};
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
    fn transitions() -> Vec<(Status, &'static str, Option<Terminal>)> {
        let diagnostic = || "private failure detail".to_owned();
        vec![
            (
                Status::Regenerated(ids()),
                "server.feed.status_write.regenerated",
                None,
            ),
            (
                Status::Pinged(ids()),
                "server.feed.status_write.publication_complete",
                Some(("publication", "completed")),
            ),
            (
                Status::RetryRegeneration {
                    ids: ids(),
                    diagnostic: diagnostic(),
                    delay: DELAY,
                },
                "server.feed.status_write.regeneration_retry",
                None,
            ),
            (
                Status::RetryPublication {
                    ids: ids(),
                    diagnostic: diagnostic(),
                    delay: DELAY,
                },
                "server.feed.status_write.publication_retry",
                None,
            ),
            (
                Status::DeadLetterRegeneration {
                    ids: ids(),
                    diagnostic: diagnostic(),
                },
                "server.feed.status_write.regeneration_dead_letter",
                Some(("regeneration", "exhausted")),
            ),
            (
                Status::DeadLetterPublication {
                    ids: ids(),
                    diagnostic: diagnostic(),
                },
                "server.feed.status_write.publication_dead_letter",
                Some(("publication", "exhausted")),
            ),
            (
                Status::RestartRegeneration(ids()),
                "server.feed.status_write.stale_generation",
                None,
            ),
            (
                Status::ResetRegeneration(ids()),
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
        for (status, _, terminal) in transitions() {
            let (guard, output) = trace_capture();
            assert_eq!(writer.write(status).await, Ok(()));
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
        for (status, context, _) in transitions() {
            let (guard, output) = trace_capture();
            assert_eq!(writer.write(status).await, Err(Failed));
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
        for (status, context, _) in transitions() {
            let (guard, output) = trace_capture();
            assert_eq!(writer.write(status).await, Err(Failed));
            drop(guard);
            assert_context_once(&trace_text(&output), context);
        }
    }

    #[test]
    fn a_deadline_past_the_last_instant_saturates() {
        assert_eq!(deadline(UtcInstant::MAX, DELAY), UtcInstant::MAX);
    }
}
