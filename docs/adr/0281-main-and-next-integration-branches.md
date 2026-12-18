# ADR-0281: `main` is the release line and `next` carries later work

- Status: accepted
- Date: 2026-11-29
- Issue: [#2204](https://github.com/jaunder-org/jaunder/issues/2204)

## Context

After 1.0, bounded 1.x releases proceed beside work, such as the architecture
proofs, that is not for the current release line and may be rejected. One branch
cannot carry both: either the release waits for the later work or it ships it
unfinished. The ADR promoter, compile cache, performance baselines and scheduled
workflows all assume `main`.

## Decision

`main` is the current release line and keeps all its automation. The long-lived
`next` branch carries later work and is not tied to a version number. `main` is
merged into `next` regularly, through pull requests. `next` reaches `main` only
at convergence, after `main`'s line has its own release branch. Neither branch,
nor a sync branch, is ever rebased or force-pushed.

Making `main` the new line and giving the 1.x release a branch was rejected: it
would forward-port every 1.x change and move the automation.

Each open milestone's description names its base, `Base: main` or `Base: next`,
and an issue takes its milestone's base.

A merge approval is for one base. The first snapshot fixes a watch's base, and a
pull request that later targets another is `stale`, before any other verdict,
`merged` included. The base's own rules and merge-queue runs decide.
`dev pr-land` and `dev pr-cleanup` accept only `main` and `next`. Following a
retargeted pull request was rejected: rules, check progress and queue history
would all have to switch mid-watch.

This extends the merge queue of [ADR-0077](0077-adopt-github-merge-queue.md) to
`next`, and amends [ADR-0087](0087-xtask-github-pr-observation.md) and
[ADR-0171](0171-explicit-post-land-cleanup-command.md), which name `main` alone.

## Consequences

- Only migration numbers on `main` are final. `next` renumbers its own at each
  sync, so databases created on `next` are disposable.
- ADR drafts merged to `next` stay `proposed` until they reach `main`.
- Issues landed on `next` are closed explicitly, and upgrade tests of `next` are
  dispatched by hand.
- Dependencies that exist only on `next` get no daily advisory scan.
- A pull request onto a branch that requires no checks, such as another feature
  branch, is never `ready-to-land`. It used to be judged by `main`'s rules.
- Another long-lived branch needs a code change in the two commands that act.

## Addendum (2026-12-18): `next` is synced by rebase (#2305)

Until 2026-12-18, `main` was merged into `next` through pull requests, and
`next` was never rebased or force-pushed. The stated reason, that a rebase would
stop `main` being an ancestor of `next`, did not hold: a rebase onto `main`
keeps it one by construction. As of
[#2305](https://github.com/jaunder-org/jaunder/issues/2305), `next` is synced by
rebasing it onto `main` and force-pushing it with a lease, and it has its own
ruleset without the non-fast-forward rule
([sync by rebase draft](drafts/sync-next-by-rebasing-onto-main.md)). `main` is
still never rebased or force-pushed, and the rest of this decision stands.
Current state: [ARCHITECTURE.md, "Integration branches"](../ARCHITECTURE.md).
