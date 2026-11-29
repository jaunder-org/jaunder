# Drop chrono from our direct croner dependency (#2194)

## Outcome

Our direct `croner` dependency no longer pulls in the unmaintained `chrono`
(RUSTSEC-2026-0543). Backup schedules parse as before, except for two kinds of
misread pattern that are now rejected.

## Approach and tradeoffs

- The workspace moves `croner` from 4.0.0 to 5.0.1 with
  `default-features = false, features = ["std"]`. `BackupSchedule` uses only the
  parser, so no time backend is enabled. `std` keeps the standard-library build
  we have today.
- `server` and `storage` declare `croner` but no source in them uses it. Both
  declarations go; `common` keeps its own.
- `Cargo.lock` and `tools/Cargo.lock` change only where this requires it.
- `docs/ARCHITECTURE.md` stops naming `croner` as a remaining chrono root;
  croner 3 stays, but only beneath `tokio-cron-scheduler`.

**What breaks.** croner 5 rejects weekday or month names outside their own field
(`0 0 0 * * JAN`) and a bare `L` in the weekday field (`0 0 0 * * L`). Both were
accepted but misread: a misplaced name counted as its number, and a bare `L` was
dropped, so `* * L` alone never ran. A saved schedule that no longer parses
loads as the daily default without a message. The operator checks the production
value before deploying; the PR says so. No migration is written.

croner 5 also reads `SUN-SUN` as Sunday only. It is accepted before and after,
and the scheduler still runs it through croner 3. Malformed text built on it
(`SUN-SUN3`, `SUN-SUNDAY`) changes verdict or message; we accept that.

Alternatives:

- **croner 4.0.0 without default features.** It also drops `chrono` and breaks
  nothing. We take croner 5 now because breaking is cheapest now, and its `jiff`
  backend is the one a jiff 1.0 scheduler can use.
- **jiff-cron 0.3.** It rejects schedules accepted today (weekday `0`, `L` as a
  day of month, `15W`, `1#2`, `@annually`) and reads weekday `1` as Sunday.
  #1446 was closed as not planned because `tokio-cron-scheduler` runs the saved
  string through croner 3.

## Acceptance

- `cargo tree --workspace --target all -i chrono`, in the product and the tools
  workspaces, lists neither croner 4.x nor 5.x.
- The existing `BackupSchedule` tests pass unchanged. A new test covers the
  rejection of a name in the wrong field and of a bare weekday `L`.
- A one-off probe compares croner 4.0.0 and 5.0.1 over valid and invalid
  patterns: apart from the changes above, same verdict and same message. Its
  summary goes in the PR; it is not committed.
- The wasm client still builds within its size budget.

## Boundaries

- `chrono` remains through `axum-embed` (#2202), `tokio-cron-scheduler` (#2201,
  after the jiff 1.0 upgrade in #2200), the atom fork (#2195) and `rss`.
- The disagreement between our validator and the scheduler's croner 3 (`LW`,
  `dom_and_dow`) is fixed with the scheduler, not here.
- The recorded `cargo-deny` fixtures in `tools/dev/tests` describe an earlier
  state and stay as they are.
