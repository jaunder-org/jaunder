# Supply `create-pg-db` passwords in files

Issue: [#2185](https://github.com/jaunder-org/jaunder/issues/2185)

## Outcome

An administrator can run `jaunder create-pg-db` without putting either
PostgreSQL password on the command line or in a URL. Each password comes from a
file named by an explicit flag.

## Approach and tradeoffs

One rule: the URL says where and who, a file holds the secret, and the
administrator names that file.

| Credential                   | Flag                               | Required                    |
| ---------------------------- | ---------------------------------- | --------------------------- |
| Bootstrap (superuser)        | `--bootstrap-password-file <path>` | no; peer/trust need no file |
| Application role (being set) | `--app-role-password-file <path>`  | yes                         |

- **`--app-role-password` is removed.** Its only function is to put a secret on
  the command line; keeping it needs a second path and an exclusivity rule. This
  breaks the CLI contract of ADR-0144 deliberately. The user approved removal on
  the condition, since checked, that the one production deployment does not use
  it: that deployment uses `jaunder-stack`, which provisions PostgreSQL through
  the NixOS module. The only in-repo script that passes it is the e2e VM setup
  in `nix/checks.nix`, which is converted.
- **File contents** follow `JAUNDER_DB_PASSWORD_FILE`: trailing whitespace is
  trimmed, so one file can provision the role and then serve the instance.
  Unlike that channel, a file that is empty after trimming is an error, since an
  empty password is never meaningful here.
- **Precedence.** A bootstrap password file overrides any password in the
  `--bootstrap-db` URL or picked up by sqlx (`PGPASSWORD`, pgpass). Without the
  flag, bootstrap connection behavior is unchanged.
- **Failure.** A file that is missing, unreadable, not UTF-8, or empty after
  trimming fails the command before any connection. The error names the flag and
  the path, never the contents. Naming the path also differs from
  `JAUNDER_DB_PASSWORD_FILE`, whose error omits it: here the administrator typed
  the path in the same command and may have two files to tell apart.

Alternatives rejected:

- _Document pgpass for the bootstrap password_ (sqlx already reads it): a
  missing or over-permissive file is only logged and the connection proceeds
  without a password, which ADR-0144 rejects for configured secrets, and it
  needs a different format from the raw files secret managers write.
- _Environment variables_, including reusing `JAUNDER_DB_PASSWORD_FILE`: the
  command handles two credentials, so a variable left in an administrator's
  shell must not decide either one. This keeps the documented explicit-flags
  policy.

The decision is recorded as a numberless ADR draft that amends ADR-0144, and is
projected into `docs/ARCHITECTURE.md`.

## Acceptance

- Against real PostgreSQL, `create-pg-db` given an app-role password file
  provisions the role and database, and the role's stored verifier in
  `pg_authid` matches the trimmed file contents. A successful login is not
  proof: the test cluster uses trust authentication.
- A test proves the bootstrap file's trimmed contents become the bootstrap
  connection password, overriding a password in the URL; and that without the
  flag the URL's password is kept.
- Tests cover missing, unreadable (a directory path), non-UTF-8 and
  empty-after-trim files for each flag. The error names the flag and path and
  contains no file contents, and no connection is attempted.
- `--app-role-password` is rejected by argument parsing, and
  `--app-role-password-file` is required.
- Existing tests that pass the old flag or field keep failing or passing for
  their stated reason, not because of the removed flag or an absent file.
- Documentation comments made false by the change are corrected.
- The secret types keep no `Debug` or `Display` that renders a password.
- The PostgreSQL e2e VM setup provisions through a password file.
- `docs/deployment.md` shows the file flags, drops the history-clearing warning
  and removes the limit that cites #2185. `CONTRIBUTING.md` and
  `docs/ARCHITECTURE.md` describe the file inputs.

## Boundaries

- No interactive prompt, environment variable or inline-password flag.
- Passwords in URLs stay accepted, as they are for `--db`; a password in
  `--app-db` stays ignored.
- `JAUNDER_DB_PASSWORD[_FILE]` behavior and `user-create --password` do not
  change.
- No file-permission check beyond readability, matching
  `JAUNDER_DB_PASSWORD_FILE`.
