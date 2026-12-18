//! Password-reset vertical — module wiring (ADR-0070). The API surface lives in
//! `api.rs`; the server-only admission limit in `server.rs`; the wasm-only UI in
//! `component.rs`.

mod api;
#[cfg(target_arch = "wasm32")]
mod component;
#[cfg(feature = "server")]
mod server;

pub use api::{Confirm, ConfirmPasswordResetRequest, Request, confirm, request};
#[cfg(target_arch = "wasm32")]
pub use component::{ForgotPasswordPage, ResetPasswordPage};
#[cfg(feature = "server")]
pub use server::PasswordResetAdmission;
