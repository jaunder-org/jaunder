# Issue #2311 — keep a hook's pathspec mode out of check steps

## Outcome

A push or commit from Magit (or any git run with `--literal-pathspecs`,
`--glob-pathspecs`, `--noglob-pathspecs` or `--icase-pathspecs`) gets the same
`dev prepush` / `dev precommit` verdict as one from a terminal.

## Approach and tradeoffs

Git exports those options to hooks as `GIT_LITERAL_PATHSPECS`,
`GIT_GLOB_PATHSPECS`, `GIT_NOGLOB_PATHSPECS` and `GIT_ICASE_PATHSPECS`. A step
that inherits `GIT_LITERAL_PATHSPECS=1` and lists files with a glob pathspec
(`git ls-files -- '*.ts'` in `e2e-telemetry-boundary`) matches nothing.

On a hook path, `dev` removes hook-exported git variables from every child it
starts through `GIT_OVERRIDES` in `tools/dev/dev/steps.py` (step children, Nix
queries, supervised children, checkout discovery). Precommit and prepush both
build their children's environments from it. Add the four pathspec variables to
that list and reword its comment (and the matching test-fixture comments): the
list is now "what a hook exports that changes how a child's git behaves", not
only repository redirects. No new mechanism. (`pr_land.py` keeps its own
redirect list, off the hook path; untouched.)

Index custody (`tools/dev/dev/index.py`) keeps the hook environment, as now. Its
only pathspec-taking call is `git add -- <path>`, with an exact path read from
git's own status output; under literal mode (Magit's case) that means exactly
that path. Icase mode could in principle widen it; no known client sets it, so
it is left alone.

## Acceptance

- Regression test, real git, beside the existing
  `test_host_checks_never_inherit_the_hooks_repository`
  (`tools/dev/tests/test_index.py`): `dev precommit` runs with
  `GIT_LITERAL_PATHSPECS=1` in its hook environment, and a scripted check step
  that lists `git ls-files -- '*.txt'` still finds the tracked `.txt` file. It
  fails without the fix.
- `GIT_LITERAL_PATHSPECS=1 traced-run -- dev source-contract e2e-telemetry-boundary`
  passes on this branch (it fails on `main`).
- The branch's own push runs prepush with `GIT_LITERAL_PATHSPECS=1` exported and
  passes (equivalent to Magit's push; a manual Magit push by the user is
  optional confirmation).

## Boundaries

- No change to index custody's git calls or to which variables it honours.
- No audit or rewrite of individual steps' pathspec usage.
