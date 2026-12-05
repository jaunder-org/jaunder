use std::sync::Arc;

use common::{ids::JobId, pagination::PageSize, time::UtcInstant};
use storage::{
    WriteScope,
    job_queue::{self, DeadLetterQueue, JobDiagnostic, JobKind},
};

use super::support;
use crate::cli::DeadLetterCursor;

/// One bounded, stable page of jobs that failed for good, as a deterministic JSON
/// document suitable for scripts.
///
/// # Errors
///
/// Returns an error if the page cannot be read or serialized.
pub(super) async fn dead_letter_page(
    queue: &dyn DeadLetterQueue,
    kind: Option<JobKind>,
    cursor: Option<DeadLetterCursor<JobId>>,
    page_size: PageSize,
) -> anyhow::Result<String> {
    let cursor = cursor.map(
        |DeadLetterCursor { terminal_at, id }| job_queue::DeadLetterCursor { terminal_at, id },
    );
    let page = queue.dead_letters(kind, cursor, page_size).await?;
    let output = DeadLetterPageOutput {
        jobs: page
            .jobs
            .iter()
            .map(|job| DeadLetterOutput {
                id: i64::from(job.id),
                kind: &job.kind,
                attempts: job.attempts.value(),
                terminal_at: job.terminal_at.to_string(),
                failure: job.failure.as_ref().map(AsRef::as_ref),
                diagnostic: job.diagnostic.as_ref().map(JobDiagnostic::as_str),
            })
            .collect(),
        next_cursor: page
            .next_cursor
            .map(|job_queue::DeadLetterCursor { terminal_at, id }| {
                DeadLetterCursor { terminal_at, id }.to_string()
            }),
    };
    Ok(serde_json::to_string(&output)?)
}

/// Atomically redrives the exact selection. One transaction means that a rejected
/// selection redrives nothing.
///
/// # Errors
///
/// Returns an error if the selected jobs cannot be redriven.
pub(super) async fn cmd_dead_letters_redrive(
    queue: Arc<dyn DeadLetterQueue>,
    write_scope: &WriteScope,
    ids: &[JobId],
) -> anyhow::Result<()> {
    let (now, selected) = (UtcInstant::now(), ids.to_vec());
    let outcome = write_scope
        .run(move |transaction| {
            Box::pin(async move { queue.redrive(transaction, &selected, now).await })
        })
        .await?;
    support::require_confirmed_mutation(outcome, "job dead-letter redrive")?;
    println!("redriven={}", ids.len());
    Ok(())
}

#[derive(serde::Serialize)]
struct DeadLetterPageOutput<'a> {
    jobs: Vec<DeadLetterOutput<'a>>,
    next_cursor: Option<String>,
}

/// A failure is absent when this build does not know it. The diagnostic is for the
/// operator, and may quote a payload or a remote reply.
#[derive(serde::Serialize)]
struct DeadLetterOutput<'a> {
    id: i64,
    kind: &'a str,
    attempts: i32,
    terminal_at: String,
    failure: Option<&'a str>,
    diagnostic: Option<&'a str>,
}

#[cfg(test)]
mod tests {
    use storage::job_queue::{
        DeadLetter, DeadLetterPage, FailureClass, JobAttempts, MockDeadLetterQueue,
    };

    use super::*;

    #[tokio::test]
    async fn the_list_is_exactly_the_operator_fields_and_a_stable_cursor() {
        let terminal_at: UtcInstant = "2026-11-30T12:00:00Z".parse().unwrap();
        let dead = |id: i64, failure, diagnostic| DeadLetter {
            id: id.into(),
            kind: "test.letter".parse().unwrap(),
            attempts: JobAttempts::saturating(7),
            terminal_at,
            failure,
            diagnostic,
        };
        let page = DeadLetterPage {
            jobs: vec![
                dead(
                    42,
                    Some(FailureClass::Rejected),
                    Some(JobDiagnostic::bounded("permanent error (550): no \"bob\"")),
                ),
                dead(41, None, None),
            ],
            next_cursor: Some(job_queue::DeadLetterCursor {
                terminal_at,
                id: 41.into(),
            }),
        };
        let resumed = job_queue::DeadLetterCursor {
            terminal_at,
            id: 43.into(),
        };
        let mut queue = MockDeadLetterQueue::new();
        queue
            .expect_dead_letters()
            .withf(move |kind, cursor, _| kind.is_none() && *cursor == Some(resumed))
            .return_once(move |_, _, _| Ok(page));
        let cursor = DeadLetterCursor {
            terminal_at,
            id: JobId::from(43),
        };
        let listed = dead_letter_page(&queue, None, Some(cursor), PageSize::default());
        assert_eq!(
            listed.await.unwrap(),
            r#"{"jobs":[{"id":42,"kind":"test.letter","attempts":7,"terminal_at":"2026-11-30T12:00:00.000000000Z","failure":"rejected","diagnostic":"permanent error (550): no \"bob\""},{"id":41,"kind":"test.letter","attempts":7,"terminal_at":"2026-11-30T12:00:00.000000000Z","failure":null,"diagnostic":null}],"next_cursor":"2026-11-30T12:00:00.000000000Z,41"}"#,
        );
    }
}
