# ADR-DRAFT: Dead Jobs are deleted and logged; only retriable Jobs are kept

- Status: proposed
- Date: 2026-12-29
- Issue: [#2303](https://github.com/jaunder-org/jaunder/issues/2303)

## Context

[ADR-0286](../0286-durable-job-queue-in-the-application-database.md) kept every
Job that failed for good as a dead letter for seven days, and banned its
payload, key and diagnostic from traces, logs and metrics. Two things followed.
A Job with no future value, such as mail the relay refused for good or a
password-reset request past its hour, sat in the database for a week holding an
address or an identifier as submitted, and nothing could come of it. And an
operator could not count such failures or look for patterns, because nothing
about them reached the logs.

[ADR-0011](../0011-unified-observability.md) and
[ADR-0147](../0147-decision-path-observability.md) ban email addresses and other
PII from telemetry. [ADR-0224](../0224-native-otlp-process-logs.md)'s Collector
policy keeps, for every `jaunder::*` log producer, only the log location, so
even `job.attempt.ended`'s kind and outcome were dropped before VictoriaLogs.

A password-reset request that matched nobody completed and left no trace at all,
so an operator could not see who was asked for.

## Decision

**Retriable and dead.** A Job that fails is kept only while something can still
come of it.

- A **Retriable Job** failed for good on its own but may still be worth
  something: an operator can inspect its failure, put the cause right and
  redrive it. It is kept for seven days, as ADR-0286's dead letter was. The code
  still names it `DeadLetter`, with status `dead`, until
  [#2325](https://github.com/jaunder-org/jaunder/issues/2325) renames it.
- A **Dead Job** has no future value. A Job is dead when its expiry passes or
  when its handler declares the failure unfulfillable. It is deleted, not
  buried, and one `job.dead` log event records it.
  - _Expiry._ Each claim already ended pending and lapsed Jobs whose expiry had
    passed; those Jobs are now dead. A failure settled at or after the Job's
    expiry kills it. A Job that fails before its expiry and cannot run again in
    time is kept as retriable while it can still be redriven; once its expiry
    passes, a step of the next claim deletes it. Feed and media Jobs have no
    expiry, so this never applies to them.
  - _Unfulfillable._ A `Failure` can be marked unfulfillable, which makes it
    terminal whatever its class. The mail courier marks a rejected send (a 5xx
    reply other than 530, 534, 535 or 538). A WebSub hub's 410 is also
    `rejected` but is not marked, so it stays retriable.
  - Every other terminal or spent failure stays retriable.
- Settlement deletes its fenced row, as completion does. A claim deletes the
  rows it kills, passing over rows another transaction holds; it deletes expired
  retriable Jobs after its burials and its deletions of superseded Jobs, just
  before it claims, since a burial may wait for a retriable row. So ADR-0286's
  no-deadlock order holds. A dead Job takes no place in the unique index of
  retriable Jobs, so the key's older retriable Job is left alone. `has_work`
  includes the same condition as the claim.

This supersedes ADR-0286's rule that a Job that fails for good becomes a dead
letter.

**Job content in logs, except secrets.** Operators may see a Job's content in
logs, except its secrets. This supersedes ADR-0286's ban on logging payloads,
keys and diagnostics. Traces and metrics still carry only the failure class.

- Each `Job` type names its secrets. The trait gives no default, so a new kind
  must say whether it holds any. `InvitationMail` names its code; no other
  stored payload holds a secret, since reset and verification tokens are minted
  when the mail is sent.
- Before `job.dead` is emitted, every occurrence of those secrets is blanked in
  both the payload and the diagnostic, including diagnostics stored before this
  decision. The courier also redacts an Invitation code from SMTP replies, as it
  already redacted a token, so the stored row does not keep it either.
- If a dead Job's payload does not decode, the event carries neither payload nor
  diagnostic, since serde's error may quote the payload.

**The events.**

- `job.dead`, from `jaunder::job_queue::runner`, after the write that killed the
  Job, from settlement and from the claim. Its fields are `kind`, `attempts`,
  `failure` (the class that killed it; `expired` for every death by expiry),
  `diagnostic`, `payload` and `committed`. `committed` is false when the commit
  was not acknowledged, so the death may not have landed. A write that rolled
  back emits nothing; its Job is claimed again.
- `password_reset.request.unmatched`, from
  `jaunder::job_queue::mail::reset_request`, when the request's handler enqueues
  no mail. Its fields are the `identifier` as submitted and a `reason`,
  `no_account` or `no_verified_address`. The request completes and nothing is
  stored.
- `job.attempt.ended` reports a dead settlement's outcome as `dead` when its
  commit was acknowledged, and as `indeterminate` when it was not; that death's
  `job.dead` then has `committed` false.

**Amendments.**

- ADR-0011's and ADR-0147's ban on email addresses and other PII in telemetry
  does not cover `job.dead` or `password_reset.request.unmatched`. It still
  covers spans, span fields, metrics and every other event.
- The 2026-12-09 addendum to
  [ADR-0167](../0167-bounded-transient-data-retention.md) said a Job that failed
  for good became a dead letter kept for seven days. Only a retriable Job is
  kept now; a dead one leaves no row. How long the logs are kept stays with the
  Collector.
- ADR-0224's rule that `jaunder::*` producers keep only their location is
  amended: the Collector keeps `kind`, `attempt`, `attempts`, `outcome`,
  `failure`, `diagnostic`, `payload` and `committed` for exactly
  `jaunder::job_queue::runner`, and `identifier` and `reason` for exactly
  `jaunder::job_queue::mail::reset_request`, in logs only, so that these three
  events reach VictoriaLogs whole. Span events of these producers are cut down
  as before.

Alternatives considered:

- _A flag per kind that discards all its failures._ It judged failures by their
  kind, not by whether they could still be of use.
- _Making the `rejected` class itself dead._ That would also have killed WebSub
  410s, and changed every fixture that buries with `rejected`.
- _Leaving expired retriable Jobs to the daily prune._ It kept them up to a day
  after they stopped being useful.

## Consequences

Accepted costs:

- Rejected mail and expired Jobs can no longer be redriven. An expired retriable
  Job stays listed until the next claim sweeps it; while `serve` is down, and
  for kinds or versions the running build does not select, it stays until prune
  deletes it.
- Email addresses, identifiers as submitted and remote replies reach
  VictoriaLogs, and stay there as long as the Collector keeps logs.
- Until [#2301](https://github.com/jaunder-org/jaunder/issues/2301)'s admission
  limit, how many unmatched events are logged depends on unauthenticated input.
- A password typed into the identifier field is logged as submitted.
- Redaction matches each secret's exact string. A remote reply that echoed a
  secret altered (folded, encoded or split) would reach the logs. This residual
  risk is accepted.
- Delivery is at-least-once, so a death whose write rolled back runs again, and
  a rejected mail may be sent again. Counting treats `committed = false` as
  "possibly".

Other consequences:

- No schema change and no data migration. After deploy, the first claim sweeps
  existing expired retriable Jobs and logs them as dead; other existing rows,
  rejected mail included, stay retriable until pruned.
- A dead password-reset request no longer keeps its identifier in the database
  for seven days.
- `CONTRIBUTING.md`'s "No PII in telemetry" names this exception. A new
  exception needs its own decision.
- The rename of the code's "dead letter" to "retriable" is
  [#2325](https://github.com/jaunder-org/jaunder/issues/2325).

Current state:
[ARCHITECTURE.md, "Background jobs"](../../ARCHITECTURE.md#background-jobs).
