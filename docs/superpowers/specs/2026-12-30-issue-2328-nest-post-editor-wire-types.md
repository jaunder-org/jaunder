# Issue #2328 — nest the Post editor wire types

## Outcome

The `posts::get_preview` and `posts::update` responses nest their inner value
under its Rust field name instead of flattening it:

| Response                                                      | Before (flat)                                                      | After (nested)                                                             |
| ------------------------------------------------------------- | ------------------------------------------------------------------ | -------------------------------------------------------------------------- |
| `get_preview` (`PostEditorSnapshot`)                          | `{post, fetched_at, audience, content_etag}`                       | `{snapshot: {post, fetched_at}, audience, content_etag}`                   |
| `update` (`UpdatedPost`, inside `MutationOutcome::Confirmed`) | `{timezone, post_id, slug, published_at, permalink, content_etag}` | `{post: {timezone, post_id, slug, published_at, permalink}, content_etag}` |

This follows the rule at `common/src/seed.rs:163` and unblocks #1418, whose type
generator does not model `#[serde(flatten)]`.

## Approach and tradeoffs

- Remove both `#[serde(flatten)]` attributes and their "Flattened so the wire
  stays…" doc comments in `web/src/posts/api.rs`. The Rust structs and every
  Rust consumer (the editor, `page_state`, `edit_state`, server tests that
  deserialize through serde) are unchanged.
- Update the readers that index the raw JSON:
  - `server/tests/web/posts/history.rs:90` — `["Confirmed"]["timezone"]` →
    `["Confirmed"]["post"]["timezone"]`.
  - `end2end/tests/summary-presentation.spec.ts` — the `UpdatedPost` type
    becomes `{ post: { post_id; permalink }; content_etag: string }`.
  - `get_preview` readers move under `snapshot`:
    `default-post-format.spec.ts:43`, `posts.spec.ts:1500` and `:3934–3955`,
    `theme.spec.ts:87–99`. `production-baseline.ts` reads `.audience`, which
    stays top-level.
- Alternative considered: inline `post`/`fetched_at` into `PostEditorSnapshot`
  so the preview wire keeps `.post`. Rejected: `AuthoredPostSnapshot` is shared
  with the public presentation response and the server tests compare the two,
  and the issue fixes the Rust shapes.
- Accepted cost (decided 2026-12-30 in the issue): a tab running pre-deploy wasm
  that saves after the deploy commits the save but cannot read the nested
  `UpdatedPost`, so it reports the outcome as indeterminate. Nothing is lost; a
  reload fixes it.

## Acceptance

- One host-native serde test in `web/src/posts/api.rs` pins the nested JSON of
  each type: the `snapshot` and `post` keys exist, and the inner fields are
  absent at the top level.
- The `server/tests/web/posts/` tests for `get_preview` and `update` pass. Two
  edits: the `history.rs` JSON path above, and the `update` responses that tests
  decoded as a bare `SavedPost` (lenient only while flat) now decode through a
  `confirmed_updated_post` helper beside `confirmed_created_post`.
- The touched Playwright specs pass under `dev e2e-local`:
  `default-post-format`, `posts` (the two `get_preview` readers), `theme` and
  `summary-presentation`. Nothing reads the `summary-presentation` type's fields
  at runtime, so `tsc` is what checks it.

## Boundaries

- No changes to Rust field names, other response types, or the request side.
- No compatibility shim for old clients. The cost is accepted above.
