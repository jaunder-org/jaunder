# Issue #2093 — Manage Posts "Next page" must not pair new filters with a stale cursor

## Outcome

On Manage Posts (`/posts/manage`), a User can only page forward from a cursor
that belongs to the page loaded for the current filters: "Next page" is disabled
while a Post list load is in flight, and a failed load no longer leaves the
previous filter's page on screen.

## Problem

Changing a filter (Apply filters, State, Audience) sets the cursor to `None` and
starts a new `list_managed_posts` load, but the previous filter's page stays
rendered until that load settles. "Next page" stays enabled in that window (it
is disabled only for a pending bulk operation or an open confirmation). Clicking
it sets the cursor to the **old** page's `next_cursor` while the filter signals
already hold the **new** values, so the next request pairs filter B with a
cursor computed for filter A. The cursor carries only `updated_at`/`post_id`, so
B's results silently start partway through.

The same pairing happens after a **failed** load: today an error leaves the old
page rendered with `loading` false, so "Next page" is enabled again with filter
B and A's cursor.

## Approach and tradeoffs

Invariant: the rendered page is either the latest list load's successful result,
or a load is in flight. Both halves already have one choke point —
`begin_list_load` / `finish_list_load` in `ManagePageState`, which every load
(filter change, Next page, post-bulk-operation reload) goes through.

- **Disable while loading.** "Next page" is also disabled while `loading` is
  true. `begin_list_load` sets it; only the latest load's completion (#1988)
  clears it.
- **Failure clears the page.** `finish_list_load` with an error clears the
  rendered page as well as showing the error, so a stale page can never outlive
  a failed load. The list blanks only on failure, alongside the error alert;
  rows from a different filter under a failure message were misleading anyway.
  Selection is separate state and is unaffected.
- **Guarded advance in host-tested state.** The click calls a new
  `ManagePageState` method that reads its own rendered page's `next_cursor` and
  does nothing while a load is in flight — the same pattern as
  `HistoryListState::begin_load_more` / `DraftListState::begin_load_more` in
  `web/src/posts/page_state.rs`. Host unit tests lock the state rule; the
  button→method wiring is CSR-only and is proved by E2E.
- **Ordering note.** Filter handlers set signals synchronously; the load effect
  (and so `begin_list_load`) runs on the next microtask. The browser drains
  microtasks before dispatching the next input event, so no click can land in
  that gap. The fix relies on this; it adds no mechanism for it.
- **Rejected:** clearing the page whenever filters change. It closes the
  in-flight window too, but blanks the list on every Next page and reload, a
  visible change the issue does not ask for.
- **Accepted cost:** during a slow load the User cannot click Next page, even
  when that load was itself a Next page.

## Acceptance

Proof to execute (no checked-in report):

1. Host unit tests on `ManagePageState`:
   - settled page with a `next_cursor` → begin a new load → advance: cursor
     unchanged; settle Ok → advance: cursor is the settled page's `next_cursor`;
   - settled page with a `next_cursor` → begin a new load → settle `Err`: page
     is cleared, error is set, and advance leaves the cursor unchanged.
2. E2E in `end2end/tests/manage-posts.spec.ts`: 52 seeded "Managed Post"s (first
   page has more); stall the `list_managed_posts` request whose search is
   `Managed` (matches all 52); while it is held, "Next page" is visible and
   disabled; after release it is enabled. This fails before the fix.
3. Existing manage-posts E2E (paging across pages, superseded-filter discard)
   still passes.

Visual impact is the button's existing disabled styling during a load and an
empty list on load failure; no visual-proof pair is required.

## Boundaries

- No server, cursor-format, or `list_managed_posts` contract change.
- No change to toolbar, selection, or confirmation behavior, or to the
  superseded-load generation (#1988).
- No previous-page navigation or other pagination redesign.
