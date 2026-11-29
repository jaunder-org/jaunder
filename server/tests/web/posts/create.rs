use axum::http::StatusCode;
use common::seed::Page;
use common::tag::MAX_TAGS_PER_POST;
use common::test_support::{parse_post_body, parse_row_limit, parse_slug, parse_tag_label};
use common::time::UtcInstant;
use common::visibility::{AudienceSelection, AudienceTarget, DefaultAudience};
use jiff::ToSpan;
use server_fn::ServerFn;
use storage::{AudienceStorage, PostFormat, WriteScope};
use web::posts::{PostInputs, UnpublishedPost};

use rstest::*;
use rstest_reuse::*;

use crate::helpers::{
    confirmed_created_post, create_post_json, create_user_and_session, make_app, post_form,
    post_json, set_public_default_audience,
};
use storage::test_support::{Backend, backends, backends_matrix, confirmed_for};

use super::fixtures::{list_drafts, login_and_env};

#[apply(backends)]
#[tokio::test]
async fn publication_timezone_web_create_retains_exact_alias(#[case] backend: Backend) {
    let env = backend.setup().await;
    let session = create_user_and_session(env.users(), env.sessions(), env.write_scope()).await;
    let cookie = session.cookie();
    let app = make_app!(&env, &env.base);
    let (status, body) = post_json(
        app,
        <web::posts::Create as ServerFn>::PATH,
        serde_json::json!({"post": {
            "body": "Zone round trip", "format": "markdown", "publish": false,
            "timezone": "US/Eastern"
        }}),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let created = confirmed_created_post(&body);
    let record = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::local(session.user_id),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.timezone.as_ref(), "US/Eastern");
}

async fn create_audience_confirmed(
    audiences: std::sync::Arc<dyn AudienceStorage>,
    write_scope: WriteScope,
    author: common::ids::UserId,
    name: common::audience::AudienceName,
) -> common::ids::AudienceId {
    let outcome = write_scope
        .run(move |transaction| {
            Box::pin(async move { audiences.create_audience(transaction, author, &name).await })
        })
        .await
        .expect("audience fixture setup should succeed");
    confirmed_for(outcome, "audience fixture setup")
}

#[apply(backends)]
#[tokio::test]
async fn invalid_highlight_query_rejects_web_creation_without_persisting_a_post(
    #[case] backend: Backend,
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
    for (format, source) in [
        (
            PostFormat::Org,
            "#+begin_src elisp\n(message \"hi\")\n#+end_src",
        ),
        (PostFormat::Markdown, "```elisp\n(message \"hi\")\n```"),
    ] {
        let (status, body) = host::test_faults::with_invalid_highlight_query(create_post_json(
            app.clone(),
            PostInputs {
                publish: Some(false),
                ..PostInputs::new(parse_post_body(source), format)
            },
            Some(&cookie),
        ))
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "body: {body}");
    }
    let count: i64 = storage::with_closeable_pool!(env.base.pool(), pool, {
        sqlx::query_scalar("SELECT count(*) FROM posts")
            .fetch_one(pool)
            .await
            .expect("Post count")
    });
    assert_eq!(count, 0, "a failed render must not commit a Post");
}

#[apply(backends)]
#[tokio::test]
async fn create_post_persists_rendered_published_post(#[case] backend: Backend) {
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

    // Title embedded as # heading in the body (verbatim storage)
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(
                parse_post_body("# Hello World\n\n**bold**"),
                PostFormat::Markdown,
            )
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    let created = confirmed_created_post(&body);
    assert_eq!(created.slug, "hello-world");
    assert!(created.published_at.is_some());

    let record = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .expect("post should exist");
    assert_eq!(record.title.as_deref(), Some("Hello World"));
    assert_eq!(record.slug.to_string(), "hello-world");
    assert_eq!(record.format, PostFormat::Markdown);
    assert!(record.published_at.is_some());
    assert!(
        record
            .rendered_html
            .as_ref()
            .contains("<strong>bold</strong>"),
        "rendered_html: {}",
        record.rendered_html
    );
    let published_at = record.published_at.expect("published post");
    let published_date = jiff::tz::TimeZone::UTC
        .to_datetime(published_at.value())
        .date();
    let expected_permalink = format!(
        "/~{}/{:04}/{:02}/{:02}/{}",
        session.username,
        published_date.year(),
        published_date.month(),
        published_date.day(),
        record.slug.as_ref()
    );
    assert_eq!(created.permalink, *expected_permalink);
}

