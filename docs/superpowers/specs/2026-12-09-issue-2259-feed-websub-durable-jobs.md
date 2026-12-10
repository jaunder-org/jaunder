# Spec: WebSub regeneration and pings as durable jobs (#2259)

## Outcome

Syndication Feed regeneration and WebSub Publish Pings run as two kinds of Job
on the durable job queue. The separate `feed_events` queue is deleted, along
with its storage, its claim, retry, dead-letter, paging and redrive code, the
worker's draining loop, and `jaunder websub`. Operators see and redrive feed
dead letters on the WebSub page, which still shows each feed's path, and with
`jaunder job-queue`.

## Base and starting point

- The branch stacks on #2238
  (`issue-2227-refactor-mail-deliver-outbound-mail-thro`), which carries account
  mail on the runner from #2262. It is rebased onto `main` once #2238 lands. The
  PR targets `main`.
- The first cut (`808022f34`, saved as branch `issue-2259-first-cut`) was built
  on an earlier #2227 branch. It is the reference for this work, rebuilt on
  #2238's runner rather than rebased.

## Approach

### Job kinds and producers

There are two job kinds, `feed.regenerate` and `feed.publish`. Each payload is
the feed path, and each job is keyed by it.

Every place that inserts `feed_events` rows today enqueues `feed.regenerate`
instead, in its own transaction (ADR-0137). These are:

- Post mutations;
- AtomPub;
- profile changes;
- media changes;
- the bounded post-projection refresh (`storage/src/posts/refresh.rs`);
- the rendered-post code migration. Code migrations run after every SQL
  migration (ADR-0226), so the queue table exists by then. That rebuild
  therefore still regenerates and announces, as ADR-0221 says.

The feed worker loses its draining loop but keeps its scheduled pass:

- At startup it catches up feeds from `feed_urls_needing_catchup`.
- After that, the go-live fan-out (ADR-0027) enqueues `feed.regenerate` in
  bounded `enqueue_many` chunks.

### Key semantics feeds inherit from #2238 (accepted cost)

A kind holds one pending job and one running job per key.

- A newer enqueue replaces the pending job in place. It keeps that job's wait
  and resets its attempts.
- A failed retry gives way to a newer pending job, which takes on the later
  wait.

`feed_events` behaved differently: it inserted a new row, due at once, for every
change. So:

- While a feed's job is backing off, a new change to that feed waits out the
  backoff: up to 2h for regeneration, and up to 24h for publication.
- A feed that keeps changing while it keeps failing does not dead-letter. Its
  job keeps retrying on the kind's schedule.

Both happen only while that feed's work is already failing, and a new change
rarely cures a render or hub failure. The issue's protocol boundary is
unchanged: the hub still receives the same `hub.mode=publish` requests.

### Regeneration handler (inside `perform`)

1. Read the snapshot and render the feed, with no gate and no transaction held.
2. Take the gate. In one short write scope (gate before transaction, ADR-0173),
   run the fenced cache commit, which uses the caller's transaction.
   - If it is committed and the fenced snapshot has a hub, enqueue
     `feed.publish` in the same transaction. A committed generation was current
     when it committed, so its hub is the one to announce to. With no hub,
     nothing is enqueued, keeping ADR-0137's rule that a hubless regeneration
     completes without sending.
   - If the generation is stale, release the gate and repeat from step 1 within
     the same `perform`. This is the loop the read path's cache-miss render
     already runs (`server/src/feed/handlers.rs`). The two share one helper, and
     the deadline bounds it.
3. Return. The runner marks the job done in its own transaction.

### Publication handler (inside `perform`)

1. Read the snapshot and the cached feed. If the feed is missing, enqueue
   `feed.regenerate` and finish.
2. Take the gate and check the generation. If it is stale, enqueue
   `feed.regenerate` and finish.
3. If there is no hub now (it was removed after the regeneration), count
   `no_hub` and finish. If there is no base URL, fail with `MissingBaseUrl`.
4. Otherwise ping through the guard, while holding it.

