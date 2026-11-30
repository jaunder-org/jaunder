# Feed Publication Core Implementation Outline

> Execute with dev-cycle-iterate. Outline needed because: a durable crate
> boundary, and concurrency rules (the publisher gate, the generation fence and
> lease recovery) that are easy to break while moving the sequencing.

## Execution summary

One path works first: a regenerated feed, committed and pinged, with the real
publisher gate held by the session on both backends. That tests what the scratch
probe could not (real storage, the real lock, our lints, coverage and the Nix
builds) before the rest is written. Then the core gets every decision, the
production worker switches over in one step, and the concurrency and recovery
proofs run against the switched worker. The spec owns scope and the behavior
table.

## Task outline

- [ ] Task 1: One path through a real core and a real gate
  - Contract: crate `application` with root app, module `feed_publication`, pin
    `crux_core =0.20.0`. The root owns the one `Event` and one `Effect` enum;
    the module exposes a function from the group's input to a Crux command. The
    root's view says whether the group finished. ADR draft and
    `docs/ARCHITECTURE.md` text land in the commit that adds the crate. The
    session starts under `#[cfg(test)]` in `server/src`, with `application` as a
    dev-dependency, since production does not call it yet; task 3 promotes it.
    Fire-and-forget effects are never resolved. If Crux refuses a resolve, the
    session gets no further effects and the group surfaces as "stopped early"
    (Crux itself asserts on this in debug builds).
  - Verification: a runtime-free core test; on both backends, a hub change waits
    while the ping is held open and succeeds after it. Clippy, coverage, doctest
    ownership, `cargo deny` and the Nix builds accept the crate with no new
    `#[allow]`, `#[expect]` or `cov:ignore`. If one is needed, stop and ask.
- [ ] Task 2: Every decision in the core
  - Contract: effects carry row ids, retry delays and diagnostic text as the
    spec states; fixed messages and both backoff schedules move here. Retries
    are emitted in attempt order, where today's map order is arbitrary. The body
    has one exit, followed by one finished event. The test-only session keeps
    compiling with a messaged `unreachable!` for effects it does not yet
    perform; task 3 removes it.
  - Verification: acceptance 2 and 3, with no database, network or async
    runtime. Every row of the behavior table ends finished, including a failed
    `mark_regenerated`.
- [ ] Task 3: The worker runs on the core
  - Contract: depends on tasks 1 and 2. Handlers for storage, gate, HTTP and
    telemetry with constructor parameters; a session per group. The session loop
    takes the core it drives, so fault tests can pass a misbehaving one without
    a production branch. The old decision and status methods are deleted in the
    same commit. `go_live_pass`, the claim, `start` and `spawn_tick` are
    untouched.
  - Verification: acceptance 4, 6 (the Rust part), 7 and 8. An inventory, made
    before any deletion, lists each assertion on a message, row set, terminal
    event or report context in `worker.rs`'s tests and where it now lives; it
    goes in the PR, not the tree.
- [ ] Task 4: Concurrency and recovery proofs
  - Contract: none.
  - Verification: acceptance 5 on both backends; the WebSub ping test in
    `end2end/tests/feeds.spec.ts`, scoped.
- [ ] Task 5: Report and cleanup
  - Contract: enduring text in `docs/ARCHITECTURE.md` matches the result.
  - Verification: the report answers every item in acceptance 9 and is posted on
    #2217; the spec and outline are deleted in a final commit after the
    conformance review.

Review deliverables: tasks 1 and 2 (the core), task 3 (the cutover), task 4
(proofs), task 5 (report). After task 3 the code's shape is visible, so the
three provisional choices come back to the user there.

## Risk checks

- The snapshot is never requested while the session holds the gate.
- The gate is released when a group finishes, faults or is abandoned.
- No database transaction is open across render, gate wait or HTTP.
- Metrics and status writes keep today's order; a failed status write does not
  stop later ones.
- A raw storage error never reaches a persisted diagnostic.
- `application`'s manifest gains none of `sqlx`, `storage`, `host` or `tokio`.
- The new crate is registered in root `Cargo.toml`, `nix/packages.nix`,
  `tools/doctests/src/roots.rs`, the crate table and member count in
  `docs/ARCHITECTURE.md`, and the root lists of the `tools/repository-policy`
  source contracts, where lint suppression matters most: omitting it fails
  nothing and leaves the crate unscanned.
- Emission order is tested with more than one effect pending.
