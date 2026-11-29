# An anonymous profile view is not a server error (#2199)

## Outcome

Opening an author's public profile while signed out no longer produces a 500
response or an ERROR log. `POST /api/subscriptions/is_subscribed` answers
`200 false` for an anonymous viewer, as its documentation already says.

## Approach and tradeoffs

**Server.** `is_subscribed` stops calling `require_auth`. It looks up the author
and asks storage whether the viewer returned by `viewer_identity()` — the helper
other public reads use — is a subscriber. Storage already answers `false` for an
anonymous viewer without running a query.

| Request                                  | Today             | After             |
| ---------------------------------------- | ----------------- | ----------------- |
| No credentials                           | 500 unauthorized  | 200 `false`       |
| Expired or invalid session cookie        | 500 unauthorized  | 200 `false`       |
| Invalid explicit `Authorization` header  | 500 unauthorized  | unchanged         |
| Unknown author, any viewer               | 200 if signed in  | 200 `false`       |
| Signed in, own profile                   | 200 `false`       | unchanged         |
| Storage fails on author lookup           | 200, if signed in | 500 storage error |
| Signed in, subscribed or not             | 200 answer        | unchanged         |
| Session store fails on a sent credential | 500               | unchanged         |

Returning a failed author lookup as an error is a deliberate fix in the same
lines: today every lookup failure is turned into "not subscribed", which
CONTRIBUTING forbids. A signed-in viewer then sees the control's existing failed
state.

Own profile needs no special case. `subscribe` rejects a self-subscription, so
storage has no such row, and the page hides the control on one's own profile
whatever the answer. The existing own-profile unit test asserts that storage is
never consulted; it changes to expect the storage call.

**Browser.** `SubscribeButton` reads the viewer from the session signal in its
outer reactive closure, before building the `Suspend`, instead of once,
untracked, when the query finishes. A read inside the `Suspend` can miss a
session change while the query is pending. Without this change, a visitor whose
session expired, but whose browser still holds the sign-in marker, could be left
with a Subscribe button now that the query succeeds with `false`. With it, the
button goes away once the page's session check succeeds and clears the marker,
and it appears for a live session whose marker was missing. The button can show
briefly before that check returns.

Rejected: having the page skip the request when no session is known. It saves
one cheap request per anonymous view, but needs a re-query when the session
check finds a live session with no marker. The server would need the fix
regardless.

No new types, endpoints, storage methods or wire changes.

## Acceptance

- A dual-backend server test posts `is_subscribed` with no credentials and gets
  200 with `false`, for a known and an unknown author; an invalid session cookie
  gets the same.
- An invalid explicit `Authorization` header is still rejected.
- A test shows an author-lookup storage failure is returned as an error rather
  than `false`; signed-in unknown author and own profile still return `false`.
- A browser test opens a public profile signed out, waits for the
  `is_subscribed` response, and sees no `/api` response with a 5xx status, no
  Subscribe control and no error.
- A browser test with a sign-in marker but no valid session cookie holds the
  session check, sees Subscribe once `is_subscribed` answers, then releases the
  check and sees the control disappear with no error. It must fail against the
  untracked read.
- The viewer-before-result rationale in `web/src/subscriptions/state.rs`, its
  logged-out test, and the comments in `component.rs` and `api.rs` state the new
  behavior; so does the subscription paragraph in
  `docs/flows/audiences-subscriptions-visibility.md`.
- Existing subscribe, unsubscribe and signed-in `is_subscribed` integration
  tests pass.

The no-ERROR-log half is covered by the 200 status: the ERROR came from the HTTP
trace layer's handling of 5xx responses, and an `Ok` result emits no boundary
event.

No visual-proof pair: the signed-out profile looks the same before and after.

## Boundaries

- Other `Auth` failures keep returning 500 here. `ErrorKind::Auth` covers not
  signed in, not an operator, and wrong login credentials, so one status would
  be wrong for some of them, and `NotFound`, `Validation` and `Conflict` have
  the same 500. #2203 covers the 4xx mapping for all of them together.
- `subscribe` and `unsubscribe` keep requiring authentication.
- No change to session reconciliation, the HTTP trace layer, or `error/wire.rs`.
