# Issue #2316 — the Post editor guards its save with the loaded content etag

## Outcome

Saving an existing Post from the web editor no longer silently overwrites a
change made elsewhere since the editor loaded it. The editor sends the
`PostContentEtag` it loaded; a stale save is rejected, writes nothing, and the
editor says the Post changed elsewhere and must be reloaded. AtomPub `PUT`
returns the validator of the state it wrote, not the state of a later read.

## Approach and tradeoffs

Jaunder already has one content validator, `PostContentEtag`, checked under the
Post's write lock by `check_expectations`
(`storage/src/posts/update_decision.rs`) through
`PostBookkeepingExpectation::content_etag`. AtomPub fills it from `If-Match`,
Org from its `JAUNDER_SYNCED` marker. This change makes the web editor a third
source of the same value. It adds no new validator and no new conflict check.
`posts.mutation_version` would also detect concurrent writes, but decision D9 on
#2216 converges every ingress on the one validator AtomPub and Org clients
already hold, so it is not used.

**The validator covers the publication instant.** `PostContentEtag` hashes only
whether the Post is a draft. A loaded Scheduled or Live editor sends its
original instant back, so a reschedule made elsewhere would pass the check and
be reverted. `PostContentEtag` therefore hashes `published_at` (absent for a
draft) in place of the `draft` flag (user decision, 2026-12-21). This applies to
all three ingresses. Every outstanding AtomPub ETag and Org `JAUNDER_SYNCED`
marker goes stale once after deploy: the client's next conditional write is
rejected and it must re-fetch or re-pull. The ADR draft records this.

| Step                | Today                                                                       | After                                                                                                                          |
| ------------------- | --------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| Editor load         | `get_preview` (Post) and `get_audience_selection` (audiences), two requests | `get_preview` alone returns the Post, its audience selection, and the etag computed from exactly those values                  |
| Editor save         | `update(post_id, post)`                                                     | `update(post_id, post, content_etag)`; the etag becomes `expectations.content_etag`                                            |
| Confirmed save      | `SavedPost`                                                                 | an update-only result: the `SavedPost` fields plus `content_etag` of the state written; the editor adopts it for its next save |
| Stale save          | `409 Conflict` shown as a raw error string                                  | the same `409 Conflict`, rendered as "changed elsewhere — reload"                                                              |
| AtomPub `PUT` reply | re-reads the Post after commit for the entry and `ETag`                     | uses the state and etag captured inside the write transaction                                                                  |

**One computation.** A storage function computes the etag from a `PostRecord`
and its audience targets. `check_expectations`, AtomPub's `etag_for`,
`get_preview`, and the update result all call it, so the four cannot drift.

**One load snapshot.** The editor currently seeds audiences from a separate
request. If the etag covered audiences read in one request while the form showed
audiences read in another, a save could pass the check and still overwrite a
concurrent audience change. `get_preview` therefore returns the audience
selection with the etag, and the editor seeds from it. The two reads inside
`get_preview` are not one transaction. That is safe because the etag is computed
from exactly the values returned: a skew between them can only cause a false
"changed elsewhere", never a lost update. `get_audience_selection` then has no
app caller and is removed (user decision, 2026-12-21).

**Post-write etag captured under the lock.** `update_post` already holds the
lock and re-reads the post-write `PostRecord`. It also re-reads the stored
audience rows, mapped the same way `check_expectations` maps them, so the
returned etag equals what the next under-lock check computes. The no-op path
uses the locked state it already read.
`perform_post_update_with_media_ownership` returns the record, the post-write
audiences, and that etag. The simpler alternative, reading the Post again after
commit as AtomPub does today, can hand back a later writer's etag. The next
conditional save would then pass and overwrite that writer's change. AtomPub
`PUT` switches to the captured state for both its entry body and its `ETag`
header (user decision, 2026-12-21). Its `If-Match` semantics are unchanged.

**Merging with an Org marker.** When a web `update` carries both an etag and an
Org `JAUNDER_SYNCED` marker, they are merged the way AtomPub's
`lock_http_precondition` merges `If-Match` with a marker. If they disagree, the
save is rejected as stale. One shared helper on `PostBookkeepingExpectation`
does the merge for both ingresses.

