# Remove unused axum-embed (#2202)

## Outcome

`server` no longer declares `axum-embed`, so the unmaintained `chrono`
(RUSTSEC-2026-0543, standing issue #2190) loses one of the paths that bring it
in. Serving of embedded assets does not change.

## Approach and tradeoffs

- Delete the `axum-embed` line from `server/Cargo.toml` and let Cargo drop what
  only it required from `Cargo.lock` (at least `axum-embed` itself and the
  `axum-core` 0.4.5 that only it reaches). No other version moves.
  `tools/Cargo.lock` never contained it and needs no edit.
- No Rust code changes: `site.rs` uses `rust-embed` and its own handler, and no
  source names `axum_embed`.
- Prose stops naming it, and states our handler's reason without the comparison:
  - the `server/src/site.rs` module comment;
  - the `ServeEmbed` sentence in `docs/ARCHITECTURE.md`;
  - the list in `docs/ARCHITECTURE.md` of non-protocol roots that still bring in
    chrono, which keeps `croner` and `tokio-cron-scheduler`.

Left alone: ADR-0003's mention, since the issue limits the change to current
prose, and `tools/dev/tests/` holds a captured cargo-deny report whose
assertions are about that capture, not today's graph.

chrono itself stays: `atom_syndication`, `rss`, `croner` and
`tokio-cron-scheduler` still reach it. Cargo unifies features, so removing
`axum-embed` (which enables chrono's defaults) could in principle expose a crate
that relied on them; the workspace build proves it does not.

## Acceptance

Searches exclude this spec, which is deleted at ship.

- `rg axum-embed` matches neither manifest nor either lockfile; the only matches
  left are ADR-0003 and the advisory test fixture and its assertions.
- `rg ServeEmbed` matches nothing.
- The `Cargo.lock` diff removes packages and changes no remaining package's
  version. The one expected rewrite is `axum`'s `"axum-core 0.5.6"` entry losing
  its version qualifier, since only one `axum-core` remains.
- The existing `site` tests pass unmodified
  (`dev test-local -p jaunder -E 'test(/site/)'`), and the gate passes.
- No visual proof: nothing user-visible changes.

## Boundaries

No other dependency is changed or removed, and no work on the remaining chrono
paths, which #2190 tracks.
