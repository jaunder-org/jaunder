# Issue #2323: serve HTTP on a Unix domain socket

## Outcome

`jaunder serve --bind unix:/run/jaunder-blog/jaunder.sock` (or the same value in
`JAUNDER_BIND`) serves HTTP on a Unix domain socket instead of TCP. A reverse
proxy on the same host connects through that file, so running several instances
needs no loopback-port bookkeeping, and the socket's permissions decide who may
connect. TCP binds behave exactly as they do today.

## Approach and tradeoffs

**Bind setting.** `--bind`/`JAUNDER_BIND` takes either today's `SocketAddr` or
`unix:<path>`. The path must be absolute and fit the kernel's `sun_path` limit
(107 bytes). Anything else is rejected at parse time, so the proxy
configuration, the runtime-info file and the operator all name the same file,
and a path that is too long fails at parse rather than at bind. axum 0.8 already
serves `tokio::net::UnixListener`, so the serve loop just accepts either
listener. No new dependency is needed.

**Transport Peer.** ADR-0205 roots forwarding trust in the Transport Peer, which
is currently a TCP `SocketAddr`. It becomes either a TCP address or "a Unix
socket peer". A Unix peer has no IP and is never an Effective Client IP itself.
axum implements connect info as `SocketAddr` only for TCP. Left alone, a Unix
request would arrive with no peer and quietly resolve as
`transport-unavailable`. To prevent that, one Jaunder Transport Peer type
supplies the connect info for both listener kinds and replaces
`ConnectInfo<SocketAddr>` everywhere, including the request-address context.
After the change no reader of `ConnectInfo<SocketAddr>` remains. Current readers
are trusted-proxy resolution, its telemetry outcome and tests. No rate or abuse
control reads it today.

