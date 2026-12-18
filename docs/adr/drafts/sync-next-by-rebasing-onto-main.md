# ADR-DRAFT: `next` is synced by rebasing it onto `main`

- Status: proposed
- Date: 2026-12-18
- Issue: [#2305](https://github.com/jaunder-org/jaunder/issues/2305)

## Context

[ADR-0281](../0281-main-and-next-integration-branches.md) made `main` the
release line and `next` the branch for later work. It said `main` is merged into
`next` through pull requests, and that neither branch, nor a sync branch, is
ever rebased or force-pushed. CONTRIBUTING.md gave the reason: otherwise `main`
would stop being an ancestor of `next`.

That reason does not hold. Rebasing `next` onto `main` makes `main` an ancestor
of `next` by construction. A merge-only rule buys nothing beyond that guarantee.
It costs a sync merge commit every week or so in `next`'s history, merging
`main` into it.

## Decision

`next` is synced by rebasing it onto `main` and force-pushing the result with a
lease. Its own commits are replayed on top of `main`, and its earlier sync
merges drop out.

1. Fetch, and create `sync-main-<YYYY-MM-DD>` from `origin/next`.
2. Rebase it onto `origin/main`.
3. Renumber `next`'s own migrations after `main`'s, and update `next`'s
   citations of drafts that `main` has since promoted, as before.
4. If the branch has commits that `origin/main` lacks, open a pull request from
   it to `next` and wait for the required checks to pass. A push to `next` runs
   no CI, so this is where the rebased tree is tested. If it has none, the
   branch is `main` itself, which `main`'s merge queue has already checked.
5. Force-push it to `next`, leased on the `next` commit it was made from. The
   push takes the human approval a sync merge took. GitHub then marks the sync
   pull request, if there is one, merged.

The sync is done when
`git merge-base --is-ancestor <synced-main-sha> origin/next` succeeds after a
fetch.

The repository rules follow from this. `next` has its own ruleset, with no
non-fast-forward rule and a bypass for repository admins, so a maintainer can
push the rebased branch. It keeps the deletion block, the pull-request
requirement, the required checks and the merge queue for ordinary work. `main`'s
ruleset covers `main` alone and is unchanged: `main` is never rebased or
force-pushed.

This amends ADR-0281's sync rule only. The rest of ADR-0281 stands: the `Base:`
line, convergence, and the merge approval per base.

## Consequences

- Each sync rewrites `next`'s own commits. A branch or pull request built on
  `next` is moved onto the new tip with
  `git rebase --onto origin/next <old-next-sha>`.
- The force-push skips the merge queue. The required checks for the rebased tree
  run on the sync pull request instead, and only when `next` has commits of its
  own.
- Ordinary pull requests still land on `next` through the merge queue as merge
  commits. Making them linear too would need repository-wide rebase merges and a
  per-base merge method in `dev pr-land`. That is not decided here.
