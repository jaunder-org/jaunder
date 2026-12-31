# ADR-DRAFT: Unix-socket listener and Transport Peer trust

- Status: proposed
- Date: 2026-12-30
- Issue: [#2323](https://github.com/jaunder-org/jaunder/issues/2323)

## Context

`jaunder serve` listens only on TCP. A host that runs several instances behind
one reverse proxy must allocate and track a loopback port for each. A Unix
domain socket per instance removes that bookkeeping, and the file's permissions
decide who may connect.

The [trusted proxy client-IP derivation](../0205-trusted-proxy-client-ip.md)
roots forwarding trust in the Transport Peer's IP, and leaves the right-to-left
chain walk to `axum-client-addr`. A Unix-socket peer has no IP. That crate's
resolver needs one to start, and axum supplies `SocketAddr` connect info only
for TCP, so on a Unix listener the peer would silently be missing.

Other decisions assume TCP:

- The
  [elisp live integration harness](../0035-elisp-live-integration-harness.md)
  publishes `{ip, port, pid, start_time}` in `runtime.json`.
- [Identity-verified local shutdown](../0181-identity-verified-local-shutdown.md)
  refuses a "port-zero" startup identity.
- The
  [process configuration CLI contract](../0144-process-configuration-cli-contract.md)
  defines `--bind` as a socket address.

## Decision

`--bind`/`JAUNDER_BIND` accepts `unix:<path>` as well as a TCP socket address.
The path must be absolute and at most 107 bytes (the `sun_path` limit), and
anything else is rejected at parse time. TCP behaviour is unchanged.

**Transport Peer.** The Transport Peer is either a TCP address or "a Unix socket
peer". One Jaunder connect-info type supplies it for both listener kinds, so
every request carries its peer. A Unix peer is never an Effective Client IP
itself.

**Trust.** The trusted-proxy list (`--trusted-proxy`, `JAUNDER_TRUSTED_PROXIES`)
accepts a literal `unix` member, which trusts every Unix socket peer. Without
it, forwarding headers from a Unix peer are inert and the request has no
Effective Client IP (`socket` outcome). IP and CIDR members keep marking trusted
peers and trusted chain hops. A list holding only `unix` trusts no TCP peer.

**Chain walk.** Jaunder walks its own canonical, agreed, bounded chain from the
right. It stops at the first hop the crate's `ClientIpConfig::is_trusted_proxy`
does not trust. This path is shared by both listener kinds. `axum-client-addr`
keeps CIDR parsing and membership only, which narrows ADR-0205's delegation.
When a trusted Unix peer's chain is absent, all-trusted, malformed, conflicting
or over-limit, the outcome is the same as for TCP, but no Effective Client IP
results: there is no peer IP to fall back to. A fake trusted peer IP for Unix
peers was rejected because it would put a magic address into the trust set.

**Socket file.** After taking the storage lock, startup inspects the path:

- Absent: bind there.
- A socket that refuses a non-blocking connect: remove it as stale, then bind.
  This also covers two data directories configured with one path, which the
  storage lock cannot see.
- A socket that accepts the connect, or would block: refuse startup.
- Anything else, or any other probe failure: refuse startup and leave the path.

Graceful shutdown removes the socket after draining, before the runtime identity
is withdrawn. It removes the path only while it still names the bound socket
(same device and inode). A forced exit leaves the socket for the next start to
clear.

**Permissions.** Jaunder never changes the socket's mode or owner. It gets the
`bind(2)` result: `0777 & ~umask`, and the process group or a setgid parent's
group. Connecting needs write permission on Linux, so the service manager
decides who may connect (`UMask=`, `Group=`, directory mode).

**Runtime identity.** TCP records are unchanged. A Unix serve publishes
`{socket: null, pid, start_time}` before binding and sets `socket` to the path
once bound. A record with neither a `socket` nor TCP fields stays malformed.
Readiness means a nonzero TCP port or a non-null `socket`. `jaunder shut-down`
refuses a record that is not ready.

Socket activation (`LISTEN_FDS`), abstract-namespace sockets and several
listeners per process are not supported.

## Consequences

Operators can give each instance a socket under its runtime directory and let
group membership authorize the proxy, with no port registry. The
forwarding-trust opt-in is explicit and fits in the existing list, so the NixOS
module's `trustedProxies` carries it unchanged.

Jaunder now owns a ten-line trust walk that it previously delegated. The
existing conformance cases, all keeping their expectations, are what guard it.
The runtime-file schema has a second form, so a discovery consumer that only
reads `ip`/`port` cannot find a Unix-bound instance; the current harnesses bind
TCP. A forced exit leaves a stale socket file until the next start.

- Amends [ADR-0205](../0205-trusted-proxy-client-ip.md): the Transport Peer may
  be a Unix socket peer, trusted only through the `unix` member, and Jaunder
  walks the chain itself, leaving only CIDR parsing and membership to
  `axum-client-addr`.
- Amends [ADR-0035](../0035-elisp-live-integration-harness.md): `runtime.json`
  gains the `socket` form beside `{ip, port}`.
- Amends [ADR-0181](../0181-identity-verified-local-shutdown.md): `shut-down`
  refuses a not-yet-bound identity of either form, not only a port-zero one.
- Amends [ADR-0144](../0144-process-configuration-cli-contract.md): `--bind` and
  `JAUNDER_BIND` accept `unix:<absolute path>`.
