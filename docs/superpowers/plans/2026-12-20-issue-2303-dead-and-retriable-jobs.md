# Dead and retriable Jobs Implementation Outline

> Execute with dev-cycle-iterate. Outline needed because: the change alters the
> queue's storage concurrency (new deleting sweeps under SKIP LOCKED and the
> no-deadlock order, on both backends), the `RunnerQueue` contract, and the
> telemetry privacy boundary (Collector allow-list, secrets in logs).

Spec: `docs/superpowers/specs/2026-12-20-issue-2303-dead-and-retriable-jobs.md`.

## Execution summary

Storage comes first, starting with the costliest assumption: that a Job can be
deleted by the settlement and by each claim sweep without changing the
no-deadlock order, and that `has_work` matches the claim on both backends. The
runner then turns what storage reports into `job.dead` events. The mail courier
and the reset-request handler come next. The Collector allow-list follows, with
proof on the wire that the fields reach the captured logs and that other
producers are still cut down. The ADR draft, the docs and the follow-up issue
close the work.

#2303 goes first; #2302 waits for it to merge.

## Task outline

### Deliverable A — storage

- [ ] Task 1: an unfulfillable or expired failure deletes the Job at settlement.
  - Contract:
    - `Failure` gains an unfulfillable mark, set through a builder such as
      `Failure::unfulfillable(self)`. A marked failure is terminal whatever its
      class.
    - `Requeued` gains `Dead(FailureClass)`: the Job was deleted, and the class
      is the one that killed it. That is `Expired` when `now` is at or after the
      Job's expiry; otherwise the failure's own class. `Requeued` stays `Copy`.
      `DeadLettered` keeps its name and now means retriable.
    - The death is a fenced delete, as in `take_claimed`. The key's older
      retriable row is left alone.
  - Verification: dual-backend tests in `storage/src/job_queue/store.rs`. An
    unfulfillable `fail` and a `fail` at expiry each return `Dead`, leave no
    row, and leave `has_work` false. The older retriable row of the key is kept.
    An unmarked terminal failure, and a spent one, are still buried with their
    class and diagnostic, and can be redriven.
- [ ] Task 2: a claim kills expired Jobs and reports them.
  - Contract:
    - `RunnerQueue::claim` returns
      `Claimed { jobs: Vec<ClaimedJob>, dead: Vec<DeadJob> }`.
    - `DeadJob` carries `kind`, `version`, `attempts`, the stored payload and
      the last stored diagnostic, in the existing types with a redacted `Debug`.
      It has a public `decode<J>()`, as `ClaimedJob` has. Its class is always
      `Expired`.
    - `LapsedForGood` and `PendingForGood` each split in two. Today each is one
      `bury_chosen` update with a `CASE` (`store.rs` ~367–389), and SQLite has
      no data-modifying CTEs. So each becomes:
      1. a delete of the rows whose expiry has passed, `RETURNING` what
         `DeadJob` needs;
      2. a burial, as `Exhausted`, of those whose attempts are used up.

      Each statement has its own `Condition` and its own `CLAIM_SWEEP` cap.
      Lapsed rows are still settled before pending rows are judged.

    - A new step deletes `dead` rows whose expiry has passed. It is filtered by
      kind and handled version, as `push_handled` is, so rows of versions this
      build does not select stay until prune. It uses SKIP LOCKED, has its own
      cap, and runs last among the sweeps (see Risk checks). It has a matching
      `Condition` in `has_work`.
    - Every `claim` caller follows the new return type. The compiler lists them;
      they include the runner, `storage/src/test_support/job_queue.rs`,
      `test-support/src/lib.rs`, `storage/src/media_manager.rs`, the server's
      test helpers and fixtures, and `store.rs`'s own tests.
    - The ordering paragraph and "a burial meets no other dead letter" in the
      `storage/src/job_queue/mod.rs` module doc name the new deletes.
  - Verification: dual-backend tests showing that each delete kills an expired
    Job, returns it in `dead`, leaves no row, and stops at its cap, while an
    exhausted Job is still buried.
    - `has_work` is true while an expired retriable row of a handled version
      exists, and false once it has been swept. A row of an unhandled version is
      left alone by both.
    - Tests that reach a burial through expiry switch to exhaustion, so the
      burial paths stay covered. In `store.rs`: the expiry tests (~1326, ~1358),
      `one_claim_can_bury_both_…` (~1380), the `"expired"` case (~1467) and
      `successive_claims_bury_more_rows_than_one_claim_may` (~1515). In
      `storage/src/postgres/job_queue.rs`:
      - `a_pending_job_is_not_buried_while_its_key_is_being_buried` (~585);
      - `a_burial_does_not_wait_for_a_redrive_refused_for_a_pending_job` (~831);
      - `a_redrive_and_a_claim_that_buries_do_not_deadlock` (~860).
    - A new PostgreSQL test shows that the dead-row delete passes over a locked
      row and that a claim which deletes does not deadlock against a redrive.

### Deliverable B — runner, courier and handler

