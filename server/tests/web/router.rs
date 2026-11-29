//! Router-level smoke tests relocated from `server/src/lib.rs` (#426): they
//! exercise the public `create_router` end to end, so they belong in the
//! integration suite where the single server-fn registrar
//! (`helpers::ensure_server_fns_registered`) lives — rather than carrying a
//! second, independently-rotting registrar in the library crate.
//!
//! They need exact storage handles, so they run over the standard `backends` fixture
//! (temp `SQLite` + Postgres) like every other `server/tests/web` test, satisfying
//! the `test-backend-pattern` guard honestly. Their assertions are
//! backend-agnostic (routing only), so running on both backends is redundant but
//! consistent and cheap. `base: _base` keeps the `TempDir` alive for the test
//! body (dropping it unlinks the `SQLite` file; ADR-0053 / #136).

use axum::{
    body::Body,
    http::{Request, StatusCode, header::CONTENT_TYPE},
};
use server_fn::ServerFn;
use tower::ServiceExt;

use rstest::*;
use rstest_reuse::*;

use crate::helpers::{
    body_string, create_user_and_session, ensure_server_fns_registered, make_app, post_form,
};
use storage::test_support::{Backend, backends, noop_mailer};

const INSTANCE_HEADER: &str = "x-jaunder-instance";

fn assert_instance_header(response: &axum::response::Response, expected: &storage::InstanceId) {
    let values = response.headers().get_all(INSTANCE_HEADER);
    assert_eq!(
        values.iter().count(),
        1,
        "response must carry one instance header"
    );
    let expected = expected.to_string();
    assert_eq!(
        values.iter().next().and_then(|value| value.to_str().ok()),
        Some(expected.as_str())
    );
}

#[apply(backends)]
#[tokio::test]
async fn home_route_returns_ok(#[case] backend: Backend) {
    let env = backend.setup().await;
    let instance_id = env.base.instance_id().clone();
    ensure_server_fns_registered();
    let storage = tempfile::TempDir::new().expect("test storage directory");
    let app = make_app!(
        &env,
        &storage;
        instance_id = instance_id.clone(),
        mailer = noop_mailer(),
        secure_cookies = true,
        resolver = std::sync::Arc::new(
            jaunder::media_ownership::LiveMediaReferenceOwnershipResolver::new(),
        )
    );
    let response = app
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_instance_header(&response, &instance_id);
}

#[apply(backends)]
#[tokio::test]
async fn spa_fallback_serves_embedded_shell_without_disk_index_html(#[case] backend: Backend) {
    let env = backend.setup().await;
    let instance_id = env.base.instance_id().clone();
    // With no declared bundle in a host test, the explicit non-production shell
    // keeps router construction possible without guessing final asset names.
    ensure_server_fns_registered();
    let storage = tempfile::TempDir::new().expect("test storage directory");
    let app = make_app!(
        &env,
        &storage;
        instance_id = instance_id,
        mailer = noop_mailer(),
        secure_cookies = true,
        resolver = std::sync::Arc::new(
            jaunder::media_ownership::LiveMediaReferenceOwnershipResolver::new(),
        )
    );
    // `/login` is a client route → not a projector route → SPA fallback.
    let response = app
        .oneshot(
            Request::builder()
                .uri("/login")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CONTENT_TYPE).unwrap(),
        "text/html; charset=utf-8"
    );
    let body = body_string(response).await;
    assert!(body.starts_with("<!doctype html>"), "{body}");
}

#[apply(backends)]
#[tokio::test]
async fn session_api_route_returns_ok(#[case] backend: Backend) {
    let env = backend.setup().await;
    let base = &env.base;
    let storage = tempfile::TempDir::new().expect("test storage directory");
    let app = make_app!(
        &env,
        &storage;
        instance_id = base.instance_id().clone(),
        mailer = noop_mailer(),
        secure_cookies = true,
        resolver = std::sync::Arc::new(
            jaunder::media_ownership::LiveMediaReferenceOwnershipResolver::new(),
        )
    );
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(<web::auth::GetSession as ServerFn>::PATH)
                .header("content-type", "application/x-www-form-urlencoded")
                .header(
                    "traceparent",
                    "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
                )
                .body(Body::empty())
                .expect("failed to build request"),
        )
        .await
        .expect("failed to get response");
    assert_eq!(response.status(), StatusCode::OK);
}