| Result                                   | Class       | Then                                                                      |
| ---------------------------------------- | ----------- | ------------------------------------------------------------------------- |
| Hub accepts                              | none        | Done                                                                      |
| Hub refuses for good (e.g. 410)          | `Rejected`  | Dead-lettered now, with a diagnostic naming the hub's HTTP status         |
| Retryable, Retry-After                   | `Transient` | The hub's delay, already bounded by the client, replaces the next backoff |
| Retryable, no Retry-After                | `Transient` | The kind's backoff                                                        |
| Snapshot, cache read or generation check | `Storage`   | Backoff                                                                   |
| Gate unavailable or render failed        | `Internal`  | Backoff                                                                   |
| Commit or enqueue failed                 | `Storage`   | Backoff, and the transaction rolls back                                   |

### No commit phase in the runner (decided)

Both handlers write in a short write scope of their own, as mail does. The
runner gains no `commit` step, no outcome type that carries a guard, and no
"declined" completion.

- **Cost accepted:** if the process crashes after the cache write and before the
  job is marked done, the lease lapses and the job runs again. The hub may then
  get a repeated ping, which ADR-0137 accepts. The `feed_events` worker had the
  same window.
- **Rejected alternative:** restore commit/decline. It makes the write and the
  completion exactly-once, but it adds machinery to the generic runner that only
  feeds would use, and it would need a completion fenced against a replaced
  claim.

### Runner additions (generic, runner-only)

- **A schedule per kind.** Each registration carries its own backoff schedule,
  and the runner fills `Selection.attempt_budget` per kind from it. Storage
  already takes a budget per kind. Each feed handler's schedule is a constant
  shared by its registration and its `exhausted` metric. Mail keeps its
  schedule. Regeneration makes 7 attempts (1m, 5m, 30m, 2h, 2h, 2h). Publication
  makes 10 attempts (1m, 5m, 30m, 2h, 4h, 8h, 12h, 24h, 24h).
- **A requested delay.** `Failure` gains an optional retry delay, which replaces
  the backoff for that retry.
- **Shared concurrency (accepted cost).** Concurrency (4), deadline and lease
  stay shared by every kind.
  - One process-wide gate serializes feed jobs. The cost falls on an instance
    with a hub: a large fan-out to a slow hub (5s client timeout each) can fill
    all four slots for about a minute, which delays mail.
  - Every gate wait stays well inside the 2-minute deadline. Hubless instances
    queue no publications.

### The `application` crate is removed (#2218, human decision D7)

Removing `application::feed_publication` empties the crate, so this issue
removes it. That covers:

- the workspace member and the dependency in `Cargo.toml`, and `Cargo.lock`;
- `nix/packages.nix`;
- in `docs/ARCHITECTURE.md`, the member count, the `application` paragraph and
  its table row;
- the ADR index in `docs/README.md`, unless promotion handles it.

A superseding ADR draft (through `jaunder-adr`) records only that the crate was
withdrawn. It replaces the first cut's ADR-0284 addendum, and it is not #2218's
decision on the server's shape. The feed decisions live in the two `server`
handlers.

**Gate at compile time (server API).**

- The publisher guard gains a cache commit that takes the caller's transaction.
  The read path keeps the one that opens its own scope.
- The ping becomes a guard method, or takes `&PublisherFinalizationGuard`.
- Existing transposition doctests (`server/src/websub/contract.rs`) are updated.
- `storage::PublisherStorage` stays public, so this guarantee covers the server
  API, not storage.

### Storage and upgrade

- Migration 0057 first deletes the cached feed of every feed with `feed_events`
  work still pending, so that the feed is rendered again on read with no ping.
  It then drops `feed_events` without converting its rows.
- `comparable_instants` drops `feed_events` from its table lists, and its
  expected counts change accordingly.
- An old backup is restored with the release that wrote it, then upgraded.
- An immutable schema-57 fixture is added to the backup corpus as the one that
  can be materialized. The schema-55 fixture stays as historical evidence, per
  the corpus README.

### Operations

**WebSub page.**

- It lists feed dead letters with their path, through a storage read that
  decodes the key only for the two feed kinds.
- Its redrive accepts only feed-kind ids.
- A redrive that is rejected because the key has newer pending or claimed work
  is reported as such, not as "no longer dead-lettered".

**CLI and maintenance.**

- `jaunder websub` is removed, and `end2end/tests/seed.ts` moves to
  `jaunder job-queue`.
