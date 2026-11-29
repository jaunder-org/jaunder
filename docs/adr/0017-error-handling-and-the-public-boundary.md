# ADR-0017: Error Handling — Typed Domain Errors, a Masked Public Boundary, and Typed Internal Sources

- Status: accepted
- Deciders: mdorman, Claude Opus
- Date: 2026-06-13

## Context and Problem Statement

Jaunder has two error "ladders":

- `WebError` (`web/src/error.rs`) — the **public**, serializable error returned
  to clients (web + API). It crosses the wire.
- `InternalError` (`web/src/error.rs`, `#[cfg(feature = "ssr")]`) — the
  **operator-side** error used inside `#[server]` functions; it never crosses
  the wire.

> **Annotation (2026-08-12).** The two locations above were accurate at decision
> time. `InternalError` now lives in `host/src/error.rs` (re-exported through
> `web::error`), and its flat `operator_message: String` has been replaced by
> the structured carrier described under "Forthcoming" below. See
> [ADR-0059](0059-thin-web-shell-error-layering.md), which picks this ADR's
> forthcoming carrier up and records the decision. Current inventory:
> [ARCHITECTURE.md](../ARCHITECTURE.md).

Beneath them, the storage and `common` crates define typed domain error enums
(`UserAuthError`, `UpdatePostError`, `PerformCreationError`, `MailError`,
`RegenerateError`, …) with `thiserror`.

Two recurring failure modes motivated recording a durable policy:

1. **Leakage.** Public constructors `WebError::storage(err)` /
   `WebError::server(err)` embedded the full `error_with_sources(err)` chain —
   raw DB/driver text — into a client-visible message. They were never used at a
   production boundary (boundaries already mask via `InternalError`), but they
   were reachable by accident. (analysis §2.4)
2. **Lossy stringification.** Several "catch-all" internal variants flattened a
   structured source into `Display` text at the point of failure
   (`Internal(String)`, `Send(String)`, `Storage(String)`, …), destroying the
   `sqlx::Error` kind / SQLSTATE / source chain needed to classify and triage
   failures. (analysis §3.1-A)

This ADR records the error-handling conventions that are now **decided and
implemented**. The further structural reshape of the internal carrier — a
`kind`/`ErrorClass`/`context` structure with field emission at the boundary
(analysis §3.1-B/C, tracked as `jaunder-kq8w.16`, pre-GitHub bead tracker) — is
**forthcoming** and will build on, not replace, this ADR.

## Decision Drivers

- Make invalid states unrepresentable; parse and reject at boundaries (project
  conventions).
- **Never leak internal error detail to a client.**
- **Preserve the typed cause to the boundary** so failures can be classified
  (infra vs. bug vs. client vs. external) — see ADR-0011 (observability).
- Prefer widely-understood tooling (`thiserror`) over bespoke machinery.
- Make the safe path the easy path: remove footguns rather than document around
  them.

## Decision Outcome

### 1. Domain errors stay typed (`thiserror`)

Expected failures are modeled as discrete variants in `storage`/`common` enums
and mapped outward to specific `WebError`/HTTP responses. We do **not** collapse
domain errors into an opaque carrier; matching on `NotFound` vs. `Unauthorized`
vs. `SlugConflict` must remain possible.

### 2. The public boundary masks; nothing else may leak

- `WebError` carries no raw internal text. Storage/server failures reach a
  client **only** through `InternalError`, which masks the public side
  (`"storage operation failed"` / `"server operation failed"`) while retaining
  operator detail for logs.
- `server_boundary` logs the operator detail and returns the masked public
  error.
- The leaky public constructors `WebError::storage`/`WebError::server` are
  **removed**; `error_with_sources` is `pub(crate)` so external code cannot
  build a leaky message with it. (§2.4)
- **Invariant:** internal error detail reaches a client only via the
  `InternalError` masking boundary. There is no public API surface that
  serializes a raw source chain into `WebError`.

### 3. Internal error variants preserve a _typed_ source, never a stringified one

At the point of failure, do not flatten the cause to a `String`. Instead:

- **Single concrete source** → carry it via `#[from]` / `#[source]` (e.g.
  `PerformCreationError::InvalidSlug(#[from] InvalidSlug)`,
  `…::Storage(#[source] sqlx::Error)`).
- **Heterogeneous sources** (a variant that legitimately wraps several unrelated
  error types) → carry `#[source] Box<dyn std::error::Error + Send + Sync>`. The
  boundary can still `downcast_ref::<sqlx::Error>()` to classify (SQLSTATE /
  pool timeout / I/O). Examples shipped in §3.1a: `UserAuthError::Internal`
  (sqlx + `io` + record-conversion) and `MailError::Send` (lettre address/SMTP +
  `serde_json` + file-capture `io`).
- **Context, not a cause** → when there is genuinely no underlying error object
  (e.g. a value that failed an `Option`-returning parse), carry the offending
  _value_ as context rather than inventing a source. Example:
  `RegenerateError::BadUrl(String)` holds the unparseable URL.

