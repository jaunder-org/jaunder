# Post update: decisions separated from effects (#1420)

## Outcome

Updating a Post through the web `update` server function or AtomPub `PUT`
behaves exactly as it does today. What changes is the code inside the storage
transaction. One pure function makes every decision, the backends only read and
write, and the decision is tested with no database, network or async runtime. A
report on #1420 answers fit question 2 of #2218 with measured line counts.

## How Post update works today

Both transports call `storage::perform_post_update_with_media_ownership`.

- **Before any transaction**, it derives the title and slug, canonicalizes and
  renders the body, resolves media ownership, and takes the media content locks.
- **Inside `WriteScope::run`**, it calls
  `PostStorage::update_post_with_proven_local_media`. Then it calls the pure
  `affected_post_feed_paths` and enqueues `feed_events` rows in the same
  transaction (ADR-0137).
- **The other trait method, `update_post`, has no production caller.** Only
  tests and the test-only `perform_post_update` use it.

The storage update is written once per dialect: a 106-line SQLite body, and a
90-line PostgreSQL body with two helpers. The two read in different orders, and
PostgreSQL reads tags and audiences twice.

Each body mixes locked reads with decisions:

- ownership (`NotFound` / `Unauthorized`);
- the expectation check (`update_expectation_error`);
- the tag diff;
- the no-op test (`update_scalar_is_noop` plus tag, audience and media
  equality);
- PostgreSQL's media lock set: the desired references plus the old current ones
  (ADR-0154).

Three keep-or-change rules are decided in SQL instead:

| Field          | SQL                                  | Rule                              |
| -------------- | ------------------------------------ | --------------------------------- |
| slug           | `CASE WHEN published_at IS NULL …`   | slug freeze (ADR-0130)            |
| `published_at` | `CASE … COALESCE(published_at, $10)` | publish transition                |
| timezone       | `COALESCE($15, timezone)`            | keep the zone unless one is given |

The publish transition is also recomputed in Rust, twice, in
`posts/lifecycle.rs`.

## Approach

### 1. One pure decision

A new module, `storage/src/posts/update_decision.rs`, holds the decision. It has
no sqlx, I/O or async.

- **Its rejection type is its own small enum.** The shell maps it to
  `UpdatePostError`, so no `sqlx::Error` type appears in the module.
- **`check_editable(Option<(owner, deleted_at)>, editor)`** returns `NotFound`
  or `Unauthorized`. It sees only the locked owner and deletion columns, so a
  missing Post or a non-owner triggers no further reads, as today.
- **`decide_post_update(locked, input)`** returns `Unchanged` or `Apply(plan)`.
  `locked` holds the locked `PostRecord` (it carries tags) and the current
  audience and media rows. `PostBookkeepingRow` is no longer used by update, and
  is deleted if nothing else uses it.
- **The plan names each change explicitly. Kept values are never re-bound.** A
  re-bound value would be rewritten from its decoded form: SQLite accepts legacy
  `published_at` encodings and always writes the canonical text.
  - The slug is kept or set, and is frozen when the locked `published_at` is
    set.
  - `published_at` is kept, set, or cleared, with the request clock used for a
    draft published now.
  - The timezone is kept, or set when the input names a different zone.
  - The plan also carries the search text from the final slug, the tag diff, the
    audience replacement (`None` keeps the current set), and the media lock set.
- **`update_scalar_is_noop` and `update_expectation_error` move into the
  module** and share one publish-transition function.
- **The rendered-title presence check stays where it is**, in row decoding. It
  is row integrity, not a decision.

### 2. One generic shell

`PostStorage` keeps one update method,
`update_post(tx, post_id, editor, input, local_media)`. It replaces both of
today's methods. Tests pass `ProvenLocalMediaRefs::default()`.

`PostStore<DB>` implements it once, in `storage/src/posts/update.rs` beside the
decision module, in this order:

1. Read the owner and deletion columns under lock, as an optional row
   (`LIFECYCLE_STATE_SQL`, shared with publish/unpublish/delete).
2. `check_editable`.
3. Read the Post record and its audience and media rows.
4. `decide_post_update`.
5. On `Apply`:
   1. `DB::lock_media_references(plan.media_lock_set)`;
   2. capture the revision (`capture_complete_post_revision::<DB>`);
   3. one `UPDATE` that applies keep-or-set binds and decides nothing, plus a
      separate `published_at` write only when the plan changes it;
   4. `replace_post_audiences::<DB>`, the tag statements (one
      `apply_post_tag_diff` helper, which `set_post_tags` on both backends now
      shares), and `replace_post_media::<DB>`;
   5. `materialize_proven_local_media`.
6. Re-read the record.

