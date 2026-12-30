# Issue #2303 — keep only retriable Jobs; delete and log dead ones

## Outcome

A Job that fails is kept only while something can still come of it. A Job with
no future value is **dead**. It is deleted, and one log event records it with
its content, so that operators can count such failures in VictoriaLogs and look
for patterns. A Job is dead when its expiry passes or when its handler declares
the failure unfulfillable; rejected mail is the first such failure. A dead
password-reset request no longer keeps its identifier in the database for seven
days, and a reset request that matches nobody is logged with its identifier.

## Terms

- **Retriable Job**: a Job that failed for good on its own but may still be
  worth something. An operator can inspect its failure, put the cause right and
  redrive it. It is kept for seven days, like today's dead letter.
- **Dead Job**: a Job with no future value. It is deleted, and only its log
  event remains.

`CONTEXT.md` defines both terms and drops "dead letter". The code keeps its
current names until a follow-up issue renames them to "retriable": the stored
`dead` status, `DeadLetterQueue`, `jaunder job-queue dead-letters` and the
WebSub page. Until then, a "dead letter" in the code means a retriable Job.

## Approach and tradeoffs

- **When a Job is dead.** One rule covers every kind.
  - _Its expiry passes._ Each claim already ends pending and lapsed Jobs whose
    expiry has passed; those Jobs are now dead. A failure settled at or after
    the Job's expiry kills it too. A Job that fails before its expiry, and
    cannot run again in time, is kept as retriable while it can still be
    redriven. Once its expiry passes, a new step in each claim deletes it. That
    step runs after the claim's existing sweeps and passes over rows that
    another transaction holds. `has_work` includes the same condition, so the
    two agree. Feed and media Jobs have no expiry, so this never applies to
    them.
  - _Its handler declares the failure unfulfillable._ A `Failure` can be marked
    unfulfillable, and such a failure is terminal. The mail courier marks a
    rejected send (a 5xx reply other than 530, 534, 535 or 538). The class stays
    `rejected`. A WebSub hub's 410 is also `rejected`, but it is not marked, so
    it stays retriable, and so do the fixtures, seeds and CLI tests that bury
    with unmarked `rejected`.
  - Every other terminal or spent failure stays retriable, as now.
- **How it is deleted.** A dead Job is deleted, not buried, so it needs no room
  in the unique index that allows one retriable Job per key.
  - Settlement deletes its fenced row, as completion does.
  - A sweep deletes the rows it chose, as the sweep of superseded Jobs does.
  - The key's older retriable Job is left alone and expires on its own schedule.

  Neither path waits for a second row, so ADR-0286's no-deadlock order holds.
  Prune and redrive do not change.

- **The dead-Job event.** After the write that killed a Job, the runner emits
  one `job.dead` event, from both settlement and the claim. A claim therefore
  also returns the Jobs its sweeps killed. The event's fields are:
  - `kind`, `attempts` and `diagnostic`;
  - `failure`: the class that killed the Job. A Job that dies by expiry, from
    any path, reports `expired`; its last stored diagnostic is still carried.
  - `payload`: the Job's log form (below);
  - `committed`: always present. It is false when the commit was not
    acknowledged; such a commit may or may not have landed.

  A write that rolled back emits nothing. Its Job is claimed again, as
  at-least-once delivery allows, so a rejected mail may be sent again. Counting
  therefore treats `committed = false` as "possibly". `job.attempt.ended`
  reports the settlement's outcome as `dead`.

- **What is logged, and secrets.** Each `Job` type must name its secrets. The
  trait gives no default, so a new kind has to say whether it holds any.
  - Before `job.dead` is emitted, every occurrence of those secrets is blanked
    in both the payload and the diagnostic. This also covers diagnostics stored
    before this change. `InvitationMail` names its code; no other stored payload
    holds a secret, since reset and verification tokens are minted when the mail
    is sent.
  - The courier now redacts an Invitation code from SMTP replies, as it already
    redacts a token, so the stored row does not keep it either.
  - Redaction matches the exact string only. A remote reply that echoed a secret
    altered (folded, encoded or split) would reach the logs. The ADR records
    this residual risk.
  - If a dead Job's payload does not decode, both `payload` and `diagnostic` are
    left out, since serde's error may quote the payload.
- **Reset requests that match nobody.** Such a request completes, and nothing is
  stored. When the handler enqueues no mail, it emits
  `password_reset.request.unmatched` with the `identifier` and a `reason`: no
  account, or no verified address.
