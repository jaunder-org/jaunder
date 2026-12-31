# Issue #2329: bump the flake's nixpkgs lock

## Outcome

Inside the devShell, `gh` is current enough to read the self-refreshing OAuth
token that current gh releases write to the keyring, so the `dev` helpers that
call `gh` work again. Every gate stays green on the new pins.

## Approach and tradeoffs

- **Move `nixpkgs` forward.** `nix flake update nixpkgs` moves the
  `nixos-unstable` lock from 2026-09-08 to the current head. Probed at
  `0a961f2b`: `gh` 2.108.0 (the version that writes the token; the devShell has
  2.100.0 now), `go` 1.27.5, and `otelcol-contrib` 0.166.0 and `kache` 2.6.1
  both prebuilt on cache.nixos.org. `fenix` follows `nixpkgs` and is otherwise
  left where it is, so the Rust toolchain and clippy do not move.
- **Drop the `nixpkgs-kache` input.** It exists only because the old `nixpkgs`
  revision had no kache, and the bump that would have added one broke
  `otelcol-contrib` (`flake.nix:13-16`). ADR-0256 records that the input goes
  once the main one carries kache. It does now, so the devShell takes `kache`
  from `pkgs` like every other tool. The issue does not require this; ADR-0256's
  exit condition and a simpler flake (one `nixpkgs`, no comment explaining a
  second) do. The cost is moving kache from 2.1.1 to 2.6.1. ADR-0278 requires
  checking the `kache stats --json --last-build --root <tree>` report again on
  any kache upgrade, because `dev` reads its `local_hits`, `prefetch_hits`,
  `remote_hits`, `misses` and `time_saved_ms` fields. Comparing the 2.1.1 and
  2.6.1 sources shows the schema changed only by addition: those fields remain,
  but `prefetch_hits` and `misses` now count slightly more cases. The PR notes
  that. A changed store format would also start CI's kache store cold once. The
  alternative, keeping the separate input, holds kache at 2.1.1 but keeps the
  second `nixpkgs`.
- **Expected tool moves.** Beyond gh: nodejs 24 → 26, playwright-driver (and its
  Chromium) 1.61 → 1.65, prettier 3.9 → 3.10, ruff 0.16 → 0.17, postgresql 18.6
  → 18.7. The Nix `@playwright/test` replaces npm's
  (`nix/node-modules-setup.nix`), so the `end2end/package.json` pin and its
  lockfile follow the Nix Playwright version. If the new Chromium changes the
  committed visual baselines, that counts as drift. Baselines are refreshed only
  after a `visual-proof` judgment, and thresholds are never loosened.
- **Fix drift, never suppress it.** If newer pinned tools (prettier, leptosfmt,
  ruff, nixfmt, and so on) reformat files or report new lint findings, the
  findings are fixed in this change. A failure the bump causes in a package
  build or a NixOS VM check is fixed at its cause or reported as a blocker.
  Pinning a single package back is not an option.
- Prose that describes the second input changes with it: the
  `flake.nix`/`nix/dev-shells.nix` wiring and any docs mentioning it. ADR-0256's
  consequence stays as written, because it already predicts this.

## Acceptance

- `flake.lock`'s `nixpkgs` node is the current `nixos-unstable` revision;
  `nixpkgs-kache` is gone from `flake.nix` and `flake.lock`.
- In the devShell (`direnv exec .`): `gh --version` ≥ 2.108.0 and
  `gh auth status` succeeds for the operator's keyring account.
- After a compiling `dev` step on kache 2.6.1, its trace span carries
  `jaunder.kache.hits`, `jaunder.kache.misses` and
  `jaunder.kache.avoided_compile_ms`. The unit tests use a fake kache, so they
  do not prove this.
- `dev validate-no-e2e` green on the bumped lock, and CI green on the PR,
  including its e2e and visual-baseline checks.

## Boundaries

- No tools added to or removed from the devShell. No `fenix`, `crane` or fork
  input moved, unless the bump forces one; if it does, say why in the PR.
- No version overrides or side-channel binaries to get around a regression.
- `dev upgrade-test`'s `mkUpgradeCheck` reads the previous flake's own lock, so
  it is unaffected and out of scope.
