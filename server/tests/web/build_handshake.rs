//! The `/api` build handshake through the real router (#2333): a tab naming
//! another WASM build is rejected before the server function runs, while the
//! served build and header-less callers behave exactly as before.

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use common::ids::PostId;
use common::test_support::parse_post_body;
use common::visibility::ViewerIdentity;
use rstest::*;
use rstest_reuse::*;
use server_fn::{ServerFn, error::FromServerFnError};
use storage::PostFormat;
use storage::test_support::{Backend, backends};
use tower::ServiceExt;
use web::client_outdated::BUILD_HEADER;
use web::error::WebError;
use web::posts::PostInputs;

use crate::helpers::{
    TEST_SERVED_BUILD, confirmed_created_post, create_post_json, create_user_and_session, make_app,
    set_public_default_audience,
};

const STALE_BUILD: &str = "/assets/csr_bg-stale.wasm";

/// `posts::update` as the browser client sends it, naming `build` when given.
async fn update_from_build(
    app: Router,
    post_id: PostId,
    body: &str,
    cookie: &str,
    build: Option<&str>,
) -> (StatusCode, String) {
    let payload = serde_json::to_string(&web::posts::Update {
        post_id,
        post: PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body(body), PostFormat::Markdown)
        },
        content_etag: None,
    })
    .expect("generated update request serializes");
    let mut request = Request::builder()
        .method("POST")
        .uri(<web::posts::Update as ServerFn>::PATH)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, cookie);
    if let Some(build) = build {
        request = request.header(BUILD_HEADER, build);
    }
    let response = app
        .oneshot(request.body(Body::from(payload)).expect("request builds"))
        .await
        .expect("router oneshot failed");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("response body reads");
    (
        status,
        String::from_utf8(bytes.to_vec()).expect("UTF-8 body"),
    )
}

#[apply(backends)]
#[tokio::test]
async fn a_stale_build_is_rejected_before_update_applies(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(env.users(), env.sessions(), env.write_scope())
        .await
        .cookie();
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("original"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let post_id = confirmed_created_post(&body).post_id;

    let (status, body) =
        update_from_build(app, post_id, "stale edit", &cookie, Some(STALE_BUILD)).await;

    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "body: {body}");
    assert_eq!(WebError::de(body.into()), WebError::ClientOutdated);
    let record = env
        .posts()
        .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
        .await
        .unwrap()
        .expect("post should exist");
    assert!(record.rendered_html.as_ref().contains("original"));
    assert!(!record.rendered_html.as_ref().contains("stale edit"));
}

#[apply(backends)]
#[tokio::test]
async fn the_served_build_and_header_less_callers_update_as_before(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(env.users(), env.sessions(), env.write_scope())
        .await
        .cookie();
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("original"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let post_id = confirmed_created_post(&body).post_id;

    for (build, edit) in [
        (Some(TEST_SERVED_BUILD), "served build edit"),
        (None, "header-less edit"),
    ] {
        let (status, body) = update_from_build(app.clone(), post_id, edit, &cookie, build).await;

        assert_eq!(status, StatusCode::OK, "{build:?} body: {body}");
        let record = env
            .posts()
            .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .expect("post should exist");
        assert!(record.rendered_html.as_ref().contains(edit), "{build:?}");
    }
}
