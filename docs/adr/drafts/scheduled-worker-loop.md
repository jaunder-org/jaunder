# ADR-DRAFT: Scheduled workers run one at a time on our own loop

- Status: proposed
- Date: 2026-11-29
- Issue: [#2201](https://github.com/jaunder-org/jaunder/issues/2201)

## Context

Database maintenance, the feed worker and scheduled backups ran on
`tokio-cron-scheduler`, which required the unmaintained `chrono` and `chrono-tz`
and carried a second croner that disagreed with the one validating backup
schedules. It spawned each run separately, so a slow feed or maintenance run
overlapped the next and scheduled backups queued behind each other. The
maintained alternatives we surveyed required `chrono` or brought a job framework
with a different cron grammar.

## Decision

Each worker, and the saturation sampler, owns one tokio task that waits for its
next time or for stop, runs its job, and repeats.

- A worker has at most one run in progress. Times that pass during a run are
  skipped, not queued.
- Stop admits no further run. Shutdown waits for a run in progress.
- A panicking run is reported and does not end the worker.
- Backups follow a UTC cron schedule against the wall clock, rechecked at least
  every 30 seconds. A time that passes while waiting runs once; a backward clock
  change keeps the time already chosen. Interval workers use the monotonic
  clock.
- One croner parser both validates a backup schedule and finds its next run. Day
  of month and weekday must both match.
- A schedule with no future run leaves the backup worker idle with a warning. It
  does not stop the server from starting.

## Consequences

- We maintain the loop and its tests; no scheduler dependency remains.
- A backup that outlasts its period runs at the next future time, up to one
  period later than it would have under queueing.
- Interval workers pause while the host is suspended, and a backup can start up
  to 30 seconds late after a clock change or resume.
- The backup form accepts a schedule that can never run; only the log says so.
