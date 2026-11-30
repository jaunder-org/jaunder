# Issue #1421: GitHub is the delivery plan

## Outcome

GitHub milestones, issues and their native relationships are the only delivery
plan. `docs/ROADMAP.md` becomes a short landing page with no status, sequence or
issue list. The M0–M21 identifiers disappear from code and live documents.

## Approach and tradeoffs

**Authority.** A new ADR draft amends ADR-0000's fourth tier (ROADMAP as the
"When"):

| Question                                        | Owner                                                  |
| ----------------------------------------------- | ------------------------------------------------------ |
| What is planned, in what state, blocked by what | GitHub milestones and issues                           |
| What was decided                                | Accepted ADRs (a draft, proposal or stash is not one)  |
| What exists now, and committed direction        | `docs/ARCHITECTURE.md`                                 |
| What is being explored                          | Future design notes such as `docs/hub-architecture.md` |
| Where to look                                   | `docs/ROADMAP.md`: navigation and history only         |

The draft is projected into ARCHITECTURE.md's documentation section in the same
change. ADR-0000 gets a status-neutral pointer only.

**ROADMAP.md.** It states the product destination in a sentence or two, then
links the live milestones page, ARCHITECTURE.md, hub-architecture.md, the old
roadmap at a commit-pinned URL, and the disposition record on #1421. The simpler
alternative, deleting the file, loses the entry point that the documentation
index and CONTRIBUTING link to. A per-M-number table in the file was rejected:
once nothing cites the numbers, it is a second list to maintain.

**Disposition record.** A dated comment on #1421 lists every old roadmap item
and where it went. Nobody maintains it afterwards. Contents:

| Item                                                                             | Disposition                                                                                                                                             |
| -------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| M0–M8                                                                            | Shipped, except the two rows below                                                                                                                      |
| M1 guided setup                                                                  | `jaunder init` shipped non-interactive; an interactive guide is not planned                                                                             |
| M2 avatars                                                                       | Generated initials shipped; uploaded avatars milestone 24                                                                                               |
| M9                                                                               | Milestone 25                                                                                                                                            |
| M10 per-source retention                                                         | Milestone 16, as a reader-side window; the received archive is kept. The old exemptions (bookmarked, liked, replied, reposted) are input to that design |
| M11 read state / search / notifications                                          | #285 / milestone 24 / milestone 24                                                                                                                      |
| M12                                                                              | Milestone 26                                                                                                                                            |
| M13 profile / source settings and mute / social graph / notification preferences | Shipped / milestone 16 / milestone 26 / milestone 24                                                                                                    |
| M14 native API / mobile clients                                                  | Milestone 27                                                                                                                                            |
| M15 interactions and moderation / bookmarks / AT labelers / revision history     | Milestone 26 / milestone 24 / milestone 28 / shipped                                                                                                    |
| M16 mobile push                                                                  | Milestone 27                                                                                                                                            |
| M17 ingestion / WebMention replies                                               | Milestones 10 and 16 / #925                                                                                                                             |
| M18 OPML, inbound JSON Feed                                                      | Milestone 16                                                                                                                                            |
| M19 AT reading / PDS                                                             | Milestone 28 / milestone 29                                                                                                                             |
| M20, M21                                                                         | Milestone 30; AT OAuth profile 29; first-party authorization 27; OIDC idea #1938                                                                        |
| Full-text search                                                                 | Milestone 24                                                                                                                                            |
| Cross-backend migration                                                          | Shipped as portable backup and restore (ADR-0054)                                                                                                       |
| Org parser evaluation                                                            | Overtaken by the `orgize` fork (ADR-0228); no evaluation was recorded                                                                                   |
| Tag autocomplete / tag cloud and trending                                        | Shipped / #1984                                                                                                                                         |
| Operations and tooling                                                           | Milestones 32, 33 and 34                                                                                                                                |

The comment also notes that Milestone 0 (GitHub milestone 22) closed
independently of any architectural migration.

**Second plan in `docs/feed-reading.md`.** Section 9 holds a hand-kept issue and
blocked-by table, retired milestone names and an ASCII dependency graph. Replace
it with links to milestones 10, 16 and 26 and a plain statement that the ideas
in §§4–8 without issues are exploratory. Confirm each table edge exists as a
native link first. Remove the stale "in flight" and "pending merge" status at
`hub-architecture.md`'s head and §4.

