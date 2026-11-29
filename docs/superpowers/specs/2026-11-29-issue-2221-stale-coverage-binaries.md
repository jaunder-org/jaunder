# Issue #2221: start each local coverage run without earlier workspace artifacts

## Outcome

A local coverage verdict (`dev prepush`, `dev check`) depends only on the
current tree. Profiles and workspace binaries left by earlier runs in
`target/llvm-cov-target` no longer add hits or lines to the report.

## Cause

Two defects in `coverage-sandbox emit`'s profile-cleanup stage:

1. **The cleanup looks in the wrong directory.** The build, test and report
   commands run inside `cargo llvm-cov show-env`'s environment, which fixes the
   target directory to `target/llvm-cov-target`. The cleanup runs outside it, so
   cargo-llvm-cov appends its own subdirectory and cleans
   `target/llvm-cov-target/llvm-cov-target`, which does not exist. Old profiles
   are never removed, and every run adds to their counts.
2. **Only profiles are targeted.** Cargo writes a new binary beside the old one
   when its hash changes (a version or dependency change, as after a rebase).
   The report reads both, and attributes hits of an unchanged function to the
   line numbers of each.

Both were reproduced with the pinned cargo-llvm-cov 0.9.0 on a two-crate
workspace. With defect 1 alone fixed, the report still showed a line recorded
only by the old binary.

## Approach and tradeoffs

Run `cargo llvm-cov clean --workspace` inside the same `show-env` environment as
the other commands. It removes the profiles, the merged profile and the
workspace members' build artifacts, and keeps dependencies. No new machinery:
the one cleanup command changes and reuses the existing environment script.

cargo-llvm-cov reports a failed inner `cargo clean` as a warning and exits 0, so
the cleanup runs with `CARGO_LLVM_COV_DENY_WARNINGS=1`. A failed cleanup then
makes the stage red instead of silently restoring this bug. The variable is set
only on the inner `cargo llvm-cov clean` (through `env` after the script's
`--`): `show-env` itself prints a rename warning, so setting it on the whole
command would fail every run.

**Cost:** every local coverage run recompiles the workspace crates instrumented,
where an unchanged crate was previously reused. The dependencies are still
reused. Two recent builds from an empty instrumented directory took 149 s and
177 s including dependencies, with workspace crates from about 30 s on, so the
estimate is about two to two and a half minutes per run, at most. This is
accepted for a correct verdict; a measured build above three minutes returns to
the human.

**Alternatives:**

- Clean only profiles, in the right directory: cheaper, but leaves defect 2.
- Also delete only outdated binaries: the proc-macro crate (`macros`) is covered
  by running during compilation. Once profiles are really removed, a run that
  does not recompile its users loses that coverage and differs from a fresh run.

**ADR-0279** said the instrumented rebuild happens on the first push from a new
worktree, and preferred the host over a Nix check that would rebuild workspace
crates on each change. This change adopts that rebuild. Its decision stands (no
sandbox, early feedback from the working tree, dependencies reused between
runs), so its record is not changed.

CI runs the same producer. A cached `jaunder-test-deps` archive does contain
uninstrumented workspace artifacts built from dummy sources; they are now
removed before the build and were rebuilt anyway. Cargo refuses to clean a
target directory without `CACHEDIR.TAG`; that archive contains the tag.

## Acceptance

- Unit proof: the cleanup command is `clean --workspace` inside the `show-env`
  environment, with warnings denied for that command only; no other producer
  command changes.
- Executed proof on this workspace, not committed: a local coverage run, then a
  change that moves lines and changes a binary's hash, then a second run. The
  second run's report equals that of a run of the same tree from an empty
  instrumented directory, comparing which lines are executable and which are
  covered. Counts may vary between runs. Any difference must be explained by
  test nondeterminism, shown by a repeat fresh run.
- The second run compiles no registry dependency, and its build time is recorded
  in the PR beside the fresh run's.
- `dev coverage` (the Nix producer) still passes.
- `CONTRIBUTING.md` (host coverage verdict) and `docs/TESTING.md` (kache) state
  that each run rebuilds the workspace crates and reuses dependencies, replacing
  their first-push wording.

## Boundaries

No change to coverage policy, test population, report commands, CI topology or
the target directory's location. Upstream's `--export-prefix` rename warning is
not addressed.
