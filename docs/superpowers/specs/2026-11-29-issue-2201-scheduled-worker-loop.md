# Replace tokio-cron-scheduler with our own loop (#2201)

## Outcome

Database maintenance, the feed worker and scheduled backups run on a small tokio
loop of our own. `tokio-cron-scheduler` goes, and with it `chrono-tz`, croner 3
and one path to `chrono`. One croner both validates a backup schedule and finds
its next run, so no accepted schedule can stop the server from starting; one
with no future run leaves the worker idle with a warning.

## Approach and tradeoffs

**One task per worker.** Each worker's guard owns one task that repeats: wait
for the next time or for stop, run the job, ask for the next time. At most one
run of a worker is in progress, so stopping needs no count of active work:
signal stop, then await the task. `WorkTracker` goes.

The saturation sampler in `server/src/metrics.rs` is already a loop of this
shape, so it moves onto the shared one instead of leaving two. It keeps its
immediate first sample and its interval; samples missed during a slow one are
now skipped instead of taken in a burst, and a panic no longer ends it.

Runs cannot fail the loop, so `shutdown` no longer returns an error. The
shutdown-error merging in `server/src/commands/lifecycle.rs` and its coverage
exclusion go. If the loop's own task panics, that is reported and swallowed.

**Two kinds of timing.**

| Worker      | First run               | Then                           | Clock           |
| ----------- | ----------------------- | ------------------------------ | --------------- |
| Maintenance | during startup          | every 24 hours                 | tokio monotonic |
| Feed        | one interval from start | every 10 s (250 ms in capture) | tokio monotonic |
| Backup      | next time in schedule   | next time in schedule          | UTC wall clock  |
| Sampler     | at once                 | its current interval           | tokio monotonic |

- A backup wait is rechecked against the wall clock at least every 30 seconds.
  If the time has passed while waiting (a forward clock change, or a suspended
  host), one backup starts within 30 seconds of the change or resume, and the
  times in between are dropped. Today does the same within 500 ms.
- A backward clock change keeps the time already chosen, as today, so a backup
  never repeats. A clock that was far ahead when the time was chosen therefore
  leaves the worker waiting until then or until a restart.
- Interval timers ignore clock changes and pause while the host is suspended, so
  maintenance can drift later by the time spent suspended.
- The feed worker's separate sub-second path goes. Capture's first tick comes
  250 ms after start instead of about 500 ms (from reading the old scheduler).
- Maintenance's startup run stays inline in startup, before any worker exists; a
  panic there still fails startup. Its 24 hours count from the end of that run.

**Backup schedule.** `BackupSchedule` in `common` gains "the next run after this
instant", in UTC. It uses the same parser configuration as validation, now with
`dom_and_dow` on, as the scheduler has today. That flag does not change which
schedules are accepted. croner's `jiff` backend is enabled; `chrono` is not.

**A run still going at its next time.** The missed times are skipped and the
worker resumes at the next future one. For interval workers the times stay on
the original grid. Today feed (except in capture) and maintenance runs overlap,
and backups queue one per missed time. A backup that outlasts its period would
otherwise run back to back; the cost is that a backup can be up to one period
later than today. A skipped backup time is logged. A scheduled backup still
waits its turn behind a manual one; that wait counts as part of its run.

**A schedule with no future run** (30 February, or a past year in croner's
optional seventh field). The server starts, logs a warning, and the worker stays
idle. From reading the old scheduler, today it does the same without a message.
Rejecting such a schedule in validation would make a saved one load as the daily
default without a message, and a year's validity would depend on the date. The
cost is that the form still accepts 30 February.

**A panicking run** is reported with its text redacted, and the worker continues
at its next time. Today a panic also leaves later runs alone, except in capture
feed, where it ends feed work. The process panic hook, which prints the panic
text to stderr, is unchanged.

**Stopping** keeps today's behaviour: once stop is signalled no new run starts,
a run in progress finishes, and `shutdown` returns after it has. Dropping a
guard signals stop without waiting. When stop and a due time coincide, stop
wins.

Alternatives: `cron_tab`, `job_scheduler_ng` and `tokio_schedule` require
`chrono`, and `apalis-cron` brings a job framework and a different grammar (the
survey on #2194). Writing this now against croner 4 and jiff 0.2 is possible,
but #2194 and #2200 would force changes to it. What we maintain is the loop and
its tests.

The policy (one run at a time, skipped times, panic handling, clocks) is
recorded in `docs/adr/drafts/scheduled-worker-loop.md` and projected into
`docs/ARCHITECTURE.md`.

## Acceptance

- `tokio-cron-scheduler`, `chrono-tz` and croner 3 are in neither lockfile.
- `cargo tree --workspace --target all -i chrono` lists only `rss`,
  `atom_syndication`, `diligent-date-parser` and their dependents.
- Tests, on a paused or injected clock where timing is asserted:
  - Schedule: every accepted schedule can be asked for its next run; next run in
    UTC; day of month and weekday must both match; `LW` gives the last weekday
    of the month; 30 February and a past year give none.
  - Backup: a run happens at its scheduled time and not before; the server's
    backup worker starts with a saved `LW` schedule and with one that never
    runs, which logs the warning; a worker whose last time passes goes idle with
    the warning; a time missed during a run is skipped and logged; a forward
    clock jump past several times gives one backup within 30 seconds; a backward
    change gives no repeat.
  - Maintenance: runs at startup, then at each interval.
  - Feed: first tick after one interval at both cadences, then at each interval;
    a tick longer than the interval does not overlap the next.
  - Any worker: stop admits no further run; shutdown waits for a run in
    progress, and returns promptly when idle; stop wins over a time due at once;
    dropping the guard stops it; a panic is reported without its text and later
    runs still happen; a zero interval is an error.
- Finding that 30 February never runs takes under one second in a debug build;
  the measured time goes in the PR and is not committed.
- The wasm client still builds within its size budget.
- `docs/ARCHITECTURE.md` names the loop and no longer lists
  `tokio-cron-scheduler` as a chrono root.

## Boundaries

- Implementation starts after #2194 (croner 5) and #2200 (jiff 1.0) are on
  `main`. Shipping also waits for #2202, because `axum-embed` pulls in `chrono`.
- The backup schedule is still read once at startup; a live reload is out of
  scope (ADR-0250).
- `chrono` beneath the feed crates is #2195's.
- The recorded `cargo-deny` fixtures in `tools/dev/tests` describe an earlier
  state and stay as they are.
