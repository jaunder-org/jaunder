# Issue #2271 — settle a failed job through one `fail` method

## Outcome

`RunnerQueue` settles a claimed job through `complete` and `fail` only. The
store, not the runner, decides whether a failed job becomes a dead letter. Rows,
statuses, failures and `job.attempt.ended` outcomes stay the same.

## Approach and tradeoffs

- **One method.** `retry` and `dead_letter` are replaced by
  `fail(transaction, job, failure, next_attempt_at, now) -> Requeued`. It buries
  the job when `failure.is_terminal()` or the job is spent by `next_attempt_at`.
  Otherwise it returns the job to pending, and gives way to a newer pending job
  of its key exactly as `retry` does today. The terminal check comes first, as
  it does now in the runner. So a terminal failure is buried even when a newer
  job of its key is pending. The SQL is unchanged; only the existing branch
  moves into `JobStore`.
  - The doc comment keeps `dead_letter`'s rule: a keyed dead letter replaces the
    one before it.
  - The two spans become one, `storage.job_queue.fail`. Nothing reads the old
    span names. Which way a failure went still shows in the `job.attempt.ended`
    outcome.
- **Runner.** `JobRunner::give_back` calls `fail` and no longer branches. The
  outcomes it reports (`retried`, `superseded`, `dead_lettered`) are mapped from
  `Requeued` as they are now.
- **Fixtures that make dead letters.** A fixture that buried a job by calling
  `dead_letter` now calls `fail`, so its failure must be terminal: a transient
  failure on a fresh job is now a retry. Each fixture checks that the job really
  was buried.
  - The public `bury` keeps its `failure` parameter. When `fail` succeeds,
    `bury` asserts that it returned `DeadLettered`.
  - The storage `Fixture` burial helpers do the same, and only on success. A
    claim-lost or database error still reaches `assert_lost`, `assert_db` and
    the PostgreSQL `hold`/`block` helpers unchanged.
  - Callers that passed a non-terminal class now pass `Rejected`:
    `Fixture::bury_letters`, `feed_jobs.rs` (`Internal`), and the parcel burial
    in `store.rs`. Two tests assert that class and change to `Rejected`
    (`store.rs` and `postgres/job_queue.rs`, one each). The spent-retry test
    keeps `Transient`, because its job is spent.
  - test-support's `seed_dead_letters` uses `Rejected`, which is always
    terminal, so it needs no runtime check (that line could never run, and the
    coverage gate measures every line). Its own test already lists every seeded
    job as a dead letter. The e2e WebSub fixture's class therefore changes from
    Transient to Rejected; no e2e test reads it.
- **No more `MockRunnerQueue`.** It has three users, and all move to the real
  store. `automock` is then removed from `RunnerQueue`.
  - The two runner tests run on both backends. The no-work test keeps
    `mock_write_scope()` as a tripwire: a claim that went past `has_work` would
    fail on the mock transaction. It also registers one kind against an empty
    store, so that `has_work` is really asked.
  - `idle_job_runner` in the `serve` lifecycle tests takes a `&StorageFactory`
    and uses its `runner_queue()`. The test that dropped its factory now keeps
    it.
- **Write-surface census (ADR-0164).** The census now lists `RunnerQueue` as
  `claim, complete, fail`, so the total drops from 97 to 96. That changes:
  - in the census check: its doc comment, the method list and its count
    assertion;
  - in `docs/ARCHITECTURE.md`: "exactly 97", "Runner Queue (4)" and "97-method
    list".

  ADR-0286's counts record history and stay as they are.

Simplest alternative: keep `dead_letter` for the fixtures. Rejected, because the
issue's aim is one place for the dead-letter rule, and only test code would
still need the method.

## Acceptance

- `RunnerQueue` declares `has_work`, `claim`, `complete` and `fail`, and has no
  `automock`. Nothing in the workspace names `MockRunnerQueue`.
- The existing store and runner tests of terminal, spent, superseded and retried
  jobs move to `fail` and pass on both backends.
- In the stale-claim test, `fail` with a transient failure and with a terminal
  one both report `ClaimLost`.
- A new store test: a terminal failure on an unspent job is `DeadLettered`
  straight away, and keeps its class and diagnostic. A newer pending job of its
  key stays pending.
- `dev check` passes, including the census and coverage.

## Boundaries

- No change to the SQL, the schema, the retry policy (backoffs, budget, lease)
  or the `Requeued` variants.
- No ADR text changes. Only the current counts in ARCHITECTURE.md change.
