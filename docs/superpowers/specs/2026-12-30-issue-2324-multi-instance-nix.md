# Issue #2324: deploy multiple isolated instances on one host

## Outcome

An operator declares any number of Jaunder instances on one NixOS host, each
keyed by its public host name. Each runs as its own system user with its own
state directory, database and systemd unit, and listens on its own Unix domain
socket. With the stack, one Caddy serves every instance's host name and one
Collector and Victoria store set receives all of their telemetry, with each
instance's records distinguishable. The existing production deployment keeps its
data in place after a small documented configuration change.

## Approach and tradeoffs

**Option shape.** Both modules key instances by public host name, the way
`services.caddy.virtualHosts` does:

```nix
services.jaunder.instances."blog.example.com" = {
  enable = true;        # runs this instance's service
  name = "jaunder-blog-example-com"; # default; see below
  package = …; bind = …; db = …; prod = …; trustedProxies = [ … ];
  socketGroup = "jaunder-blog-example-com"; # default: the instance's group
};
services.jaunder.stack.instances."blog.example.com" = {
  enable = true;        # serve through the stack; implies the instance's enable
  database = "sqlite";  # or "postgresql"
};
services.jaunder.stack.observability = { … }; # unchanged, stack-wide
```

There is no top-level `enable` in either module: each instance has its own
`enable` (default `false`). The stack's shared services (Caddy, Collector,
VictoriaMetrics/Logs/Traces, the optional observability host) run when at least
one stack instance is enabled. A stack instance only adds settings to the
minimal-module entry with the same key, so there is one key and one naming rule,
not a translation between two key spaces. The removed options
(`services.jaunder.{enable,bind,db,prod,trustedProxies,package}`,
`services.jaunder.stack.{enable,hostName,database}`) are declared with
`lib.mkRemovedOptionModule`, so an old configuration fails evaluation with a
pointer to the new shape.

