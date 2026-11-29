# Issue #2183 — the scheduled Mutants run finishes and reports honestly

## Outcome

The scheduled Mutants run is one full scan a month. It runs in an environment
where the unmutated workspace passes, fits its job cap, and gives a verdict that
matches what was tested. A shard that was cut off, or whose baseline failed, is
reported as incomplete by package and shard, and fails the run.

## What is wrong today

| Defect                                                  | Evidence                                                                                                                                                                                                                                                                                                                                                           |
| ------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| A cut-off shard counts as finished                      | Runs 42474959323, 43711309648 and 45022948790: four `host` shards cancelled at 330 min. In the last, their `outcomes.json` has `"end_time": null`, yet the report counted 48/48 and passed.                                                                                                                                                                        |
| `storage` and `jaunder` shards fail their baseline      | Sampled shards have baseline `Failure` and `total_mutants: 0`, yet were green. Their tests need `JAUNDER_TEST_EXECUTABLE` and the CSR bundle (`JAUNDER_CSR_BUNDLE_DIR`), which `dev test-local` supplies and `ci-shard.sh` does not.                                                                                                                               |
| `common`, `host` and `macros` results are untrustworthy | The baseline tests only the mutated package, but each mutant tests the workspace, including storage tests that panic without `JAUNDER_TEST_EXECUTABLE`. In the six shards examined from run 45022948790, all 580 mutants that built were "caught". With the environment set, a sample of the same packages found 11 survivors. Local `verify.sh` has the same gap. |
| Incremental shards do not partition the package         | `--iterate` drops a shard's own cached mutants before `--shard` slices. Shards restore different caches, so a mutant can fall in no slice.                                                                                                                                                                                                                         |
| `--timeout 300` is too tight                            | Whole-workspace survivors took 288–295 s of tests; 15 of 211 mutants in the first probe timed out. With 900 s, 279 mutants in the second probe had no timeouts.                                                                                                                                                                                                    |
| Sizing figures are stale                                | 5944 mutants (`cargo mutants --list`), not 1660. `host` is 1451, not 87.                                                                                                                                                                                                                                                                                           |

## Approach

**One invocation, in `dev`.** Both commands reuse test-local's CSR admission,
bundle, worker, host-artifacts lock and `pg-run`, and build the cargo-mutants
command in one place.

- `dev mutants-shard <package> <k> <n> <output>` replaces `ci-shard.sh`.
- `dev mutants-verify <package> <file>` replaces `verify.sh` and still delegates
  evidence to `coverage-check mutants-verify`.
- `common.sh`, `ci-shard.sh` and `verify.sh` are deleted.
  `MUTANTS_WITH_POSTGRES` goes too: a cluster is always provisioned, so there is
  no no-cluster filter or `storage/src/postgres` exclusion.
- Flags carry over, with `--timeout 900`, `--sharding round-robin` and
  `--gitignore true` (a test run leaves unreadable files under the ignored
  `.tmp`, which fail cargo-mutants' copy). The default slicing gives one shard a
  run of slow neighbours: sampled `storage` shards averaged 109 to 412 s per
  mutant.

**Prove the workspace first.** A preflight job runs `dev test-local` with no
selectors, and shards need it to pass. cargo-mutants' own baseline covers only
one package, so it cannot catch a broken workspace environment.

**Full scans, monthly.** `--iterate`, the result cache, the `full` input and the
weekly cron are removed. Keeping incremental scans sound would need a merged
state per package.

**Sizing from measured rates**, under the 330 min cap, with roughly 25 min of
setup and baseline per shard:

| Package | Mutants | Mean s/mutant (sample) | Shards | Min/shard |
| ------- | ------- | ---------------------- | ------ | --------- |
| common  | 899     | 110 (116)              | 12     | 138       |
| host    | 1451    | 114 (131)              | 16     | 173       |
| macros  | 122     | 145 (32)               | 4      | 75        |
| storage | 2318    | 165, up to 237 (75)    | 48     | 135–194   |
| jaunder | 1154    | 69, up to 95 (136)     | 12     | 111–153   |

The upper figures assume every sampled 300 s timeout would run to 900 s.
`storage` and `jaunder` samples cover only their first eighth. That is 92 shard
jobs, about 250–300 runner-hours and 16–20 h of wall clock at
`max-parallel: 16`.

**Judge on evidence**, in a stdlib-only leaf module of `dev` that the report
runs on `ubuntu-slim`, as `ci.yml` runs `dev.scope`.

- A shard is complete when `outcomes.json` has a successful baseline, a non-null
  `end_time`, and outcomes matching every mutant in its uploaded `mutants.json`
  by identity. An empty `mutants.json` is incomplete.
- The judge gets the plan's matrix, so it names missing shards. A failed plan or
  preflight fails the report.
- Incomplete or missing shards, timeouts and survivors each fail the run, and
  all are reported, with untested counts for incomplete shards.
- `dev mutants-shard` applies the same rule, so an incomplete shard is red.
  Survivors alone leave it green. The per-shard Summarize step is removed.

**Tradeoffs accepted.** Survivors surface monthly. The worker binary is
unmutated, so a mutation that matters only inside it goes unseen. The preflight
runs in the checkout, not cargo-mutants' copied tree. A hang costs 15 min. The
Python judge and Rust `verify_evidence` both check baseline and completion.

## Acceptance

Before the PR is ready:

- pytest fixtures from the real artifact shapes: cut off, failed baseline, empty
  list, missing shard, unlisted or untested mutant, timeout, survivor, failed
  plan and failed preflight each fail; several at once are all reported; a clean
  scan passes.
- Tests with cargo-mutants substituted show that the bundle, worker, timeout and
  sharding reach the producer in both commands, that shards fail on incomplete
  evidence, and that verify delegates. `mutants_verify.rs` no longer runs
  `verify.sh`.
- A branch dispatch of `macros`: the preflight passes, every shard completes,
  and the report runs on `ubuntu-slim` and judges the evidence correctly. The
  other packages' widths rest on the sampled rates until the full run below.

After merge, a full run on `main` (the 1 December schedule, or a dispatch if
that has passed) is recorded on #2183, which stays open until every shard is
`success`. A shard that overruns is reported incomplete, widened in a follow-up
and re-run. The report may still fail on survivors or timeouts.

## Boundaries

- `web` and `client` stay excluded. `next-work.sh` is not ported.
- Killing survivors and resolving timeouts belongs to the `jaunder-mutants`
  loop. Earlier "killed" records are not re-audited here; the first full scan
  does that.
- References move to the new commands and cadence: `PROTOCOL.md` (with a note
  that verify holds the host-artifacts lock), `next-work.sh`,
  `.cargo/mutants.toml`, `docs/TESTING.md`, `nix/dev-shells.nix`,
  `tools/coverage/src/host/mutants.rs` and the workflow. The `jaunder-mutants`
  skill lives outside this repo and is updated separately.
