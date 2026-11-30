# Run feed publication through an application core module (#2217)

## Outcome

Once a group of feed events is claimed, everything the worker decides about it
is decided by a pure Rust module with no database, network or async runtime. The
server only performs the work that module asks for. Publication behaves as it
does today. A report on #2217 says what Crux supplied, what Jaunder had to
write, and which candidate #1420 should use.

Merging this does not adopt Crux; #2218 decides that. The issue says the
dependency is added "on the proof branch only", and #2216 accepts that retained
proof code replaces the production path before adoption. This spec reads them
together: the branch and its dependency merge to `next`, and a "reject" decision
rewrites the slice back.

## Approach and tradeoffs

```text
FeedWorker::tick  (unchanged: timer, go_live_pass, claim, group by path)
   └─ per group: one session + one short-lived core
        core    ── effect ──▶ session   (snapshot, render, gate, commit, ping, status)
        core    ◀─ result ─── session   (what happened)
        … until the core has no more effects; the session then drops its resources
```

**New crate `application`** (host-only,
`docs/adr/drafts/application-core-crate.md`). It depends on `common` and
`crux_core` only; not `storage`, `host`, `sqlx` or `tokio`. A root app composes
modules; `feed_publication` is the first and #1420 adds the next. It owns plain
input types (row id, phase and attempt counts; whether a hub and a base URL are
configured; failure categories; diagnostic text for render and ping only), and
the server maps `FeedEventRecord` and `PublisherSnapshot` into them. Cost: that
mapping is code we maintain.

**Crux `async` commands.** `feed_publication` is one `async` command per group:
it requests an effect, awaits the result, and branches. The model records only
that the command finished. This reads in the order the worker runs today and
uses Crux as intended, so the report's tally is fair to it. Cost: the state
between effects is inside a future, so tests observe it only through the effects
asked for. The alternative, an explicit state machine with one event per result,
keeps that state as plain data but adds an unexpected-event case and leaves Crux
little to do. A scratch probe passed for this form: guard held by the session,
effects performed in emission order, and a core whose request is dropped is
distinguishable from one that finished.

**The session owns what cannot be plain data**: the snapshot, the rendered
`FeedCacheRow` and the publisher gate's guard. Rendering, the fenced cache
commit and the ping are each one opaque effect. The fence comparison therefore
stays in storage, inside the short write transaction, where ADR-0173 puts it.

**Time.** The core emits retry delays (`Duration`), never instants. Handlers
read the clock and keep saturating at `UtcInstant::MAX`.

**Telemetry.** Handlers report errors with today's contexts, render success and
duration, and `feed.event.terminal`. Metrics that record a decision (no hub,
ping outcome, retry, exhausted) are fire-and-forget effects from the core.

**Faults inside the proof.** The command ends with a finished event, and the
core's view reports it, so a session that runs out of effects can tell "done"
from "stopped early". The session also stops if it is asked to use a resource it
does not hold, such as a commit with no rendered row. Both are reported under
one new `report_swallowed` context, the rows are left to their lease, and
nothing panics. The issue says those contexts are unchanged; this one addition
was approved with the spec.

**Crux.** Pin `crux_core =0.20.0`, the newest version cargo resolves.
Apache-2.0, MSRV 1.90; `cargo deny` passed in a scratch crate only. A scratch
probe ran one core per unit of work inside a spawned Tokio task, with no serde
on the types. Not established: yank state from crates.io, advisories at `all`
scope, and whether any other project runs Crux on a server (a small, partial
GitHub search confirmed no case; a proper search precedes the survey). 0.21.0 is
breaking, so the pin will age. Dependencies that exist only on `next` get no
daily advisory scan.

**Simplest credible alternative:** the same pure module with a hand-written loop
and no Crux. It is the null option in the survey and may well be what the report
recommends. It is not built here because #2217 asks what Crux supplies, and a
second implementation would be a parallel path. The report must estimate it
honestly: the module's types and decisions should need little change without
Crux, and the report says what would.

### Provisional choices

Each may be reconsidered before this proof ends; changing one returns to the
user.

- **The gate stays**, held by the session from the cache commit through the ping
  and, as today, until the group ends. The question behind it: if hub changes
  were durable events in the worker's own sequence, would the lock be needed?
  They are not today. The admin page and the CLI process change settings outside
  the worker, so a change could land between commit and ping. Removing the lock
  supersedes ADR-0173 and is out of scope; the report carries the question to
  #2218.
- **One short-lived core per group**, judged once the code can be read.
- **`async` commands**, against an explicit state machine, on the same terms.

### Behavior to preserve