**Host-side name.** `name` is the instance's user, group, systemd unit
(`<name>.service`), `StateDirectory` (`/var/lib/<name>`, also the user's home)
and, in PostgreSQL mode, its role and database. It defaults to `jaunder-` plus
the lowercased host name with dots replaced by hyphens. The `name` option's type
rejects a value that is not a valid system user name (`[a-z_][a-z0-9_-]*`, at
most 31 characters, NixOS's own cap). The rejection lives in the type, not in an
assertion, so it fires before `users.users` sees the name; NixOS's own
over-length check aborts uncatchably. An assertion rejects two enabled instances
that share a name, telling the operator to set `name` explicitly. The host name
key must be a DNS host name (the stack's existing rule), and enabled stack host
names must be unique after lowercasing and differ from the observability host.
Using the host name verbatim was rejected: user names allow no dots and are
capped at 32 characters. A hash default was rejected as unreadable in `ps` and
`/var/lib`.

**Socket and access.** By default an instance binds
`unix:/run/jaunder/<name>/jaunder.sock`. The interface comes from #2323 (being
built in parallel): `JAUNDER_BIND=unix:<absolute path>` (at most 107 bytes), the
literal `unix` member in `JAUNDER_TRUSTED_PROXIES` to trust forwarding headers
from socket peers, no chmod/chown by Jaunder, and Jaunder itself removes a stale
socket at start and its own socket on graceful stop. The module creates
`/run/jaunder/<name>` with tmpfiles as `<name>:<socketGroup>` mode `2750`
(setgid), and every unit sets `UMask=0007` whatever its bind, so there is one
unit shape. The socket is then group `socketGroup`, mode `0770`. The stack sets
`socketGroup = config.services.caddy.group`: Caddy can connect, nobody else can,
and Caddy gains no access to instance data because each instance's own group
contains only its user. The accepted cost: `UMask=0007` makes the files Jaunder
writes group-readable and group-writable, but only by that single-member group,
and they stay closed to others. Isolation between instances rests on that and on
the state directory being `0700`. The unit sets `StateDirectoryMode = "0700"`;
systemd's `0755` default would otherwise reopen the user's `0700` home on every
start. The module manages the socket directory only for the default bind. A TCP
`bind`, or a custom `unix:` path whose directory the operator provides, creates
none. The stack asserts that its instances keep the default bind, because its
Caddy upstream is that path. Adding Caddy to every instance group was rejected
because it would expose instance data to Caddy.

**Stack composition per enabled stack instance.** `prod = true`,
`trustedProxies = [ "unix" ]` (replacing today's `127.0.0.1/32`),
`socketGroup = config.services.caddy.group`, and `db` of
`sqlite:/var/lib/<name>/data/jaunder.db` or
`postgresql://<name>@localhost/<name>?host=/run/postgresql` (peer authentication
over the host's shared PostgreSQL, with `ensureDatabases`/ `ensureUsers` per
instance). One Caddy vhost per host name proxies to
`unix//run/jaunder/<name>/jaunder.sock` with today's `header_up -Forwarded`
policy and its own JSON access log `access-<host>.log`, which the Collector
already ships per file. Each unit sets
`OTEL_RESOURCE_ATTRIBUTES=service.instance.id=<name>`; the SDK's default
resource (`Resource::builder()`, opentelemetry_sdk 0.32) reads it, so no Rust
change is needed, and the Collector privacy policy does not touch resource
attributes. Units are independent: restarting, failing or upgrading one does not
touch another (PostgreSQL instances still share the host's PostgreSQL service).

**Existing production deployment (tendentious-nix).** Its documented change is:

```nix
services.jaunder.instances.${host.domain}.name = "jaunder";
services.jaunder.stack.instances.${host.domain}.enable = true;
```

replacing `stack.enable` and `stack.hostName`; `observability.hostName = null`
and its `services.caddy.virtualHosts.${host.domain}.extraConfig` stay. With
`name = "jaunder"` the user, group, `jaunder.service`, `/var/lib/jaunder` and
`sqlite:/var/lib/jaunder/data/jaunder.db` are unchanged, so no data moves. The
only runtime change is Caddy reaching Jaunder over the socket instead of
`127.0.0.1:3000`.

**Decision record.** A tracked ADR draft (`jaunder-adr`) records multi-instance
deployment, amending ADR-0142 (one service), ADR-0196 (one loopback-bound
instance) and ADR-0205 (the stack trusts exactly `127.0.0.1/32`), with the
matching `docs/ARCHITECTURE.md` projection.

## Acceptance

Proof to execute:

- A new NixOS VM check deploys two stack instances on one host, `alpha` (SQLite)
  and `beta` (PostgreSQL), and shows: each host name serves its own instance (a
  distinct site title set on each instance appears only on its own host);
  separate users, state directories and units; `beta`'s user cannot read
  `alpha`'s state directory or database file; each socket is group `caddy` and a
  non-Caddy user cannot connect; restarting one instance leaves the other's
  process (MainPID) untouched; records from both instances in VictoriaLogs and
  VictoriaTraces carry their own distinct `service.instance.id`.
- The existing stack VM check, evaluation checks (`jaunderStackModuleCheck`),
  e2e, wasm-coverage and upgrade checks pass on the new option shape.
- Evaluation checks cover the name default and its rejections, duplicate
  names/host names, removed-option errors, the stack's rejection of a
  non-default bind, the socket directory/UMask/ environment of an instance, TCP
  `bind` creating no socket directory, and the tendentious-nix shape yielding
  user `jaunder`, `StateDirectory = "jaunder"`, `jaunder.service` and
  `sqlite:/var/lib/jaunder/data/jaunder.db`.

Deliverables to commit: the module and check changes in `nix/nixos.nix` and
`nix/checks.nix`; `docs/deployment.md` documenting multi-instance configuration,
the socket/group rule, per-instance CLI use (`sudo -iu <name> jaunder …`) and
the tendentious-style migration; updated examples in `README.md`,
`docs/DESIGN.md` and `CONTRIBUTING.md`; the ADR draft and `docs/ARCHITECTURE.md`
projection.

## Boundaries

- No change to the Rust server; Unix-socket serving is #2323. This branch merges
  after #2323, and the VM proofs run against its interface; a change to that
  interface returns here.
- No multi-instance serving from one process, no domain-model change, no
  compatibility alias for the old options, no systemd socket activation.
- In-repo consumers (interactive and PostgreSQL testing VMs, e2e, wasm-coverage
  and upgrade harnesses) move to the new shape as the instance key `localhost`
  with `name = "jaunder"` and their current TCP binds, keeping their existing
  paths.
- Shared services stay single: one Caddy, one Collector, one Victoria set, one
  PostgreSQL service, one optional observability host.
