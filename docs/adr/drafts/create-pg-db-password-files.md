# ADR-DRAFT: `create-pg-db` takes passwords from named files

- Status: proposed
- Date: 2026-11-28
- Issue: [#2185](https://github.com/jaunder-org/jaunder/issues/2185)

## Context

`jaunder create-pg-db` handles two PostgreSQL credentials: the bootstrap role it
connects as, and the password it sets on the new application role.
[ADR-0144](../0144-process-configuration-cli-contract.md) keeps secrets out of
command lines and persisted URLs, but its `JAUNDER_DB_PASSWORD[_FILE]` channels
cover only the application connection. An inline application-role password is
visible in the process list and shell history.

## Decision

Each password comes from a file that the administrator names with a flag:

- `--app-role-password-file <path>` is required.
- `--bootstrap-password-file <path>` is optional, because peer and trust
  authentication need no password. When given, it overrides a password in
  `--bootstrap-db` and any that sqlx resolves from `PGPASSWORD` or pgpass.

There is no inline password flag. Trailing whitespace is trimmed as for
`JAUNDER_DB_PASSWORD_FILE`, so one file can provision the role and then serve
the instance. A file that cannot be read as UTF-8 or is empty after trimming
fails the command before it connects. The error names the flag and path, never
the contents.

This amends ADR-0144 (which stays `accepted`) by extending its secret channels
to `create-pg-db`, as the compatibility review it requires for a flag change.
Removing `--app-role-password` breaks scripts that pass it.

## Consequences

Neither password has to appear on a command line or in a URL. Passwords in
PostgreSQL URLs are still accepted, as they are for `--db`.

Rejected alternatives:

- Keeping the inline flag beside the file. It leaves an unsafe second path and
  needs a rule for choosing between them.
- Environment variables, including `JAUNDER_DB_PASSWORD_FILE`. The command
  handles two credentials, so a variable left in an administrator's shell must
  not decide either one.
- Relying on pgpass for the bootstrap password. sqlx only logs a missing or
  over-permissive file and then connects without a password, which ADR-0144
  rejects for configured secrets.