| When                                                                                               | Then                                                                                                                                                                                          |
| -------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Snapshot, gate, cache read, generation check or cache commit fails, or the commit is indeterminate | Retry regeneration for every row, with today's fixed message for that step                                                                                                                    |
| Render fails                                                                                       | Retry only rows in the regeneration phase, with the render error's text                                                                                                                       |
| Publication-only group, cache row missing                                                          | Reset regeneration for every row                                                                                                                                                              |
| Generation is stale                                                                                | Restart regeneration, no retry charged                                                                                                                                                        |
| Cache commit confirmed                                                                             | `mark_regenerated` for regeneration-phase rows only, then publish. A publication-only group checks the generation instead                                                                     |
| `mark_regenerated` fails or its commit is indeterminate                                            | Stop; leave the claim to its lease                                                                                                                                                            |
| No hub                                                                                             | `NoHub` metric, then mark pinged                                                                                                                                                              |
| Hub set, base URL unset (only a publication-only group gets here; otherwise render has failed)     | Retry regeneration for every row, fixed message                                                                                                                                               |
| Ping succeeds                                                                                      | `Success` metric, then mark every row pinged                                                                                                                                                  |
| Ping terminal                                                                                      | `Terminal` metric, then dead-letter publication for every row, with the reason's text                                                                                                         |
| Ping retryable                                                                                     | Retry publication with the reason's text; `Retry-After` overrides the backoff, capped at 24h                                                                                                  |
| A retry budget is exhausted for some rows                                                          | `Exhausted` metric, dead-letter those; then, only if rows remain, `Error` (regeneration) or `Failed` (publication) metric and one retry per attempt count. Exhaustion wins over `Retry-After` |
| A later status write fails or is indeterminate                                                     | Report it with today's context, kind and class; still perform the remaining writes                                                                                                            |

Fixed messages are persisted for storage and gate failures, so no raw storage
error reaches a row. Effects are performed in the order the core emits them.

The snapshot is always requested before the gate, since `snapshot()` may take
the gate itself to repair a malformed hub.

## Acceptance

1. Before any product code: a one-page survey of alternatives and the pin
   evidence are posted as a comment on #2217: licence, MSRV, release cadence,
   server-side use, the `bincode` advisory (RUSTSEC-2025-0141), and the gaps.
   `cargo deny` passes in this workspace.
2. Every row of the table, both backoff schedules, their last attempts and
   mixed-attempt partitions are tested in `application` with no database,
   network or async runtime. Its manifest has none of `sqlx`, `storage`, `host`,
   `tokio`.
3. Tests of the core prove that no path requests a snapshot after the gate, or a
   ping without a preceding successful commit or generation check.
4. Each effect handler (storage, gate, HTTP, telemetry) is tested on its own,
   including its failure and commit-indeterminate outcomes. Both faults are
   tested: a core that has not finished, and a resource the session does not
   hold.
5. On SQLite and PostgreSQL: a hub change during the ping waits for it; a hub
   change before the commit makes the attempt stale and no ping is sent; a write
   on another connection succeeds while a render, gate wait and ping are each
   held open; and a group abandoned before `mark_regenerated`, or after it and
   before the ping, is reclaimed and pinged once its lease has passed (the test
   backdates `claimed_at`). The gate can be acquired after a group finishes,
   faults or is abandoned.
6. `server/tests/feed/feed_worker.rs` passes with its assertions unchanged, as
   does the WebSub ping test in `end2end/tests/feeds.spec.ts`. Every assertion
   in `worker.rs`'s own tests on a message, row set, terminal event, or report
   context survives there or in a core, handler or session test.
7. Handlers take constructor parameters and the session is built per group from
   them; `FeedWorker` gains no bundle. If ADR-0016 conflicts, the report says
   so.
8. The replaced decision and status methods are gone from `FeedWorker`; nothing
   falls back to them. The crate ADR draft and its `docs/ARCHITECTURE.md` text
   land in the commit that adds the crate.
9. The report is posted on #2217: fit questions 1, 3, 4 and 5 of #2216; a tally,
   with line counts, of what Crux supplied and what Jaunder wrote; friction; the
   three provisional choices; the candidate for #1420; and, if warranted, a
   recommendation to stop early.

Items 5, 6 and the gates are proof to run. The report and survey are issue
comments, not checked-in files.

## Boundaries

- Unchanged: timer, claim query, `go_live_pass`, schema, WebSub wire behavior,
  `PublisherService`, and the request-path cache-miss handler.
- #2201 replaces the scheduler in the same file from `main`. This change leaves
  `start` and `spawn_tick` alone so the later sync stays small.
- No typegen, FFI or client use of Crux; no second workflow; no event bus
  between modules. Modules meet only through durable rows (ADR-0137).
- Incompatible behavior, security effects, or a change to an accepted ADR stops
  the work and goes to the user.
