# WebSub regeneration and pings as durable jobs: implementation outline (#2259)

> Execute with dev-cycle-iterate. An outline is needed because the work adds a
> schema migration and changes the order in which the publisher gate, write
> scopes and the job queue are taken. It also replaces a durable queue across
> storage, server, web and CLI.

## Execution summary

The work runs in this order:

1. **Small runner change.** The generic runner gains a backoff schedule per kind
   and a retry delay that a failure can request. Mail behaves exactly as before.
2. **Riskiest assumption, proved early.** The two feed handlers are built and
   registered before any producer uses them. This tests the guard API that takes
   a transaction, and the order in which locks are taken: the gate, then one
   short write scope, then the job inserts. Deterministic concurrency tests
   check it on both backends while `feed_events` still exists, so a design
   problem shows up before the large deletion.
3. **The cut-over, in three commits that each pass the gate:**
   - producers switch, and the old drain and its modules are removed;
   - operator surfaces move to the job queue;
   - `feed_events` is deleted, with migration 0057 and the new corpus fixture.
4. **The `application` crate is removed.**
5. **Documentation, ADRs, and the #2218 report.**

## Task outline

- [x] **Task 1: each kind retries on its own schedule, and a failure can ask for
      its retry delay.**
  - Contract:
    - `Handler::SCHEDULE: Backoffs`, an associated const, so that a handler's
      registration and its own metrics read one schedule. `Registration::new`
      takes it from the handler. The `Backoffs` type and its `attempt_budget`
      and `after` methods become public in `server::job_queue`.
    - The runner fills `Selection.attempt_budget` for each kind from its
      schedule. `give_back` uses the schedule of the claimed job's own kind.
    - `storage::job_queue::Failure` gains `retry_after: Option<Duration>` and an
      `after(delay)` builder. Retrying uses that delay in place of the
      schedule's.
    - The mail handlers use mail's current schedule (`job_queue::mail`'s
      `BACKOFFS`).
  - Verification:
    - `dev test-local -p jaunder -E 'test(/job_queue::/)'`.
    - Two kinds with different schedules each retry and are buried according to
      their own schedule.
    - A requested delay sets `next_attempt_at`.
    - The existing mail tests are unchanged.

- [x] **Task 2: the feed handlers regenerate and publish under the gate (tracer
      bullet, no producers yet).**
  - Contract:
    - `storage::feed_jobs::{FeedRegeneration, FeedPublication}`: the `Job` kinds
      `feed.regenerate` and `feed.publish`. The payload is a `FeedPath`, and
      `new_job()` is keyed by the path.
    - `storage::feed_jobs::enqueue_regenerations(&dyn JobQueue, &mut WriteTransaction, paths, now)`:
      one `enqueue_many` call per transaction. Task 3's producers use it.
    - `PublisherFinalizationGuard` gains
      `commit_cache_in(&self, &mut WriteTransaction, generation, row)` and a
      guarded ping (`ping(&self, &dyn WebSubClient, hub, feed)`). The existing
      `commit_cache` stays, for the read path.
    - The handler holds the guard as an `Arc<PublisherFinalizationGuard>`
      outside `WriteScope::run`, and the closure captures a clone of it. The
      gate is therefore released only after COMMIT; moving the owned guard into
      the closure would release it before COMMIT.
    - One render loop is shared by the read path's cache-miss render and the
      regeneration handler. It runs snapshot, render, gate, then commit, and
      retries on `StaleGeneration`. The commit step is a parameter:
      - the read path passes the `commit_cache` that opens its own scope;
      - the handler passes `commit_cache_in` and `enqueue_many`, which share one
        transaction.
    - The commit step receives the `Arc<PublisherFinalizationGuard>` and the
      snapshot, whose hub decides whether `feed.publish` is enqueued. No clone
      of the `Arc` is kept across a stale retry.
    - The loop's error type keeps snapshot, render, gate and commit failures
      distinct, carrying the commit step's own error. The handler then maps them
      to `Storage`, `Internal`, `Internal` and `Storage`.
    - Regeneration metrics are emitted by the handler, not by the loop, so
      cache-miss reads still count nothing.
    - `server::job_queue::feed::{RegenerationHandler, PublicationHandler}`, each
      with a `SCHEDULE` constant. Both are registered at the composition root.
  - Verification (both backends):
    - The handler tests in the spec's acceptance list, covering each row of its
      class table.
    - Compile-fail doctests: neither the transactional commit nor the ping
      compiles without the guard. The transposition doctests in
      `websub/contract.rs` are updated.
    - Deterministic, timeout-free ports of the four concurrency tests in
      `server/src/feed/publication_operations.rs`:
      - `a_hub_change_waits_for_an_open_ping`;
      - the render and gate-wait writers (lines 667 and 686);
      - `another_connection_writes_during_a_ping`.
    - The metric rules: `exhausted` is counted on the last attempt of the kind's
      schedule, and `no_hub` only when the hub was removed between regeneration
      and publication.

