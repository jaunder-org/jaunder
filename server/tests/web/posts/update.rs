use std::sync::Arc;

use axum::{Router, http::StatusCode};
use common::ids::PostId;
use common::tag::MAX_TAGS_PER_POST;
use common::test_support::{
    parse_etag, parse_post_body, parse_slug, parse_tag_label, parse_utc_instant,
};
use common::visibility::{AudienceSelection, AudienceTarget, ViewerIdentity};
use server_fn::ServerFn;
use storage::PostFormat;
use web::posts::{PostInputs, SavedPost, UpdatedPost};

use rstest::*;
use rstest_reuse::*;

use crate::helpers::{
    confirmed_created_post, confirmed_mutation, create_post_json, create_user_and_session,
    make_app, post_form, post_json, set_public_default_audience, update_post_json,
    update_post_json_with_etag,
};
use storage::test_support::{Backend, backends, backends_matrix};

use super::fixtures::{
    editor_snapshot, get_post_form, list_drafts, list_local_timeline, list_user_posts,
    login_and_env, publish_post_form,
};

async fn unpublish_post_form(
    app: Router,
    post_id: PostId,
    cookie: Option<&str>,
) -> (StatusCode, String) {
    post_form(
        app,
        <web::posts::Unpublish as ServerFn>::PATH,
        format!("post_id={post_id}"),
        cookie,
    )
    .await
}

