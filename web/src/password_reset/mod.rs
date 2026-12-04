//! Password-reset vertical — module wiring (ADR-0070). The API surface lives in
//! `api.rs`; the wasm-only UI in `component.rs`; the host-only seam in `server.rs`.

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