**Commit-indeterminate.** After `CommitIndeterminate` the editor keeps the etag
it had. If the write did commit, the next save is rejected as stale and the
author reloads. If it did not commit, the old etag is still current and the save
succeeds. Either way nothing is overwritten. The existing "Refresh to check"
text stays.

**Wire compatibility.** Every change is additive. The request gains one optional
`content_etag` argument: an omitted argument (an old open tab, or a script)
keeps today's unconditional last-writer-wins behaviour. `update` returns its own
type, the flattened `SavedPost` fields plus a required `content_etag`, following
the `ClassifiedSavedPost` precedent and ADR-0097. `SavedPost` itself, which
`list_drafts` rows, `create`, `publish` and `unpublish` also carry, is
unchanged. `get_preview` returns a new editor snapshot type whose JSON is the
old snapshot plus two fields. Removing `get_audience_selection` is the only
non-additive change. An old tab that is open during a deploy fails its next
editor load once and recovers on reload. The compatibility rule (an omitted
validator means an unconditional write; the post-write validator comes from the
write transaction) is recorded as an ADR draft through `jaunder-adr` and
projected into `docs/ARCHITECTURE.md`.

The editor keeps its current etag in the host-tested `EditLifecycleState`. That
type already adopts only confirmed settlements. Save is disabled while an update
is pending, as Delete already is. Otherwise a double click sends two saves with
the same etag, and the second gets a false "changed elsewhere".

For a non-Org save, `update` reads the existing title outside the lock to keep a
separately supplied title. When an etag is supplied, a passing check means
title, body and format are unchanged since load. The only exception is an A→B→A
edit sequence that ends where it started; that case is accepted.

Accepted cost: an author whose save is rejected has no merge UI. Their unsaved
text stays in the editor until they reload, so they can copy it.

## Acceptance

Proof to run:

- Integration test, both backends (`#[apply(backends)]`): a web `update` with a
  stale etag returns `409` and leaves the Post and its revisions unchanged. With
  the current etag it succeeds and returns the new etag. That etag equals the
  one `get_preview` then reports, and a second update made with it succeeds.
- Integration test: an Org update whose marker and request etag disagree is
  rejected and writes nothing.
- Integration tests: an update made with an etag loaded before an audience-only
  change, and one made before a reschedule, are each rejected with `409`, and
  the stored audiences and instant are unchanged.
- Host test: the etag changes when `published_at` changes between two non-draft
  instants.
- Integration test: an update without `content_etag` still succeeds over a
  concurrent change (the compatibility rule).
- AtomPub integration test: the `PUT` response `ETag` matches the written state,
  and an existing stale-`If-Match` test still returns `412`.
- Storage test: the no-op and changed update paths both return the etag of the
  post-write state.
- Host unit tests: `EditLifecycleState` adopts the etag only on `Confirmed`, and
  keeps it on `CommitIndeterminate` and on error. The save gate is closed while
  an update is pending.
- E2E: one author opens the same Post in two editor tabs and saves from both.
  The second save shows the reload outcome, and the Post keeps the first tab's
  content.
- E2E: two successive draft saves from one editor both succeed.
- The existing e2e for a failed audience load is removed with its endpoint. A
  failed `get_preview` still renders no saveable editor.

Deliverables to commit: the code and tests above, the ADR draft, and the
`docs/ARCHITECTURE.md` projection. Removing `get_audience_selection` also
updates its other callers: `server/tests/web/server_fn_wire.rs`,
`server/tests/helpers/registrar.rs`, `server/tests/web/posts/audiences.rs` and
`create.rs`, `end2end/tests/production-baseline.ts` and `posts.spec.ts`. Where a
test used it to read back stored audiences, it reads the audience selection in
`get_preview` instead.

## Boundaries

- No change to AtomPub `If-Match` or Org marker semantics, or to `create`,
  `publish`, `unpublish`, or delete.
- No merge or conflict-resolution UI. No change to the commit-indeterminate
  message.
- No new validator. `PostContentEtag`'s only input change is `published_at`
  replacing the `draft` flag.