- [ ] Task 3: the runner emits `job.dead`.
  - Contract:
    - `Job` gains a required `fn secrets(&self) -> Vec<&str>`, with no default.
      - Every Job implements it: the four mail Jobs, the feed and media Jobs,
        and the test Jobs.
      - `InvitationMail` returns its code; the others return none.
    - The erased handler (`server/src/job_queue/handler.rs`) decodes a
      `&ClaimedJob` or a `&DeadJob` and gives its log form: the payload as JSON
      and the diagnostic, each with every occurrence of the secrets blanked. It
      is `None` when the payload does not decode.
    - The runner module itself (`jaunder::job_queue::runner`) emits `job.dead`
      after the write, for each `Requeued::Dead(class)` it settles and for each
      `DeadJob` a claim returns. The Collector admits the event by that target.
      - The fields are exactly `kind`, `attempts`, `failure`, `diagnostic`,
        `payload` and `committed`.
      - `committed` is false when the write is `CommitIndeterminate`. A claim's
        `CommitIndeterminate` still carries its `dead` list; the runner no
        longer throws it away.
      - The settling path copies the diagnostic before the `Failure` moves into
        the write closure.
      - With no log form, both `payload` and `diagnostic` are left out.
    - `job.attempt.ended` reports outcome `dead` for a confirmed death. An
      indeterminate commit still reports `indeterminate`, and its `job.dead` has
      `committed=false`.
  - Verification: runner tests in `server/src/job_queue/runner.rs` capture the
    events. They cover:
    - a dead settlement and a swept death;
    - a lost commit acknowledgement, through
      `write_scope_with_commit_acknowledgement_loss`, giving `committed=false`;
    - an expired Job reporting `expired`;
    - an `InvitationMail` whose stored diagnostic quotes its code, which appears
      in neither field;
    - an undecodable payload.
- [ ] Task 4: the courier marks rejected sends, and the reset-request handler
      logs requests that match nobody.
  - Contract:
    - `server/src/job_queue/mail/courier.rs` marks only the `Rejected` 5xx
      replies as unfulfillable, and redacts an Invitation code from SMTP
      replies, as it already redacts a token.
    - `server/src/job_queue/mail/reset_request.rs`
      (`jaunder::job_queue::mail::reset_request`) emits
      `password_reset.request.unmatched` with `identifier` and `reason`
      (`no_account` | `no_verified_address`).
    - The WebSub 410 in `feed/publication.rs` stays unmarked.
  - Verification:
    - courier tests: marked and unmarked replies, and code redaction;
    - handler tests for both reasons;
    - the rewritten `server/src/commands/lifecycle/mail_tests.rs` (~296–302,
      ~338–339): rejected mail is dead and logged with its address, and no token
      or Invitation code appears in the trace, the CLI or a diagnostic.

### Deliverable C — Collector, policy and docs

- [ ] Task 5: the fields reach VictoriaLogs, and only there.
  - Contract:
    - `nix/otel-processors.yaml` adds `keep_keys` statements to the log
      statements only. The `spanevent` statements stay as they are, so none of
      these fields reach traces. The keys admitted are:
      - for `jaunder::job_queue::runner`: `kind`, `attempt`, `attempts`,
        `outcome`, `failure`, `diagnostic`, `payload` and `committed`;
      - for `jaunder::job_queue::mail::reset_request`: `identifier` and
        `reason`.
    - The generic `^jaunder::` log statement excludes these two producers, as it
      already excludes the others with their own lists.
    - `POLICY_DIGEST` in
      `tools/repository-policy/src/source_contracts/e2e_collector_config_check.rs`
      is updated to the reviewed value.
  - Verification: a scoped e2e test on the `otel-logs` capture stream.
    - `capturePathViaTool` (`end2end/tests/capture.ts`) learns that stream, and
      the test parses `resourceLogs`.
    - A reset request for an unknown identifier yields an unmatched record with
      `identifier` and `reason`, and a `job.attempt.ended` record with `kind`
      and `outcome`.
    - A test-support seed of an already-expired `InvitationMail`, following
      `seed_dead_letters` (`test-support/src/lib.rs`), is swept by the server's
      runner. Its `job.dead` record carries all six fields, and no Invitation
      code appears anywhere in the capture.
    - A record from another `jaunder::` target, and a span event from the
      runner, still lack the admitted keys.
    - The existing checker tests and the NixOS stack assertions still pass.
- [ ] Task 6: the policy record and the docs.
  - Contract:
    - The ADR draft, written through `jaunder-adr`, as the spec's "Policy
      record" describes. It is projected, through `jaunder-adr-projection`, into
      `docs/ARCHITECTURE.md`: Background jobs, the Password-reset request
      boundary, the retention summary and telemetry.
    - `docs/observability.md`; `CONTRIBUTING.md`'s "No PII in telemetry";
      `CONTEXT.md`'s two terms.
    - The doc comments that the change makes false or incomplete:
      - `storage/src/job_queue/mod.rs`: "None of them is ever traced" (~44), the
        `JobDiagnostic` doc (~223), the `FailureClass` doc (~176), `Job`,
        `RunnerQueue`, `claim`, `fail` and `DeadLetter`;
      - `server/src/job_queue/runner.rs`: `signal_ended` (~303).
    - The follow-up rename issue, filed through `jaunder-issues`.
  - Verification: `dev check` passes, coverage included, and the follow-up
    issue's URL is recorded in the PR.

## Risk checks

- **The no-deadlock order.** In a claim, nothing may wait once the dead-row
  delete holds rows. `bury()` deletes a key's old dead row without SKIP LOCKED,
  so the dead-row delete runs after every burial and superseded-delete. The
  claim's last `UPDATE` cannot wait, so the delete runs just before it. The
  settlement deletes only its fenced row.
- **`has_work` matches `claim`.** Each delete and burial has its matching
  `Condition`, on both backends, with the same kind and version filters. If
  `has_work` reported work that `claim` never does, the runner would poll its
  writer lock for nothing. If it missed work, expired rows would stay.
- **Only expiry kills in a sweep.** Exhausted Jobs stay retriable.
- **Secrets.**
  - Every Job's `secrets` names every secret it stores. The Invitation code is
    blanked from the payload and from any diagnostic, old or new.
  - A diagnostic from an undecodable payload is never logged.
  - The Collector admits only the listed keys, for the two producers, in logs
    alone.
- **Unmarked `rejected` callers.** The WebSub 410, fixtures, seeds and CLI tests
  keep burying with unmarked `rejected`.
