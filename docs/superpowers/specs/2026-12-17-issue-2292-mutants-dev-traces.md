# Issue #2292: Mutants workflow keeps its `dev` traces

## Outcome

Every `preflight` and `shard` job of the scheduled Mutants workflow
(`.github/workflows/mutants.yml`) appends `dev trace summary --markdown` to its
step summary and uploads `.xtask/run/` as an artifact, also when the job fails
or hits its timeout. The report job's verdict is unchanged.

## Approach and tradeoffs

Copy the two-step pattern every `ci.yml` lane already uses, inline, after each
job's `dev` step:

- `Trace summary`: `if: always()`, runs
  `nix develop .#mutants … -c sh -c 'dev trace summary --markdown >> "$GITHUB_STEP_SUMMARY"'`
  and falls back to a `::warning::` annotation, so it never decides the job.
- `Upload … traces`: `actions/upload-artifact@v7.0.1`, `if: always()`,
  `continue-on-error: true`, path `.xtask/run/`, `include-hidden-files: true`,
  `if-no-files-found: warn`, `retention-days: 14` (the milestone's CI policy).

Artifact names: `trace-mutants-preflight` and `trace-mutants-<package>-<shard>`.
They start with `trace-`, so the report's `pattern: mutants-*` download (a
whole-name glob) never fetches them; the pattern stays as is. A shared composite
action was considered and rejected: `ci.yml`, `upgrade.yml` and
`performance.yml` already inline these steps, and two more copies do not justify
a new abstraction in this issue.

A YAML comment beside the names says why they must not start with `mutants-`
(the issue's own example, `mutants-trace-*`, would match).

Cut-off shards: the job's `timeout-minutes: 330` cancels the job, and
`if: always()` steps still run after cancellation, until the runner's cancel
timeout kills the worker. That is the same mechanism the existing results upload
relies on. Because that window is short, in `shard` the new steps go **after**
`Upload results`, so the verdict's evidence is never delayed by the summary's
`nix develop`. If the worker is killed mid-summary the traces may be lost; this
limitation is accepted and untested (no dispatch reaches 330 minutes).

`plan` and `report` get nothing: neither runs `dev`, so they write no trace.

## Acceptance

- A repository test in `tools/dev/tests/test_workflow_callers.py` parses
  `mutants.yml` and asserts: the report's download pattern matches only the
  shard results artifact's name, not any trace artifact's; and `preflight` and
  every `shard` have an `always()` trace summary after their `dev` step and an
  `always()`, `continue-on-error` upload of `.xtask/run/`.
- `dev check` green on the branch.
- The PR description says why `plan` and `report` get no trace steps.
- After merge (recorded on the issue): a dispatched run with `package=macros`
  shows a trace summary and a trace artifact for the preflight and each shard,
  and its report job judges the scan as before. Run ID and artifact names go on
  #2292.

## Boundaries

No change to `plan`/`report`, shard sizing, timeouts, schedule, or the
preflight's package scope (#2288).
