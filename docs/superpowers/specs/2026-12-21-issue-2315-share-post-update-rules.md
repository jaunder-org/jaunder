# Issue #2315 — share Post update rules between server decisions and the web editor

## Outcome

Three Post update rules are defined once in `common`, which builds for wasm. The
server's update decision (`storage/src/posts/update_decision.rs`), the web
server functions and the web editor all call them. The rules are the slug
freeze, the publication outcome with its intent vocabulary, and the Post content
validator. No update changes what it does, no wire value changes, and AtomPub
`ETag`/`If-Match` bytes stay identical.

## Approach and tradeoffs

A new module `common::post_update` holds the publication rules:

- **One intent type.** The editor's
  `PublicationIntent { Draft, PublishNow, PublishAt(t) }` and storage's
  `PublishUpdate { Unpublish, Publish { at } }` are the same three choices under
  two names. They become one
  `common::post_update::PublicationIntent { Draft, Publish, PublishAt(t) }`.
  `Publish` replaces `PublishNow`: on an update it keeps a stored instant, so
  "now" would mislead (AtomPub sends it for a live Post with no lifecycle). Its
  doc spells out the keep-or-stamp rule. Every `PublishUpdate` use (92, mostly
  in tests) is renamed. Storage's `From<PublicationState>` conversion moves with
  the type. We keep no alias or second enum.
- **Publication outcome.** `published_at_after` becomes
  `PublicationIntent::published_at_after(current, request_clock)`. The rule is
  unchanged: `Draft` clears it, `PublishAt(t)` sets `t`, and `Publish` keeps a
  stored instant or stamps the request clock. No editor code works out this
  outcome today. It moves so the client core (#1418) can call the server's own
  rule.
- **Wire mapping.** The server functions take `publish: Option<bool>` and
  `publish_at: Option<UtcInstant>`. Three places decode that pair today in
  `web/src/posts/api.rs`: the non-Org create, which also writes its own copy of
  the outcome (`publish_at.unwrap_or(request_clock)`), the non-Org update, and
  `structured_lifecycle` for Org. The editor encodes it in
  `ComposeState::inputs`. `PublicationIntent` gets
  `wire(self) -> (bool, Option<UtcInstant>)` and
  `from_wire(publish: bool, publish_at)`. The decode ignores `publish_at` when
  `publish` is false, as the server does today. Callers keep their own "missing
  lifecycle" handling for `publish: None`. All three decodes use `from_wire`.
  Create computes its instant with `published_at_after(None, ..)`.
  `structured_lifecycle` classifies that instant with the constructor below. The
  wire fields do not change.
- **Loaded classification.** The editor's
  `LoadedPublication { Draft, Scheduled, Live }` has the same shape and the same
  test (Scheduled iff `at > clock`, equality is live) as
  `common::org::PublicationState { Draft, Scheduled, Published }`.
  `PublicationState` moves into `common::post_update`, where Org normalization
  imports it. It gains a constructor from `(published_at, clock)` that replaces
  `loaded_publication` and the classification inside `structured_lifecycle`. The
  editor uses it in place of `LoadedPublication`. Its doc absorbs the editor's
  "classified once at load" note. `EditPublicationState::Live` is renamed
  `Published`, so the editor uses one word.
- **Slug freeze (ADR-0130).** `slug_is_frozen(published_at: Option<UtcInstant>)`
  is true when the Post is published or scheduled at the start of the update.
  `decide_post_update` uses it to decide whether the requested slug applies. The
  editor's `ComposeOptions` passes the `published_at` of its _current_
  publication. That is the loaded state, or Draft after a confirmed pullback
  (`EditLifecycleState::current_publication`). So the editor tracks the stored
  state the next update will start from. The editor's own `matches!(.., Draft)`
  check goes away.

**Content validator.** `PostContentEtag` and its canonical JSON hashing move
from `host::etag` to `common::etag`, next to the existing `ETag` type. The
SHA-256 `ETag` constructors (`sha256_of`, `from_sha256`, `from_content_hash`)
move too, and every caller imports them from `common`, with no forwarding shim
left in `host`. The audience canonicalization the validator serializes also
moves, into `common::visibility`: an empty list projects to Private, the targets
sort Public, Subscribers, Named by id, then Private, and the tokens are
`public`, `subscribers`, `named:<id>` and `private`. Host AtomPub's
`canonical_audiences` and its marker writer call it. `common` already depends on
`sha2` and `serde_json`. Feed fingerprints stay in `host`, because they hash
host feed types. The `common::etag` module doc stops pointing at `host::etag`.

The storage-specific parts stay in `storage`: locking, the tag diff over rows,
media locks and the search projection.

**Slug control presentation (decision for you).** The issue asks that the editor
"show the slug as fixed" for a published or scheduled Post, on the premise that
the field stays editable. It does not stay editable. ADR-0130 says scheduled and
live editors hide the slug control, and the editor does. This spec keeps it
hidden and changes only where that decision comes from. The alternative is to
show the frozen slug read-only, which is a new presentation that contradicts
ADR-0130's wording. It would need an ADR amendment and visual proof. The e2e for
a live Post is strengthened: `posts.spec.ts:1988` asserts `not.toBeVisible()`,
which a rendered but collapsed disclosure also satisfies. It changes to
`toHaveCount(0)`, as the scheduled checks at 3893 and 3966 already use.

Accepted cost: a wide, mechanical rename across storage, server and test code,
in exchange for one vocabulary across client and server.

## Acceptance

Proof to execute:

- Before the move, a fixture test pins the exact `ETag` strings for several
  `PostContentEtag` values. One is fully populated: title, summary, tags, and
  named plus subscribers plus public audiences. One is a draft with an empty
  audience list, which projects to `private`. After the move, the same literals
  pass from `common`.
- The existing `update_decision.rs` tests pass unchanged apart from the rename.
  The rules' own unit tests sit beside them in `common`:
  - the outcome table;
  - the slug freeze for draft, scheduled and published;
  - `from_wire(wire(intent)) == intent` for each intent, and that `from_wire`
    ignores `publish_at` when `publish` is false;
  - classification at the `at == clock` boundary.
- The existing tests pass unchanged: AtomPub, Org sync-marker and stale-content
  (`server/tests`), and the storage refresh and migration etag tests.
- The e2e passes for the hidden slug control on live and scheduled Posts and the
  visible control on a reopened draft, with the strengthened live assertion. Run
  it with `dev e2e-local` on those tests.
- `rg` finds no `PublishUpdate`, `LoadedPublication` or `PublishNow`. The
  compiler enforces the etag move.
- `dev validate-no-e2e` is green. The PR reports the change in raw wasm size
  against the ADR-0106 ceiling.

Deliverables to commit: the code move, the tests, the e2e assertion, and the
`docs/ARCHITECTURE.md` prose that names `PublishUpdate` and where the slug
freeze lives (around lines 1240 and 1269).

## Boundaries

- No change to update behaviour, the server-function or AtomPub wire, storage or
  migrations.
- The editor does not send or compute the etag yet (#2316).
- No ADR: D10 on #2216 already records the decision to share these rules. This
  is its application.
- No slug-control redesign, unless you choose the read-only alternative above.
