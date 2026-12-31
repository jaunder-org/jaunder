# ADR-0286: Durable job queue in the application database

- Status: accepted
- Date: 2026-12-01
- Issue: [#2227](https://github.com/jaunder-org/jaunder/issues/2227)

## Context

Password-reset, email-verification and invitation mail is sent inside the
request that asks for it. A relay that is slow, down or refusing fails the
request or loses the mail, and a reset's response time can show whether an
account exists. This decision adds a durable place for such work to wait, and
#2227 then moves account mail onto it. Milestone 7
([#2216](https://github.com/jaunder-org/jaunder/issues/2216)) set out to show
whether one background-work mechanism could serve more than one kind of work.
#2218 owns that question, and the feed worker and `feed_events` stayed separate.

The work has to be enqueued in the transaction of the mutation that causes it,
so that, for example, an Invitation and its mail commit together or neither does
([ADR-0164](0164-structural-write-scopes-and-mutation-outcomes.md)). Jaunder
runs on SQLite or PostgreSQL with no other service. Moving the queue to an
external broker, such as a Redis-like store, was considered and deferred. It
would have given up transactional enqueue, and nothing yet needed what it would
add.

## Decision

- **Table.** Background work is stored as Jobs in a `job_queue` table in the
  application database, on both backends. Each Job has a kind, a payload
  version, a JSON payload, an optional key and an optional expiry. A finished
  Job is deleted; a Job that fails for good becomes a dead letter.
- **Queue traits.** Three traits in `storage/src/job_queue/` are the only way to
  write to the table, one per caller: producers enqueue through `JobQueue`, the
  runner claims and settles through `RunnerQueue`, and operators and maintenance
  redrive and prune through `DeadLetterQueue`. A caller holds only its own, so a
  producer cannot claim a Job. One store implements all three. Every write takes
  the caller's `WriteTransaction`. The store is not designed to be swapped for
  another.
- **Delivery.** Delivery is at-least-once, so a handler must tolerate running
  twice.
- **Claims and keys.**
  - A claim counts as an attempt and holds a lease. It takes the longest-due
    Jobs first, whatever their kind, so no kind's backlog starves another.
  - A claim is fenced by the row's claim count, which only rises. A claim that
    another has replaced cannot settle the Job.
  - A claim whose lease has lapsed, but that nothing has replaced, may still
    settle it, so that a slow attempt is not repeated needlessly.
  - A kind holds at most one pending and one dead Job per key; partial unique
    indexes enforce both. A newer enqueue replaces the pending Job and keeps its
    wait. A retry gives way to a newer pending Job, which takes on the later
    wait. A later burial replaces the key's dead letter.
  - A kind runs at most one Job per key at a time, with neither a lock nor an
    index on claimed Jobs. A Job is claimed only from pending, and a pending Job
    is neither claimed nor buried while its key has a claimed one. On PostgreSQL
    an enqueue that meets the pending row a claim is taking waits, in the unique
    index's check, for that claim to commit; so a claim that sees the newer Job
    also sees the claimed one. Only a lapsed lease lets two attempts overlap,
    and the fence keeps the older from settling.
  - A burial updates the row in place: it holds the row, deletes the key's dead
    letter, then makes the row dead. Burials of one key never overlap, so it
    meets no other dead letter. A retry deletes its row and a redrive takes its
    dead letter, and each inserts a pending row `ON CONFLICT`, which waits for a
    newer Job of the key and gives way to it rather than failing.
  - On PostgreSQL the queue's operations cannot deadlock one another. Claims,
    redrives' takes of their dead letters and prunes pass over held rows;
    enqueues and redrives take pending places in one (kind, key) byte order;
    settling holds its row before it waits for a dead letter.
- **Runner.** `JobRunner` runs inside the `serve` process. It polls the table
  and runs each claimed Job in its own task. One policy covers every kind: a
  shared concurrency, deadline and backoff schedule, sized for account mail as
  the first user. Handlers are registered at the composition root.
- **Handlers.** A handler only performs: it does the slow, external part with no
  transaction of the runner's open, under a deadline shorter than the lease. The
  runner then completes the Job in a transaction of its own.
- **Deferred to #2259.** Account mail needs none of the following, so they wait
  for the feed-publication port
  ([#2259](https://github.com/jaunder-org/jaunder/issues/2259)), which will add
  what it needs: a handler half that writes in the transaction completing the
  Job, an outcome carried from performing to that write, declining a Job without
  charging the attempt, and a policy per kind.
- **Admission.** Each kind's producer rejects what it cheaply can before
  enqueuing. The runner takes no part. A private fact, such as whether an
  account exists, must not change the response.
- **Failures.** A failure has a class from a closed list and may have a
  diagnostic.
  - The class alone decides whether to retry, and it is all that metrics and
    traces carry. One class covers a failure inside this server itself.
  - The diagnostic is free text of at most 1,024 characters, such as a remote
    reply. It is stored with a retry or a dead letter and shown to operators,
    but never traced, logged or counted, since it may quote a payload or a
    remote reply. No diagnostic text is reduced to a class.
- **Dead letters.** They are kept for seven days. An operator lists and redrives
  them with `jaunder job-queue`.

## Consequences

- Real databases carry a `job_queue` table and the `jaunder job-queue` command.
  Reversing this decision needs a follow-up migration, not a revert.
- Work on the queue survives restarts, and its retries outlast about nine hours
  of a dependency's outage.
- A handler can run more than once for one Job, so its effect can repeat.
- The queue shares the application database's write capacity. On SQLite an idle
  runner reads before it writes, so it does not take the write lock.
- What another kind of work needs from the queue is still open in #2218. The
  #2227 report on that issue lists what a feed-publication port would need
  first.
- A dead letter's diagnostic can quote a payload or a remote reply, so the
  database and `jaunder job-queue` output can hold that much more personal data
  until it is pruned.
- Changing a payload's shape needs a new payload version. A build ignores kinds
  and versions it cannot handle, and leaves them for a build that can.
- The audited write surface of
  [ADR-0164](0164-structural-write-scopes-and-mutation-outcomes.md) grows from
  102 to 109 methods: Dead Letter Queue (2), Job Queue (1) and Runner Queue (4).
  A handler receives no transaction of the runner's.
- Dead letters join the transient surfaces of
  [ADR-0167](0167-bounded-transient-data-retention.md). Database maintenance
  deletes them seven days after they terminate, against the same frozen instant,
  and reports a failure without the database's text. Pending and claimed Jobs
  are work, not retained data.

## Addendum (2026-12-09): feed work moved onto the queue (#2259)

As of [#2259](https://github.com/jaunder-org/jaunder/issues/2259), Syndication
Feed regeneration and WebSub publication ran on this queue, as the kinds
`feed.regenerate` and `feed.publish`, and `feed_events` was dropped.

- The port added two things to the runner: a backoff schedule per kind, which
  also set each kind's attempts, and a delay a failure could request in place of
  its kind's next wait, such as a hub's `Retry-After`. Concurrency, deadline and
  lease stayed shared. Mail kept about nine hours of retries; feed regeneration
  got about six and a half, and WebSub publication about three days.
- It added no phase that wrote in the completing transaction, no outcome carried
  into it, and no decline that spared the attempt, which the Decision above had
  deferred to it. Each feed handler wrote in a short write scope of its own
  while it held the publisher gate
  ([ADR-0173](0173-publisher-generation-gate.md)). A crash after that write and
  before completion ran the Job again; ADR-0137 accepted the repeated ping. A
  commit phase would have made the write and completion exactly-once, but only
  feeds would have used it.
- Because a newer enqueue kept the replaced Job's wait, new work for a key that
  was backing off waited out that backoff, and a key that kept getting new work
  while it kept failing never became a dead letter.
- Shared concurrency meant a burst of slow feed jobs, which the gate serialized,
  could fill the runner's slots and delay mail.
- The WebSub page listed the feed kinds' dead letters with their feed path and
  redrove only those kinds.
- The audited write surface of ADR-0164 lost `feed_events`'s twelve methods, so
  the census held 97.

Current state: [Background jobs](../ARCHITECTURE.md#background-jobs).

## Addendum (2026-12-18): #2218 decided

The Context's "#2218 owns that question" and the Consequence that left other
kinds of work open in #2218 were decided on 2026-12-17
([server application shape](0292-server-application-shape.md)). Deferred work
caused by a mutation became a Job kind on this queue wherever it needed
durability and retry; periodic work stayed on scheduled loops and offline code
migrations on their own queue. The Admission rule above was restated: a producer
may reject without a write on any fact the requester is entitled to learn, and a
check whose outcome the requester may not learn changes neither the response nor
its timing, so for password reset it runs in the Job.

Current state: [Background jobs](../ARCHITECTURE.md#background-jobs).

## Addendum (2026-12-29): dead Jobs deleted and logged; content logged except secrets (#2303)

As of [#2303](https://github.com/jaunder-org/jaunder/issues/2303), two rules of
the Decision above were superseded
([dead and retriable Jobs](drafts/dead-and-retriable-jobs.md)):

- The rule that a Job that failed for good became a dead letter gave way to a
  split. A Job whose expiry had passed, or whose handler declared its failure
  unfulfillable, was dead: it was deleted, at settlement or by a claim, and
  logged as `job.dead`. Rejected mail was the first unfulfillable failure. Every
  other Job that failed for good was a retriable Job, kept for seven days as
  before; the code still called it a dead letter.
- The ban on tracing, logging or counting payloads, keys and diagnostics gave
  way to "operators may see Job content in logs, except secrets". Each Job type
  named its secrets, which were blanked before `job.dead` was emitted. Traces
  and metrics still carried only the failure class.

The rest of this decision, the no-deadlock order included, was unchanged.

Current state: [Background jobs](../ARCHITECTURE.md#background-jobs).

## Addendum (2026-12-31): each kind got its own runner slots (#2302)

As of [#2302](https://github.com/jaunder-org/jaunder/issues/2302), a claim no
longer took the longest-due Jobs first whatever their kind, and the runner's
concurrency was no longer shared by every kind
([each Job kind has its own runner slots](drafts/job-kinds-have-their-own-runner-slots.md)).
Each kind had four slots of its own. A poll's one claim took up to each kind's
free slots, the longest due first within the kind, and left out a kind with no
free slot. The deadline, lease and poll interval stayed shared, and the
no-deadlock order was unchanged.

Current state: [Background jobs](../ARCHITECTURE.md#background-jobs).

<!--
Shipping an ADR includes updating docs/ARCHITECTURE.md (and CONTEXT.md when
the ubiquitous language changes) in the same change — the view is the home
of current truth. Later addenda to a shipped ADR are written in past tense
("as of <date>, Y held; current state: ARCHITECTURE.md §Z"), never as
present-tense patches: an ADR is an immutable event. See
docs/adr/0127-architecture-view-materialized-from-adrs.md.
-->