**Trust opt-in.** The existing trusted-proxy list (`--trusted-proxy`,
`JAUNDER_TRUSTED_PROXIES`, and through it the NixOS module's `trustedProxies`)
accepts a literal `unix` member. With `unix` present, every Unix socket peer is
trusted. Without it, forwarding headers from Unix peers are ignored, just as
they are for an untrusted TCP peer. A Unix listener's peers are all
proxy-equivalent processes that passed the socket's permission check, so a
yes/no trust is enough. A separate flag was rejected because it would add a
second trust setting and a second module option. IP and CIDR members keep their
meaning: they mark which hops in the forwarded chain are trusted.

| Listener | Peer trusted? | Forwarding evidence    | Effective Client IP | Outcome             |
| -------- | ------------- | ---------------------- | ------------------- | ------------------- |
| TCP      | no            | ignored                | peer IP             | `socket`            |
| TCP      | yes           | valid chain            | first untrusted hop | `forwarded`         |
| TCP      | yes           | bad/absent/all-trusted | peer IP             | as today            |
| Unix     | no (default)  | ignored                | none                | `socket`            |
| Unix     | yes (`unix`)  | valid chain            | first untrusted hop | `forwarded`         |
| Unix     | yes           | bad/absent/all-trusted | none                | same outcome as TCP |

A bad or absent chain never rejects the request, as ADR-0205 already requires.

**Chain walk ownership.** `axum-client-addr`'s resolver needs the peer's IP to
start a walk, and a Unix peer has none. Jaunder already parses both header
families into canonical, agreed IP chains (≤32 hops) before calling the crate.
So Jaunder walks that validated chain from right to left itself, using the
crate's `ClientIpConfig::is_trusted_proxy` for CIDR matching. It does this for
both listener kinds, which removes the two per-header resolver configs. Header
grammar and canonicalization are already Jaunder's. The crate keeps CIDR parsing
(`IpCidr`) and membership only. That walk is about ten lines (`resolve.rs`) and
already sits behind Jaunder's opaque-hop rejection. This narrows ADR-0205's "the
crate owns right-to-left resolution". The simplest alternative, feeding the
crate a fake trusted IP for Unix peers, would put a magic address into the trust
set, and was rejected. Every existing conformance case keeps its expectation
against the new walk.

**Socket file lifecycle.** Startup takes the storage lock first, as today, then
handles the socket path:

- If nothing is at the path, bind there.
- If a socket is at the path and refuses a connection, it is stale from an
  unclean exit: remove it, then bind.
- If a socket is at the path and accepts a connection, or would block because
  its backlog is full, a live server owns it: refuse to start. The probe is a
  non-blocking connect, so it never hangs.
- If the path holds anything other than a socket, or the probe fails any other
  way (for example permission denied): refuse to start. Nothing is removed.

The connect probe covers what the storage lock cannot: two instances on
different data directories pointed at the same socket path. On graceful shutdown
the server removes the socket after draining, before the runtime file is removed
and the storage lock is released. It removes the socket only while the path
still names the socket it bound (same device and inode), so it never removes a
replacement or a non-socket. A forced exit (second SIGINT) removes the runtime
file but deliberately leaves the socket; the next start clears it as stale.

**Permissions.** Jaunder adds no mode option. The socket gets the ordinary
`bind(2)` result: mode `0777 & ~umask`, and the process's group, or the parent
directory's group if that directory is setgid. Linux needs write permission on
the socket to connect, so the default umask `022` leaves only the owning user
able to connect. Operators widen access with the service manager (`UMask=`,
`Group=`, a restricted `RuntimeDirectory`). This is the "set by the service
manager" option in the issue. A `--bind-mode` flag was rejected because the
service manager already controls this.

**Runtime-info file.** A TCP serve writes exactly what it writes today. A Unix
serve writes `{"pid","start_time"}` before binding and
`{"socket":"/abs/path","pid","start_time"}` after binding. The `socket` field is
its readiness signal, as a nonzero port is for TCP. `jaunder shut-down` accepts
either ready form and still refuses a not-yet-ready one. The existing TCP-only
consumers (e2e, Elisp, ux-sandbox and proxy harnesses) are untouched, because
they always bind TCP.

**Decision record.** One new ADR draft, "Unix-socket listener and Transport Peer
trust", covers the peer kinds, the `unix` trust member, the narrowed chain walk
ownership and the socket lifecycle. It names each decision it amends:

- ADR-0205: the delegation narrows to CIDR matching, and a Unix peer with no
  usable chain yields no Effective Client IP.
- ADR-0035: the runtime-file schema gains the Unix form.
- ADR-0181: "port-zero" generalizes to "not ready".
- ADR-0144: `--bind` gains the `unix:` form.

Its projection goes into `docs/ARCHITECTURE.md` ("Deployment" and the
runtime-file paragraph). The `--trusted-proxy` and `--bind` help text is updated
to match. The NixOS option description is left to #2324.

## Acceptance

Proof to execute: focused Rust tests through `dev test-local`, then the ordinary
ship gates.

1. CLI parses `unix:/abs/path` for flag and env, and rejects `unix:rel/path`,
   `unix:` and a path over the `sun_path` limit. TCP values parse exactly as
   before. `unix` is accepted as a trusted-proxy member, alone and next to
   CIDRs.
2. End-to-end serve over a real Unix socket on both backends
   (`#[apply(backends)]`): an HTTP request over the socket gets a 200. The
   runtime file names the socket path. The socket is gone after graceful
   shutdown.
3. Forwarding over a Unix socket: with no `unix` member, a request carrying
   `X-Forwarded-For` resolves to no Effective Client IP with outcome `socket`.
   With `unix`, it resolves to the forwarded client with outcome `forwarded`,
   and IP members still mark trusted hops. A trusted Unix peer with a malformed
   or conflicting chain gets that outcome and no Effective Client IP. A list
   holding only `unix` leaves TCP peers untrusted. Every existing TCP
   trusted-proxy case keeps its expected result.
4. Stale and foreign paths: a stale socket file is replaced and serving
   succeeds. A live listener at the path refuses startup. A regular file at the
   path refuses startup and is left intact. A socket that replaced ours before
   shutdown is not removed. Socket tests create their sockets under a short
   directory, since session temp paths can exceed `sun_path`.
5. `jaunder shut-down` stops a Unix-bound instance and refuses its pre-bind
   identity.
6. Deliverables to commit: the ADR draft and its ARCHITECTURE projection, plus
   `docs/DESIGN.md#trusted-reverse-proxies` and `docs/deployment.md` sections
   covering the `unix:` bind, the `unix` trust member, the umask/group
   permission rule and a Caddy `reverse_proxy unix//…` example.

## Boundaries

- No NixOS module change (#2324 consumes this interface).
- No systemd socket activation (`LISTEN_FDS`), abstract-namespace sockets,
  multi-listener or multi-instance-per-process serving.
- No new IP-aware control or telemetry field. The outcome set is unchanged.
- TCP bind, trust and runtime-file behaviour stay byte-for-byte the same.
