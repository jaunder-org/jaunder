# ADR-DRAFT: Pre-push runs the workspace tests instrumented under CI's coverage policy

- Status: proposed
- Date: 2026-11-27
- Issue: [#2180](https://github.com/jaunder-org/jaunder/issues/2180)

## Context

Pre-push ran the root workspace's Rust tests plainly (`test-local`). CI ran the
same tests only inside the hermetic coverage producer, then applied the
coverage/CRAP policy. [ADR-0029](../0029-git-enforced-verify-gate.md)'s #1117
supplement left Rust coverage/CRAP out of pre-push because instrumentation and
SQLite/PostgreSQL backend parity are part of its verdict. A coverage gap
therefore passed pre-push and was first reported by CI. From 2026-11-12 to
2026-11-26, 4 of about 98 PRs failed CI on coverage, each costing a 15–18 minute
CI round plus a re-push.

The test run itself is the same cost whether or not it is instrumented. The
instrumented build loses kache, because `cargo llvm-cov show-env` replaces
`RUSTC_WRAPPER`. Running the Nix `coverage` check locally instead would rebuild
every workspace crate instrumented from scratch on each change.

## Decision

`dev prepush` and `dev check` run the root workspace's tests once, instrumented,
on the host, through CI's own verdict chain. That chain is
`pg-run coverage-sandbox emit` into `.xtask/coverage-local`, then
`coverage-sandbox validate-status`, then `coverage-check policy`. It is the same
producer, status gate and source policy as the Nix `coverage` check and
`coverage-gate`. This replaces their plain whole-workspace nextest run, so the
tests still run once. The build uses CI's lean debuginfo profile and its own
target directory (`target/llvm-cov-target`). Focused and bare `dev test-local`
stay plain and kache-backed.

This revises ADR-0029's #1117 supplement for Rust coverage/CRAP. The backend
parity it cited is kept, because the host producer runs both backends under
`pg-run` exactly as the hermetic one does.

The host verdict blocks the push, but it is early feedback, not an authority: CI
still executes coverage for every tested commit and never reuses a local result
([ADR-0192](../0192-split-ci-non-e2e-validation-lanes.md)). A disagreement
between the host and CI on the same tree, beyond the documented environment
differences (devShell toolchain; working tree rather than the filtered coverage
source), is a bug.

## Consequences

- A coverage gap, guard violation or CRAP excess fails `dev prepush` and
  `dev check` locally, before a PR's CI run.
- The first push from a new worktree builds the instrumented workspace without
  kache, and each worktree keeps a second target directory, which `wt remove`
  deletes with the worktree.
- The coverage nextest profile writes JUnit under the workspace's nextest store,
  not a fixed `/tmp` path, so checkouts can run the producer concurrently.
- The host is a second caller of `emit`, so changes to the producer must keep
  working outside the Nix sandbox.
