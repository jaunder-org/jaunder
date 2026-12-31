//! Stale-client detection (#2333,
//! `docs/adr/drafts/stale-web-client-build-handshake.md`).
//!
//! A tab keeps running the WASM it booted with long after a deploy. Every
//! server-function request therefore names that build in [`BUILD_HEADER`]; the
//! server's `/api` seam answers a mismatch with [`OUTDATED_STATUS`] before the
//! function runs. On wasm, [`BuildClient`] sends the header and raises the
//! shell's reload banner on that status. On the host the server-function
//! client is never invoked, so `BuildClient` is the framework's default type,
//! which `#[macros::server]` needs to name on every target.
mod handshake;
pub use handshake::{BUILD_HEADER, OUTDATED_STATUS, build_header, is_outdated};

#[cfg(target_arch = "wasm32")]
mod client;
#[cfg(target_arch = "wasm32")]
pub use client::BuildClient;
#[cfg(not(target_arch = "wasm32"))]
pub use leptos::server_fn::client::browser::BrowserClient as BuildClient;

#[cfg(target_arch = "wasm32")]
mod component;
#[cfg(target_arch = "wasm32")]
pub(crate) use component::ClientOutdatedBanner;