- [x] **Task 3a: every producer enqueues feed jobs, and the old drain is
      removed.**
  - Contract:
    - A crate-private
      `insert_jobs::<DB: JobDialect>(conn: &mut DB::Connection, Vec<NewJob>, now)`
      takes over all of `enqueue_many`'s body: dedupe by key, order by key,
      split into bind batches, and the `REPLACE_PENDING` insert.
      `JobStore::enqueue_many` calls it, and so does the rendered-post code
      migration. The drain repeats the `JobDialect` bounds. There is no second
      hand-written INSERT.
    - Each `Arc<dyn FeedEventStorage>` dependency becomes `Arc<dyn JobQueue>`,
      and each enqueue goes through `enqueue_regenerations`. The producers are:
      - `post_service`, `posts/store`, `account_mutations` (profile and
        licence), `media`, `media_manager`, `atompub/posts`, `web/posts` and
        `web/profile`;
      - `posts/refresh.rs`;
      - `code_migrations/rendered_posts.rs`;
      - the wiring in `server/src/context.rs`.
    - The feed worker's catch-up and go-live fan-out enqueue in chunks of 256
      (`ENQUEUE_CHUNK`). Its draining loop goes in this commit, and with it
      everything only the loop used, so that clippy's `-D warnings` stays green:
      - `server/src/feed/{status,publication_operations}.rs`;
      - the worker's `feed_cache`, `websub` and `statuses` fields, and their
        wiring in `commands/lifecycle.rs` and `context.rs`;
      - the drain-only tests and helpers
        (`server/tests/helpers/websub_capturing.rs` and the drain cases in
        `server/tests/feed/feed_worker.rs`);
      - the `application` dependency in `server/Cargo.toml`.
    - The `migrations.rs` drain tests assert job rows instead of `feed_events`
      rows.
  - Verification:
    - A producer test shows each path enqueues `feed.regenerate`, including the
      go-live fan-out, the catch-up, the refresh and the code migration.
    - `dev test-local -p storage`.
    - `dev test-local -p jaunder -E 'test(/feed|atompub|posts|profile|media/)'`.

- [x] **Task 3b: operators use the job queue for feed dead letters.**
  - Contract:
    - `DeadLetterQueue` gains two operator reads:
      - `feed_dead_letters(cursor, size)`, which decodes the key only for the
        two feed kinds and returns the feed path;
      - `due_count(kinds)`, which counts due pending jobs of the given kinds.
    - `server/src/context.rs` provides `Arc<dyn DeadLetterQueue>`, and its
      context test is updated.
    - The page's web code (`web/src/websub/{api,server,component}.rs`) moves
      from `FeedEventId` to `JobId`, and from a phase selector to a kind
      selector.
    - `DeadLetterQueue::redrive` gains `kinds: Option<&[JobKind]>`, so the kind
      is checked in the same statement. `jaunder job-queue` passes `None`, and
      the WebSub page passes the feed kinds. The census count stays the same.
    - A rejected redrive is shown with the queue's existing generic text, which
      covers "newer work pending". No new rejection variant is added.
    - Test-support seeds feed-kind dead letters in `job_queue`, through the
      `seed-dead-letters` tool and `seed_dead_letters`.
    - `end2end/tests/seed.ts` moves to `jaunder job-queue`, and `jaunder websub`
      (`commands/websub.rs`, the CLI wiring and dispatch) is removed.
    - `feed_queue_depth` reads `due_count` for the feed kinds.
    - The maintenance prune of `feed_events` and its retention label are
      removed.
  - Verification:
    - `dev test-local -p jaunder -E 'test(/websub|commands|maintenance|metrics/)'`.
    - A mail job's id is refused by the page's redrive.
    - `dev e2e-local` on the WebSub dead-letter spec: list with the feed path,
      then redrive.

