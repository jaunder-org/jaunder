# Deploying and operating Jaunder

How to deploy, upgrade, back up and recover a Jaunder instance, and what Jaunder
leaves to you. Jaunder is one binary that serves plain HTTP; TLS always belongs
to a reverse proxy in front of it ([ADR-0008](adr/0008-deployment-model.md)).

## Deploy

### NixOS: the single-host stack (preferred)

`nixosModules.jaunder-stack` deploys a complete instance on one host: Caddy with
automatic HTTPS as the only public listener (ports 80 and 443), production-mode
Jaunder on loopback, and a loopback-only OpenTelemetry Collector with
VictoriaMetrics, VictoriaLogs and VictoriaTraces.

```nix
{
  imports = [ inputs.jaunder.nixosModules.jaunder-stack ];

  services.jaunder.stack = {
    enable = true;
    hostName = "jaunder.example.com"; # public DNS name pointing at this host
    database = "sqlite"; # or "postgresql" for this host's local PostgreSQL
  };
}
```

In PostgreSQL mode the stack creates a `jaunder` role and database on the host's
ordinary PostgreSQL service and connects over its Unix socket with peer
authentication, so there is no database password. The
[stack runbook](DESIGN.md#nixos-deployment-stack) covers forwarding trust, the
observability UIs and their optional Basic Auth host, retention, and the stack's
PostgreSQL boundaries.

### NixOS: the minimal module behind your own proxy

`nixosModules.jaunder` runs only the Jaunder service. Use it when you already
run a reverse proxy, database or observability. Set production mode explicitly,
keep Jaunder on loopback, and trust only the proxy that connects to it
([trusted reverse proxies](DESIGN.md#trusted-reverse-proxies)):

```nix
services.jaunder = {
  enable = true;
  prod = true;
  bind = "127.0.0.1:3000";
  db = "sqlite:/var/lib/jaunder/data/jaunder.db";
  trustedProxies = [ "127.0.0.1/32" ];
};
```

The module owns the `jaunder` user, the `/var/lib/jaunder` state directory,
initialization (`jaunder init --skip-if-exists` before every start), and restart
on failure. You own the proxy, TLS certificates and any secret injection.

### Without NixOS

Run `jaunder init` once, then run `jaunder serve` under your service manager
with `JAUNDER_ENV=prod`, `JAUNDER_BIND`, `JAUNDER_DB`, `JAUNDER_STORAGE_PATH`
and, behind a proxy, `JAUNDER_TRUSTED_PROXIES`. Command-line flags override the
matching `JAUNDER_*` variables, which override the defaults. Upgrades, restarts
and stop timeouts are yours to manage (see [Backup](#backup) for why stopping
can take minutes).

### Listening on a Unix socket

Instead of a loopback port, `JAUNDER_BIND=unix:/run/jaunder/jaunder.sock` (or
`--bind unix:…`) serves on a Unix domain socket, so several instances behind one
proxy need no port bookkeeping. The path must be absolute and at most 107 bytes.
Jaunder clears a stale socket left by a crash. It refuses to start if a live
server answers on that path, or if the path is not a socket. On a graceful stop
it removes the socket it created.

Jaunder never changes the socket's mode or owner. Who may connect is decided by
your service manager: the socket is created with the process umask and group (or
the group of a setgid parent directory), and connecting needs write permission.
For a proxy running as another user, put Jaunder and the proxy in a shared group
and set `UMask=0007`, or keep the socket in a directory only that group can
enter. Forwarding headers from a socket peer are ignored unless
`JAUNDER_TRUSTED_PROXIES` includes `unix`
([trusted reverse proxies](DESIGN.md#trusted-reverse-proxies)).

### PostgreSQL outside the stack

To provision a database once, `jaunder create-pg-db` connects with a superuser,
creates an application role and database, and fails if either already exists.
Then `jaunder init --db <url>` initializes it. Both passwords come from files:

```bash
jaunder create-pg-db \
  --bootstrap-db 'postgresql://postgres@db.example.com/postgres' \
  --bootstrap-password-file /run/secrets/postgres-superuser-password \
  --app-db 'postgresql://jaunder@db.example.com/jaunder' \
  --app-role-password-file /run/secrets/jaunder-db-password
```

Trailing whitespace in either file is ignored, and the bootstrap file overrides
a password in its URL. Omit `--bootstrap-password-file` when the superuser needs
no password, such as with peer authentication over a socket. The application
role's file can be the one `JAUNDER_DB_PASSWORD_FILE` names below.

## Secrets

Give the PostgreSQL password to Jaunder in a file named by
`JAUNDER_DB_PASSWORD_FILE`. Never put it in the database URL, on a command line
or in the Nix store. With the minimal module, point the variable at a runtime
file that your secret manager writes and that the `jaunder` user can read:

```nix
systemd.services.jaunder.environment.JAUNDER_DB_PASSWORD_FILE =
  "/run/secrets/jaunder-db-password";
```

## Running the CLI against an instance

CLI commands default to `--storage-path ./data` and
`--db sqlite:./data/jaunder.db`, and they do not read the service's environment.
On NixOS, run them as the `jaunder` user from `/var/lib/jaunder` (its home), for
example `sudo -iu jaunder jaunder backup --path /srv/backups/now`. That matches
a SQLite instance. A PostgreSQL stack also needs
`--db 'postgresql://jaunder@localhost/jaunder?host=/run/postgresql'`. Elsewhere,
pass the instance's `--storage-path` and `--db` explicitly.

## Upgrade

Change the package (update the flake input, or `services.jaunder.package`) and
rebuild. The service stops gracefully and the new build migrates the database as
it starts. A manual deployment replaces the binary and restarts it through its
service manager. Neither path has a separate migration step.

Syndication Feed regeneration and WebSub publication run as background jobs.
Upgrading across migration 0057 drops the old `feed_events` table without
converting its rows. Before it does, it deletes the cached copy of every feed
that still had unfinished or dead-lettered work there, so that feed renders
again on its next read, without a ping. The WebSub page (`/admin/websub`) lists
feed dead letters with their kind and feed path, and redrives them. From the
command line, `jaunder job-queue dead-letters list --kind feed.regenerate` (or
`--kind feed.publish`) and `jaunder job-queue dead-letters redrive <id>…` do the
same, without the feed path.

## Backup

A backup holds the database and Media, not the stack's telemetry stores
([stack persistence](DESIGN.md#database-retention-persistence-and-maturity)).

- **Scheduled backups** are off until a destination is saved. Configure the
  destination, a six-field cron schedule (default daily at midnight), the number
  of backups to keep (at least 1, default 7) and directory or archive mode on
  `/admin/backups`, or with `jaunder site-config set` on the keys
  `backup.destination_path`, `backup.schedule`, `backup.retention_count` and
  `backup.mode`. A new schedule, or turning scheduled backups on or off, takes
  effect after Jaunder restarts. Destination, retention and mode apply from the
  next backup.
- **An immediate backup** is **Back Up Now** on `/admin/backups`, or
  `jaunder backup --path <dir>` for a directory, or
  `jaunder backup --mode archive --path <file>.tar.gz` for an archive.
- **A final backup on stop.** Once a destination is saved, every graceful stop
  (including the restart a rebuild does) takes one more backup
  ([ADR-0250](adr/0250-graceful-shutdown-takes-a-final-backup.md)). The NixOS
  unit allows 15 minutes for it; raise `TimeoutStopSec` for a larger instance.

You own the destination's permissions and free space, copying backups off the
host, and encrypting them.

## Recovery

Restore only onto an isolated target that holds no user data, never over a live
deployment. No Jaunder process may be running on it. A target on which
`jaunder serve` has run is fine as long as nobody has used or configured it.

1. Prepare a target with its own storage path and database, and run
   `jaunder init` on it. A new NixOS host has already initialized itself and
   started the service at boot, so only run `systemctl stop jaunder`.
2. Restore the backup, a directory or a `.tar.gz` archive, as the same user the
   service runs as (on NixOS, `sudo -iu jaunder`):

   ```bash
   jaunder restore --storage-path <target-state> --db <target-db> <backup>
   ```

3. Start the service and check that sign-in, Posts, Media and Syndication Feeds
   work.

A restore needs a supported backup format and exactly the same database schema
version as the build doing the restore
([ADR-0174](adr/0174-backup-format-and-schema-compatibility.md)). A backup can
move between SQLite and PostgreSQL, but not across a schema change: restore it
with a build at the same schema version, such as the one that wrote it, then
upgrade. A backup from before migration 0057 is therefore restored with the
release that wrote it, then upgraded as above. A rejected restore is a
rejection, not a recovery.

## Limits

Jaunder does not provide or promise:

- remote backup transport or backup encryption;
- public DNS, or certificates beyond what Caddy obtains on the stack;
- availability, performance, capacity or long-running (soak) behaviour;
- on-disk upgrades of the stack's VictoriaTraces data, which is upstream work in
  progress.