#[apply(backends)]
#[tokio::test]
async fn published_org_post_preserves_source_block_as_safe_code(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let source = "#+TITLE: Code sample\n\n#+begin_src rust\nfn main() {\n    println!(\"<script>alert(1)</script>\");\n}\n#+end_src\n";
    let (status, body) = create_post_json(
        app,
        PostInputs {
            publish: Some(true),
            audience: Some(AudienceSelection {
                public: true,
                subscribers: false,
                named: Vec::new(),
            }),
            ..PostInputs::new(parse_post_body(source), PostFormat::Org)
        },
        Some(&session.cookie()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let created = confirmed_created_post(&body);
    let record = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .expect("published Post must be visible");
    let html = record.rendered_html.as_ref();
    assert_eq!(
        record.body,
        "#+begin_src rust\nfn main() {\n    println!(\"<script>alert(1)</script>\");\n}\n#+end_src\n"
    );
    assert!(html.contains("<pre><code"), "source block missing: {html}");
    assert!(
        html.contains("\n    <span class=\"j-syn-"),
        "indentation missing before highlighted code: {html}"
    );
    assert!(
        html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "escaping missing: {html}"
    );
    assert!(
        !html.contains("<script>"),
        "executable code escaped incorrectly: {html}"
    );
}

#[apply(backends)]
#[tokio::test]
async fn labeled_org_and_markdown_posts_preserve_source_and_highlight(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    for (format, label, code) in [
        (PostFormat::Org, "emacs-lisp", "(message \"hi\")"),
        (PostFormat::Org, "haskell", "foo :: Int\nfoo = 1"),
        (PostFormat::Markdown, "elisp", "(message \"hi\")"),
        (PostFormat::Markdown, "hs", "foo :: Int\nfoo = 1"),
    ] {
        let source = match format {
            PostFormat::Org => format!("#+begin_src {label}\n{code}\n#+end_src\n"),
            PostFormat::Markdown => format!("```{label}\n{code}\n```\n"),
            PostFormat::Html => unreachable!(),
        };
        let (status, body) = create_post_json(
            app.clone(),
            PostInputs {
                publish: Some(true),
                audience: Some(AudienceSelection {
                    public: true,
                    subscribers: false,
                    named: Vec::new(),
                }),
                ..PostInputs::new(parse_post_body(&source), format)
            },
            Some(&session.cookie()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{format:?}/{label}: {body}");
        let created = confirmed_created_post(&body);
        let post = env
            .posts()
            .get_post_by_id(
                created.post_id,
                &common::visibility::ViewerIdentity::Anonymous,
            )
            .await
            .unwrap()
            .expect("published Post is visible");
        assert_eq!(post.body, source.as_str(), "{format:?}/{label}");
        assert!(
            post.rendered_html.contains("class=\"j-syn-"),
            "{format:?}/{label}: {}",
            post.rendered_html
        );
    }
}

#[apply(backends)]
#[tokio::test]
async fn create_post_retries_slug_conflicts_for_same_user(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    // Title embedded as # heading; two posts with same heading produce conflicting slugs
    let (first_status, first_body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(
                parse_post_body(
                    "# Repeated Title
    
    first",
                ),
                PostFormat::Markdown,
            )
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(first_status, StatusCode::OK, "body: {first_body}");

    let (second_status, second_body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            ..PostInputs::new(
                parse_post_body(
                    "# Repeated Title
    
    second",
                ),
                PostFormat::Markdown,
            )
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(second_status, StatusCode::OK, "body: {second_body}");
    let created = confirmed_created_post(&second_body);
    assert_eq!(created.slug, "repeated-title-1");
}

#[apply(backends)]
#[tokio::test]
async fn create_post_accepts_slug_override_and_saves_draft(#[case] backend: Backend) {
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
            slug_override: Some(parse_slug("Custom-Slug")),
            publish: Some(false),
            ..PostInputs::new(parse_post_body("*bold*"), PostFormat::Org)
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    let created = confirmed_created_post(&body);
    assert_eq!(created.slug, "custom-slug");
    assert!(created.published_at.is_none());
    // A draft carries its canonical (created_at-based) permalink; the permalink
    // view renders the draft for the author (#24).
    assert!(
        created
            .permalink
            .as_ref()
            .starts_with(&format!("/~{}/", session.username)),
        "draft should carry a canonical permalink: {}",
        created.permalink
    );

    let record = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .expect("post should exist");
    assert_eq!(record.slug.to_string(), "custom-slug");
    assert_eq!(record.format, PostFormat::Org);
    assert!(record.published_at.is_none());
    assert!(record.rendered_html.as_ref().contains("<b>bold</b>"));
}

#[apply(backends)]
#[tokio::test]
async fn create_post_accepts_titleless_body(#[case] backend: Backend) {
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
            ..PostInputs::new(parse_post_body("Titleless note"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    let created = confirmed_created_post(&body);
    assert_eq!(created.slug, "titleless-note");
    let record = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .expect("post should exist");
    assert_eq!(record.title, None);
    // A stored Markdown body ends with exactly one newline: canonicalization applies
    // to every format except HTML (#811). Rendering is unaffected — CommonMark treats a
    // trailing newline as insignificant — but the stored bytes are canonical, not raw.
    assert_eq!(record.body, "Titleless note\n");
}

#[apply(backends)]
#[tokio::test]
async fn create_post_extracts_markdown_heading_title(#[case] backend: Backend) {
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
            ..PostInputs::new(
                parse_post_body("# Extracted Title\n\nBody text"),
                PostFormat::Markdown,
            )
        },
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    let created = confirmed_created_post(&body);
    assert_eq!(created.slug, "extracted-title");
    let record = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .expect("post should exist");
    assert_eq!(record.title.as_deref(), Some("Extracted Title"));
    // The heading survives in the body — unlike Org, Markdown's title source is content,
    // not a header line, so extracting the title does not consume it. Only whitespace is
    // canonicalized (#811), hence the terminating newline.
    assert_eq!(record.body, "# Extracted Title\n\nBody text\n");
    // Rendered HTML contains the heading because body is rendered verbatim
    assert!(
        record
            .rendered_html
            .as_ref()
            .contains("<h1>Extracted Title</h1>")
    );
}

// Shape B — create_post rejection cluster. Identical setup (author + session)
// and assertion structure (BAD_REQUEST + body substring); only the request
// body/format and the expected error message vary. An invalid `slug_override`
// and a blank body are both typed-wire-arg decode rejections (`Option<Slug>`,
// `PostBody` — ADR-0065, #811), so the expected messages are the types', not the
// handler's; client pre-validation is the user-facing path, and the serde-bridge
// rejection is unit-tested in `common::slug`.
#[apply(backends_matrix)]
#[case::empty_post(
    "",
    "markdown",
    None,
    "post body must contain at least one non-blank line"
)]
#[case::invalid_format("body", "invalid_format", None, "post format must be")]
#[tokio::test]
async fn create_post_rejects(
    backend: Backend,
    #[case] request_body: &str,
    #[case] format: &str,
    #[case] slug_override: Option<&str>,
    #[case] expected: &str,
) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_json(
        app.clone(),
        <web::posts::Create as ServerFn>::PATH,
        serde_json::json!({
            "post": {
                "body": request_body,
                "format": format,
                "slug_override": slug_override,
                "publish": false,
            }
        }),
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(body.contains(expected), "body: {body}");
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
async fn invalid_post_title_create_reports_validation_without_a_saved_post(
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
    let (status, body) = post_json(
        app.clone(),
        <web::posts::Create as ServerFn>::PATH,
        serde_json::json!({"post": {"body": source, "format": format, "publish": false}}),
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
    let (status, body) = list_drafts(app, None, 10, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "list drafts: {body}");
    let drafts: Page<UnpublishedPost> = serde_json::from_str(&body).expect("draft page");
    assert!(
        drafts.posts.is_empty(),
        "invalid title must not persist a Post"
    );
}

// A future `publish_at` on create schedules the post: storage records the exact
// future instant and the post stays off the public timeline until then (#70).
#[apply(backends)]
#[tokio::test]
async fn create_post_with_future_publish_at_is_scheduled(#[case] backend: Backend) {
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

    let future = "2099-01-01T00:00:00Z"
        .parse::<jiff::Timestamp>()
        .expect("valid test instant");
    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            publish_at: Some(
                UtcInstant::try_from(future).expect("test instant is within application bounds"),
            ),
            ..PostInputs::new(parse_post_body("scheduled body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let created = confirmed_created_post(&body);

    let record = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .expect("post should exist");
    assert_eq!(
        record.published_at,
        Some(
            common::time::UtcInstant::try_from(future)
                .expect("test instant is within application bounds")
        )
    );

    // The scheduled post is invisible on the public timeline at "now".
    let published = env
        .posts()
        .list_published(
            storage::PublishedPageRequest::first(
                common::seed::TimelineOrder::Newest,
                parse_row_limit("50"),
            ),
            &common::visibility::ViewerIdentity::Anonymous,
            common::time::UtcInstant::now(),
        )
        .await
        .unwrap();
    assert!(
        !published.iter().any(|p| p.post_id == created.post_id),
        "scheduled post must not appear in the public timeline"
    );
}

// Publishing without a `publish_at` goes live immediately: the post is stamped
// ~now and appears on the public timeline (#70).
#[apply(backends)]
#[tokio::test]
async fn create_post_publish_without_publish_at_is_live_now(#[case] backend: Backend) {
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
            ..PostInputs::new(parse_post_body("live now body"), PostFormat::Markdown)
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let created = confirmed_created_post(&body);

    let record = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .expect("post should exist");
    let published_at = record
        .published_at
        .expect("published post has published_at");
    let now = UtcInstant::now();
    let earliest = now
        .value()
        .checked_sub(1.minute())
        .expect("test window is within Timestamp range");
    assert!(
        published_at.value() >= earliest && published_at <= now,
        "publish-now should stamp ~now, got {published_at}"
    );

    let published = env
        .posts()
        .list_published(
            storage::PublishedPageRequest::first(
                common::seed::TimelineOrder::Newest,
                parse_row_limit("50"),
            ),
            &common::visibility::ViewerIdentity::Anonymous,
            now,
        )
        .await
        .unwrap();
    assert!(
        published.iter().any(|p| p.post_id == created.post_id),
        "publish-now post must appear in the public timeline"
    );
}

#[apply(backends)]
#[tokio::test]
async fn create_post_applies_tags_from_param(#[case] backend: Backend) {
    let (env, cookie) = login_and_env(backend).await;
    set_public_default_audience(env.site_config(), env.write_scope())
        .await
        .unwrap();
    let app = make_app!(&env, &env.base);

    let (status, body) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(true),
            tags: Some(vec![parse_tag_label("Rust"), parse_tag_label("web-dev")]),
            ..PostInputs::new(
                parse_post_body("# Tagged via API\n\nbody"),
                PostFormat::Markdown,
            )
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);

    let stored_tags = env
        .posts()
        .get_post_by_id(
            created.post_id,
            &common::visibility::ViewerIdentity::Anonymous,
        )
        .await
        .unwrap()
        .expect("post exists")
        .tags;
    let slugs: Vec<&str> = stored_tags.iter().map(|t| t.tag_slug.as_ref()).collect();
    assert_eq!(slugs, vec!["rust", "web-dev"]);
    assert!(stored_tags.iter().any(|t| t.tag_display == "Rust"));
}

#[apply(backends)]
#[tokio::test]
async fn create_post_resolves_explicit_then_user_then_site_default_audience(
    #[case] backend: Backend,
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
    let site_config = std::sync::Arc::clone(&env.site_config());
    let user_config = std::sync::Arc::clone(&env.user_config());
    let site_config_for_write = std::sync::Arc::clone(&site_config);
    let user_config_for_write = std::sync::Arc::clone(&user_config);
    env.write_scope()
        .run(move |transaction| {
            Box::pin(async move {
                site_config_for_write
                    .set_default_audience(transaction, &DefaultAudience::Subscribers)
                    .await?;
                storage::set_user_default_audience(
                    user_config_for_write.as_ref(),
                    transaction,
                    session.user_id,
                    Some(DefaultAudience::Private),
                )
                .await
            })
        })
        .await
        .unwrap();

    let create = |title: &'static str, audience| PostInputs {
        publish: Some(false),
        audience,
        ..PostInputs::new(parse_post_body(title), PostFormat::Markdown)
    };
    let (status, body) = create_post_json(
        app.clone(),
        create("Uses user default", None),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let user_default = confirmed_created_post(&body);
    assert!(
        env.posts()
            .get_post_audiences(user_default.post_id)
            .await
            .unwrap()
            .is_empty()
    );

    let (status, body) = create_post_json(
        app.clone(),
        create(
            "Uses explicit audience",
            Some(AudienceSelection {
                public: true,
                subscribers: false,
                named: Vec::new(),
            }),
        ),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let explicit = confirmed_created_post(&body);
    assert_eq!(
        env.posts()
            .get_post_audiences(explicit.post_id)
            .await
            .unwrap(),
        vec![AudienceTarget::Public]
    );

    let user_config_for_write = std::sync::Arc::clone(&user_config);
    env.write_scope()
        .run(move |transaction| {
            Box::pin(async move {
                storage::set_user_default_audience(
                    user_config_for_write.as_ref(),
                    transaction,
                    session.user_id,
                    None,
                )
                .await
            })
        })
        .await
        .unwrap();
    let (status, body) =
        create_post_json(app, create("Uses site default", None), Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let site_default = confirmed_created_post(&body);
    assert_eq!(
        env.posts()
            .get_post_audiences(site_default.post_id)
            .await
            .unwrap(),
        vec![AudienceTarget::Subscribers]
    );
}

#[apply(backends)]
#[tokio::test]
async fn create_post_rejects_malformed_user_default_only_when_a_default_is_needed(
    #[case] backend: Backend,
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
    let user_config = std::sync::Arc::clone(&env.user_config());
    env.write_scope()
        .run(move |transaction| {
            Box::pin(async move {
                user_config
                    .set(
                        transaction,
                        session.user_id,
                        host::config_key::UserConfigKey::DefaultAudience,
                        "friends",
                    )
                    .await
            })
        })
        .await
        .unwrap();

    let (status, _) = create_post_json(
        app.clone(),
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(
                parse_post_body("Missing audience fails"),
                PostFormat::Markdown,
            )
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);

    let (status, body) = create_post_json(
        app,
        PostInputs {
            publish: Some(false),
            audience: Some(AudienceSelection {
                public: true,
                subscribers: false,
                named: Vec::new(),
            }),
            ..PostInputs::new(
                parse_post_body("Explicit audience succeeds"),
                PostFormat::Markdown,
            )
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn create_post_propagates_site_default_audience_storage_errors(#[case] backend: Backend) {
    let env = backend.setup().await;
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let mut site_config = storage::MockSiteConfigStorage::new();
    site_config
        .expect_get_default_audience()
        .times(1)
        .return_once(|| Err(sqlx::Error::PoolClosed));
    let app = make_app!(
        &env,
        &env.base;
        override_site_config = std::sync::Arc::new(site_config)
    );

    let (status, _) = create_post_json(
        app,
        PostInputs {
            publish: Some(false),
            ..PostInputs::new(
                parse_post_body("Unavailable site default"),
                PostFormat::Markdown,
            )
        },
        Some(&session.cookie()),
    )
    .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[apply(backends)]
#[tokio::test]
async fn create_org_header_merges_structured_metadata_and_stores_canonical_body(
    #[case] backend: Backend,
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
    let (status, body) = create_post_json(app.clone(), PostInputs {
        publish: Some(false),
        tags: Some(Vec::new()),
        summary: Some(common::test_support::parse_post_summary("Structured summary")),
        audience: Some(AudienceSelection {
            public: false,
            subscribers: false,
            named: Vec::new(),
        }),
        ..PostInputs::new(
            parse_post_body("#+TITLE: Header title\n#+DESCRIPTION: Header summary\n#+KEYWORDS: header, ignored\n#+PROPERTY: JAUNDER_AUDIENCE public\n#+PROPERTY: JAUNDER_STATUS published\n#+PROPERTY: JAUNDER_SLUG header-title\n#+PROPERTY: JAUNDER_FORMAT org\n#+UNKNOWN: preserved\n\nBody"),
            PostFormat::Org,
        )
    },
    Some(&cookie),)
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    let record = env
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
    assert_eq!(record.title.as_deref(), Some("Header title"));
    assert_eq!(record.summary.as_deref(), Some("Structured summary"));
    assert_eq!(record.body, "#+UNKNOWN: preserved\n\nBody\n");
    assert!(record.tags.is_empty());
    let (status, body) = post_form(
        app.clone(),
        <web::posts::GetAudienceSelection as ServerFn>::PATH,
        format!("post_id={}", created.post_id),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "audience body: {body}");
    let audience: common::visibility::AudienceSelection = serde_json::from_str(&body).unwrap();
    assert!(!audience.public);
    assert!(!audience.subscribers);
    assert!(audience.named.is_empty());
    assert!(record.published_at.is_none());
}

#[apply(backends)]
#[tokio::test]
async fn create_org_uses_header_lifecycle_when_publish_is_omitted(#[case] backend: Backend) {
    let env = backend.setup().await;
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
        PostInputs::new(
            parse_post_body(
                "#+TITLE: Header lifecycle\n#+PROPERTY: JAUNDER_STATUS published\n\nBody",
            ),
            PostFormat::Org,
        ),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    assert!(
        created.published_at.is_some(),
        "an omitted transport lifecycle must leave the valid Org header effective"
    );
}

#[apply(backends)]
#[tokio::test]
async fn create_org_without_any_lifecycle_stays_draft(#[case] backend: Backend) {
    let env = backend.setup().await;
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
        PostInputs::new(parse_post_body("Body"), PostFormat::Org),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    assert!(
        created.published_at.is_none(),
        "absent transport and Org lifecycle state must create a draft"
    );
}

#[apply(backends)]
#[tokio::test]
async fn create_non_org_requires_publish_presence(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    let payload = serde_json::json!({
        "post": {
            "body": "No lifecycle",
            "format": "markdown",
        }
    });
    let (status, body) = post_json(
        app.clone(),
        <web::posts::Create as ServerFn>::PATH,
        payload,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn create_org_header_named_audience_is_author_scoped_and_opaque(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let author = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let foreign = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = author.cookie();
    let owned = create_audience_confirmed(
        std::sync::Arc::clone(&env.audiences()),
        env.write_scope(),
        author.user_id,
        common::test_support::parse_audience_name("Owned"),
    )
    .await;
    let foreign = create_audience_confirmed(
        std::sync::Arc::clone(&env.audiences()),
        env.write_scope(),
        foreign.user_id,
        common::test_support::parse_audience_name("Foreign"),
    )
    .await;

    let post = |audience_id| PostInputs {
        publish: Some(false),
        ..PostInputs::new(
            parse_post_body(&format!(
                "#+TITLE: Named\n#+PROPERTY: JAUNDER_AUDIENCE named:{audience_id}\n#+PROPERTY: JAUNDER_STATUS draft\n\nBody"
            )),
            PostFormat::Org,
        )
    };
    let (status, body) = create_post_json(app.clone(), post(owned), Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    let (status, body) = post_form(
        app.clone(),
        <web::posts::GetAudienceSelection as ServerFn>::PATH,
        format!("post_id={}", created.post_id),
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "audience body: {body}");
    let selection: common::visibility::AudienceSelection = serde_json::from_str(&body).unwrap();
    assert_eq!(selection.named, vec![owned]);

    let (foreign_status, foreign_body) =
        create_post_json(app.clone(), post(foreign), Some(&cookie)).await;
    let (unknown_status, unknown_body) = create_post_json(
        app.clone(),
        post(common::ids::AudienceId::from(999_999)),
        Some(&cookie),
    )
    .await;
    assert_eq!(
        foreign_status,
        StatusCode::BAD_REQUEST,
        "body: {foreign_body}"
    );
    assert_eq!(
        unknown_status,
        StatusCode::BAD_REQUEST,
        "body: {unknown_body}"
    );
    assert_eq!(
        foreign_body, unknown_body,
        "audience existence must remain opaque"
    );
    let drafts = env
        .posts()
        .list_drafts_by_user(
            author.user_id,
            None,
            parse_row_limit("10"),
            common::time::UtcInstant::now(),
        )
        .await
        .unwrap();
    assert_eq!(
        drafts.len(),
        1,
        "rejected audience writes must not create posts"
    );
}

#[apply(backends)]
#[tokio::test]
async fn create_org_publish_now_overrides_header_draft(#[case] backend: Backend) {
    let env = backend.setup().await;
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
            ..PostInputs::new(
                parse_post_body("#+TITLE: Publish now\n#+PROPERTY: JAUNDER_STATUS draft\n\nBody"),
                PostFormat::Org,
            )
        },
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create body: {body}");
    let created = confirmed_created_post(&body);
    assert!(
        created.published_at.is_some(),
        "structured publish-now wins over header draft"
    );
}
#[apply(backends)]
#[tokio::test]
async fn create_org_metadata_failures_do_not_create_rows(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();
    let structured_publish_at = UtcInstant::try_from(
        "2020-01-01T00:00:00Z"
            .parse::<jiff::Timestamp>()
            .expect("valid test instant"),
    )
    .expect("test instant is within application bounds");
    let cases = [
        ("#+PROPERTY: JAUNDER_STATUS draft", false, None),
        (
            "#+PROPERTY: JAUNDER_STATUS scheduled\n#+DATE: [2026-02-30 Mon 12:00]\n#+PROPERTY: JAUNDER_DATE_TZ UTC\n\nBody",
            false,
            None,
        ),
        (
            "#+TITLE: Expected slug\n#+PROPERTY: JAUNDER_STATUS draft\n#+PROPERTY: JAUNDER_SLUG wrong\n\nBody",
            false,
            None,
        ),
        (
            "#+PROPERTY: JAUNDER_STATUS draft\n#+PROPERTY: JAUNDER_FORMAT markdown\n\nBody",
            false,
            None,
        ),
        (
            "#+PROPERTY: JAUNDER_STATUS draft\n#+PROPERTY: JAUNDER_DATE_UTC 2020-01-01T00:00:01Z\n\nBody",
            true,
            Some(structured_publish_at),
        ),
    ];
    for (org_body, publish, publish_at) in cases {
        let post = PostInputs {
            publish: Some(publish),
            publish_at,
            ..PostInputs::new(parse_post_body(org_body), PostFormat::Org)
        };
        let (status, body) = create_post_json(app.clone(), post, Some(&cookie)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    }
    let drafts = env
        .posts()
        .list_drafts_by_user(
            session.user_id,
            None,
            parse_row_limit("10"),
            common::time::UtcInstant::now(),
        )
        .await
        .unwrap();
    assert!(drafts.is_empty(), "rejected creates must not leave rows");
}

#[apply(backends)]
#[tokio::test]
async fn create_post_rejects_invalid_tag_token(#[case] backend: Backend) {
    let (env, cookie) = login_and_env(backend).await;
    let app = make_app!(&env, &env.base);

    let payload = serde_json::json!({
        "post": {
            "body": "# Bad Tag\n\nbody",
            "format": "markdown",
            "slug_override": null,
            "publish": true,
            "tags": ["rust", "not a valid tag!"],
        }
    });
    let (status, body) = post_json(
        app.clone(),
        <web::posts::Create as ServerFn>::PATH,
        payload,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    // The invalid token is rejected at the wire→TagLabel parse, surfacing
    // InvalidTagLabel's own message — the single validation source.
    assert!(body.contains("tag must be non-empty"), "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn create_post_rejects_over_limit_tags(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let session = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let cookie = session.cookie();
    let many: Vec<String> = (0..=MAX_TAGS_PER_POST).map(|n| format!("tag{n}")).collect();

    let payload = serde_json::json!({
        "post": {
            "body": "# Too Many\n\nbody",
            "format": "markdown",
            "slug_override": null,
            "publish": true,
            "tags": many,
        }
    });
    let (status, body) = post_json(
        app.clone(),
        <web::posts::Create as ServerFn>::PATH,
        payload,
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(body.contains("too many tags"), "body: {body}");

    let posts = env
        .posts()
        .list_collection_by_user(session.user_id, None, parse_row_limit("50"))
        .await
        .unwrap();
    assert!(
        posts.is_empty(),
        "over-limit request created posts: {posts:?}"
    );

    let tags = env
        .posts()
        .list_tags(None, parse_row_limit("50"))
        .await
        .unwrap();
    assert!(tags.is_empty(), "over-limit request created tags: {tags:?}");
}

#[apply(backends)]
#[tokio::test]
async fn get_default_post_format_returns_markdown_by_default(#[case] backend: Backend) {
    let (env, cookie) = login_and_env(backend).await;
    let app = make_app!(&env, &env.base);

    let (status, body) = post_form(
        app.clone(),
        <web::profile::GetDefaultPostFormat as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "get body: {body}");
    assert_eq!(
        body, "\"markdown\"",
        "expected default format to be markdown"
    );
}

#[apply(backends)]
#[tokio::test]
async fn set_default_post_format_persists_and_retrieves_markdown(#[case] backend: Backend) {
    let (env, cookie) = login_and_env(backend).await;
    let app = make_app!(&env, &env.base);

    let (status, body) = post_form(
        app.clone(),
        <web::profile::SetDefaultPostFormat as ServerFn>::PATH,
        "format=markdown",
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "set body: {body}");

    let (status, body) = post_form(
        app.clone(),
        <web::profile::GetDefaultPostFormat as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "get body: {body}");
    assert_eq!(
        body, "\"markdown\"",
        "expected format to be markdown after setting"
    );
}