- [ ] **Task 3c: `feed_events` is deleted.**
  - Contract:
    - These are deleted:
      - the storage trait, its dialect and backends;
      - `common` ids;
      - `storage/src/sql.rs` `FeedEvent*` bridges;
      - `host/src/feed/{event_status,event_phase}.rs`;
      - `host::feed::FeedEventClaimLimit`;
      - backup restore validation and binding.
    - The write-transaction census and `FeedEventDialect` entries in
      `tools/repository-policy/.../write_transaction_contract_check.rs` are
      updated in this commit, along with the sqlx-decode scan.
    - Migration 0057 (both backends) deletes the `feed_cache` rows of feeds with
      unfinished events, then drops the table.
    - `comparable_instants` drops `feed_events` from its table lists, and its
      counts change to match.
    - A new immutable `format-3-schema-57` corpus fixture becomes the
      materializable one, and schema 55 is demoted.
  - Verification:
    - The migration and corpus tests pass under `dev test-local -p storage`.
    - `dev check-no-test`.
    - A search finds no Rust `FeedEvent` symbol, no `feed_events()` accessor and
      no `websub` CLI command outside migrations and the corpus.

- [ ] **Task 4: the `application` crate is withdrawn.**
  - Contract:
    - The crate is removed from the workspace `Cargo.toml` (as a member and a
      dependency), `Cargo.lock`, `server/Cargo.toml` and `nix/packages.nix`.
    - A `jaunder-adr` draft supersedes ADR-0284, recording only that the crate
      was withdrawn.
    - ADR-0284 gets the status change, and `.#adr-promoter -- sync-readme`
      updates the `docs/README.md` index.
    - `docs/ARCHITECTURE.md` gets its projection: the member count, the
      paragraph and the table row. It cites the new draft by its path,
      `docs/adr/drafts/<slug>.md`, in the same commit.
  - Verification:
    - `dev check-no-test` is green.
    - The ADR draft policy checks pass.

- [ ] **Task 5: the docs describe the new path.**
  - Contract (the spec's Docs list):
    - The job-queue draft:
      - its "Deferred to #2259" text is replaced;
      - its ADR-0164 write-surface count changes to match the census changed in
        Task 3c.
    - Addenda to ADR-0137, 0173 and 0167.
    - These ADRs are reviewed, and get an addendum only where a statement became
      false: 0016, 0021, 0090, 0092, 0122, 0163, 0164, 0206, 0213, 0221
      and 0245. ADR-0271 is historical evidence and is left alone.
    - These are updated: `ARCHITECTURE.md`, `CONTEXT.md`, `deployment.md`,
      `observability.md`, `flows/administration.md`,
      `flows/post-authoring-lifecycle.md` and `hub-architecture.md`.
  - Verification:
    - `dev check-no-test`.
    - A search of the non-ADR docs finds no remaining `feed_events` or
      `jaunder websub` prose: `ARCHITECTURE.md`, `CONTEXT.md`, `deployment.md`,
      `observability.md`, `hub-architecture.md` and `flows/*`.
    - `jaunder-adr-projection` confirms that `ARCHITECTURE.md` matches the ADRs.

## Risk checks

**Lock order.**

- The gate always comes before any write scope.
- No transaction spans a render, a gate wait or HTTP.
- Each handler transaction makes exactly one `enqueue_many` call.
- Producers never take the gate.

**Keys and retries.**

- Producers rely on #2238's key rules and add no "due now" override, as the spec
  accepts.
- A stale render loops inside `perform`, so it does not depend on key ordering.

**Hubs.** With no hub, no `feed.publish` is enqueued. Publication still
re-checks the hub under the gate.

**Write surface.** Adding or removing write-transaction methods changes the
ADR-0164 count and the policy check in the same commit.

**Mail.** It keeps its schedule, and the runner's mail tests do not change.

**Backup.** Restore validation stops expecting `feed_events`, and older corpus
fixtures still load through the upgrade.

**Coverage.** New handler and storage code meets the coverage and CRAP gates
(see `coverage-gate.md` if they fail).

**Final gate and report.**

- `dev validate-no-e2e` runs once at ship.
- The server-fn coverage is regenerated once at the end, not mid-cycle.
- The #2218 report is posted at ship.