- **Getting the fields to VictoriaLogs.** The Collector's privacy processor
  keeps only a fixed list of attribute keys for each producer. For `jaunder::*`,
  it drops everything except the log location. So today even
  `job.attempt.ended`'s `kind` and `outcome` are lost.
  - The processor (`nix/otel-processors.yaml`) admits these three events' fields
    for their producers: the runner and the reset-request handler.
  - Its checker learns them.
  - ADR-0224's discard rule is amended to match.
- **Policy record.** A new ADR draft supersedes:
  - ADR-0286's ban on logging payloads, keys and diagnostics, in favour of
    "operators may see Job content in logs, except secrets";
  - ADR-0286's dead-letter rule, in favour of the retriable/dead split.

  It also amends:
  - ADR-0011's and ADR-0147's ban on email addresses in telemetry, for these
    events;
  - the 2026-12-09 addendum to ADR-0167 on dead-letter retention;
  - ADR-0224, as above.

  `CONTRIBUTING.md`'s "No PII in telemetry" names the exception. How long the
  logs are kept stays at the Collector.

Alternatives considered:

- _A flag per kind that discards all of its failures._ It judged failures by
  their kind rather than by whether they could still be of use.
- _Making the `rejected` class itself dead._ That would also have killed WebSub
  410s, and changed every fixture that buries with `rejected`.
- _Leaving expired retriable Jobs to the daily prune._ It kept them up to a day
  after they stopped being useful.

What this accepts:

- Rejected mail and expired Jobs can no longer be redriven. An expired retriable
  Job stays listed until the next claim sweeps it. While `serve` is down, and
  for kinds or versions this build does not select, it stays listed until prune
  deletes it.
- Email addresses, identifiers as submitted and remote replies reach
  VictoriaLogs. Until #2301's admission limit, how many unmatched events are
  logged depends on unauthenticated input. A password typed into the identifier
  field would be logged as submitted.

## Acceptance

Proof to run (storage tests on both backends):

- **Storage.** A Job dies, leaves no row, and leaves `has_work` false, by each
  path:
  - an unfulfillable `fail`;
  - a `fail` at or after its expiry;
  - the pending and lapsed expiry sweeps;
  - the sweep of an expired retriable Job.

  An older retriable Job of the same key is kept. A spent or terminal failure
  that is not unfulfillable is still kept as retriable, with its class and
  diagnostic. It can be redriven before its expiry, and `has_work` is true once
  that expiry passes. `fail` returns a distinct dead result, and a claim returns
  each Job its sweeps killed.

- **Runner.** A dead settlement and a swept death each emit `job.dead` with
  exactly `kind`, `attempts`, `failure`, `diagnostic`, `payload` and
  `committed`. `committed` is false when the commit acknowledgement is lost.
  - An expired Job reports `expired`.
  - A dead `InvitationMail`'s event contains no code, in the payload or the
    diagnostic, even when the stored diagnostic quotes it.
  - An undecodable payload has neither `payload` nor `diagnostic`.
  - The settlement's `job.attempt.ended` outcome is `dead`.
- **Courier.** Only rejected sends are marked unfulfillable. An SMTP reply that
  quotes an Invitation code is redacted.
- **Handler.** The reset-request handler emits the unmatched event, with the
  identifier, for both reasons.
- **Collector.** The processor check proves that these events' fields survive
  for their producers, and that every other producer is still cut down as
  before.
- **Rewritten tests.**
  - The expiry tests that expect `expired` dead letters: `store.rs`, and the
    PostgreSQL concurrency tests.
  - The serve mail test (`server/src/commands/lifecycle/mail_tests.rs`), which
    expects rejected dead letters and an address-free trace. It now expects
    rejected mail to be dead and logged with its address. It still asserts that
    no token or Invitation code reaches the trace, the CLI or a diagnostic.

Deliverables in the change:

- `CONTEXT.md` terms;
- the ADR draft and its projection:
  - into `docs/ARCHITECTURE.md`: Background jobs, Password-reset request
    boundary, the retention summary and the telemetry sections;
  - into `docs/observability.md`;
  - into `CONTRIBUTING.md`;
- the job-queue module and trait doc comments;
- the Collector config;
- a filed follow-up issue for the rename.

`dev check` passes, coverage included.

## Boundaries

- No schema change and no data migration. After deploy, the first claim sweeps
  expired dead letters that already exist, and logs them as dead. Other existing
  rows, rejected mail included, stay retriable until prune deletes them.
- No renaming of statuses, traits, the CLI or the UI.
- No content on other events. Admission (#2301) and lanes (#2302) are out of
  scope, but #2302 also changes `RunnerQueue::claim` and the runner, so the user
  settles the order of the two branches.