- Maintenance stops pruning `feed_events`, so the `retention.domain=feed_events`
  label goes. Feed dead letters follow job-queue retention.

**Metrics.**

- `feed_queue_depth` keeps its meaning: feed jobs a claim could take now (due
  pending jobs not held back by a live claim of their feed, plus lapsed claims)
  of the two kinds. It reads through a new count method.
- These keep their names and labels:
  - `jaunder.feed.regenerations{ok,error,exhausted}`;
  - `jaunder.feed.regeneration_duration`;
  - `jaunder.feed.websub_pings{success,no_hub,terminal,failed,exhausted}`.
- A missed deadline or a panic never reaches the handler, so `error` and
  `exhausted` do not count those. The runner's job-outcome signals do.
- `no_hub` is now counted only when a hub was removed between regeneration and
  publication, so on a hubless instance the label stays at zero.

### Docs

**ADRs.**

- The job-queue draft replaces its "Deferred to #2259" bullet with what
  happened: a schedule per kind and a requested delay were added, and a commit
  phase was not. It updates the ADR-0164 write-surface count.
- Addenda go to:
  - ADR-0137: the queue, and the key semantics above;
  - ADR-0173: each handler holds the gate through its own write scope or ping;
  - ADR-0167: feed-event retention gives way to job-queue retention.
- Other ADRs that mention feed events (0016, 0092, 0221, 0245) get an addendum
  only where a statement becomes false.

**Other documents.** These are updated:

- `docs/ARCHITECTURE.md`;
- `CONTEXT.md` (its feed-event entries);
- `docs/deployment.md`;
- `docs/observability.md` (queue depth and the retention label);
- `docs/flows/administration.md`;
- `docs/hub-architecture.md`.

The `feed_events` references in
`tools/repository-policy/.../write_transaction_contract_check.rs` are updated
too.

## Acceptance

Run on both backends (`#[apply(backends)]`):

**Regeneration handler.**

- A regeneration caches the feed and enqueues its publication when there is a
  hub, and enqueues nothing without one.
- A stale generation renders again inside the same attempt and commits under the
  new generation.
- Each failure in the class table gives its class and diagnostic. A failed
  enqueue rolls back the cache write.

**Publication handler.**

- A publication pings the composed public URL through the guard.
- Each other case gives its outcome:
  - no hub;
  - a missing cache;
  - an old generation, which enqueues a regeneration;
  - a terminal refusal, which is dead-lettered;
  - a retryable failure, with and without Retry-After;
  - a missing base URL.

**Producers.**

- Each producer above enqueues `feed.regenerate`, including the scheduled
  go-live fan-out, the startup catch-up, the projection refresh and the
  rendered-post code migration.

**Runner.**

- Each kind retries on its own schedule and budget.
- A requested delay replaces the backoff.

**Gate and concurrency.**

- Compile-fail doctests show that neither the transactional cache commit nor the
  ping compiles without the guard.
- Two concurrency tests the first cut dropped are rewritten deterministically,
  with no timeouts:
  - a hub change waits for an open ping;
  - another connection can write during a render or a gate wait.

**Upgrade.**

- 0057 deletes the cached feeds that have pending events, then drops
  `feed_events`.
- The backup corpus tests pass with the new schema-57 fixture.

**Operations.**

- An end-to-end test on the WebSub page lists a feed dead letter with its path
  and redrives it.
- A mail-job id is refused by the page's redrive.

**Removals.**

- No Rust `FeedEvent*` type, no `feed_events()` accessor and no `jaunder websub`
  command remain. Historical migrations, migration tests and the corpus are
  excluded.
- The `application` crate and every reference to it are gone, and the
  superseding ADR draft exists.

**Report on #2218** (D7, item 5). It says:

- whether the compile-time gate guarantee was kept;
- which feed decisions are tested without a database, and which only through
  real backends.

**Gates.**

- `dev validate-no-e2e` is green, and CI is green on the PR.

## Boundaries

- The WebSub protocol is unchanged. Retry timing changes only as described under
  the key semantics.
- No commit/decline phase is added to the runner, and no concurrency per kind.
- #2218 still decides the server's decision/effect shape, and #1420 still
  decides where its decisions live. Removing the crate prejudges neither.
- Password-reset admission (#2260) and media reclaim (#2256) are out of scope.
