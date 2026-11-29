# Support a `next` integration branch (#2204)

## Outcome

A pull request that targets the long-lived `next` branch can be watched, landed
and cleaned up with the same guarantees as one that targets `main`.
`CONTRIBUTING.md` tells contributors and agents which branch work belongs on and
how the two lines meet.

## Approach and tradeoffs

`main` stays the release line (1.x today) and keeps all its automation. `next`
carries work that is not for the current release line; it is not tied to a
version number. Changes flow from `main` to `next` by merge. `next` reaches
`main` only at convergence, after `main`'s line has its own release branch.

The rejected alternative makes `main` the new line and gives 1.1 a branch. It
would forward-port every 1.1 change and move the ADR promoter, compile cache,
performance baselines and scheduled workflows, which all assume `main`.

| Tool             | Today                                                            | Change                                                                                                     |
| ---------------- | ---------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| `dev pr-watch`   | Reads `main`'s rules; finds only `main`'s merge-queue runs       | The first snapshot fixes the base; rules (URL-encoded name) and merge-queue runs are read for that base    |
| `dev pr-land`    | Refuses any base but `main`                                      | Accepts `main` or `next`, refuses any other; the first live read fixes the base for the whole invocation   |
| `dev pr-cleanup` | Requires base `main`; detaches at `origin/main`; protects `main` | Accepts base `main` or `next`; detaches at that base on `origin`; refuses to delete local `main` or `next` |

**A base change is drift, like a head change.** Today the fixed `main` check
also binds an approval to its base. With two accepted bases, a retarget at the
same head would otherwise pass. A watch that sees another base ends as `stale`,
ahead of any other verdict, `merged` included. `pr-land` passes its base to the
observer and refuses a different one at every live read, including before a
re-enqueue and in the readback. Following the pull request to its new base was
rejected: rules, check progress and queue history would all have to switch
mid-watch.

The observer needs no list of allowed bases. A base whose rules require no
checks already ends as `watcher-error`, never `ready-to-land`. A stacked pull
request, whose base is a feature branch, therefore becomes `watcher-error`;
today it is wrongly judged by `main`'s rules. The cost accepted is that another
long-lived branch needs a code change in the two commands that act.

Process rules that `CONTRIBUTING.md` records:

- **Base.** Each open milestone's description has one `Base: main` or
  `Base: next` line, and an issue takes its milestone's base. The rule takes
  effect once every open milestone has its line; after that, a missing line
  means stop and ask. Until then the base is `main`.
- **Sync.** A branch `sync-main-<YYYY-MM-DD>` made from `next` merges `main` and
  opens a pull request to `next`. It needs no issue of its own, as an exception
  beside the commit-reference rule, but does need the usual checks and per-PR
  merge approval. It lands as a merge commit. A conflicted sync branch merges
  `origin/next`; neither it nor `next` is ever rebased or force-pushed, because
  that would stop `main` being an ancestor of `next`. Sync about weekly, and
  after any migration or large refactor on `main`.
- **Migrations.** Only numbers on `main` are final. A sync renumbers `next`'s
  own migrations after them, on both backends and in the version literals that
  tests and code use. Databases created on `next` are disposable, and `next` is
  never deployed to a site whose data matters.
- **ADRs.** Drafts merged to `next` stay `proposed` until they reach `main`. A
  sync also updates `next`'s citations of drafts that `main` has since promoted.
- **Issues.** GitHub closes linked issues only for the default branch, so an
  issue landed on `next` is closed explicitly.
- **Automation.** Scheduled workflows run only on `main`. The upgrade test is
  dispatched with `dev upgrade-dispatch --from <commit> --ref next`, where the
  commit is the newest release already merged into `next`. Dependencies that
  exist only on `next` get no daily advisory scan; their pull requests are still
  checked when they change. That gap is accepted.

The observer's conflict text stops saying that the branch "needs a rebase".

A numberless ADR draft records the branch model, with its projection in
`docs/ARCHITECTURE.md`. ADR-0087 (both passages that name `main`) and ADR-0171
(cleanup's base and step names) get in-place `Amended` notes, as ADR-0220 and
ADR-0264 do. The draft extends ADR-0077's queue to `next`.

## Acceptance

- Watching a `next` pull request reads `next`'s rules and reports an ejection
  from `next`'s queue as `ejected`. A `main` queue run for the same number is
  not taken for its ejection, and the reverse.
- A base change during a watch ends it as `stale`, including when the pull
  request is merged into the other base.
- `dev pr-land` lands on `main` and on `next`, and refuses any other base before
  acting. A retarget between the first read and the arm, after the arm, or
  before a re-enqueue is never reported as success and is never armed again.
- `dev pr-cleanup` detaches at `origin/next` after a `next` merge. It refuses
  any other base, and refuses to delete local `main` or `next`, including for a
  convergence pull request whose head is `next`.
- Existing `main` behavior is unchanged. Tests change only for read order,
  refusal wording, cleanup step names and fixture plumbing.
- `CONTRIBUTING.md`, `docs/ci-merge-queue.md` (including its ejection text) and
  `docs/ARCHITECTURE.md` describe the delivered behavior, and the ADR draft and
  amendments are committed.

## Boundaries

Not included: creating `next`, changing the ruleset, editing milestone
descriptions or agent skills, and release branches. Nor does this make the ADR
promoter, compile cache, performance baselines or scheduled workflows run for
`next`. The follow-up ruleset change must forbid deleting `next`, since the
repository deletes merged head branches.