/// `server/src/lib.rs:65` mounts every server fn under one wildcard,
/// `"/api/{*fn_name}"`. The #684 endpoint scheme (`/api/<vertical>/<op>`) is only
/// viable if that wildcard captures multi-segment remainders — matchit's own
/// doctest says it does (`matchit-0.8.4/src/lib.rs:47-48`); this pins it so an
/// axum upgrade cannot silently 404 every server-fn route at once.
#[apply(backends)]
#[tokio::test]
async fn multi_segment_server_fn_route_is_reachable(#[case] backend: Backend) {
    let env = backend.setup().await;
    let base = &env.base;
    let storage = tempfile::TempDir::new().expect("test storage directory");
    let app = make_app!(
        &env,
        &storage;
        instance_id = base.instance_id().clone(),
        mailer = noop_mailer(),
        secure_cookies = true,
        resolver = std::sync::Arc::new(
            jaunder::media_ownership::LiveMediaReferenceOwnershipResolver::new(),
        )
    );
    let path = <web::auth::GetSession as ServerFn>::PATH;
    assert_eq!(path, "/api/auth/get_session", "the #684 scheme under test");
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::empty())
                .expect("failed to build request"),
        )
        .await
        .expect("failed to get response");
    assert_ne!(
        response.status(),
        StatusCode::NOT_FOUND,
        "`/api/{{*fn_name}}` must capture a multi-segment server-fn path"
    );
}

#[apply(backends)]
#[tokio::test]
async fn instance_header_covers_not_found_method_not_allowed_and_handler_error(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let instance_id = env.base.instance_id().clone();
    ensure_server_fns_registered();

    let storage = tempfile::TempDir::new().expect("test storage directory");
    let app = make_app!(
        &env,
        &storage;
        instance_id = instance_id.clone(),
        mailer = noop_mailer(),
        secure_cookies = true,
        resolver = std::sync::Arc::new(
            jaunder::media_ownership::LiveMediaReferenceOwnershipResolver::new(),
        )
    );
    let not_found = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/style/jaunder.css")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(not_found.status(), StatusCode::NOT_FOUND);
    assert_instance_header(&not_found, &instance_id);

    let method_not_allowed = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/feed.rss")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(method_not_allowed.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_instance_header(&method_not_allowed, &instance_id);

    env.base.close_pool().await;
    let handler_error = app
        .oneshot(
            Request::builder()
                .uri("/feed.rss")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(handler_error.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_instance_header(&handler_error, &instance_id);
}

/// Targets of the ERROR events seen while it is the default subscriber.
#[derive(Clone, Default)]
struct ErrorTargets(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for ErrorTargets {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if *event.metadata().level() == tracing::Level::ERROR {
            self.0
                .lock()
                .expect("error targets mutex")
                .push(event.metadata().target().to_owned());
        }
    }
}

// The trace layer logs every 5xx at ERROR, so only the HTTP status keeps a caller's
// mistake out of the operator's error log. The closed pool proves that the layer's own
// event is observable here; the error boundary logs that failure separately.
// guard:low-level-db — closes one pool to make a server function fail internally.
#[tokio::test]
async fn only_internal_server_function_failures_log_an_error() {
    use tracing_subscriber::prelude::*;

    let errors = ErrorTargets::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(errors.clone()));
    let env = Backend::Sqlite.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(env.users(), env.sessions(), env.write_scope())
        .await
        .cookie();

    for (cookie, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(cookie.as_str()), StatusCode::FORBIDDEN),
    ] {
        let (status, body) = post_form(
            app.clone(),
            <web::site::GetIdentity as ServerFn>::PATH,
            "",
            cookie,
        )
        .await;
        assert_eq!(status, expected, "{body}");
    }
    assert_eq!(
        *errors.0.lock().expect("error targets mutex"),
        Vec::<String>::new()
    );

    env.base.close_pool().await;
    let (status, body) = post_form(
        app,
        <web::site::GetIdentity as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    let targets = errors.0.lock().expect("error targets mutex");
    assert!(
        targets
            .iter()
            .any(|target| target.starts_with("tower_http::trace")),
        "{targets:?}"
    );
}