The lock order and the "only on change" rules are the same as today. No new
dialect surface is added: the shell reuses `LIFECYCLE_STATE_SQL`,
`fetch_lifecycle_post` and `lock_media_references`. `PostDialect::update_post`,
both dialect bodies and their helpers, and `PostPublicationClear` are deleted.

### 3. Feed invalidation stays put

After the write, `post_service` calls
`affected_post_feed_paths(previous, current)` in the same closure. It needs the
re-read record, which is the return value anyway. It stays in `post_service`
beside its other callers: create, publish, unpublish, delete and projection
refresh.

### 4. The test-only twins go

`perform_post_update` is deleted. Its callers, and the store-level tests of
`update_post`, move to the production path:
`perform_post_update_with_media_ownership` with a local-only
`PostMediaOwnership`, or the single `update_post`. That includes
`test_support::update_post_body_via_service` and
`test-support/src/performance.rs`.

### Unchanged

- Rendering, media resolution and content locks stay before the transaction.
- Transports keep their authentication, `If-Match` handling, wire mapping and
  error mapping.
- Audience omission stays `audiences: None` ("keep the locked set"). Each
  transport sets it deliberately, and since #2215 both keep the set.
- The web pre-read that decides `preserved_non_org_title` stays outside the
  transaction, because rendering depends on it. The report names it.

### Why this is equivalent

- **Concurrency.** The decision reads the slug, `published_at` and timezone from
  the row loaded under lock. On PostgreSQL that is `FOR UPDATE`, held until
  commit. On SQLite the whole scope runs under `BEGIN IMMEDIATE`. No other
  writer can change them before the `UPDATE`, so "keep" leaves the same bytes
  the `CASE`/`COALESCE` left.
- **Values.** "Set" binds the same value the SQL would have chosen.
- **Locks.** PostgreSQL takes the row lock, then the advisory media locks, then
  captures the revision, as today.

### Alternatives rejected

- **A new decision crate.** D7 has just removed the empty `application` crate. A
  crate needs mapping types and an ADR. Purity and runtime-free tests need only
  a module, and the report says what a crate would add.
- **Splitting `PostStorage` so that `post_service` orchestrates.** More trait
  churn and no extra purity.
- **Deciding feed paths before the write.** It would mean reshaping a helper
  that five other callers share.

### Cost accepted

Only review keeps the module free of sqlx, as D7 accepted.

## Acceptance

Proof to run:

- Unit tests (`#[test]`, no runtime) for `check_editable` and
  `decide_post_update`:
  - missing Post, wrong owner, deleted Post;
  - each expectation mismatch and a stale content etag;
  - a no-op across every compared field, tags, audiences and media;
  - the slug freeze for a published, scheduled and draft locked row, including a
    pull-back to draft that keeps the slug;
  - every `PublishUpdate` against a locked draft and a locked published row,
    giving keep, set or clear;
  - timezone kept or set;
  - search text from the final slug;
  - the tag diff;
  - audience replacement for `None` and `Some`;
  - a media lock set equal to desired ∪ old current references.
- Existing update tests pass on both backends (`#[apply(backends)]`), migrated
  where they used a removed twin:
  - storage `store.rs` and `post_service.rs`;
  - `server/tests/storage/posts.rs` and `server/tests/web/posts/update.rs`;
  - AtomPub `PUT`, including `If-Match` 412;
  - media ownership and materialization;
  - revision capture;
  - feed-enqueue rollback;
  - commit-indeterminate mapping.
- `rg` finds no `perform_post_update\b`, `PostPublicationClear`,
  `update_post_with_proven_local_media` or `PostDialect::update_post`. The
  update SQL decides nothing: `COALESCE($n, column)` only keeps a column the
  plan leaves unbound.
- `dev check` is green, including coverage and CRAP.

Deliverables to commit:

- the module and its tests;
- the generic shell;
- the migrated tests;
- the `docs/ARCHITECTURE.md` slug-freeze pointer (line ~1174) and the update
  description near line 959, retargeted (line 1075 stays accurate).

The report is a comment on #1420, not a committed file. It covers:

- fit question 2: how the in-transaction read was handled, and what stayed in
  the shell;
- where `affected_post_feed_paths` lives and why;
- what callers no longer need to know;
- the web title pre-read;
- ADR-0016 (no new dependencies; unchanged);
- before/after non-blank, non-comment production line counts (test modules
  excluded) for `storage/src/{sqlite,postgres}/posts.rs`,
  `storage/src/posts/{lifecycle,models,store,tags,update,update_decision}.rs`
  and `storage/src/post_service.rs`.

## Boundaries

- Only Post update. Create, publish, unpublish, delete, bulk mutations and
  `create_rendered_post` are unchanged. `set_post_tags` shares the tag-diff
  statements through one helper, with identical SQL.
- No schema, wire, error-mapping or observable behavior change on either
  transport or backend.
- No new crate, ADR or dependency. Whether the shape spreads is #2218's
  decision.
