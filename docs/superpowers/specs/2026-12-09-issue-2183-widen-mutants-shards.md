# Issue #2183 follow-up: size the mutants shards from a full run

## Outcome

A full Mutants scan on `main` finishes every shard inside the job's 330-minute
cap with a wide margin, so the report judges a complete scan. PR #2198 fixed the
verdict (a cut-off shard is reported incomplete) but sized the shards from small
samples; this change re-sizes them from the first full run.

## What the full run showed

Run 46709650307 (dispatched on `main`, 2026-12-01) examined every listed mutant
except 20 in `host` shards 2, 4, 6 and 14, which hit the cap; the report
correctly failed as incomplete. Mean seconds per mutant over the whole
population, against the samples the current comment cites:

| package | mutants | sampled s/mutant | measured s/mutant | worst shard (min) | shards now |
| ------- | ------- | ---------------- | ----------------- | ----------------- | ---------- |
| common  | 902     | 110              | 169               | 300               | 12         |
| storage | 2321    | 165              | 247               | 305               | 48         |
| host    | 1452    | 114              | 178               | 318 (cut off)     | 16         |
| jaunder | 1149    | 69               | 142               | 290 + 13 baseline | 12         |
| macros  | 122     | 165              | 166               | 110               | 4          |

"Worst shard" is time spent testing mutants; setup and the baseline add 10-15
minutes. The slowest shard runs 1.3-1.55 times its package's mean, and the
spread comes from runner speed, not the slicing: a shard's baseline time tracks
its per-mutant rate (correlation 0.79-0.96). So `storage`, `common` and
`jaunder` also finished within 15-30 minutes of the cap, and narrower shards
will not narrow the spread.

## Approach and tradeoffs

Only the `SIZED` widths and the sizing comment in
`.github/workflows/mutants.yml` change. The rule: the smallest power of two
giving a mean of at most about 170 minutes of mutant time per shard (at most
`170 * 60 / s-per-mutant` mutants per shard), so a later resize recomputes from
mutant counts. Powers of two match the dispatch `shards` choices. A resample of
the measured shard speeds at these widths puts the slowest shard at 1.45-1.63
times the mean (p95), about 245 minutes of mutant time at worst (`storage`,
`jaunder`). With setup and the baseline that is about 270, 60 minutes under the
cap:

| package | shards | mean min/shard | p95 slowest (approx.) |
| ------- | ------ | -------------- | --------------------- |
| common  | 16     | 159            | 240                   |
| storage | 64     | 149            | 243                   |
| host    | 32     | 134            | 215                   |
| jaunder | 16     | 170            | 247 + baseline        |
| macros  | 4      | 84             | 135                   |

`host` and `storage` land well under the target, because the next power of two
down (16, 32) is far over it. That overshoot also suits `host`, whose true
slowest shard is unknown because it was cut off.

The matrix grows from 92 to 132 jobs (limit 256). Mutant time is unchanged,
about 323 runner-hours. The 40 extra jobs each repeat setup and the baseline,
which adds roughly 10 runner-hours. At `max-parallel: 16`, a full scan takes
about 21 hours of wall time.

The comment records the measured rates, the run they came from, and the target,
replacing the sampled figures.

Alternative considered: restore a saved result cache so cut-off shards resume
next run. PR #2198 removed that cache because it broke the shards' partition.
Sizing to fit is the simpler workflow the issue allows.

## Acceptance

- Proof on the branch: a `workflow_dispatch` of `package=host` on this branch,
  with the default widths, runs 32 shards to `success`. Its report may still
  fail on survivors, but must not report the scan incomplete.
- After merge: a dispatched full run on `main` has every shard `success`. Its
  run ID goes on #2183, which closes then. The survivors are the
  `jaunder-mutants` loop's work list, not this issue's. If a shard is cut off
  again, #2183 stays open and is resized from that run.
- The issue's second item, a cut-off shard judged incomplete, is already met:
  `test_a_cut_off_shard_is_incomplete_with_its_untested_count` in
  `tools/dev/tests/test_mutants_report.py`, and run 46709650307's report. The
  close-out comment cites both.

## Boundaries

- No change to the report's rules, `dev mutants-shard`, timeouts, the schedule
  or `max-parallel`.
- Surviving mutants are not fixed here.