#[apply(backends)]
#[tokio::test]
async fn update_post_updates_draft_content_and_slug(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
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
    let created = confirmed_created_post(&body);
    let post_id = created.post_id;

    // Title embedded as # heading; slug_override takes precedence over the derived slug
    let (status, body) = update_post_json(
        app.clone(),
        post_id,
        PostInputs {
            slug_override: Some(parse_slug("updated-slug")),
            publish: Some(false),
            ..PostInputs::new(
                parse_post_body("# Updated Title\n\n**new body**"),
                PostFormat::Markdown,
            )
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "update body: {body}");
    let updated = confirmed_mutation::<SavedPost>(&body);
    assert_eq!(updated.slug, "updated-slug");
    assert!(updated.published_at.is_none());

    let record = env
        .posts()
        .get_post_by_id(post_id, &common::visibility::ViewerIdentity::Anonymous)
        .await
        .unwrap()
        .expect("post should exist");
    assert_eq!(record.title.as_deref(), Some("Updated Title"));
    assert_eq!(record.slug.to_string(), "updated-slug");
    assert!(
        record
            .rendered_html
            .as_ref()
            .contains("<strong>new body</strong>")
    );
}

// An AtomPub client can supply a title separately from Markdown/HTML source.
// Editing that source in the web UI must not erase the separate title or add
// a heading to the canonical body.
#[apply(backends)]
#[tokio::test]
async fn web_update_preserves_separately_supplied_non_org_title(#[case] backend: Backend) {
    use common::post_update::PublicationIntent;
    use common::visibility::AudienceTarget;
    use storage::test_support::fixture_post_media_ownership;
    use storage::{
        PostBookkeepingExpectation, PostUpdate, perform_post_update_with_media_ownership,
    };

    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        Arc::clone(&env.users()),
        Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let title = "Supplied separately".parse().unwrap();

    for format in [PostFormat::Markdown, PostFormat::Html] {
        let (status, body) = create_post_json(
            app.clone(),
            PostInputs {
                publish: Some(false),
                ..PostInputs::new(parse_post_body("Original body"), format)
            },
            Some(&cookie),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "create body: {body}");
        let post_id = confirmed_created_post(&body).post_id;
        let record = env
            .posts()
            .get_post_by_id(post_id, &common::visibility::ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .unwrap();
        perform_post_update_with_media_ownership(
            &env.write_scope(),
            &env.media_content_locks(),
            env.posts(),
            env.jobs(),
            &fixture_post_media_ownership(),
            PostUpdate {
                timezone: None,
                post_id,
                editor_user_id: record.user_id,
                body: parse_post_body("Original body"),
                title: Some(&title),
                format,
                slug_override: Some(&record.slug),
                publish: PublicationIntent::Draft,
                summary: None,
                audiences: Some(vec![AudienceTarget::Public]),
                tags: None,
                request_clock: common::time::UtcInstant::now(),
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let (status, body) = update_post_json(
            app.clone(),
            post_id,
            PostInputs {
                publish: Some(false),
                slug_override: Some(record.slug.clone()),
                ..PostInputs::new(parse_post_body("Edited body"), format)
            },
            Some(&cookie),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "update body: {body}");
        let record = env
            .posts()
            .get_post_by_id(post_id, &common::visibility::ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.title.as_deref(), Some("Supplied separately"));
        assert_eq!(
            record.body.as_ref(),
            if format == PostFormat::Markdown {
                "Edited body\n"
            } else {
                "Edited body"
            }
        );

        let (status, body) = update_post_json(
            app.clone(),
            post_id,
            PostInputs {
                publish: Some(false),
                slug_override: Some(record.slug.clone()),
                ..PostInputs::new(
                    parse_post_body("# New heading\n\nFurther edited body"),
                    PostFormat::Markdown,
                )
            },
            Some(&cookie),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "second update body: {body}");
        let record = env
            .posts()
            .get_post_by_id(post_id, &common::visibility::ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.title.as_deref(), Some("New heading"));
        assert_eq!(
            record.body.as_ref(),
            "# New heading\n\nFurther edited body\n"
        );
    }
}

#[apply(backends)]
#[tokio::test]
async fn update_post_freezes_slug_when_published(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(parse_post_body("body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    let post_id = created.post_id;
    let original_slug = created.slug.clone();

    let (status, body) = update_post_json(
        app.clone(),
        post_id,
        PostInputs {
            slug_override: Some(parse_slug("new-slug")),
            publish: Some(true),
            ..PostInputs::new(parse_post_body("new body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "update body: {body}");
    let updated = confirmed_mutation::<SavedPost>(&body);
    assert_eq!(
        updated.slug, original_slug,
        "slug must not change after publication"
    );
    assert!(updated.published_at.is_some());
}

#[apply(backends)]
#[tokio::test]
async fn update_post_publishes_draft(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("draft body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    assert!(created.published_at.is_none());
    let post_id = created.post_id;

    let (status, body) = update_post_json(
        app.clone(),
        post_id,
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(parse_post_body("draft body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "update body: {body}");
    let updated = confirmed_mutation::<SavedPost>(&body);
    assert!(updated.published_at.is_some());
    assert!(!updated.permalink.as_ref().is_empty());
}

#[apply(backends)]
#[tokio::test]
async fn update_post_rejects_non_author(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let author_cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let stranger_cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("body"), PostFormat::Markdown)
        },
        Some(&author_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    let (status, body) = update_post_json(
        app.clone(),
        created.post_id,
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("hacked"), PostFormat::Markdown)
        },
        Some(&stranger_cookie),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    assert!(body.contains("Post not found"), "body: {body}");
}

// Shape B — update_post rejection cluster. Identical setup (author + session +
// a freshly created draft) and assertion structure (BAD_REQUEST + body
// substring); only the update body/format and expected message vary. The initial
// draft body is immaterial to the assertion, so it is fixed. As on the create
// side, a blank body is an arg-decode rejection carrying `PostBody`'s message
// rather than the handler's (#811).
#[apply(backends_matrix)]
#[case::empty_post("", "markdown", "post body must contain at least one non-blank line")]
#[case::invalid_format("body", "invalid_format", "post format must be")]
#[tokio::test]
async fn update_post_rejects(
    backend: Backend,
    #[case] update_body: &str,
    #[case] update_format: &str,
    #[case] expected: &str,
) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();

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
    let created = confirmed_created_post(&body);

    let (status, body) = post_json(
        app.clone(),
        <web::posts::Update as ServerFn>::PATH,
        serde_json::json!({
            "post_id": created.post_id,
            "post": {
                "body": update_body,
                "format": update_format,
                "slug_override": null,
                "publish": false,
            }
        }),
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(body.contains(expected), "body: {body}");
    let retained = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::local(session.user_id),
        )
        .await
        .expect("read after rejected update")
        .expect("previous Post remains");
    assert_eq!(retained.body, "original\n");
    assert_eq!(retained.title, None);
}

#[apply(backends_matrix)]
#[case::derived_markdown(
    "# First\u{2028}Second\nBody",
    "markdown",
    "post title must be non-empty and contain no line breaks"
)]
#[case::repeated_org_header(
    "#+TITLE: First\n#+TITLE: Second\nBody",
    "org",
    "invalid Org metadata: invalid TITLE"
)]
#[tokio::test]
async fn invalid_post_title_update_reports_validation_without_mutating_post(
    backend: Backend,
    #[case] source: &str,
    #[case] format: &str,
    #[case] expected: &str,
) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("Original body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    let (status, body) = post_json(
        app,
        <web::posts::Update as ServerFn>::PATH,
        serde_json::json!({
            "post_id": created.post_id,
            "post": {"body": source, "format": format, "publish": false}
        }),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    let error: serde_json::Value = serde_json::from_str(&body).expect("validation JSON");
    assert_eq!(
        error
            .pointer("/validation/message")
            .and_then(|v| v.as_str()),
        Some(expected)
    );
    let retained = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::local(session.user_id),
        )
        .await
        .expect("read after rejection")
        .expect("original Post remains");
    assert_eq!(retained.body, "Original body\n");
    assert_eq!(retained.title, None);
    assert_eq!(retained.format, PostFormat::Markdown);
}

#[apply(backends)]
#[tokio::test]
async fn update_post_returns_not_found_for_missing_post(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = update_post_json(
        app.clone(),
        PostId::from(99999),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    assert!(body.contains("Post not found"), "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn update_post_returns_not_found_for_deleted_post(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    let posts = Arc::clone(&env.posts());
    env.write_scope()
        .run(move |transaction| {
            Box::pin(async move {
                posts
                    .soft_delete_post(
                        transaction,
                        created.post_id,
                        session.user_id,
                        common::time::UtcInstant::now(),
                    )
                    .await
            })
        })
        .await
        .unwrap();

    let (status, body) = update_post_json(
        app.clone(),
        created.post_id,
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    assert!(body.contains("Post not found"), "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn publish_post_publishes_draft_and_returns_permalink(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("draft body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    assert!(created.published_at.is_none());

    let (status, body) = publish_post_form(app.clone(), created.post_id, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "publish body: {body}");
    let published = confirmed_mutation::<SavedPost>(&body);
    assert_eq!(published.post_id, created.post_id);
    assert!(
        published
            .permalink
            .contains(&format!("/~{}/", session.username))
    );

    let record = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(record.published_at.is_some());
}

#[apply(backends)]
#[tokio::test]
async fn publish_post_rejects_non_author(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let author_cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let stranger_cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("secret"), PostFormat::Markdown)
        },
        Some(&author_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    let (status, body) =
        publish_post_form(app.clone(), created.post_id, Some(&stranger_cookie)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    assert!(body.contains("Post not found"), "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn publish_post_returns_not_found_for_missing_or_deleted_posts(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();

    let (status, body) = publish_post_form(app.clone(), PostId::from(999_999), Some(&cookie)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    assert!(body.contains("Post not found"), "body: {body}");

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    let posts = Arc::clone(&env.posts());
    env.write_scope()
        .run(move |transaction| {
            Box::pin(async move {
                posts
                    .soft_delete_post(
                        transaction,
                        created.post_id,
                        session.user_id,
                        common::time::UtcInstant::now(),
                    )
                    .await
            })
        })
        .await
        .unwrap();

    let (status, body) = publish_post_form(app.clone(), created.post_id, Some(&cookie)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    assert!(body.contains("Post not found"), "body: {body}");
}

async fn delete_post_form(
    app: Router,
    post_id: PostId,
    cookie: Option<&str>,
) -> (StatusCode, String) {
    post_form(
        app,
        <web::posts::Delete as ServerFn>::PATH,
        format!("post_id={post_id}"),
        cookie,
    )
    .await
}

#[apply(backends)]
#[tokio::test]
async fn delete_post_soft_deletes_post(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(parse_post_body("gone"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    let (status, body) = delete_post_form(app.clone(), created.post_id, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");

    let post = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(post.deleted_at.is_some(), "expected deleted_at to be set");
}

#[apply(backends)]
#[tokio::test]
async fn delete_post_rejects_non_author(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let author_cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let stranger_cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(parse_post_body("mine"), PostFormat::Markdown)
        },
        Some(&author_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    let (status, body) =
        delete_post_form(app.clone(), created.post_id, Some(&stranger_cookie)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    assert!(body.contains("Post not found"), "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn delete_post_rejects_unauthenticated(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(parse_post_body("body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    let (status, body) = delete_post_form(app.clone(), created.post_id, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert!(body.contains("unauthorized"), "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn delete_post_returns_not_found_for_already_deleted_post(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(parse_post_body("body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    let (status, body) = delete_post_form(app.clone(), created.post_id, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "first delete body: {body}");

    let (status, body) = delete_post_form(app.clone(), created.post_id, Some(&cookie)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    assert!(body.contains("Post not found"), "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn deleted_post_excluded_from_timelines_and_returns_404_at_permalink(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(
                parse_post_body(
                    "# Deletable Post
    
    body",
                ),
                PostFormat::Markdown,
            )
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    let permalink = String::from(created.permalink);

    // Presence before deletion proves the exclusions below are the delete's doing.
    let (status, body) = list_user_posts(app.clone(), &session.username, None, 10, None).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(body.contains("Deletable Post"), "expected post in timeline");

    let (status, body) = delete_post_form(app.clone(), created.post_id, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "delete body: {body}");

    let (status, body) = list_user_posts(app.clone(), &session.username, None, 10, None).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(
        !body.contains("Deletable Post"),
        "expected post excluded from timeline: {body}"
    );

    let (status, body) = list_local_timeline(app.clone(), None, 10, None).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(
        !body.contains("Deletable Post"),
        "expected post excluded from local timeline: {body}"
    );

    // permalink format: /~username/year/month/day/slug
    let parts: Vec<&str> = permalink.trim_start_matches('/').split('/').collect();
    let year: i32 = parts[1].parse().unwrap();
    let month: u32 = parts[2].parse().unwrap();
    let day: u32 = parts[3].parse().unwrap();
    let slug = parts[4];

    let (status, body) =
        get_post_form(app.clone(), &session.username, year, month, day, slug, None).await;
    assert_eq!(StatusCode::NOT_FOUND, status, "body: {body}");
    assert!(body.contains("Post not found"), "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn unpublish_post_reverts_published_post_to_draft(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(
                parse_post_body(
                    "# Unpublish Me
    
    body",
                ),
                PostFormat::Markdown,
            )
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    assert!(created.published_at.is_some(), "should be published");

    let (status, body) = unpublish_post_form(app.clone(), created.post_id, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "unpublish body: {body}");

    // Should no longer appear in the user timeline
    let (status, body) = list_user_posts(app.clone(), &session.username, None, 10, None).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(
        !body.contains("Unpublish Me"),
        "expected post removed from timeline: {body}"
    );

    // Should appear in drafts
    let (status, body) = list_drafts(app.clone(), None, 50, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(
        body.contains("unpublish-me"),
        "expected post in drafts: {body}"
    );
}

// Unpublish reports where the post lives *after* reverting to draft. A permalink is
// `published_at.unwrap_or(created_at)`-based, so reverting moves it back to the
// created_at-based URL — and an implementation that reads the permalink off the
// pre-unpublish record would hand back the published one it just left.
//
// The fixture deliberately forces the two dates apart: the post is created as a draft
// (created_at = today) and then published with a backdated `publish_at` in another
// year, so the published and draft permalinks cannot coincide. Publishing at "now"
// would make them byte-identical and the test would pass either way.
#[apply(backends)]
#[tokio::test]
async fn unpublish_post_returns_the_draft_permalink(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let body_text = "# Moved Permalink\n\nbody";
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body(body_text), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let draft = confirmed_created_post(&body);
    assert!(draft.published_at.is_none(), "should start as a draft");

    // `publish` stamps `now`, so the backdate has to come through `update`'s
    // explicit `publish_at`.
    let backdated = "2020-03-05T12:00:00Z"
        .parse::<jiff::Timestamp>()
        .expect("valid test instant");
    let (status, body) = update_post_json(
        app.clone(),
        draft.post_id,
        PostInputs {
            publish: Some(true),
            publish_at: Some(
                common::time::UtcInstant::try_from(backdated)
                    .expect("test instant is within application bounds"),
            ),
            ..PostInputs::new(parse_post_body(body_text), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update body: {body}");
    let published = confirmed_mutation::<SavedPost>(&body);
    assert!(
        published.permalink.contains("/2020/03/05/"),
        "published permalink should carry the backdated date: {}",
        published.permalink
    );

    let (status, body) = unpublish_post_form(app.clone(), draft.post_id, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "unpublish body: {body}");
    let unpublished = confirmed_mutation::<SavedPost>(&body);
    assert!(unpublished.published_at.is_none(), "reverted to draft");
    assert_eq!(
        unpublished.permalink, draft.permalink,
        "unpublish must report the created_at-based draft permalink"
    );
    // Fails loudly if the fixture ever stops making the two dates differ, which would
    // make the assertion above vacuous.
    assert_ne!(
        unpublished.permalink, published.permalink,
        "fixture must keep the draft and published permalinks distinct"
    );
}

#[apply(backends)]
#[tokio::test]
async fn unpublish_post_rejects_non_author(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let author_cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let other_cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(
                parse_post_body(
                    "# Others Post
    
    body",
                ),
                PostFormat::Markdown,
            )
        },
        Some(&author_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    let (status, body) =
        unpublish_post_form(app.clone(), created.post_id, Some(&other_cookie)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    assert!(body.contains("Post not found"), "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn update_post_applies_tag_set_diff(#[case] backend: Backend) {
    let env = backend.setup().await;
    let session = create_user_and_session(env.users(), env.sessions(), env.write_scope()).await;
    let cookie = session.cookie();
    let app = make_app!(&env, &env.base);

    // Create with two tags.
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            tags: Some(vec![parse_tag_label("rust"), parse_tag_label("old-tag")]),
            ..PostInputs::new(parse_post_body("# Diff Me\n\nbody"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    // Update: replace old-tag with new-tag, keep rust.
    let (status, body) = update_post_json(
        app.clone(),
        created.post_id,
        PostInputs {
            publish: Some(false),
            tags: Some(vec![parse_tag_label("rust"), parse_tag_label("new-tag")]),
            ..PostInputs::new(parse_post_body("# Diff Me\n\nbody"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update body: {body}");

    let stored = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::local(session.user_id),
        )
        .await
        .unwrap()
        .expect("post exists")
        .tags;
    let slugs: Vec<&str> = stored.iter().map(|t| t.tag_slug.as_ref()).collect();
    assert_eq!(slugs, vec!["new-tag", "rust"]);
}

#[apply(backends)]
#[tokio::test]
async fn update_post_rejects_over_limit_tags_without_mutating_post_or_tags(
    #[case] backend: Backend,
) {
    let (env, cookie) = login_and_env(backend).await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let original_body = "# Original Title\n\noriginal body";
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            tags: Some(vec![parse_tag_label("original-tag")]),
            ..PostInputs::new(parse_post_body(original_body), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    let original = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .expect("created post exists");
    let original_title = original.title;
    let original_body = original.body;
    let original_tags: Vec<String> = original
        .tags
        .iter()
        .map(|tag| tag.tag_slug.to_string())
        .collect();

    let replacement_tags: Vec<String> =
        (0..=MAX_TAGS_PER_POST).map(|n| format!("tag{n}")).collect();
    let update_payload = serde_json::json!({
        "post_id": created.post_id,
        "post": {
            "body": "# Replacement Title\n\nreplacement body",
            "format": "markdown",
            "slug_override": null,
            "publish": false,
            "tags": replacement_tags,
        }
    });
    let (status, body) = post_json(
        app.clone(),
        <web::posts::Update as ServerFn>::PATH,
        update_payload,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(body.contains("too many tags"), "body: {body}");

    let stored = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .expect("post exists");
    assert_eq!(stored.title, original_title);
    assert_eq!(stored.body, original_body);
    let tags: Vec<String> = stored
        .tags
        .iter()
        .map(|tag| tag.tag_slug.to_string())
        .collect();
    assert_eq!(tags, original_tags);
}

#[apply(backends)]
#[tokio::test]
async fn update_post_with_tags_unset_leaves_existing_tags_alone(#[case] backend: Backend) {
    let env = backend.setup().await;
    let session = create_user_and_session(env.users(), env.sessions(), env.write_scope()).await;
    let cookie = session.cookie();
    let app = make_app!(&env, &env.base);

    // Create with one tag.
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            tags: Some(vec![parse_tag_label("keep")]),
            ..PostInputs::new(parse_post_body("# Untouched\n\nbody"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    // `None` leaves the existing tag set unchanged.
    let (status, body) = update_post_json(
        app.clone(),
        created.post_id,
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(
                parse_post_body("# Untouched edited\n\nbody"),
                PostFormat::Markdown,
            )
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update body: {body}");

    let stored = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::local(session.user_id),
        )
        .await
        .unwrap()
        .expect("post exists")
        .tags;
    let slugs: Vec<&str> = stored.iter().map(|t| t.tag_slug.as_ref()).collect();
    assert_eq!(slugs, vec!["keep"]);
}

#[apply(backends)]
#[tokio::test]
async fn update_org_header_applies_tags_and_rejects_mismatched_bookkeeping(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("original"), PostFormat::Org)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    let org_body = format!(
        "#+TITLE: Canonical title\n#+KEYWORDS: org-tag, other\n#+PROPERTY: JAUNDER_STATUS draft\n#+PROPERTY: JAUNDER_ID {}\n\nUpdated body",
        created.post_id
    );
    let (status, body) = update_post_json(
        app.clone(),
        created.post_id,
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body(&org_body), PostFormat::Org)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update body: {body}");
    let updated = confirmed_mutation::<SavedPost>(&body);
    let record = env
        .posts()
        .get_post_by_id(
            updated.post_id,
            &common::visibility::ViewerIdentity::Local {
                user_id: session.user_id,
            },
        )
        .await
        .unwrap()
        .expect("updated post exists");
    assert_eq!(record.title.as_deref(), Some("Canonical title"));
    assert_eq!(record.body, "Updated body\n");
    assert_eq!(
        record
            .tags
            .iter()
            .map(|tag| tag.tag_slug.as_ref())
            .collect::<Vec<_>>(),
        vec!["org-tag", "other"]
    );

    let (status, body) = update_post_json(
        app.clone(),
        updated.post_id,
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(
                parse_post_body("#+TITLE: rejected\n#+PROPERTY: JAUNDER_ID 999\n\nRejected body"),
                PostFormat::Org,
            )
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(
        body.contains("JAUNDER_ID does not match update target"),
        "body: {body}"
    );
    let unchanged = env
        .posts()
        .get_post_by_id(
            updated.post_id,
            &common::visibility::ViewerIdentity::Local {
                user_id: session.user_id,
            },
        )
        .await
        .unwrap()
        .expect("post survives rejected write");
    assert_eq!(unchanged.body, record.body);
    assert_eq!(
        unchanged
            .tags
            .iter()
            .map(|tag| (&tag.tag_slug, &tag.tag_display))
            .collect::<Vec<_>>(),
        record
            .tags
            .iter()
            .map(|tag| (&tag.tag_slug, &tag.tag_display))
            .collect::<Vec<_>>()
    );
    assert_eq!(unchanged.title, record.title);
}

#[apply(backends)]
#[tokio::test]
async fn update_org_uses_header_lifecycle_when_publish_is_omitted(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("original"), PostFormat::Org)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    let (status, body) = update_post_json(
        app.clone(),
        created.post_id,
        PostInputs::new(
            parse_post_body(
                "#+TITLE: Header lifecycle\n#+PROPERTY: JAUNDER_STATUS published\n\nUpdated body",
            ),
            PostFormat::Org,
        ),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update body: {body}");
    let updated = confirmed_mutation::<SavedPost>(&body);
    assert!(
        updated.published_at.is_some(),
        "an omitted transport lifecycle must leave the valid Org header effective"
    );
}

#[apply(backends)]
#[tokio::test]
async fn update_org_without_any_lifecycle_unpublishes_post(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(parse_post_body("Original"), PostFormat::Org)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    assert!(
        created.published_at.is_some(),
        "fixture must start published"
    );

    let (status, body) = update_post_json(
        app.clone(),
        created.post_id,
        PostInputs::new(parse_post_body("Updated body"), PostFormat::Org),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update body: {body}");
    let updated = confirmed_mutation::<SavedPost>(&body);
    assert!(
        updated.published_at.is_none(),
        "absent transport and Org lifecycle state must unpublish"
    );
}

#[apply(backends)]
#[tokio::test]
async fn update_non_org_requires_publish_presence(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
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
    let created = confirmed_created_post(&body);
    let payload = serde_json::json!({
        "post_id": created.post_id,
        "post": {
            "body": "No lifecycle",
            "format": "markdown",
        }
    });
    let (status, body) = post_json(
        app.clone(),
        <web::posts::Update as ServerFn>::PATH,
        payload,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn update_org_current_sync_succeeds_and_stale_sync_preserves_post(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("original"), PostFormat::Org)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    let before = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Local {
                user_id: session.user_id,
            },
        )
        .await
        .unwrap()
        .expect("created post exists");
    let before_audiences = env
        .posts()
        .get_post_audiences(before.post_id)
        .await
        .expect("read current audiences");
    let current_etag = before.content_etag(&before_audiences);
    let (status, body) = update_post_json(app.clone(), created.post_id,
    PostInputs {
        publish: Some(false),
        ..PostInputs::new(
            parse_post_body(&format!("#+TITLE: Changed\n#+PROPERTY: JAUNDER_STATUS draft\n#+PROPERTY: JAUNDER_ID {}\n#+PROPERTY: JAUNDER_SYNCED {current_etag}\n\nChanged body", created.post_id)),
            PostFormat::Org,
        )
    },
    Some(&cookie),)
    .await;
    assert_eq!(status, StatusCode::OK, "matching sync update: {body}");
    let changed = confirmed_mutation::<SavedPost>(&body);
    let before_stale = env
        .posts()
        .get_post_by_id(
            changed.post_id,
            &common::visibility::ViewerIdentity::Local {
                user_id: session.user_id,
            },
        )
        .await
        .unwrap()
        .expect("changed post exists");

    let (status, body) = update_post_json(app.clone(), changed.post_id,
    PostInputs {
        publish: Some(false),
        ..PostInputs::new(
            parse_post_body(&format!("#+TITLE: Stale\n#+PROPERTY: JAUNDER_STATUS draft\n#+PROPERTY: JAUNDER_ID {}\n#+PROPERTY: JAUNDER_SYNCED {current_etag}\n\nStale body", changed.post_id)),
            PostFormat::Org,
        )
    },
    Some(&cookie),)
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "stale sync body: {body}");
    assert!(body.contains("\"conflict\""), "stale sync body: {body}");
    let unchanged = env
        .posts()
        .get_post_by_id(
            changed.post_id,
            &common::visibility::ViewerIdentity::Local {
                user_id: session.user_id,
            },
        )
        .await
        .unwrap()
        .expect("stale update must not remove post");
    assert_eq!(unchanged.body, before_stale.body);
    assert_eq!(unchanged.title, before_stale.title);
    assert_eq!(
        unchanged
            .tags
            .iter()
            .map(|tag| (&tag.tag_slug, &tag.tag_display))
            .collect::<Vec<_>>(),
        before_stale
            .tags
            .iter()
            .map(|tag| (&tag.tag_slug, &tag.tag_display))
            .collect::<Vec<_>>()
    );
}

// ── Editor content etag (#2316) ───────────────────────────────

/// Creates a Markdown Post through the web create endpoint and returns its id.
async fn create_web_post(app: Router, post: PostInputs, cookie: &str) -> PostId {
    let (status, body) = create_post_json(app, post, Some(cookie)).await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    confirmed_created_post(&body).post_id
}

fn markdown_draft(body: &str) -> PostInputs {
    PostInputs {
        publish: Some(false),
        ..PostInputs::new(parse_post_body(body), PostFormat::Markdown)
    }
}

#[apply(backends)]
#[tokio::test]
async fn web_update_guarded_by_the_loaded_content_etag(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(env.users(), env.sessions(), env.write_scope()).await;
    let cookie = session.cookie();
    let post_id = create_web_post(app.clone(), markdown_draft("original"), &cookie).await;
    let loaded = editor_snapshot(app.clone(), post_id, &cookie)
        .await
        .content_etag;

    let (status, body) = update_post_json_with_etag(
        app.clone(),
        post_id,
        markdown_draft("first save"),
        Some(loaded.clone()),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "current-etag update: {body}");
    let saved = confirmed_mutation::<UpdatedPost>(&body);
    assert_ne!(saved.content_etag, loaded);
    assert_eq!(
        editor_snapshot(app.clone(), post_id, &cookie)
            .await
            .content_etag,
        saved.content_etag,
        "the returned etag is the one the editor would load next"
    );

    let viewer = ViewerIdentity::local(session.user_id);
    let before_stale = env
        .posts()
        .get_post_by_id(post_id, &viewer)
        .await
        .unwrap()
        .unwrap();
    let revisions = env.count_post_revisions(post_id).await.unwrap();
    let (status, body) = update_post_json_with_etag(
        app.clone(),
        post_id,
        markdown_draft("stale save"),
        Some(loaded),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "stale-etag update: {body}");
    let after_stale = env
        .posts()
        .get_post_by_id(post_id, &viewer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_stale.body, before_stale.body);
    assert_eq!(after_stale.updated_at, before_stale.updated_at);
    assert_eq!(env.count_post_revisions(post_id).await.unwrap(), revisions);

    let (status, body) = update_post_json_with_etag(
        app.clone(),
        post_id,
        markdown_draft("second save"),
        Some(saved.content_etag),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "returned-etag update: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn web_org_update_whose_marker_and_etag_disagree_writes_nothing(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(env.users(), env.sessions(), env.write_scope()).await;
    let cookie = session.cookie();
    let post_id = create_web_post(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(parse_post_body("original"), PostFormat::Org)
        },
        &cookie,
    )
    .await;
    let current = editor_snapshot(app.clone(), post_id, &cookie)
        .await
        .content_etag;
    let viewer = ViewerIdentity::local(session.user_id);
    let before = env
        .posts()
        .get_post_by_id(post_id, &viewer)
        .await
        .unwrap()
        .unwrap();
    let revisions = env.count_post_revisions(post_id).await.unwrap();

    // The marker names the current state; the request etag names another.
    let (status, body) = update_post_json_with_etag(
        app.clone(),
        post_id,
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(
                parse_post_body(&format!(
                    "#+TITLE: Changed\n#+PROPERTY: JAUNDER_STATUS draft\n#+PROPERTY: JAUNDER_ID {post_id}\n#+PROPERTY: JAUNDER_SYNCED {current}\n\nChanged body"
                )),
                PostFormat::Org,
            )
        },
        Some(parse_etag("\"sha256-another-state\"")),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "disagreeing update: {body}");
    let after = env
        .posts()
        .get_post_by_id(post_id, &viewer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.body, before.body);
    assert_eq!(after.title, before.title);
    assert_eq!(env.count_post_revisions(post_id).await.unwrap(), revisions);
}

#[apply(backends)]
#[tokio::test]
async fn web_update_with_an_etag_loaded_before_an_audience_change_conflicts(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(env.users(), env.sessions(), env.write_scope())
        .await
        .cookie();
    let public = AudienceSelection {
        public: true,
        subscribers: false,
        named: vec![],
    };
    let with_audience = |audience: &AudienceSelection| PostInputs {
        audience: Some(audience.clone()),
        ..markdown_draft("same body")
    };
    let post_id = create_web_post(app.clone(), with_audience(&public), &cookie).await;
    let loaded = editor_snapshot(app.clone(), post_id, &cookie)
        .await
        .content_etag;

    // Elsewhere, only the audiences change.
    let subscribers = AudienceSelection {
        public: false,
        subscribers: true,
        named: vec![],
    };
    let (status, body) = update_post_json(
        app.clone(),
        post_id,
        with_audience(&subscribers),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "audience-only update: {body}");

    let (status, body) = update_post_json_with_etag(
        app.clone(),
        post_id,
        with_audience(&public),
        Some(loaded),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "stale audience save: {body}");
    assert_eq!(
        env.posts().get_post_audiences(post_id).await.unwrap(),
        vec![AudienceTarget::Subscribers]
    );
}

#[apply(backends)]
#[tokio::test]
async fn web_update_with_an_etag_loaded_before_a_reschedule_conflicts(#[case] backend: Backend) {
    let env = backend.setup().await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(env.users(), env.sessions(), env.write_scope()).await;
    let cookie = session.cookie();
    let scheduled = |at| PostInputs {
        publish: Some(true),
        publish_at: Some(parse_utc_instant(at)),
        ..PostInputs::new(parse_post_body("scheduled body"), PostFormat::Markdown)
    };
    let original = "2099-01-01T12:00:00Z";
    let post_id = create_web_post(app.clone(), scheduled(original), &cookie).await;
    let loaded = editor_snapshot(app.clone(), post_id, &cookie)
        .await
        .content_etag;

    // Elsewhere, only the publication instant changes.
    let rescheduled = "2099-02-01T12:00:00Z";
    let (status, body) =
        update_post_json(app.clone(), post_id, scheduled(rescheduled), Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "reschedule: {body}");

    // The stale editor sends back the instant it loaded.
    let (status, body) = update_post_json_with_etag(
        app.clone(),
        post_id,
        scheduled(original),
        Some(loaded),
        Some(&cookie),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "stale reschedule save: {body}"
    );
    let stored = env
        .posts()
        .get_post_by_id(post_id, &ViewerIdentity::local(session.user_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.published_at, Some(parse_utc_instant(rescheduled)));
}

// An omitted `content_etag` (an old open tab, a script) keeps the
// unconditional last-writer-wins save.
#[apply(backends)]
#[tokio::test]
async fn web_update_without_content_etag_overwrites_a_concurrent_change(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(env.users(), env.sessions(), env.write_scope()).await;
    let cookie = session.cookie();
    let post_id = create_web_post(app.clone(), markdown_draft("original"), &cookie).await;
    let (status, body) = update_post_json(
        app.clone(),
        post_id,
        markdown_draft("concurrent"),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "concurrent update: {body}");

    let payload = serde_json::json!({
        "post_id": post_id,
        "post": {
            "body": "last writer",
            "format": "markdown",
            "publish": false,
        }
    });
    let (status, body) = post_json(
        app.clone(),
        <web::posts::Update as ServerFn>::PATH,
        payload,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "unconditional update: {body}");
    let stored = env
        .posts()
        .get_post_by_id(post_id, &ViewerIdentity::local(session.user_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.body.as_ref(), "last writer\n");
}
