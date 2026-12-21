# ADR-DRAFT: Web Post editor saves are conditional on the content etag

- Status: proposed
- Date: 2026-12-21
- Issue: [#2316](https://github.com/jaunder-org/jaunder/issues/2316)

## Context

Jaunder has one content validator for a Post, `PostContentEtag`. It is checked
under the Post's write lock against `PostBookkeepingExpectation::content_etag`.
AtomPub clients supply it through `If-Match`, and Org clients through the
`JAUNDER_SYNCED` marker. The web editor supplied nothing, so a save from a stale
editor overwrote any change made elsewhere since the editor loaded. Decision D9
on #2216 (2026-12-21) converged the web editor on the same validator.

Three further facts shaped the decision:

- The validator hashed only whether a Post was a draft. A loaded Scheduled or
  Live editor sends its original instant back, so a reschedule made elsewhere
  passed the check and was reverted.
- The editor loaded the Post and its audiences in two requests. The etag could
  therefore describe a state the form did not show.
- AtomPub `PUT` built its response `ETag` from a read made after commit. A write
  landing in between could make that ETag cover a change the client never saw,
  and the next conditional write would overwrite it.

`posts.mutation_version` would also detect concurrent writes, but it is not the
value AtomPub and Org clients already hold.

## Decision

1. **The web editor sends the validator it loaded.** `get_preview` returns the
   Post, its audience selection, and the `PostContentEtag` computed from exactly
   those values. The editor seeds the form from that one snapshot and sends the
   etag with `update`. A stale save is rejected as `409 Conflict`.
2. **An omitted validator means an unconditional write.** The `update` argument
   is optional; clients that omit it keep last-writer-wins. This is the
   compatibility rule for older clients and scripts. When both an Org marker and
   a request etag are present, they must agree, as with AtomPub `If-Match`.
3. **The post-write validator comes from the write transaction.** The update
   computes the etag of the state it wrote, from rows read under the lock, and
   returns it. The editor adopts it only on a confirmed commit. AtomPub `PUT`
   returns that same captured state and ETag instead of reading again after
   commit.
4. **`PostContentEtag` covers the publication instant.** It hashes
   `published_at` (absent for a draft) in place of the draft flag.
5. **One computation.** A single storage function derives the validator from a
   Post record and its audience targets. The lock check, the editor snapshot,
   the update result, and AtomPub all use it.

## Consequences

- Every outstanding AtomPub ETag and Org `JAUNDER_SYNCED` marker was computed
  without the publication instant. Each one goes stale once after deploy: the
  client's next conditional write is rejected, and it must re-fetch or re-pull.
- After a commit-indeterminate save, the editor keeps its old etag. If the write
  did commit, the next save is rejected and the author reloads. Nothing is
  silently overwritten.
- `get_audience_selection` had no other app caller and was removed.
- There is no merge UI. A rejected author copies their unsaved text and reloads.
- A new Post-writing ingress that edits loaded state must supply this validator,
  or document why it writes unconditionally.
