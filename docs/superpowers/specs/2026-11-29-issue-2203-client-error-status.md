# Client errors from server functions return 4xx

## Outcome

When a caller causes a server-function error (not signed in, denied, not found,
rejected value, conflict), `/api` answers with a 4xx status, so the HTTP trace
layer logs no ERROR and the request is not counted as a 5xx. Errors classed
storage, internal or external still return 500.

## Approach and tradeoffs

The `/api` response adapter (`server/src/server_fn_response.rs`) already decodes
each framework error body into `WebError` and asks
`WebError::server_fn_error_status` for a status. That mapping gains the missing
client variants; no new types or second path are added.

| `WebError`                                 | Status      |
| ------------------------------------------ | ----------- |
| `ServerFunctionInput` (rejected arguments) | 400 (today) |
| `Validation`                               | 400         |
| `Unauthorized`                             | 401         |
| `Forbidden`                                | 403 (today) |
| `NotFound`                                 | 404         |
| `Conflict`                                 | 409         |
| `Unavailable`                              | 503 (today) |
| `Storage`, `Server`, `ServerFunction`      | 500 (today) |

- **Denials become `Forbidden`.** A signed-in non-operator (`require_operator`)
  and a user without invitation authority have established an identity, so they
  raise `ErrorKind::Forbidden` with class `Client`. Their body changes from
  `"unauthorized"` to `{"forbidden":{"message":…}}`, for example "operator
  access required". The alternative, a new kind projecting to `Unauthorized`
  with a 403, was rejected: more machinery for a body that contradicts its
  status. Accepted cost: these denials move from `error.kind=auth` to
  `forbidden` in logs and metrics.
- **Every other `Auth` error is 401**, body unchanged: missing or stale session,
  wrong password at login or on re-entry, explicit credential on a cookie-only
  endpoint, a session whose user is gone, and the neutral passkey-deletion
  rejection. No `WWW-Authenticate` is sent, because a Basic challenge would make
  browsers show their own password prompt.
- **Status follows the existing kind.** Passkey sign-in failures are already
  `Validation`, so they become 400 where a wrong password is 401; upload size,
  quota and theme rate limits are `Validation` too and become 400. Reclassifying
  those is not part of this issue.
- **Installed-theme faults stay internal.** A missing installed built-in theme
  (preview and copy) raised `NotFound`; it becomes an internal error with the
  generic body (approved during review). `canonical_copy_draft`
  (`web/src/themes/api.rs`) reports an invalid _installed_ theme package as
  `Validation`, unlike the integrity checks beside it. Left alone, this change
  would remove its only ERROR log, so it becomes an internal error; its body
  becomes the generic server error. Two other server-side conditions reported as
  `Validation` are accepted as 400: a missing site base URL (an operator
  setting, shown by the warning banner), and a passkey ceremony whose commit was
  not acknowledged (already reported at WARN by the write scope).
- **Hidden resources stay hidden.** Private Posts keep answering the same 404 as
  missing ones.
- **The per-site 404 goes away.** `set_not_found_status` in
  `web/src/posts/server.rs` duplicates the mapping and is deleted.
- **Plain HTML form posts.** The framework answers these with a 302 to the
  referrer. Every mapped error now gets its real status with `Location` removed,
  as rejected arguments do today. Nothing depends on that redirect: all forms
  are rendered by wasm components, and nothing reads the error query the
  framework appends. Unmapped (500-class) errors are untouched.

Body exceptions to the issue's "bodies unchanged" are the denials and the
installed-theme fault above. Record the mapping as a dated addendum to ADR-0017,
correct ADR-0065's statement that all function-body errors remain 500, and
update `docs/ARCHITECTURE.md` (error pipeline and `require_operator`).

## Acceptance

- Tests on the adapter cover every row of the table, including that 500-class
  errors stay 500, and that a mapped form-post error has its status and no
  `Location`.
- A test through the observability-wrapped router shows that a client error from
  a real server function logs nothing at ERROR. Its control is a 500-class error
  that produces the trace layer's own failure event (not merely the error
  boundary's ERROR).
- A signed-in non-operator gets 403 and an anonymous caller gets 401 from an
  operator-only function; likewise for invitation authority. A wrong password at
  login gets 401.
- Existing server tests and `end2end/tests/theme-api.spec.ts` assert the new
  statuses, and `end2end/tests/admin-site.spec.ts` asserts the denial message.
  Each changed assertion keeps its body check, except where the body changes
  above. Assertions on storage, internal and external failures stay 500.
- The browser client decodes 4xx bodies as before: the two specs above and an
  existing login-failure flow pass.
- Comments and docs no longer describe the 500s as the contract, including the
  `require_operator` doc and the adapter's module doc.

## Boundaries

- #2199 (`is_subscribed` should return `false` for anonymous callers) stays
  separate; here that call only goes from 500 to 401.
- No change to who is allowed to do what, to AtomPub, media, feed or projector
  responses, or to the log level of 5xx responses (503 included).
- No visual change, apart from the denial message text on operator pages.
