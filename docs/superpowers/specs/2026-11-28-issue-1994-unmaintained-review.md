# Weekly review of transitive unmaintained advisories (#1994)

## Outcome

Once a week, the Advisories workflow lists every unmaintained advisory that
either Cargo workspace of `main` reaches, transitive ones included. When that
set differs from the set last recorded on one standing issue, it comments there:
each advisory added, with the direct dependencies that pull its crate in, and
each one gone. A human answers each added one with accept or replace. An
unchanged week posts nothing.

## Approach and tradeoffs

- **Command.** A new `dev unmaintained-scan`, in `tools/dev/dev/advisories.py`
  beside `dev advisory-scan`. It shares the workspace list, the cargo-deny
  invocation (`_check`, given extra arguments), the run link and the per-ID
  merge. `findings` gains a record selector: the daily scan keeps "severity
  error with an advisory"; the weekly one takes `fields.code == "unmaintained"`,
  so a vulnerability, unsound or yanked record never enters the set. Each
  `Place` gains the direct dependencies that reach it there, so `merged` carries
  them across workspaces unchanged.
- **Scan.** For each workspace:
  `cargo deny --config <tmp> --format json check -W unmaintained advisories`.
  `<tmp>` is the root `deny.toml` with its one `unmaintained = "workspace"` line
  rewritten to `"all"`; ignores, sources and everything else stay the gate's
  single definition. If that line is not found exactly once, the scan fails
  rather than silently scanning the gate's scope. `-W unmaintained` demotes
  unmaintained findings to warnings, so a finding alone never fails the run.
  Probed on `main` b8e3728fe: both exit 0; the product workspace reports the
  four advisories the issue lists, the tools workspace RUSTSEC-2026-0543
  (`chrono`).
  - Rejected: parsing `deny.toml` with `tomllib` and re-serialising it. The
    stdlib has no TOML writer; a one-line rewrite with an exactly-once check is
    smaller and still single-sourced. cargo-deny has no flag for the scope.
- **Direct dependencies.** Read from the inclusion graph cargo-deny already puts
  in each diagnostic: a non-member crate whose parent is a workspace member.
  Graph nodes carry only name and version, and members such as `common` sit
  mid-graph, so member names come from `cargo metadata --no-deps` per workspace.
  For `chrono` in the product workspace that gives `atom_syndication` 0.13.0,
  `axum-embed`, `croner` 4.0.0, `rss` and `tokio-cron-scheduler`.
  - Rejected: `cargo tree -i` per crate (the issue's suggestion). It is one more
    invocation per advisory, and its text output needs the same member knowledge
    to read; the graph is already in hand.
- **State.** The standing issue is found by exact title
  (`chore(deps): transitive unmaintained advisories`) in any state, the oldest
  if several. If none exists the scan opens it with labels `security` and
  `dependencies` in milestone 34 ("Dependency security automation"). The
  recorded set is the advisory IDs in the last comment on it carrying the marker
  `<!-- unmaintained-advisories: ["RUSTSEC-…", …] -->`; none means empty, so the
  first run reports every current finding as added. Judgement replies carry no
  marker and are ignored. No other state: no ignore list, no `deny.toml` change.
- **Identity.** An advisory is its ID, merged across workspaces. A change in
  which version or direct dependency reaches it is not a change in the set.
- **Comment.** A run link, then `Added` (ID linked to rustsec.org; crate,
  version and direct dependencies per workspace) and `Gone` (IDs), then the
  reply instructions: **accept** with a reason, or **replace** by filing an
  issue to move off the direct dependency and linking it. The marker holds the
  full new set.
- **Failure.** Unlike the daily scan, the weekly one compares and posts only
  when cargo-deny succeeded on both workspaces. A failed report (a database
  fetch failure has no diagnostics) would otherwise record every advisory as
  gone, then re-add them all. On failure it posts nothing, writes each failed
  report to stderr and exits red. A `gh` error also fails it. Accepted cost: an
  open vulnerability on `main` (an error under the gate's ignores) keeps the
  weekly run red and its diff unposted until fixed or ignored; the daily scan
  already tracks that vulnerability.
- **Workflow.** `.github/workflows/advisories.yml` gains a weekly cron (Monday
  06:47 UTC). The one existing job keeps its setup; the daily step runs on the
  daily cron or a dispatch, the weekly step on the weekly cron or a dispatch,
  and the weekly step still runs after a red daily step. The daily verdict is
  unchanged.

## Acceptance

- Tests in `tools/dev/tests/test_advisories.py` run `dev unmaintained-scan`
  against fake `cargo` and `gh`, with product and tools fixture reports captured
  from the probes above, and show: an unchanged set posts nothing; an added
  advisory's comment names its crate and the direct dependencies; a removed one
  is reported as gone; no prior marker reports all as added; a missing standing
  issue is opened in the milestone; a cargo-deny failure on either workspace
  posts nothing, is red and shows its report; a `deny.toml` without exactly one
  `unmaintained = "workspace"` line is red. The daily scan's existing tests
  still pass.
- Documentation of the weekly scan beside the daily one: CONTRIBUTING's
  "Coverage and dependency policy" bullet and the verification families'
  cargo-deny note, the `advisories.yml` header comments, the `advisories.py`
  module docstring, and `deny.toml`'s comment (pointing at the weekly scan
  instead of "the periodic review in #1994"). ADR-0276 stays unedited.
- After merge: one dispatched run on `main` opens the standing issue and records
  the four current advisories; the run is linked on #1994.
- The human records a judgement for each on the standing issue; each "replace"
  links its filed issue. Proposed judgements are drafted for approval, not
  posted unasked.

## Boundaries

- No dependency changes (for example `croner` `default-features = false`); those
  are "replace" follow-ups.
- No change to the gate's `deny.toml` scope or the daily scan's behaviour.
- No new ADR: this is the reuse ADR-0276 anticipates, and the accepted ADR is
  not edited.
