# An update with no audience keeps the Post's audiences

Issue: [#2215](https://github.com/jaunder-org/jaunder/issues/2215). Base:
`main`.

## Outcome

Updating a Post without stating an audience leaves its audience targets exactly
as they are when the write happens. Today the web `update` server function makes
such a Post Public.

"Without stating an audience" means the request has no structured audience and,
for Org, the body has no audience directive. A stated audience still replaces
the whole set, and a stated empty selection still means Private.

## Approach and tradeoffs

The audience of a storage update becomes optional, as its tags and timezone
already are. `PostUpdate` and `UpdatePostInput` carry
`Option<Vec<AudienceTarget>>`: `Some` replaces the set and `None` preserves it.

- **Storage (both backends).** `None` leaves the `post_audiences` rows
  untouched. This is decided inside the write transaction, after the existing
  ownership check and under the existing lock (`FOR UPDATE` on PostgreSQL,
  `BEGIN IMMEDIATE` on SQLite). `None` counts as "audience unchanged" for no-op
  detection. Revisions still capture the prior audiences as they do now.
- **Feed events.** After an update, whether the Post has a Public audience comes
  from the stated set, or from the locked prior state when none is stated.
- **Web.** `update` passes omission through as `None` for Org and non-Org.
  Validation of stated Org audiences is unchanged; preserved targets are not
  revalidated.
- **AtomPub.** `update` passes omission through as `None` in place of its second
  audience read. The first read stays, because it feeds the ETag precondition.
- **Cleanup.** `audience_targets_or_public` is removed. Its remaining uses have
  a selection in hand and call `audience_selection_to_targets`.

Alternative rejected: reading the current audience in the web handler before the
write, as AtomPub does now. That is a smaller diff, but if the author narrows
the Post between the read and the write, the update restores the wider set.
`If-Match` covers that only when a client sends it.

Alternative rejected: requiring an audience on update. It differs from tags,
timezone and AtomPub, and breaks callers that omit it, including three browser
specs and the Emacs publish integration test.

Cost accepted: a client that forgets the field gets no error. Storage's update
types, both backends and their test constructors change.

No schema or wire change, and no new ADR. ADR-0212 says existing Posts change
only by explicit mutation; ADR-0207 already gives AtomPub this omission rule,
and ADR-0155 leaves each surface's omission rule to that surface. This brings
web into line with AtomPub.

No outline: the preserved-tags path already establishes the locking pattern.

## Acceptance

Each runs on both backends.

1. Web, non-Org: a Post targeting a Named Audience, and a Private Post, keep
   their audiences when updated with the audience omitted. The body edit is
   saved.
2. Web, Org: the same, for a body with no audience directive and no structured
   audience. A directive, or a structured audience, still replaces the set.
3. Web: a stated empty selection still makes the Post Private, and a Public Post
   updated with the audience omitted stays Public.
4. Race, through the web and AtomPub handlers: the author narrows a Post from
   Public after an audience-omitting update has passed its handler's reads but
   before its write transaction starts. The update does not restore Public. The
   test narrows from an injected media-ownership resolver, which runs at that
   point, and fails if either the handler or the service reads the audience
   beforehand and writes it back.
5. Storage: an otherwise unchanged update with no audience is a no-op, with no
   Revision and no new `updated_at`. A changed one writes one Revision with the
   prior audiences.
6. Feed events: an audience-omitting update that publishes a Public draft
   enqueues the public feeds, and one that publishes a restricted draft enqueues
   none. A content edit of a published Public Post still enqueues them.
7. AtomPub: the existing audience tests pass with unchanged assertions, and an
   update with the audience omitted keeps the current set.

Item 1, the omission half of item 2, and item 4 for both transports are seen to
fail before the fix.

Two existing web tests depend on the bug: `update_post_applies_tag_set_diff` and
`update_post_with_tags_unset_leaves_existing_tags_alone` create a Private Post,
rely on the update making it Public, and read it anonymously. They read it as
its author instead; their tag assertions stay.

`docs/ARCHITECTURE.md` states the audience omission rule for updates once, for
both transports; the AtomPub paragraph and the general Org omission sentence
agree with it and do not restate it. Doc comments on the changed fields and on
`update` agree with it.

## Boundaries

- Creation is unchanged: omission uses the Effective Default Audience.
- Bulk audience changes, publish/unpublish and the web editor are unchanged; the
  editor keeps sending its audience.
- Other update omissions (summary, lifecycle, title) are unchanged.
- No validation is added for structured Named targets on non-Org updates.
