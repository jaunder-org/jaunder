# ADR-DRAFT: The server's application shape: jobs, pure decisions, no Crux

- Status: proposed
- Date: 2026-12-18
- Issue: [#2297](https://github.com/jaunder-org/jaunder/issues/2297)

## Context

Milestone 23 ([#2218](https://github.com/jaunder-org/jaunder/issues/2218)) set
out to decide, from server proofs, whether the decision/effect shape and the
durable job runner should spread through the server. Three proofs reported:

- [#2227](https://github.com/jaunder-org/jaunder/issues/2227) moved account mail
  onto the durable job queue
  ([ADR-0286](../0286-durable-job-queue-in-the-application-database.md)).
- [#1420](https://github.com/jaunder-org/jaunder/issues/1420) made Post update's
  in-transaction decisions one pure function, called inside `WriteScope::run`
  (`storage/src/posts/update_decision.rs`). Post update came out 303 lines
  (5.9%) smaller, mostly because it dropped its per-backend copies. Workflows
  without that duplication would show a smaller or negative change.
- [#2259](https://github.com/jaunder-org/jaunder/issues/2259) moved Syndication
  Feed regeneration and WebSub publication onto the queue, and
  [#2280](https://github.com/jaunder-org/jaunder/issues/2280) removed the
  runner's commit phase and `feed_events`.

Media reclaim ([#2276](https://github.com/jaunder-org/jaunder/issues/2276))
needed nothing new from the queue. The `application` crate of
[ADR-0284](../0284-application-core-crate.md) had already been withdrawn once it
was empty ([ADR-0287](../0287-withdraw-the-empty-application-crate.md)), without
deciding the shape. This records the human decision on #2218 (D8, 2026-12-17),
with its item 6 as amended by D9 (2026-12-18).

## Decision

1. **Deferred work caused by a mutation is a Job kind on the durable job queue**
   (ADR-0286), wherever it needs durability and retry. Today that covers mail,
   feed publication and media reclaim.
   - The Job is enqueued in the transaction of the mutation that causes it.
   - Handlers write in short write scopes of their own. The runner has no commit
     phase, and delivery is at least once.
   - Periodic work stays on scheduled loops
     ([ADR-0282](../0282-scheduled-worker-loop.md)). Offline code migrations
     stay on their queue ([ADR-0226](../0226-offline-code-migration-queue.md)),
     which must drain before any server runs.
2. **Request-driven transactional work separates its decisions from its
   effects.**
   - The decisions are pure functions in the module that owns the workflow,
     called inside `WriteScope::run`, as #1420 did for Post update. They are
     unit-tested with no database, network or async runtime.
   - Job handlers may keep their decisions inline where those interleave with a
     held resource, a write scope and HTTP, as the feed handlers do.
3. **There is no separate decision crate.** ADR-0287's withdrawal stands. A
   crate would need its own ADR, made on evidence across workflows.
4. **Crux has no server role.** This places no constraint on the client:
   [#2216](https://github.com/jaunder-org/jaunder/issues/2216) and
   [#1418](https://github.com/jaunder-org/jaunder/issues/1418) keep the client
   question, and [#284](https://github.com/jaunder-org/jaunder/issues/284) keeps
   Q8 of `docs/hub-architecture.md`.
5. **Modules connect only through durable state,** such as Job rows
   ([ADR-0137](../0137-publisher-side-websub.md)), never through in-memory
   events or a publish/subscribe bus.
6. **Admission.** Cheap admission may reject, without a write, on any fact the
   requester is entitled to learn: its shape, its rate, its own credentials. A
   check whose outcome the requester may not learn must change neither the
   response nor its timing. For password reset, that puts the check in the job.

State lives in the database, with no in-memory model: Jobs carry identifiers,
and handlers re-read current state. Handlers are constructor-injected and
registered at the composition root
([ADR-0016](../0016-dependency-injection-and-appstate.md)).

## Alternatives considered

- **Crux** ([#2217](https://github.com/jaunder-org/jaunder/issues/2217)) added
  20 registry packages and barely used its model and view. It turned a WebSub
  ping without the publisher gate
  ([ADR-0173](../0173-publisher-generation-gate.md)) from a compile error into a
  runtime fault.
- **A decision crate with one effect trait per module** (ADR-0284) needed
  mapping code between storage records and its inputs; #1420 estimated 60 to 100
  lines for Post update alone.
- **apalis** supports both backends and joins an enqueue to the caller's
  transaction. #2227 ruled it out, by reading its code rather than compiling it:
  it acknowledges completion in its own later transaction, stores no backoff,
  and uses a different schema per backend.
- **Nothing else** in #2217's survey met the constraints. Jaunder's own queue
  and runner are about 1,530 non-comment production lines.

## Consequences

- Only review keeps a decision from reaching storage.
- WebSub pings are delivered at least once: a crash between a handler's write
  and its Job's completion can repeat one, which ADR-0137 accepts.
- `storage::PublisherStorage::commit_cache` stays public at the storage level,
  so the fenced cache commit is protected only within `server`'s API.
- Decisions kept inside job handlers are mostly tested only through real
  backends.
- Pure decisions inside the transaction are not yet complete for Post update:
  its stale-title decision is still made outside the lock
  ([#2277](https://github.com/jaunder-org/jaunder/issues/2277)).
- SQLite's write lock is the ceiling, since each claim and each completion is a
  write. It has not been measured.