**Tracker edits.** Each milestone's "In scope" line gains one clause, with the
rest of the description, including `Base:`, unchanged:

- 16:
  `per-source settings, including mute and a reader-side retention window that keeps the received archive`
- 24:
  `bookmarks, uploaded avatars, and notifications (follows, replies, mentions, boosts, and likes) with preferences and email and Web Push delivery`
- 26:
  `replies, boosts, quotes, likes, and content warnings; following and follower management, follow approval, block and mute, and operator defederation`
- 27:
  `a documented native API with its client authorization, and mobile push notifications`
- 28: `AT labeler integration`

#1984 gains a note for tag cloud and trending tags. No issues are created.

**M-number removal.** Comment and prose edits only:

- Drop `M2.9.8:`-style labels from tests (`server/tests`, `end2end/tests`), and
  `(M8)` from `feed_regenerate.rs`, `CONTEXT.md` and the MarsEdit checklist.
- Reword "M13 swaps this", "later milestones" and similar in
  `common/src/visibility.rs`, `storage/src/subscriptions.rs`,
  `server/src/media.rs`, `server/tests/storage/lookups.rs` and
  `server/tests/web/web_tags.rs`. `SubscriptionPolicy` keeps, in words, that it
  is the seam where follow approval goes.
- ADR-0015, ADR-0020 and the Layer C draft: replace each M-number with the
  capability it named ("M12" becomes "ActivityPub publishing"), and drop
  ADR-0020's "Roadmap:" line. No decision changes, but some of this is accepted
  Decision text, which ADR-0127 says is never edited and #1421 advised against
  editing. The user judged the references not worth keeping; the new ADR records
  this as a one-off exception, not a precedent.
- Drop the same plan's `tags.N` labels (`web_tags.rs`,
  `server/tests/storage/tags.rs`, `server/tests/web/posts/listing.rs`) and
  CONTRIBUTING's "no `M`/`§` prefix" clause.

**Guidance.** CONTRIBUTING's development workflow gains a short section: GitHub
is the delivery authority; containment (parent/child) is not a prerequisite
(blocked-by); issues state fixed outcome, non-goals, invariants, flexible
implementation choices and completion evidence; landing a changed contract
obliges updating directly dependent issues; consequential behavior, security,
compatibility or ADR changes need an explicit decision. Its ROADMAP entry,
`docs/README.md`'s ROADMAP row and the hub-architecture header follow suit.

**Agent skills** live in the NixOS repo. The `nixos-7c` session is asked to
update `triage.md`, `jaunder-milestones` and `jaunder-adr-projection`. This PR
does not depend on that work; activation is the user's.

**#172 handoff.** At landing, a comment on #172 gives the authority rule and
links, and notes that `main` must sync into `next` before #172 uses it.

## Acceptance

- `rg '\bM([0-9]|1[0-9]|2[01])\b'` matches only SVG path data
  (`web/src/icon/paths.rs`, `web/src/themes/component.rs`,
  `test-support/src/lib.rs`), `elisp/README.md`,
  `tools/dev/tests/test_index.py`, the new ADR, and this spec until its
  deletion. `rg 'tags\.[0-9]' server/tests` matches nothing.
- Every item in the old ROADMAP appears in the #1421 comment, and every open
  milestone it names has matching scope.
- ROADMAP and `feed-reading.md` hold no status, order or issue list;
  CONTRIBUTING, ARCHITECTURE, `docs/README.md` and hub-architecture agree on the
  authority table. Review of the diff is the check; no gate covers the draft's
  projection or links under `docs/superpowers/`.
- The code diff is comments only. `doc-links`, `adr-view-parity`, `dev check`
  and CI pass.
- #172 has the handoff comment, and the NixOS agent has acknowledged the
  request.

## Boundaries

No product work, protocol redesign, acceptance of #282's proposed ADRs, stash
changes, or detailed plans for distant milestones. ADR-0020's model is
unchanged. No new gate enforces the M-number removal.
