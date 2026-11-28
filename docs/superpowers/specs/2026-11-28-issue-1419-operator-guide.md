# Issue #1419: operator guide

## Outcome

An operator can read one short page, `docs/deployment.md`, to learn how to
deploy, upgrade, back up and recover a Jaunder 1.0 instance, and what Jaunder
does not cover. `README.md` and `docs/README.md` point to it. This is scope item
3 of #1419. It ships as its own PR, before the release-candidate (RC) work in
items 1 and 2.

## Approach and tradeoffs

The guide is written fresh against today's NixOS modules and CLI. Its starting
point is the "Supported production deployment and operator handoff" text of the
retired `docs/production-baseline.md` (`git show 25e2a6ebf:...`). Sections:

- **Deploy.** Leads with `nixosModules.jaunder-stack`, the supported single-host
  composition (ADR-0196), which sets production mode itself. The alternatives
  are `nixosModules.jaunder` behind a TLS reverse proxy the operator manages,
  and a manual single binary (`jaunder init`, then `jaunder serve` under a
  service manager). Both alternatives need `prod = true` / `JAUNDER_ENV=prod`
  set explicitly. PostgreSQL bootstrap with `jaunder create-pg-db` is the path
  for a database outside the stack.
- **Secrets.** The steady-state PostgreSQL password goes in
  `JAUNDER_DB_PASSWORD_FILE`, never in a database URL or on a command line. On
  `nixosModules.jaunder`, the operator injects it outside the module (ADR-0142),
  for example through `systemd.services.jaunder.environment` pointing at a
  runtime file. The stack uses peer authentication and needs no password.
- **Running the CLI against an instance.** Commands default to `./data` and
  SQLite, so the guide says to run them as the `jaunder` user, with the
  instance's `--storage-path` and `--db` (on the stack, its socket URL from
  `nix/nixos.nix`).
- **Upgrade.** Change the package, then let the service lifecycle migrate on
  start. The module's `preStart` runs `jaunder init --skip-if-exists`, and
  opening the database runs pending migrations. On the stack, VictoriaTraces
  data has no on-disk upgrade promise (ADR-0196).
- **Backup.** Scheduled backups through `BackupConfig`, set on `/admin/backups`
  or with
  `jaunder site-config set backup.{destination_path,schedule, retention_count,mode}`.
  An immediate backup with `jaunder backup --path` (directory or archive mode).
  Once a destination is saved, every graceful stop takes a final backup
  (ADR-0250) within `TimeoutStopSec`. By default there is no destination, so no
  backups. The operator owns destination permissions, capacity, off-host copies
  and encryption.
- **Recovery.** Restore only onto a fresh, isolated, empty target, with no
  Jaunder process running on it (restore takes the instance locks).
  `jaunder init` the target, then run
  `jaunder restore --storage-path … --db … <backup>`, then start the service.
  Restore needs the exact backup format and schema version (ADR-0174), so a
  rejected restore is a rejection, not a recovery. Victoria telemetry is not
  part of a backup.
- **Limits.** These are stated as unsupported: remote backup transport, backup
  encryption, public DNS and CA, availability, performance, capacity, soak
  behaviour, and on-disk upgrades of VictoriaTraces. One current gap is listed:
  `create-pg-db` has no file channel for its credentials (see Acceptance).

The guide links to `docs/DESIGN.md` for proxy trust, the observability host and
Basic Auth, and the stack's PostgreSQL details, rather than repeating them. Each
fact lives in one place. README's NixOS snippet, which currently leads with
`nixosModules.jaunder` on `0.0.0.0:3000`, is replaced by a short stack example
and a link to the guide. CONTRIBUTING.md's "NixOS integration" pointer names the
guide as the operator entry point. The cost is that a stack operator follows
links into DESIGN.md. Moving that runbook into the guide was rejected as a much
larger diff for the same facts.

Rejected alternative: leading with `nixosModules.jaunder`, as the issue text
says. That contradicts ADR-0196, and the user chose the stack (2026-11-28).

## Acceptance

- `docs/deployment.md` exists, at about 150 lines or fewer, and covers each
  section above. Every command, flag, option, site-config key and environment
  variable it names exists on `main`. Check against `server/src/cli.rs`,
  `server/src/commands/support.rs`, `host/src/config_key.rs` and
  `nix/nixos.nix`.
- `README.md` and `docs/README.md` (a hand-maintained table row) point to it,
  and CONTRIBUTING.md's pointer names it.
- The pre-commit hook's Markdown-only lane (`dev precommit`: Prettier, doc links
  and doc shape) passes, and so does CI on the PR. `doc-links` does not check
  `#fragment` anchors, so each DESIGN.md anchor the guide uses is checked by
  hand against its heading.
- Each gap found while writing is filed as its own M22 issue after a duplicate
  search, and is not fixed inline. One is known already: `create-pg-db` takes
  the application role password only as `--app-role-password`, and the bootstrap
  credential only inside the `--bootstrap-db` URL or through peer/socket
  authentication. Neither input reads `JAUNDER_DB_PASSWORD_FILE`.

## Boundaries

- Documentation only: no product, module or CLI changes.
- No new deployment automation and no harness revival.
- The upgrade check, the restore drill and RC selection (items 1 and 2) are not
  part of this PR. RC selection waits for #2093 and its own approval halt.
- The local branch `issue-1419-deployment-recovery-baseline` is not touched.
