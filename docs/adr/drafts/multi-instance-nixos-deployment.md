# ADR-DRAFT: Multiple isolated instances per NixOS host

- Status: proposed
- Date: 2026-12-31
- Issue: [#2324](https://github.com/jaunder-org/jaunder/issues/2324)

## Context

[ADR-0142](../0142-declarative-nixos-deployment-package-outputs.md) defined
`nixosModules.jaunder` as an adapter from Jaunder's process configuration to one
systemd service with a fixed `jaunder` user and state directory.
[ADR-0196](../0196-single-host-nixos-deployment-stack.md) composed one
loopback-bound instance behind Caddy, and
[ADR-0205](../0205-trusted-proxy-client-ip.md) had that stack trust exactly
`127.0.0.1/32`. Operators who run several low-volume blogs on one server had to
hand-write units outside the modules, because a second instance collided on
user, unit, state directory, port and database.

`jaunder serve` can listen on a Unix domain socket (issue #2323) and trusts
forwarding headers from socket peers only when its trusted-proxy list contains
`unix`. A socket's file permissions decide who may connect, which removes
per-instance port bookkeeping. The existing production deployment must keep its
data in place.

## Decision

Both modules declare instances as attribute sets keyed by public host name, the
way `services.caddy.virtualHosts` does: `services.jaunder.instances.<host>` in
the minimal module and `services.jaunder.stack.instances.<host>` in the stack.
Each instance has its own `enable` (default `false`); neither module has a
top-level `enable`. The stack's shared services (Caddy, the Collector, the three
Victoria stores, the optional observability host) run while at least one stack
instance is enabled. A stack instance adds settings to the minimal-module entry
of the same key rather than defining a second instance. The single-instance
options are removed with `mkRemovedOptionModule`; there is no compatibility
alias.

Each instance has a host-side `name`, defaulting to `jaunder-` plus its
lowercased host name with dots replaced by hyphens. The name is its system user
and group, `<name>.service`, its `StateDirectory` (`/var/lib/<name>`, also its
home) and, in stack PostgreSQL mode, its role and database. The option type
accepts only system user names of at most 31 characters, so an invalid name
fails as a catchable type error before NixOS's own uncatchable user-name abort;
two enabled instances may not share a name.

Isolation rests on separate users: the state directory is `0700`
(`StateDirectoryMode`, which otherwise resets the `0700` home to `0755` on every
start), and each instance group contains only its user. By default an instance
listens on `unix:/run/jaunder/<name>/jaunder.sock`. The module creates that
directory with tmpfiles as `<name>:<socketGroup>`, mode `2750`, and every unit
runs with `UMask=0007`, so the socket inherits `socketGroup` with mode `0770`.
`socketGroup` defaults to the instance's own group. The stack sets it to Caddy's
group, trusts `unix` as its only forwarding peer, keeps the default bind
(asserted, since the Caddy upstream is that path), and sets
`OTEL_RESOURCE_ATTRIBUTES=service.instance.id=<name>` so the shared stores tell
instances apart. Caddy writes one access log per host name. A TCP or custom
`unix:` bind remains available outside the stack; the module then manages no
socket directory.

## Consequences

An operator can serve any number of instances from one host and one shared
observability pipeline, with no shared data between them. Restarting, upgrading
or losing one instance leaves the others running, although PostgreSQL instances
still share the host's PostgreSQL service.

`UMask=0007` makes the files Jaunder writes group-readable and group-writable;
that group holds only the instance's user, so no other principal gains access.
Caddy can open every instance socket and nothing else of an instance.

Every existing configuration needs a small change. An instance that keeps
`name = "jaunder"` keeps its user, unit, `/var/lib/jaunder` and database, so the
existing deployment moves no data; Caddy reaches it over the socket instead of
`127.0.0.1:3000`. Serving several instances from one process, systemd socket
activation and per-instance observability hosts remain outside this decision.
