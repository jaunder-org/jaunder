# ADR-DRAFT: lettre is patched to a rev-pinned fork for the QUIT timeout

- Status: proposed
- Date: 2026-12-10
- Issue: [#2287](https://github.com/jaunder-org/jaunder/issues/2287)

## Context

[ADR-0119](../0119-lettre-fork-pinned-by-rev.md) patched lettre to a
`jaunder-org` fork for its mailbox-grammar fix (#297). The fork later also
carried a fix for the async SMTP transport, which waited forever for the reply
to `QUIT` (lettre/lettre#1191). That made a Mail Job's send hang after the
message was already accepted, so a retry could send it again.

lettre v0.11.26 fixed the mailbox grammar upstream (`15fb55d`) and added
security fixes: SMTP commands and header values that aren't a single line are
refused or encoded, an address literal must be an IP address, and IDNA checks
are stricter. The old fork was based on lettre from before that release, so it
had none of those fixes.

## Decision

`[patch.crates-io]` points lettre at `jaunder-org/lettre` branch
`stack/quit-timeout`: upstream `master` (v0.11.26 and later) with only the QUIT
fix on top. The fork exists for that fix alone.

ADR-0119's mechanics stand:

- The patch is pinned by rev, never by branch.
- `deny.toml`'s `jaunder-org` allow entry documents it.

To move the rev:

1. Push the fork.
2. Update the rev in `Cargo.toml` and `tools/Cargo.toml`.
3. Re-resolve both lockfiles with `cargo update -p lettre` (in `tools`, add
   `--manifest-path tools/Cargo.toml`). `tools` resolves lettre through
   `common`. If nothing there ever depends on lettre again, the patch becomes a
   `[[patch.unused]]` entry, which `-p` cannot name; use
   `cargo update --workspace` then.

Drop the patch once a lettre release bounds async `QUIT`: lettre/lettre#1191, or
lettre/lettre#1157 (per-operation async timeouts) if that lands first. Remove
the `deny.toml` rationale with it if no other `jaunder-org` patch remains.

## Consequences

- Jaunder builds lettre's v0.11.26 security fixes now, rather than when the QUIT
  fix is released.
- Until #1157 or an equivalent lands, the transport's other post-connect reads
  remain unbounded.
- Supersedes ADR-0119.
