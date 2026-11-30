# Remove stale references to `server/src/assets.rs` (#2224)

## Outcome

Neither the mutation-testing configuration nor the theme repository fixture
workflow names `server/src/assets.rs`, which e99189dbd (#1695) deleted. What is
mutated and when the workflow runs are otherwise unchanged.

## Approach and tradeoffs

- `.cargo/mutants.toml`: delete `exclude_globs`, whose only entry matches
  nothing, and the comment justifying it. The remaining comment says that
  nothing is excluded and keeps the three notes on why tempting exclusions are
  wrong. One of those notes names `server/src/observability.rs`, which is also
  gone. Its filter, threshold and parsing code is now in
  `host/src/telemetry.rs`, so the note names that file and drops the line count.
- `.github/workflows/theme-repository-fixture.yml`: delete the path, with no
  replacement. The workflow builds Jaunder from a separate checkout pinned by
  `jaunder-revision`, so no server source in a pull request affects the run. The
  current embedding files (`site.rs`, `system_artifacts.rs`) would only add runs
  that test the same pinned code.

The alternative is to list `server/src/system_artifacts.rs`, which supplies the
stylesheet the thumbnail command now uses. It would trigger runs that cannot
observe the change. The same is true of the filter's other Jaunder source paths;
pruning those is a separate decision (see Boundaries).

## Acceptance

- `rg --hidden 'assets\.rs' .cargo .github` matches nothing.
- `cargo mutants --list-files` output is identical before and after.
- Every path named in `.cargo/mutants.toml` exists, and each note describes what
  that path contains today.
- The existing workflow test,
  `tools/dev/tests/test_theme_repository_release.py`, passes.

## Boundaries

- No new exclusion: `site.rs` and `system_artifacts.rs` contain tested logic.
- The filter's remaining paths, the pinned revision and the workflow's jobs stay
  as they are.
- No regression guard against stale paths in configuration.
