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
lease on the `next` commit it was made from. Its own commits are replayed on top
of `main`, and its earlier sync merges drop out. Migration renumbering and
promoted-draft citations are handled as before. CONTRIBUTING.md's "Integration
branches" section holds the procedure.

Three rules bound it:

- **The pushed tree is the tested tree.** When `next` has commits that `main`
  lacks, `dev validate` runs on the rebased branch before the push. A push to
  `next` runs no CI. A pull request would not help either: its `pull_request`
  run tests the branch merged into the old `next`, not the rebased tree. When
  `next` has no commits of its own, the rebased branch is `main` itself, which
  `main`'s merge queue has already checked.
- **The push takes the human approval a sync merge took.**
- **Only repository admins can push it.** `next` has its own ruleset, with no
  non-fast-forward rule and an admin bypass. It keeps the deletion block, the
  pull-request requirement, the required checks and the merge queue for ordinary
  work. `main`'s ruleset covers `main` alone and is unchanged: `main` is never
  rebased or force-pushed.

The sync is done when
`git merge-base --is-ancestor <synced-main-sha> origin/next` succeeds after a
fetch.

This amends ADR-0281's sync rule only. The rest of ADR-0281 stands: the `Base:`
line, convergence, and the merge approval per base.

## Consequences

- Each sync rewrites `next`'s own commits. A branch or pull request built on
  `next` is moved onto the new tip with
  `git rebase --onto origin/next <old-next-sha>`.
- The force-push skips the merge queue and CI. The local `dev validate` run
  stands in for both, and only when `next` has commits of its own.
- Ordinary pull requests still land on `next` through the merge queue as merge
  commits. Making them linear too would need repository-wide rebase merges and a
  per-base merge method in `dev pr-land`. That is not decided here.
