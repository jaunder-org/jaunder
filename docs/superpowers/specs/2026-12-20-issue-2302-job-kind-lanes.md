# Issue #2302: each Job kind has its own runner slots

## Outcome

A backlog of one Job kind can no longer hold up the others. Each kind has four
runner slots of its own, so mail keeps moving during a Syndication Feed fan-out,
and feeds keep moving during a mail burst. The bound is this: a kind's
longest-due claimable Job is claimed on the first poll at which that kind has a
free slot, whatever the other kinds hold.

## Today

`JobRunner` polls once a second. It claims up to `4 − in flight` Jobs in one
write transaction, the longest due first whatever their kind
(`ORDER BY next_attempt_at, id`). A backlog of one kind that is older than
everything else therefore takes every slot. For example, `feed.publish` Jobs
waiting one by one on the publisher gate each hold a slot, and #2280 records
that this delays mail by about a minute.

## Approach and tradeoffs

- **Slots per kind.** Each registered kind gets `SLOTS_PER_KIND = 4` slots, one
  runner-wide constant that replaces `CONCURRENCY`.
  - Each kind's slots are a `tokio::sync::Semaphore`. A claimed Job's task holds
    one owned permit and drops it when the attempt ends, however it ends,
    including early returns and storage errors. A slot cannot leak.
  - No kind gets less throughput than today: 4 slots, claimed per poll.
- **The cost: a higher concurrency ceiling.**
  - The total rises from 4 Jobs at once to 4 × kinds, which is 28 with the 7
    kinds today. It is reached only when every kind is busy at once.
  - That allows up to 12 SMTP sends at once across the three sending mail kinds.
  - It also allows up to 28 settle writes, plus the handlers' own write scopes,
    competing for SQLite's single writer, which gives each a 5-second
    `busy_timeout`, and for the connection pool, alongside request writes.
  - Nothing here has been measured. It is the accepted cost.
- **One claim, with a limit per kind.** `Selection` gains `limit`, the free
  slots of its kind, and that replaces `RunnerQueue::claim`'s `free` argument.
  - The runner passes `has_work` and `claim` only the kinds with a free slot, so
    the two still answer for the same arguments.
  - A poll still makes one read, then at most one write transaction. In it, the
    settling sweeps (with #2303's kill of expired Jobs) run once over the
    selections passed in, as they do now. Then one claim statement per selection
    takes up to its limit, the longest due first within the kind.
  - A claim with no selections does nothing, and a selection with a limit of 0
    claims nothing (`RowLimit` would otherwise round 0 up to 1).
- **Why per-statement claims stay safe.** Per-key exclusion, fencing, leases and
  `SKIP LOCKED` are per row, and a key never spans two kinds. So no statement
  meets a row that an earlier statement in the same transaction has locked, and
  ADR-0286's deadlock argument holds. Combining the kinds into one windowed
  statement would lose `FOR UPDATE SKIP LOCKED` on PostgreSQL.
- **A full kind is not swept until a slot frees.** Its sweepable rows are never
  claimable, and a lapsed-and-superseded row only holds back its own kind's key.
  Slots free within the 2-minute deadline plus settling, so sweeps are delayed,
  never starved. A full kind's backlog also opens no write scope, so a runner
  that has nothing else to claim stays off SQLite's writer lock.
- **Claims stay on the poll.** A slot that frees up is filled at the next poll.
  Waking the poll whenever a Job ends would add a write per Job during exactly
  the floods this addresses, and throughput is not this issue's goal.
- **Shutdown is unchanged.** One `TaskTracker` still holds every Job in flight,
  and drain waits for all of them after the poll stops.

Rejected alternatives, which the ADR records:

- **Slots per group** (mail / feed / media): every handler would need a group
  label, and kinds within one group could still starve each other.
- **A runner, or a claim call, per kind:** it needs no storage change, but it
  costs up to 7 reads and 7 write transactions per poll instead of 1 of each.
- **Reserved plus shared slots:** needs a two-phase claim.
- **A rotating fair claim:** carries state between polls and gives no hard
  bound.
- **A slot count per kind** (`Handler::SLOTS`): a setting no kind needs yet.

## Record

- A numberless draft,
  `docs/adr/drafts/job-kinds-have-their-own-runner-slots.md`, holds this
  decision and the rejected alternatives.
- ADR-0286 gets a past-tense addendum. It records that "longest-due first,
  whatever their kind" and the shared concurrency gave way to per-kind slots,
  and it points to the draft.
- `docs/ARCHITECTURE.md` "Background jobs", in the **Runner** paragraph and the
  feed-delay sentence, describes the slots and cites the draft.
- The doc comments that state the old rule are updated: `RunnerQueue::claim` in
  `storage/src/job_queue/mod.rs`, and `choose` in `store.rs`.
- The prose says "slots"; "lane" is avoided, because ARCHITECTURE.md already
  uses it for CI and e2e lanes.

## Acceptance

Proof to run:

- **Storage, both backends.** Kind A has a due backlog larger than its limit and
  older than everything else; kind B has one due Job. One claim takes exactly
  A's limit of A, and B's Job. This replaces
  `claims_take_the_longest_due_jobs_whatever_their_kind`.
- **Runner, both backends.** With every slot of kind A in flight and blocked, a
  poll claims and runs a due Job of kind B, and A's next Job waits until one of
  A's own slots frees. This reworks
  `no_more_jobs_run_at_once_than_the_concurrency`.
- **Runner, slot release.** After attempts end as completed, retried,
  dead-lettered, claim lost and storage error on settle, the kind's slots are
  all free again.
- **Runner, idle poll.** A full kind with no other work opens no write scope (an
  extension of `a_poll_that_finds_no_work_opens_no_write_scope`).
- **Runner, constant.**
  `jobs_run_four_at_once_within_a_deadline_shorter_than_the_lease` asserts
  `SLOTS_PER_KIND`.
- `dev test-local -p storage -p jaunder` passes, and `dev check` is clean.

Deliverables to commit: the code, the tests, the draft ADR, the ADR-0286
addendum and the ARCHITECTURE.md projection.

## Boundaries

- No change to the poll interval, lease, deadline, backoff or admission.
- No change to the queue tables or migrations.
- Test fixtures that claim keep their `claim(selections, n, now)` shape by
  setting `n` as each selection's limit. `job_selection` selects one Job at a
  time (`limit: 1`); direct claim calls that need more set their own.
- #2272 and #2273 also touch the runner; they are not folded in.
