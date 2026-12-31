# Reject stale web clients with a build handshake (#2333)

## Outcome

A browser tab running a WASM bundle from a different build than the server it
calls is rejected before any server function runs, and the author sees a
"Jaunder was updated — reload" banner instead of decode errors or a save
misreported as failed. Unsaved editor text stays on screen; reloading is the
author's choice.

## Approach and tradeoffs

**Build identity is the Vite-hashed WASM URL** (e.g.
`/assets/csr_bg-AbC123.wasm`). The server already compiles it in
(`server/build.rs` → `bundle::WASM_URL`), and the running page already exposes
the URL it booted from (`window.__jaunderWasmUrl`, set by `csr/entry.js`). Wire
types are compiled into the WASM, so any reshaped server-fn payload changes the
URL, while a server-only change (a server-fn body) does not and prompts no
needless reload. Rejected: a git revision, which would rebuild the
content-addressed WASM and server on every commit and prompt on every deploy.

**Flow:**

| Step   | Who                                            | What                                                                                                                                                                                                                                         |
| ------ | ---------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| send   | WASM client (`#[macros::server]`'s `client =`) | A thin wrapper around `BrowserClient` adds `x-jaunder-build: <booted WASM URL>` to every server-fn request. If the page has no `window.__jaunderWasmUrl` (e.g. wasm-bindgen browser tests), the header is omitted, which means pass-through. |
| check  | server, `/api` seam (`server_fn_response`)     | Before calling `leptos_axum`: header present and not equal to this server's build → reject. Header absent, or the server built without a CSR bundle (`WASM_URL = None`) → pass through unchanged.                                            |
| reject | server                                         | HTTP **412 Precondition Failed** with body `WebError::ClientOutdated` (a unit variant, JSON `"client_outdated"`; its `Display` is the reload message). 412 is used by no other `WebError` variant.                                           |
| detect | WASM client wrapper                            | On a 412 response, set a module-global "client outdated" signal; the response still decodes into `ClientOutdated`, whose message per-component error displays show.                                                                          |
| prompt | `AppShell` `WarningBanners`                    | A `role="alert"` banner in both layouts, outside `<Outlet/>` so the current route (and the editor's `ComposeState`) is not remounted, with a Reload button that calls `window().location().reload()`.                                        |

The expected build value is a constructor parameter of the `/api` route
(ADR-0016), not read from a global inside the handler, so server tests inject it
without a real CSR bundle. Strict equality, not a minimum floor: client and
server ship from one build. The server check is pure (expected build, request
header → pass or reject) and unit-tested.

**Where the client code lives.** A new `web/src/client_outdated/` vertical
(ADR-0070 split): an ungated, host-tested pure module decides the header value
from the optional boot URL and whether a response status means "outdated"; the
wasm-only shells are the `Client` wrapper (window global, header, signal) and
`component.rs`, the banner. Because the macro emits `type Client = …` on every
target, `client =` names a target-selected alias: the wrapper on wasm, the
macro's existing default on host. Wasm-only shells stay outside the host
coverage denominator as other `component.rs` files do.

**ADR-0076 amendment.** A new draft ADR,
`docs/adr/drafts/stale-web-client-build-handshake.md`, amends ADR-0076: the
user-initiated stale-build reload is a permitted document load, the one entry in
a scan that otherwise has no allowlist. The `no-full-reload` ast-grep rule gains
one `ignores:` entry naming exactly `web/src/client_outdated/component.rs`;
every other `web`/`client` file stays covered.

**Accepted limitations** (recorded in the ADR):

- Tabs opened before this feature ships, and non-browser callers (curl, direct
  e2e `page.request.post`, hand-built server-test requests) send no header and
  are never checked.
- The 412 status and the unit `client_outdated` body are permanent: an outdated
  client must recognize the status and decode the body.
- During a multi-instance rolling deploy a fresh client reaching an old instance
  is told to reload; it recovers when the deploy completes.
- The banner warns that reloading discards unsaved edits; drafts are not
  persisted locally.

## Acceptance

Proof to execute:

- Server integration (`server/tests/web/`, real router via `make_app!`, both
  backends): `posts::update` with a mismatched `x-jaunder-build` returns 412
  with a `ClientOutdated` body, and the Post's content is unchanged afterwards.
- Server integration: the same call with the matching build value, and with no
  header, succeeds exactly as today.
- Unit: the server check passes when its expected build is absent or the header
  is absent, and rejects only a present mismatch; the client's pure module omits
  the header without a boot URL and recognizes only 412 as outdated.
- E2e (`end2end/tests/`): with the editor open and text typed, a `page.route`
  rewrite of `x-jaunder-build` to a stale value makes a save show the banner;
  the typed text is still in the editor. The route is then removed; clicking
  Reload boots the current build (declared with `allowSecondBoot`), and after a
  server-fn call on the reloaded page the banner is absent.
- The `no-full-reload` ast-grep tests still reject
  `window().location().reload()`, and the static scan over `web/src` passes only
  because of the single named exemption.

Deliverables to commit: the code, those tests, the ADR draft, and its projection
into `docs/ARCHITECTURE.md` (Server-fn surface and Rendering model sections).

## Boundaries

In scope: `/api/{*fn_name}` server functions and the web SPA only. Out of scope:
AtomPub, feeds, media, `/api/client-telemetry`, the early WASM fetch, automatic
reload, local draft persistence, the hub version floor
(`docs/hub-architecture.md`), and native or Emacs clients.
