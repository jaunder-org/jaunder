# ADR-DRAFT: Stale web clients are rejected by a build handshake

- Status: proposed
- Date: 2026-12-31
- Issue: [#2333](https://github.com/jaunder-org/jaunder/issues/2333)

## Context

The web client is a long-lived SPA
([ADR-0076](../0076-no-full-load-spa-navigation.md)), so a tab opened before a
deploy keeps running the old WASM indefinitely. Content-sensitive asset names
([ADR-0236](../0236-csr-vite-content-addressed-assets.md)) invalidate caches but
do nothing for a loaded tab. A reshaped server-function payload then breaks the
old tab: responses fail to decode, and a mutation the server applied is reported
to the author as a failure (#2328 nested `PostEditorSnapshot`, after which an
old tab's `posts::update` saved, failed to decode, and on retry hit the content
etag conflict of [ADR-0293](../0293-web-editor-content-etag.md)).

Server-function wire types are compiled into the WASM, so the WASM's identity is
exactly what an old tab and a new server can disagree on. The server already
compiles in the Vite-hashed WASM URL to render its shell, and the running page
knows the URL it booted from.

## Decision

1. **Build identity is the Vite-hashed WASM URL.** Server-only changes leave it
   unchanged and prompt no reload; any change to the WASM, including any wire
   type, changes it. A git revision was rejected: it would rebuild the
   content-addressed WASM and server derivations on every commit and prompt on
   every deploy.
2. **Every server-function call carries it.** The `#[macros::server]` client
   adds an `x-jaunder-build` header with the booted WASM URL.
3. **The `/api` seam rejects a mismatch before the function runs.** A present
   header that differs from the server's build gets HTTP 412 with body
   `WebError::ClientOutdated`; no server-function input is decoded and no body
   runs. Strict equality, not a minimum floor: client and server ship from one
   build. An absent header, or a server built without a CSR bundle, passes
   through unchanged — non-browser callers keep today's behavior.
4. **The `x-jaunder-build` header name, the 412 status and the unit
   `client_outdated` body are permanent.** A renamed header would silently
   return every deployed tab to pass-through. Only an outdated client receives
   the 412, so every past client that sends the header must recognize the status
   (which drives its prompt) and decode the body (which drives per-operation
   error text).
5. **The client prompts; the author reloads.** On a 412 the client shows an
   application-shell banner without remounting the current route, so unsaved
   editor text stays visible. Its Reload button performs a user-initiated
   document load: the old bundle cannot continue against the new server.

- Amends [ADR-0076](../0076-no-full-load-spa-navigation.md): its scan keeps no
  general allowlist, but exempts exactly one file,
  `web/src/client_outdated/component.rs`, for this stale-build Reload. Every
  other in-app navigation remains client-side.

## Consequences

- An old tab can no longer apply a mutation whose response it cannot read; the
  author gets one clear "reload" prompt instead.
- Tabs from builds before this decision, and callers that send no header, are
  never checked.
- In a multi-instance rolling deploy, a fresh client that reaches an old
  instance is told to reload; it recovers once the deploy completes. Jaunder
  deploys as one binary per site, so nothing more is built for this.
- Reloading discards unsaved edits; the banner says so. Local draft persistence
  is separate work.
- The hub multi-client version floor (`docs/hub-architecture.md`) remains
  separate and unimplemented; this handshake covers only the web SPA's private
  `/api` protocol.
