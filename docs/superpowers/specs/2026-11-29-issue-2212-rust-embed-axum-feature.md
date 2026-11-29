# Drop rust-embed's unused axum feature (#2212)

## Outcome

`server` no longer enables `rust-embed`'s `axum` feature, so `rust-embed` stops
depending on `axum`. Serving of embedded assets does not change.

## Approach and tradeoffs

- Remove `"axum"` from the `rust-embed` feature list in `server/Cargo.toml`;
  `debug-embed` and `interpolate-folder-path` stay. Cargo drops the one `"axum"`
  entry from `rust-embed` in `Cargo.lock`.
- No Rust code changes: the feature only adds an optional dependency, which
  nothing in the library's source uses. `server/src/site.rs` and
  `server/src/system_artifacts.rs` use `rust-embed` to embed and look up files.

Cargo unifies features, so `rust-embed` also turned on `axum`'s `http1` and
`tokio` for everyone. `server` declares the workspace `axum` with default
features, which include both, so it does not rely on that. Other workspace
crates that use `axum` also take its defaults.

## Acceptance

- `rust-embed`'s feature list in `server/Cargo.toml` and its dependencies in
  `Cargo.lock` no longer name `axum`.
- The `Cargo.lock` diff is that one removed line: no package is added, removed
  or changes version.
- `cargo tree -p jaunder -e features -i axum` still shows `http1` and `tokio`
  enabled through `axum`'s `default`, which `jaunder` requests, and no
  `rust-embed`.
- The existing `site` tests pass unmodified
  (`dev test-local -p jaunder -E 'test(/site/)'`), and the gate passes.
- No visual proof: nothing user-visible changes.

## Boundaries

No other dependency or feature changes.
