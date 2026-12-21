//! Typed JSON request fixtures for valid Post create/update server-function calls.
//!
//! Malformed-input and exact wire-shape contracts deliberately stay on the raw
//! [`super::post_json`] seam.

use axum::{Router, http::StatusCode};
use common::etag::ETag;
use common::ids::PostId;
use server_fn::ServerFn;
use web::posts::PostInputs;

use super::post_json;

/// Sends a valid typed create-post request through the generated server-function wire contract.
pub async fn create_post_json(
    app: Router,
    post: PostInputs,
    cookie: Option<&str>,
) -> (StatusCode, String) {
    let payload = serde_json::to_value(web::posts::Create { post })
        .expect("generated create request serializes");
    post_json(app, <web::posts::Create as ServerFn>::PATH, payload, cookie).await
}

/// Sends a valid typed, unconditional update-post request through the generated
/// server-function wire contract.
pub async fn update_post_json(
    app: Router,
    post_id: PostId,
    post: PostInputs,
    cookie: Option<&str>,
) -> (StatusCode, String) {
    update_post_json_with_etag(app, post_id, post, None, cookie).await
}

/// Sends a valid typed update-post request guarded by the editor's loaded
/// `content_etag` through the generated server-function wire contract.
pub async fn update_post_json_with_etag(
    app: Router,
    post_id: PostId,
    post: PostInputs,
    content_etag: Option<ETag>,
    cookie: Option<&str>,
) -> (StatusCode, String) {
    let payload = serde_json::to_value(web::posts::Update {
        post_id,
        post,
        content_etag,
    })
    .expect("generated update request serializes");
    post_json(app, <web::posts::Update as ServerFn>::PATH, payload, cookie).await
}
