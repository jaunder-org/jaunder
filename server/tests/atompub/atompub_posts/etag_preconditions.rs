use axum::{
    body::Body,
    http::{Method, StatusCode, header},
};
use common::ids::PostId;
use common::root_relative_url::RootRelativeUrl;
use common::test_support::{parse_post_body, parse_slug};
use common::visibility::ViewerIdentity;
use rstest::*;
use rstest_reuse::*;
use tower::ServiceExt;

use crate::helpers::{
    SeededSession, atompub, atompub_at, atompub_get, atompub_location, atompub_post_xml,
    atompub_put_xml, body_string, create_user_and_session, make_app,
};
use storage::sql::QueryStorageExt;
use storage::test_support::{Backend, backends, backends_matrix};

use super::fixtures::{entry_xml, etag_of, location_post_id};

#[apply(backends)]
#[tokio::test]
async fn update_with_stale_if_match_returns_412(#[case] backend: Backend) {
    let env = backend.setup().await;
    let base = &env.base;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;

    let post = session
        .seed_post()
        .seed(
            std::sync::Arc::clone(&env.posts()),
            std::sync::Arc::clone(&env.jobs()),
            env.write_scope(),
        )
        .await;

    let app = make_app!(&env, base);

    let xml = entry_xml("New", "text", "new body");
    let response = app
        .oneshot(
            atompub(&session, Method::PUT, &format!("posts/{}", post.post_id))
                .header(header::CONTENT_TYPE, "application/atom+xml")
                .header(header::IF_MATCH, "\"0\"") // Wrong ETag
                .body(Body::from(xml))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-transform");
}

/// A stale Org `JAUNDER_SYNCED` is an independent `AtomPub` precondition: even a
/// matching HTTP `If-Match` cannot make it apply, and the stored member remains
/// unchanged.
#[apply(backends)]
#[tokio::test]
async fn stale_org_synced_returns_412_despite_matching_if_match_without_mutation(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let base = &env.base;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let post = session
        .seed_post()
        .body(parse_post_body("Original body"))
        .seed(
            std::sync::Arc::clone(&env.posts()),
            std::sync::Arc::clone(&env.jobs()),
            env.write_scope(),
        )
        .await;
    let member = format!("posts/{}", post.post_id);
    let initial = make_app!(&env, base)
        .oneshot(atompub_get(&session, &member))
        .await
        .unwrap();
    assert_eq!(initial.status(), StatusCode::OK);
    let current_etag = etag_of(&initial);
    let xml = entry_xml(
        "Replacement",
        "text/org",
        &format!(
            "#+PROPERTY: JAUNDER_ID {}\n#+PROPERTY: JAUNDER_SYNCED \"stale\"\n\nReplacement body",
            post.post_id
        ),
    );

    let response = make_app!(&env, base)
        .oneshot(
            atompub(&session, Method::PUT, &member)
                .header(header::CONTENT_TYPE, "application/atom+xml")
                .header(header::IF_MATCH, current_etag)
                .body(Body::from(xml))
                .expect("build matching If-Match PUT"),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
    let response = make_app!(&env, base)
        .oneshot(atompub_get(&session, &member))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_string(response).await;
    assert!(body.contains("Original body"), "body: {body}");
    assert!(!body.contains("Replacement body"), "body: {body}");
}

/// Matching update bookkeeping uses the target ID and the pre-write content
/// `ETag`; it is accepted independently of the optional HTTP conditional header.
#[apply(backends)]
#[tokio::test]
async fn matching_org_id_and_synced_bookkeeping_updates_member(#[case] backend: Backend) {
    let env = backend.setup().await;
    let base = &env.base;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let post = session
        .seed_post()
        .seed(
            std::sync::Arc::clone(&env.posts()),
            std::sync::Arc::clone(&env.jobs()),
            env.write_scope(),
        )
        .await;
    let member = format!("posts/{}", post.post_id);
    let initial = make_app!(&env, base)
        .oneshot(atompub_get(&session, &member))
        .await
        .unwrap();
    assert_eq!(initial.status(), StatusCode::OK);
    let etag = etag_of(&initial);
    let xml = entry_xml(
        "Updated title",
        "text/org",
        &format!(
            "#+PROPERTY: JAUNDER_ID {}\n#+PROPERTY: JAUNDER_SYNCED {etag}\n#+PROPERTY: JAUNDER_SLUG {}\n#+PROPERTY: JAUNDER_FORMAT org\n#+PROPERTY: JAUNDER_STATUS draft\n\nUpdated body",
            post.post_id, post.slug
        ),
    );

    let response = make_app!(&env, base)
        .oneshot(atompub_put_xml(&session, &member, &xml))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = body_string(response).await;
    assert!(body.contains("Updated body"), "body: {body}");
    assert!(body.contains(post.slug.as_ref()), "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn update_with_matching_if_match_succeeds(#[case] backend: Backend) {
    let env = backend.setup().await;
    let base = &env.base;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let app = make_app!(&env, base);

    let xml = r#"<?xml version="1.0"?>
<entry xmlns="http://www.w3.org/2005/Atom">
  <title>T</title>
  <content type="text">body</content>
</entry>"#;

    let created = app
        .clone()
        .oneshot(atompub_post_xml(&session, "posts", xml))
        .await
        .unwrap();
    let location = atompub_location(
        created
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
    );
    let etag = created
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(created.headers()[header::CACHE_CONTROL], "no-transform");

    let fetched = app
        .clone()
        .oneshot(
            atompub_at(&session, Method::GET, &location)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fetched.headers()[header::CACHE_CONTROL], "no-transform");
    assert_eq!(fetched.headers()[header::ETAG], etag);

    // A matching If-Match passes the precondition and the update proceeds.
    let updated = app
        .clone()
        .oneshot(
            atompub_at(&session, Method::PUT, &location)
                .header(header::CONTENT_TYPE, "application/atom+xml")
                .header(header::IF_MATCH, etag)
                .body(Body::from(xml))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    assert_eq!(updated.headers()[header::CACHE_CONTROL], "no-transform");
    let updated_etag = updated.headers()[header::ETAG].clone();
    let deleted = app
        .oneshot(
            atompub_at(&session, Method::DELETE, &location)
                .header(header::IF_MATCH, updated_etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_eq!(deleted.headers()[header::CACHE_CONTROL], "no-transform");
}

const ETAG_POST_XML: &str = r#"<?xml version="1.0"?>
<entry xmlns="http://www.w3.org/2005/Atom">
  <title>T</title>
  <category term="rust"/>
  <content type="text">body</content>
</entry>"#;

/// POST `ETAG_POST_XML` as alice; return the create response's (`Location`, `ETag`).
async fn create_location_etag(
    app: axum::Router,
    session: &SeededSession,
) -> (RootRelativeUrl, String) {
    let created = app
        .oneshot(atompub_post_xml(session, "posts", ETAG_POST_XML))
        .await
        .unwrap();
    let location = atompub_location(
        created
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
    );
    let etag = created
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    (location, etag)
}

/// POST `ETAG_POST_XML` as alice and return the create response's `ETag`.
async fn create_etag(app: axum::Router, session: &SeededSession) -> String {
    create_location_etag(app, session).await.1
}

/// GET `location` as alice, returning the response status.
async fn get_status(
    app: axum::Router,
    session: &SeededSession,
    location: &RootRelativeUrl,
) -> StatusCode {
    app.oneshot(
        atompub_at(session, Method::GET, location)
            .body(Body::empty())
            .expect("failed to build atompub GET request"),
    )
    .await
    .unwrap()
    .status()
}

/// How a DELETE request carries (or omits) `If-Match`. `MatchingEtag` uses the
/// post's current `ETag` (captured at creation); the literals model a stale
/// precondition (`"0"`) and the `*` wildcard.
enum DeleteIfMatch {
    Absent,
    Literal(&'static str),
    MatchingEtag,
}

// AC7: `If-Match` on DELETE. A stale precondition is refused (412) and the post
// survives; a matching ETag, an absent header, and the `*` wildcard each delete
// unconditionally (204) and the post is then gone. Uses `backends_matrix` so each
// precondition case runs on both backends.
#[apply(backends_matrix)]
#[case::stale(DeleteIfMatch::Literal("\"0\""), StatusCode::PRECONDITION_FAILED, true)]
#[case::matching(DeleteIfMatch::MatchingEtag, StatusCode::NO_CONTENT, false)]
#[case::absent(DeleteIfMatch::Absent, StatusCode::NO_CONTENT, false)]
#[case::wildcard(DeleteIfMatch::Literal("*"), StatusCode::NO_CONTENT, false)]
#[tokio::test]
async fn delete_if_match_precondition(
    backend: Backend,
    #[case] if_match: DeleteIfMatch,
    #[case] expected_status: StatusCode,
    #[case] post_survives: bool,
) {
    let env = backend.setup().await;
    let base = &env.base;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let app = make_app!(&env, base);
    let (location, etag) = create_location_etag(app.clone(), &session).await;

    let builder = atompub_at(&session, Method::DELETE, &location);
    let builder = match if_match {
        DeleteIfMatch::Absent => builder,
        DeleteIfMatch::Literal(value) => builder.header(header::IF_MATCH, value),
        DeleteIfMatch::MatchingEtag => builder.header(header::IF_MATCH, etag),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), expected_status);

    let expected_after = if post_survives {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    };
    assert_eq!(get_status(app, &session, &location).await, expected_after);
}

#[apply(backends)]
#[tokio::test]
async fn editing_content_via_put_changes_etag(#[case] backend: Backend) {
    // AC4 (HTTP): a PUT that changes the body changes the ETag end-to-end.
    let env = backend.setup().await;
    let base = &env.base;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let app = make_app!(&env, base);
    let (location, e1) = create_location_etag(app.clone(), &session).await;

    let edited = r#"<?xml version="1.0"?>
<entry xmlns="http://www.w3.org/2005/Atom">
  <title>T</title>
  <category term="rust"/>
  <content type="text">a different body</content>
</entry>"#;
    let updated = app
        .oneshot(
            atompub_at(&session, Method::PUT, &location)
                .header(header::CONTENT_TYPE, "application/atom+xml")
                .header(header::IF_MATCH, &e1)
                .body(Body::from(edited))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    let e2 = updated
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_ne!(e1, e2);
}

// The PUT reply's validator is the one the client's next `If-Match` must
// carry, so it is the written state's etag and also what a fresh read reports.
#[apply(backends)]
#[tokio::test]
async fn put_response_etag_is_the_written_states_validator(#[case] backend: Backend) {
    let env = backend.setup().await;
    let base = &env.base;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let app = make_app!(&env, base);
    let created = app
        .clone()
        .oneshot(atompub_post_xml(&session, "posts", ETAG_POST_XML))
        .await
        .unwrap();
    let post_id = PostId::from(location_post_id(&created));
    let location = atompub_location(created.headers()[header::LOCATION].to_str().unwrap());

    let updated = app
        .clone()
        .oneshot(
            atompub_at(&session, Method::PUT, &location)
                .header(header::CONTENT_TYPE, "application/atom+xml")
                .header(header::IF_MATCH, etag_of(&created))
                .body(Body::from(entry_xml("Edited", "text", "an edited body")))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    let put_etag = etag_of(&updated);
    assert!(
        body_string(updated).await.contains("an edited body"),
        "the reply entry is the written state"
    );

    let stored = env
        .posts()
        .get_post_by_id(post_id, &ViewerIdentity::local(session.user_id))
        .await
        .unwrap()
        .unwrap();
    let audiences = env.posts().get_post_audiences(post_id).await.unwrap();
    assert_eq!(put_etag, stored.content_etag(&audiences).to_string());
    let fetched = app
        .oneshot(
            atompub_at(&session, Method::GET, &location)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(etag_of(&fetched), put_etag);
}

#[apply(backends)]
#[tokio::test]
async fn etag_is_content_hash_format(#[case] backend: Backend) {
    // AC1: the emitted ETag is a strong, quoted "sha256-<64 lowercase hex>" token.
    let env = backend.setup().await;
    let base = &env.base;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let app = make_app!(&env, base);

    let etag = create_etag(app, &session).await;
    let hex = etag
        .strip_prefix("\"sha256-")
        .and_then(|s| s.strip_suffix('"'))
        .expect("ETag is a quoted sha256- token");
    assert_eq!(hex.len(), 64);
    assert!(
        hex.chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    );
}

#[apply(backends)]
#[tokio::test]
async fn colliding_post_slugs_produce_distinct_etags(#[case] backend: Backend) {
    // Two otherwise-identical Posts receive different canonical slugs, and the
    // slug is part of the mutable Member representation guarded by the ETag.
    let env = backend.setup().await;
    let base = &env.base;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let app = make_app!(&env, base);

    let e1 = create_etag(app.clone(), &session).await;
    let e2 = create_etag(app, &session).await;
    assert_ne!(e1, e2);
}

#[apply(backends)]
#[tokio::test]
async fn canonical_slug_repair_invalidates_the_prior_etag(#[case] backend: Backend) {
    let env = backend.setup().await;
    let base = &env.base;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let post = session
        .seed_post()
        .seed(env.posts(), env.jobs(), env.write_scope())
        .await;
    let member = format!("posts/{}", post.post_id);
    let before = make_app!(&env, base)
        .oneshot(atompub_get(&session, &member))
        .await
        .unwrap();
    let prior_etag = etag_of(&before);
    let repaired_slug = parse_slug("repaired-canonical-slug");
    storage::with_closeable_pool!(env.base.pool(), pool, {
        sqlx::query("UPDATE posts SET slug = $1 WHERE post_id = $2")
            .bind_storage(&repaired_slug)
            .bind_storage(post.post_id)
            .execute(pool)
            .await
            .unwrap();
    });

    let repaired = make_app!(&env, base)
        .oneshot(
            atompub(&session, Method::GET, &member)
                .header(header::IF_NONE_MATCH, prior_etag.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        repaired.status(),
        StatusCode::OK,
        "the pre-repair validator must revalidate to the repaired representation"
    );
    assert_ne!(etag_of(&repaired), prior_etag);
    let repaired_body = body_string(repaired).await;
    let repaired_entry = repaired_body
        .parse::<host::atompub::Entry>()
        .expect("repaired Member response is an Atom Entry");
    assert_eq!(
        host::atompub::j_slug(&repaired_entry).as_deref(),
        Some(repaired_slug.as_ref())
    );

    let response = make_app!(&env, base)
        .oneshot(
            atompub(&session, Method::PUT, &member)
                .header(header::CONTENT_TYPE, "application/atom+xml")
                .header(header::IF_MATCH, prior_etag)
                .body(Body::from(entry_xml("Changed", "text", "changed")))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
}

#[apply(backends)]
#[tokio::test]
async fn idempotent_reput_keeps_etag(#[case] backend: Backend) {
    // AC3 + AC5: re-PUT byte-identical content → the ETag is unchanged (a
    // timestamp ETag would have bumped on the write).
    let env = backend.setup().await;
    let base = &env.base;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let app = make_app!(&env, base);

    let created = app
        .clone()
        .oneshot(atompub_post_xml(&session, "posts", ETAG_POST_XML))
        .await
        .unwrap();
    let location = atompub_location(
        created
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
    );
    let e1 = created
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let updated = app
        .oneshot(
            atompub_at(&session, Method::PUT, &location)
                .header(header::CONTENT_TYPE, "application/atom+xml")
                .header(header::IF_MATCH, &e1)
                .body(Body::from(ETAG_POST_XML))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    let e2 = updated
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(e1, e2);
}
