# Issue #2244: build exiftool-rs from the jaunder-org fork

## Outcome

Jaunder fetches `exiftool-rs` from `https://github.com/jaunder-org/exiftool-rs`
instead of upstream `Le-Syl21/exiftool-rs`, at the unchanged commit
`863f9b8eb47f995eddef657e006e1a22b3a28334` (upstream release `v0.13.0`). The
built library is byte-for-byte the same source; only where Cargo and Nix fetch
it from changes.

## Approach and tradeoffs

- `host/Cargo.toml`: swap the git URL, keep `rev`, and reword the comment to say
  the source is our fork of upstream `v0.13.0`, kept reachable by the fork's
  `jaunder-pin-863f9b8e` tag.
- Regenerate the two locks that carry the source, `Cargo.lock` and
  `tools/Cargo.lock`, with a targeted `cargo update -p exiftool-rs` (the second
  with `--manifest-path tools/Cargo.toml`) so nothing else moves. Crane's
  `vendorCargoDeps` reads the lock and fetches a lock entry that has only a
  `rev` with `allRefs = true`, so the tag is enough and no Nix change is needed.
- `deny.toml`: the `[sources.allow-org] jaunder-org` comment lists only
  `[patch.crates-io]` forks and says to drop each when upstream ships the
  behavior. Add a line for `exiftool-rs` as a direct, unpatched source pin kept
  for trust and reachability, which that drop rule does not cover. The
  allow-list itself is unchanged; the `unknown-git` warning for `Le-Syl21` goes
  away.
- Amend ADR-0223's Decision in place: the source is the fork at the same commit;
  this issue is the "separate decision" its last source sentence requires. Fix
  its "three workspace locks" claim to the two that exist. The ADR's "no fork"
  clause concerns patching around an editor limitation; a verbatim mirror does
  not weaken that, and the amendment says so.
- Update `docs/ARCHITECTURE.md`'s ADR-0223 projection in the same commit. It
  still names the earlier `b60a7844…` (0.12.0) pin and "one upstream editor",
  both stale.

Accepted cost: the fork's default branch (`main`) lags upstream at `v0.9.0`; the
pin depends on the tag, not a branch. Cargo fetches a full-SHA `rev` directly,
which works while any ref keeps the commit reachable.

## Acceptance

- No `Le-Syl21/exiftool-rs` in any manifest or lock (`rg` over `*.toml`,
  `*.lock`).
- Both locks resolve `exiftool-rs` to
  `...#863f9b8eb47f995eddef657e006e1a22b3a28334`, and the lock diff touches only
  that `source` line.
- ADR-0223 and its ARCHITECTURE.md projection name the fork and commit.
- The full gate passes on the PR (CI), including the host image-privacy tests,
  which proves a cold Nix vendor fetch from the fork URL works. It does not
  prove the tag alone keeps the commit alive: a GitHub fork shares upstream's
  objects, so that rests on the tag existing, checked with `git ls-remote`.

## Boundaries

- No version change (stay on `v0.13.0`); no fork patches; library replacement is
  #2245.
- Historical issue-1702 spec/plan files are left as written.
