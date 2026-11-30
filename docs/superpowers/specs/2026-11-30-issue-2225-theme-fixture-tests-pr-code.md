# The theme repository fixture tests the pull request's code (#2225)

## Outcome

When a pull request changes theme-command code, the theme repository fixture
workflow builds that pull request's Jaunder and runs `theme check`,
`theme thumbnail` and `theme package` with it, failing if the thumbnail no
longer matches the committed `preview.png`. This is the browser coverage that
ADR-0197 assigns to the workflow. Today every run builds a commit from
2026-09-13.

## Approach and tradeoffs

- **Revision.** Both jobs in `theme-repository-fixture.yml` pass
  `jaunder-revision: ${{ github.sha }}` in place of the fixed commit. On a pull
  request that is the merge commit GitHub also checks out for the fixture. The
  reusable `theme-repository.yml` is unchanged, and outside theme repositories
  keep choosing their own immutable revision.
- **Preview.** Regenerate `testdata/theme-repository/minimal/preview.png` with
  current Jaunder. The exact comparison stays, so a later change to the rendered
  public page regenerates the image in the same pull request, as the visual
  snapshots already require. `CONTRIBUTING.md` documents the command.
- **Triggers.** A path belongs if changing it can change what the theme commands
  do, not merely whether Jaunder compiles. Keep the current paths except
  `storage/src/public_theme.rs`, which the theme commands never call, and add
  the files that produce, stage, embed and load the application stylesheet:
  `host/src/system_theme.rs`, `server/build.rs`, `server/src/build_staging.rs`,
  `server/src/system_artifacts.rs` and `tools/system-artifacts/**`. Listing
  everything compiled into the binary would run the workflow on most code pull
  requests; the cost of the shorter list is that an indirect change can go
  unnoticed until the next triggering one.
- **Not blocking.** The check stays outside the required checks, because GitHub
  leaves a required check pending when a path filter skips it. Nothing forces
  anyone to act on a failure.

The simpler alternative, cutting the triggers to the three paths that matter
under the pin, would leave the theme commands without end-to-end coverage.

## Acceptance

- Neither job names a fixed revision. A test in
  `tools/dev/tests/test_theme_repository_release.py` asserts that both pass
  `${{ github.sha }}`, and that every `pull_request` path matches a file in the
  checkout.
- The pull request's own fixture run passes, and its log or checkout step shows
  that the Jaunder revision built is that run's `github.sha`. Its duration is
  reported in the pull request beside the previous median of 15 minutes.
- Before/after images of `preview.png` (minimal theme, public site timeline,
  1200×800) are shown for judgment.
- The documented command, run as written, reproduces the committed `preview.png`
  byte for byte.
- `docs/TESTING.md` says the run tests the pull request's own code, and records
  the accepted gap: it runs only on its listed paths and does not block.

## Boundaries

- No change to the reusable workflow's interface or its release job.
- No tag is pushed: the tag path changes only its revision value, and the test
  above covers it.
- Fork pull requests are not tried; failing to fetch their merge commit would
  show as a checkout failure in a check that does not block.
- No change to theme rendering or to the thumbnail fixture.
