# Issue #2180: pre-push runs the workspace tests instrumented, under CI's coverage policy

## Outcome

`dev prepush` and `dev check` run the root workspace's Rust tests once,
instrumented, and then apply the coverage/CRAP policy that CI applies. An
uncovered line, a guard violation or a CRAP score over the threshold now fails
pre-push, so the PR's CI run no longer reports it first. Focused
`dev test-local <nextest args>` and bare `dev test-local` stay plain and keep
using kache.

## Approach and tradeoffs

The host reuses CI's coverage verdict chain, using the same three components in
the same order:

| Step             | CI (`dev coverage`)                                     | Host (`dev prepush`, `dev check`)                          |
| ---------------- | ------------------------------------------------------- | ---------------------------------------------------------- |
| Producer         | Nix `coverage`: `pg-run coverage-sandbox emit --out …`  | `pg-run coverage-sandbox emit --out .xtask/coverage-local` |
| Hard status gate | Nix `coverage-gate`: `coverage-sandbox validate-status` | the same subcommand, on the host's `status.json`           |
| Source policy    | `coverage-check policy --out .xtask/gcroots/coverage`   | `coverage-check policy --out .xtask/coverage-local`        |

Both sides use the same `coverage-sandbox` package. It owns profile cleanup
(`cargo llvm-cov clean --profraw-only`), the census, the instrumented
`nextest run --profile coverage`, population reconciliation and the
text/LCOV/CRAP reports, so the host cannot drift from CI's definition. `dev`
builds the package as a tool step, as it already does for `coverage-check`.

The host producer runs inside test-local's existing host-artifacts lock, against
the same verified CSR bundle (CSR admission and `.#csrBundle`, as today). The
producer step sets exactly `CFLAGS` (as test-local's Cargo steps do),
`JAUNDER_CSR_BUNDLE_DIR` (the resolved bundle root) and CI's lean profile,
`CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`. Instrumented line
coverage does not use DWARF, and the lean profile is what keeps CI's
instrumented build small. It also sets
`CARGO_TARGET_DIR=<checkout>/target/llvm-cov-target`, because
`cargo llvm-cov show-env` otherwise builds in `target/` over the plain build
(found on the first real run, 2026-11-27). `emit` itself sets
`JAUNDER_TEST_EXECUTABLE` to the census's instrumented `jaunder`, so the
whole-workspace path no longer needs the plain `image-worker` build or the
separate `nextest-build` step. Both stay for focused and bare `dev test-local`.
Before `emit` runs, the step empties `.xtask/coverage-local`, as Nix starts from
an empty `$out`, so a run that dies early cannot leave the previous run's
evidence behind. The step also attaches the producer's stage spans (build, test
run, reports) from `status.json`, as CI's step does.

**One producer change, for host concurrency.** The `coverage` nextest profile
currently writes JUnit to the fixed `/tmp/jaunder-coverage-junit.xml`, which is
the only fixed path two worktrees would share. The profile will use a relative
path instead. nextest resolves it under its store, which stays at the
workspace's `target/nextest/` even when `CARGO_TARGET_DIR` moves the build
(probed 2026-11-27 with `CARGO_TARGET_DIR` set). So `emit` reads
`target/nextest/coverage/junit.xml` relative to the workspace root it runs in,
and its stale-file removal and diagnostics copy are otherwise unchanged. If the
file is not where `emit` expects it, the run already fails red ("invalid JUnit
census"). The unused `coverage-worker-{1,2}` profiles, which also write fixed
`/tmp` paths, are deleted.

**Alternatives rejected.**

- _Run the Nix `coverage` check in pre-push (`coverage_workflow()`, which
  `validate-no-e2e` already uses)._ This needs no new code and is the identical
  derivation. However, crane rebuilds every workspace crate instrumented from
  scratch on each change, with no incremental build. That is the issue's
  measured cold instrumented build (198–249 s) on every push, compared with
  about 77 s warm on the host, so every push costs about 2–3 minutes more. The
  host route accepts a small, documented difference in environment in exchange
  for that time.
- _Reimplement the producer steps in `tools/dev`._ This would give two
  definitions of the census, reconciliation and reports, which is the drift the
  issue forbids.
- _Teach the policy to read the plain run's output._ The plain run produces no
  profile, so this is not possible without instrumenting it.

**Accepted costs.** `cargo llvm-cov show-env` replaces `RUSTC_WRAPPER`, so the
instrumented build does not use kache. The first push from a new worktree costs
about 100 s more than a plain build. The issue's measurements suggest warm
pushes cost roughly the 33 s report step, less the image-worker build that is no
longer needed. The before-and-after timings measured on this change replace that
estimate. `target/llvm-cov-target` is a second target directory in each
worktree.

**Environment differences that remain** (to be documented): the host uses the
devShell toolchain and the checkout's working tree, not the Nix-filtered
`coverageSrc`; the host CSR bundle is `.#csrBundle`, which is the same
derivation as CI's `csrWasmBundle`. The policy verdict should match CI's on the
same tree; a mismatch is a bug.

**Decision record.** This reverses the documented rationale for "Rust
coverage/CRAP: does not run" in pre-push (ADR-0029's #1117 supplement and
CONTRIBUTING's parity table). A `jaunder-adr` draft records that pre-push owns
an early coverage verdict that blocks the push but is not authoritative: CI
still executes coverage for every tested commit (ADR-0192, unchanged).
`docs/ARCHITECTURE.md` is projected in the same commit, including its
`coverage-sandbox` description, which currently says the tool produces only
"into `$out`".

## Acceptance

Proof to run:

- `tools/dev` pytest: the `prepush` and `check` declarations run producer →
  status gate → policy in place of the plain whole-workspace nextest, inside the
  lock. A fixture whose policy step fails makes `dev prepush` fail, and a
  failing status gate stops the run before the policy runs.
- A real host run and CI's `coverage` build both reconcile the population, which
  proves nextest wrote JUnit where `emit` reads it.
- On a real tree, a deliberately uncovered line makes `dev prepush` fail with
  the policy's `file:line` report. Recorded on #2180.
- On the same real tree, the host policy verdict and CI's `dev coverage` verdict
  agree. Recorded on #2180.
- Before-and-after `dev prepush` timings on the same machine, warm and on the
  first push from a fresh worktree. Recorded on #2180, with a note on #2160
  saying that this change is in effect.

Deliverables to commit:

- The `gates.py` change, the producer's JUnit-path change and their tests.
- CONTRIBUTING: the parity table row ("Rust coverage/CRAP"), "Coverage and
  dependency policy", the `dev` gate table and the git-hooks text describe
  pre-push as owning an early coverage verdict. The disk note says that
  `target/llvm-cov-target` sits inside the worktree, that `wt remove` deletes
  it, and gives its measured size.
- The ADR draft and the `docs/ARCHITECTURE.md` projection; the
  `coverage-sandbox` module doc (`main.rs`) no longer says it runs only inside
  Nix.
- #2140's layer document, only if it has landed by then.

## Boundaries

- CI is unchanged apart from the JUnit file's location. No local result is
  reused by CI.
- E2E server-function coverage is out of scope.
- No new caching, no kache support for instrumented builds, and no change to
  focused `dev test-local`.
