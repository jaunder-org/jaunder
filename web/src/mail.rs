//! The base-URL guard shared by the verticals whose mail needs a link (`invites`,
//! `email` verification).
//!
//! It runs inside the `error::server_boundary` wrapper `#[macros::server]` emits
//! around every server-fn body, so it propagates the domain
//! [`InternalError`] (converted to the public `WebError` at the boundary), not
//! `WebError` directly.

use crate::error::InternalError;
use common::tagged_url::BaseUrl;
use storage::SiteConfigStorage;

/// The site's absolute base URL, or a validation error when it is unset — a
/// followable email link cannot be composed without it, so the caller must fail
/// rather than mail a dead relative link.
pub async fn require_base_url(
    site_config: &dyn SiteConfigStorage,
) -> Result<BaseUrl, InternalError> {
    site_config
        .get_identity()
        .await?
        .base_url
        .ok_or_else(|| InternalError::validation("set the site base URL before sending email"))
}