The `Box<dyn Error>` choice for heterogeneous variants is deliberate: it
preserves `source()` for every site and stays `downcast_ref`-able, without
forcing an artificial sub-enum or pulling the domain error into `anyhow` (which
would erase the typed outward mapping in #1).

## Forthcoming (not decided here)

The structured internal carrier — replacing `InternalError`'s flat
`operator_message: String` with `kind` / `ErrorClass` / `context` and emitting
them as discrete fields at the boundary, with `anyhow` as the operator-context
carrier — is analysis §3.1-B/C and is tracked as `jaunder-kq8w.16`. It extends
this ADR; the typed sources preserved per #3 are exactly what it will classify.

> **Annotation (2026-08-12).** This is no longer forthcoming. The bead-tracker
> id `jaunder-kq8w.16` is dead (the project moved to GitHub issues), and the
> structured carrier landed — `host/src/error.rs`, with `kind`/`ErrorClass`/
> `context`. [ADR-0059](0059-thin-web-shell-error-layering.md) records that
> decision, stating that it extends ADR-0017 and picks up its forthcoming
> carrier.

## Consequences

- Good: no client-facing leakage of DB/driver internals; operator logs retain
  full cause chains; sources remain typed and downcastable for classification;
  tooling stays familiar (`thiserror`).
- Cost: `Box<dyn Error>` erases the static type for heterogeneous variants —
  mitigated by `downcast_ref` at the boundary. The masking boundary must be used
  at every server function — enforced structurally by removing the leaky
  constructors.
- The typed-source convention (#3) must be **preserved through the
  SQLite/Postgres storage dedup** (analysis §1.1, `jaunder-kq8w.3`); the
  `authenticate` source-preservation in particular is noted there so the merge
  does not silently re-stringify.

## Addendum (2026-08-13): unexpected failures propagate or report (issue #58)

Preserving a typed source in an error enum is insufficient if a caller erases
the error before it reaches the T1→T2→T3 pipeline. The same typed-source
invariant therefore governs every continued-after-error path:

- An expected validation or domain rejection may deliberately become ordinary
  control flow (`Option`, a domain variant, or a documented fallback).
- An unexpected infrastructure, I/O, browser, subprocess, invariant, or decode
  failure must propagate with its typed source.
- If preserving the primary result or an intentional degradation makes
  continuation correct, the site reports the failure before continuing and
  states why continuation is safe. A comment without a diagnostic is not
  observability.

The rule is semantic. The spellings `.ok()`, `unwrap_or`, `let _`, `Err(_)`, and
`map_err` each express valid expected control flow as well as concealment, so no
broad syntax gate polices them. Clippy continues to reject bare unused
`must_use` results; review and behavior tests distinguish the error semantics.

Native runtime continuation goes through one `host::error` reporting interface
that emits the fixed warning and error-event metric atomically. Client-side
continuation uses the bounded authenticated intake recorded in ADR-0011.
Short-lived developer tools instead fail correctness-affecting operations or
write a contextual stderr warning for legitimate ancillary/cleanup failure.
Diagnostic self-failure uses only its fallback sink: reporting a reporter
failure through the same path would recurse.

The PII rule remains unchanged. A native typed source is rendered only after its
source chain is reviewed as PII-safe; the client intake cannot carry arbitrary
source text at all.

## Addendum (2026-11-29): client errors return 4xx (issue #2203)

The framework encodes every server-function error as HTTP 500, and the HTTP
trace layer logs every 5xx at ERROR. The `/api` response adapter therefore maps
the public error to a status, so that a caller's mistake does not look like a
server failure:

| `WebError`                            | Status |
| ------------------------------------- | ------ |
| rejected arguments, `Validation`      | 400    |
| `Unauthorized`                        | 401    |
| `Forbidden`                           | 403    |
| `NotFound`                            | 404    |
| `Conflict`                            | 409    |
| `Unavailable`                         | 503    |
| `Storage`, `Server`, `ServerFunction` | 500    |

- Status follows the kind that the raising site chose, so a server-side fault
  raised as a client kind loses its ERROR log. Two are accepted as `Validation`:
  a missing site base URL, which operators see as a warning banner, and an
  unacknowledged passkey-ceremony commit, which the write scope reports at WARN.
- `Unauthorized` means that no acceptable identity or credential was presented,
  including a wrong password. Deleting an unknown passkey also answers it, to
  stay neutral. It carries no `WWW-Authenticate`, because a Basic challenge
  makes browsers show their own password prompt.
- A known caller without the required authority is `Forbidden`, with a message.
  A separate kind that kept the `"unauthorized"` body under a 403 was rejected:
  more machinery for a body that contradicts its status.
- A hidden resource stays `NotFound`, the same as a missing one.
- A classified error on a plain HTML form post gets its status, without the
  redirect that the framework adds. The 500 rows have no mapping, so there the
  framework's redirect stands.
