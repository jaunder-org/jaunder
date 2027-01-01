use common::{
    MutationOutcome,
    content_license::ContentLicense,
    display_name::DisplayName,
    ids::{PostId, UserId},
    post_body::PostBody,
    post_summary::PostSummary,
    render::PostFormat,
    tagged_url::HubUrl,
    test_support::{parse_post_body, parse_slug},
    time::UtcInstant,
    visibility::AudienceTarget,
};
use host::feed::FeedPath;
use jaunder::{
    feed::regenerate::render,
    job_queue::{Handler, feed::RegenerationHandler},
    publisher::{PublisherService, SiteIdentityMutation},
};

use jiff::Timestamp;
use rstest::*;
use rstest_reuse::*;

use std::sync::Arc;

use tokio::sync::Barrier;

use storage::{
    CacheCommitOutcome, FeedCacheRow, ProfileUpdate, PublisherGeneration, PublisherStorage,
    WriteScope,
    feed_jobs::FeedRegeneration,
    job_queue::JobAttempts,
    sql::QueryStorageExt,
    test_support::{Backend, SeedRawPost, SeedUser, backends, backends_matrix, confirmed_for, fp},
};

use crate::helpers::{enqueued, take_feed_regenerations};

async fn render_feed(
    publisher: Arc<dyn PublisherStorage>,
    posts: Arc<dyn storage::PostStorage>,
    feed_path: host::feed::FeedPath,
) -> storage::FeedCacheRow {
    let snapshot = publisher.snapshot().await.expect("publisher snapshot");
    render(&snapshot, posts.as_ref(), feed_path)
        .await
        .expect("render feed")
}

fn fixed_instant(day: u32) -> UtcInstant {
    UtcInstant::try_from(
        format!("2024-01-{day:02}T00:00:00Z")
            .parse::<Timestamp>()
            .expect("fixed test instant"),
    )
    .expect("test instant is within application bounds")
}

async fn set_tagline(
    env: &storage::test_support::TestEnv,
    publisher: &PublisherService,
    tagline: Option<&str>,
) {
    let tagline = tagline
        .map(str::parse)
        .transpose()
        .expect("valid test site tagline");
    confirmed_for(
        publisher
            .mutate_identity_with_feedback(
                env.site_config(),
                env.passkeys(),
                SiteIdentityMutation::SetTagline(tagline),
            )
            .await
            .expect("set site tagline"),
        "set site tagline",
    );
}

fn assert_description(row: &FeedCacheRow, expected: Option<&str>, markup_is_escaped: bool) {
    match row.representation().format() {
        common::feed::FeedFormat::Rss => {
            let body = row.representation().body();
            let description = expected.map(xml_text).unwrap_or_default();
            assert!(
                body.contains(&format!("<description>{description}</description>")),
                "RSS description: {body}"
            );
            if markup_is_escaped {
                assert!(
                    body.contains("&lt;local &amp; tagline&gt;"),
                    "RSS escapes markup: {body}"
                );
            }
        }
        common::feed::FeedFormat::Atom => {
            let body = row.representation().body();
            match expected {
                Some(expected) => assert!(
                    body.contains(&format!("<subtitle>{}</subtitle>", xml_text(expected))),
                    "Atom subtitle: {body}"
                ),
                None => assert!(!body.contains("<subtitle"), "Atom omits subtitle: {body}"),
            }
            if markup_is_escaped {
                assert!(
                    body.contains("&lt;local &amp; tagline&gt;"),
                    "Atom escapes markup: {body}"
                );
            }
        }
        common::feed::FeedFormat::Json => {
            let value: serde_json::Value =
                serde_json::from_str(row.representation().body()).expect("JSON Feed parses");
            assert_eq!(
                value.get("description").and_then(serde_json::Value::as_str),
                expected,
                "JSON Feed description"
            );
        }
    }
}

fn xml_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

async fn render_and_commit(
    posts: Arc<dyn storage::PostStorage>,
    publisher: &PublisherService,
    feed_path: host::feed::FeedPath,
    generated_at: UtcInstant,
) -> FeedCacheRow {
    let snapshot = publisher.snapshot().await.expect("publisher snapshot");
    let candidate = render(&snapshot, posts.as_ref(), feed_path)
        .await
        .expect("render feed");
    let candidate = FeedCacheRow::new(
        candidate.feed_path().clone(),
        candidate.representation().clone(),
        candidate.etag.clone(),
        candidate.representation_modified_at,
        generated_at,
        candidate.semantic_fingerprint().clone(),
    )
    .expect("rendered row has matching feed format");
    let guard = publisher
        .finalization_guard()
        .await
        .expect("publisher finalization guard");

    match guard
        .commit_cache(snapshot.generation, candidate)
        .await
        .expect("commit cache")
    {
        CacheCommitOutcome::Committed(row) => row,
        CacheCommitOutcome::StaleGeneration => panic!("unchanged generation should commit"),
    }
}

fn with_generated_at(candidate: &FeedCacheRow, generated_at: UtcInstant) -> FeedCacheRow {
    FeedCacheRow::new(
        candidate.feed_path().clone(),
        candidate.representation().clone(),
        candidate.etag.clone(),
        candidate.representation_modified_at,
        generated_at,
        candidate.semantic_fingerprint().clone(),
    )
    .expect("rendered row has matching feed format")
}

async fn commit_after_barrier(
    publisher: Arc<dyn PublisherStorage>,
    write_scope: WriteScope,
    generation: PublisherGeneration,
    candidate: FeedCacheRow,
    barrier: Arc<Barrier>,
) -> FeedCacheRow {
    // Both candidates are fully rendered before this rendezvous. In particular, no
    // SQLite write transaction exists while either task waits at the barrier.
    barrier.wait().await;
    let outcome = write_scope
        .run(move |transaction| {
            Box::pin(async move {
                publisher
                    .commit_cache(transaction, generation, candidate)
                    .await
            })
        })
        .await
        .expect("generation-fenced cache commit");
    match outcome {
        MutationOutcome::Confirmed(CacheCommitOutcome::Committed(row)) => row,
        MutationOutcome::Confirmed(CacheCommitOutcome::StaleGeneration) => {
            panic!("unchanged generation should commit")
        }
        MutationOutcome::CommitIndeterminate(_) => {
            panic!("test storage confirms cache commits")
        }
    }
}

async fn delete_post(
    posts: Arc<dyn storage::PostStorage>,
    write_scope: WriteScope,
    post_id: PostId,
    user_id: UserId,
    deleted_at: UtcInstant,
) {
    let outcome = write_scope
        .run(move |transaction| {
            Box::pin(async move {
                posts
                    .soft_delete_post(transaction, post_id, user_id, deleted_at)
                    .await
            })
        })
        .await
        .expect("soft-delete post");
    confirmed_for(outcome, "soft-delete post");
}

#[apply(backends)]
#[tokio::test]
async fn render_user_feed_returns_expected_rss_representation(#[case] backend: Backend) {
    let env = backend.setup().await;

    let user = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await;

    SeedRawPost::new(user.user_id)
        .seed(std::sync::Arc::clone(&env.posts()), env.write_scope())
        .await;
    SeedRawPost::new(user.user_id)
        .seed(std::sync::Arc::clone(&env.posts()), env.write_scope())
        .await;

    let row = render_feed(
        Arc::clone(&env.publisher()),
        Arc::clone(&env.posts()),
        fp(&format!("/~{}/feed.rss", user.username)),
    )
    .await;

    assert_eq!(
        row.representation().content_type(),
        "application/rss+xml; charset=utf-8",
        "RSS content type"
    );
}

#[apply(backends)]
#[tokio::test]
async fn regenerated_feed_uses_the_repaired_current_slug(#[case] backend: Backend) {
    let env = backend.setup().await;
    let user = SeedUser::new()
        .seed(Arc::clone(&env.users()), env.write_scope())
        .await;
    let post = SeedRawPost::new(user.user_id)
        .slug("pre-repair-feed-slug")
        .seed(Arc::clone(&env.posts()), env.write_scope())
        .await;
    let repaired_slug = parse_slug("repaired-feed-slug");
    storage::with_closeable_pool!(env.base.pool(), pool, {
        sqlx::query("UPDATE posts SET slug = $1 WHERE post_id = $2")
            .bind_storage(&repaired_slug)
            .bind_storage(post.post_id)
            .execute(pool)
            .await
            .unwrap();
    });

    let row = render_feed(
        env.publisher(),
        env.posts(),
        fp(&format!("/~{}/feed.rss", user.username)),
    )
    .await;
    let body = row.representation().body();
    assert!(body.contains("/repaired-feed-slug"), "feed body: {body}");
    assert!(!body.contains("/pre-repair-feed-slug"), "feed body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn existing_org_post_rebuild_refreshes_rss_atom_json_feed_and_validator(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let user = SeedUser::new()
        .seed(Arc::clone(&env.users()), env.write_scope())
        .await;
    let post = SeedRawPost::new(user.user_id)
        .format(PostFormat::Org)
        .title("A---B...")
        .body(parse_post_body("A---B..."))
        .published_at(fixed_instant(1))
        .seed(Arc::clone(&env.posts()), env.write_scope())
        .await;
    storage::with_closeable_pool!(env.base.pool(), pool, {
        sqlx::query(
            "UPDATE posts SET rendered_html = '<p>A---B...</p>', rendered_title = 'A---B...'
             WHERE post_id = $1",
        )
        .bind_storage(post.post_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO pending_code_migrations (operation) VALUES ('rebuild_rendered_posts')",
        )
        .execute(pool)
        .await
        .unwrap();
    });
    let paths = [fp("/feed.rss"), fp("/feed.atom"), fp("/feed.json")];
    let mut previous = Vec::new();
    for path in &paths {
        let row = render_feed(env.publisher(), env.posts(), path.clone()).await;
        assert!(row.representation().body().contains("A---B..."));
        previous.push(row);
    }
    let options = match backend {
        Backend::Sqlite => storage::test_support::sqlite_url(&env.base),
        Backend::Postgres => storage::test_support::recorded_postgres_url(&env.base)
            .parse()
            .expect("recorded PostgreSQL URL"),
    };
    storage::open_existing_database(&options, &storage::StorageRuntimeConfig::default())
        .await
        .expect("reopening drains the queued rebuild before returning storage");
    for (path, before) in paths.into_iter().zip(previous) {
        let after = render_feed(env.publisher(), env.posts(), path).await;
        assert!(after.representation().body().contains("A—B…"));
        assert!(!after.representation().body().contains("A---B..."));
        assert_ne!(
            before.semantic_fingerprint(),
            after.semantic_fingerprint(),
            "a changed body or title changes the feed validator's semantic identity"
        );
        assert_ne!(before.etag, after.etag);
    }
}

/// A projection refresh that changes how a public post renders enqueues the
/// regeneration of its feeds, and those jobs re-render each cached feed under a
/// new validator.
#[apply(backends)]
#[tokio::test]
async fn refreshed_highlighting_is_regenerated_into_feed_caches_with_new_validators(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let user = SeedUser::new().seed(env.users(), env.write_scope()).await;
    SeedRawPost::new(user.user_id)
        .body(parse_post_body("```elisp\n(message \"refreshed\")\n```"))
        .seed(env.posts(), env.write_scope())
        .await;
    env.execute_raw_sql("UPDATE posts SET rendered_html = '<p>old presentation</p>'")
        .await;
    let publisher = PublisherService::new(
        env.base.path().to_path_buf(),
        env.publisher(),
        env.write_scope(),
    );
    let handler = RegenerationHandler::new(
        env.posts(),
        Arc::new(publisher),
        env.jobs(),
        env.write_scope(),
        UtcInstant::now,
    );
    let regenerate = async |job: &FeedRegeneration| {
        handler
            .perform(job, JobAttempts::saturating(1))
            .await
            .expect("regenerated");
    };
    let paths = ["atom", "rss", "json"].map(|extension| {
        let path = fp(&format!("/~{}/feed.{extension}", user.username));
        FeedRegeneration { path }
    });
    let mut before = Vec::new();
    for job in &paths {
        regenerate(job).await;
        let cached = env
            .feed_cache()
            .get(&job.path)
            .await
            .expect("feed cache lookup");
        let cached = cached.expect("stale feed cached");
        assert!(cached.representation().body().contains("old presentation"));
        before.push(cached);
    }
    take_feed_regenerations(&env).await;

    env.refresh_current_post_projections()
        .await
        .expect("atomic presentation refresh");
    let refreshed = enqueued::<FeedRegeneration>(&env).await;
    for job in &refreshed {
        regenerate(job).await;
    }

    let refreshed: Vec<&FeedPath> = refreshed.iter().map(|job| &job.path).collect();
    for (job, previous) in paths.iter().zip(before) {
        let path = &job.path;
        assert!(
            refreshed.contains(&path),
            "{path} is enqueued: {refreshed:?}"
        );
        let current = env.feed_cache().get(path).await.expect("feed cache lookup");
        let current = current.expect("regenerated feed cached");
        let body = current.representation().body();
        assert!(body.contains("j-syn-"), "{path}: {body}");
        assert!(!body.contains("old presentation"), "{path}: {body}");
        assert_ne!(
            current.etag, previous.etag,
            "{path}: a changed representation changes its validator"
        );
    }
}

#[apply(backends)]
#[tokio::test]
async fn code_quality_rebuild_changes_public_feed_bytes_and_validators_without_duplicate_events(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let user = SeedUser::new()
        .seed(Arc::clone(&env.users()), env.write_scope())
        .await;
    let post = SeedRawPost::new(user.user_id)
        .format(PostFormat::Org)
        .body(parse_post_body(
            "#+begin_src elisp\n(message \"hello\")\n#+end_src",
        ))
        .published_at(fixed_instant(1))
        .seed(Arc::clone(&env.posts()), env.write_scope())
        .await;
    storage::with_closeable_pool!(env.base.pool(), pool, {
        sqlx::query(
            "UPDATE posts
             SET rendered_html = '<pre><code class=\"language-elisp\">(message &quot;hello&quot;)</code></pre>'
             WHERE post_id = $1",
        )
        .bind_storage(post.post_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO pending_code_migrations (operation) VALUES ('rebuild_rendered_posts')",
        )
        .execute(pool)
        .await
        .unwrap();
    });
    let paths = [fp("/feed.rss"), fp("/feed.atom"), fp("/feed.json")];
    let mut previous = Vec::new();
    for path in &paths {
        let row = render_feed(env.publisher(), env.posts(), path.clone()).await;
        assert!(!row.representation().body().contains("j-syn-function-call"));
        previous.push(row);
    }
    let options = match backend {
        Backend::Sqlite => storage::test_support::sqlite_url(&env.base),
        Backend::Postgres => storage::test_support::recorded_postgres_url(&env.base)
            .parse()
            .expect("recorded PostgreSQL URL"),
    };
    let factory =
        storage::open_existing_database(&options, &storage::StorageRuntimeConfig::default())
            .await
            .expect("offline code quality rebuild drains before serving");
    factory.refresh_current_post_projections().await.unwrap();
    for (path, before) in paths.into_iter().zip(previous) {
        let after = render_feed(env.publisher(), env.posts(), path).await;
        assert!(
            after
                .representation()
                .body()
                .contains("j-syn-function-call")
        );
        assert_ne!(
            before.representation().body(),
            after.representation().body()
        );
        assert_ne!(before.semantic_fingerprint(), after.semantic_fingerprint());
        assert_ne!(before.etag, after.etag);
    }
    assert_eq!(
        env.base
            .pool()
            .scalar_i64("SELECT COUNT(*) FROM job_queue WHERE kind = 'feed.regenerate'")
            .await
            .unwrap(),
        6,
        "the offline rebuild and the bounded pass each leave one pending regeneration per feed"
    );
}

#[apply(backends_matrix)]
#[case::markdown_youtube(
    PostFormat::Markdown,
    "{{< youtube dQw4w9WgXcQ >}}",
    "youtube-nocookie.com/embed/dQw4w9WgXcQ",
    "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
)]
#[case::org_vimeo(
    PostFormat::Org,
    "{{< vimeo 123456789 >}}",
    "player.vimeo.com/video/123456789",
    "https://vimeo.com/123456789"
)]
#[tokio::test]
async fn syndication_feed_renders_canonical_shortcode_html(
    backend: Backend,
    #[case] format: PostFormat,
    #[case] source: &str,
    #[case] player_url: &str,
    #[case] fallback_url: &str,
) {
    let env = backend.setup().await;
    let user = SeedUser::new()
        .seed(Arc::clone(&env.users()), env.write_scope())
        .await;
    SeedRawPost::new(user.user_id)
        .body(parse_post_body(source))
        .format(format)
        .seed(Arc::clone(&env.posts()), env.write_scope())
        .await;

    let row = render_feed(
        Arc::clone(&env.publisher()),
        Arc::clone(&env.posts()),
        fp(&format!("/~{}/feed.rss", user.username)),
    )
    .await;
    let feed = row.representation().body();
    assert!(
        feed.contains(player_url),
        "Syndication Feed renders the canonical provider player: {feed}"
    );
    assert!(
        feed.contains(fallback_url),
        "Syndication Feed renders the canonical provider fallback link: {feed}"
    );
    assert!(
        !feed.contains(source),
        "Syndication Feed serializes expanded HTML rather than native source: {feed}"
    );
}

#[apply(backends)]
#[tokio::test]
async fn render_empty_user_feed_returns_representation(#[case] backend: Backend) {
    let env = backend.setup().await;

    // Create a user but no posts
    let user = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await;

    let row = render_feed(
        Arc::clone(&env.publisher()),
        Arc::clone(&env.posts()),
        fp(&format!("/~{}/feed.rss", user.username)),
    )
    .await;

    assert_eq!(
        row.representation().content_type(),
        "application/rss+xml; charset=utf-8",
        "empty feed has correct content type"
    );
    assert!(
        !row.representation().body().is_empty(),
        "empty feed still has valid body"
    );
}

#[apply(backends)]
#[tokio::test]
async fn render_tag_surfaces_returns_representations(#[case] backend: Backend) {
    let env = backend.setup().await;

    // Create a user (posts are not required: the tag-window queries and the
    // SiteTag/UserTag canonical_url arms execute regardless of matches).
    let user = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await;

    // Site-tag surface exercises the SiteTag canonical_url arm and the
    // window_site_tag storage query.
    let site_tag = render_feed(
        Arc::clone(&env.publisher()),
        Arc::clone(&env.posts()),
        fp("/tags/rust/feed.rss"),
    )
    .await;
    assert_eq!(
        site_tag.representation().content_type(),
        "application/rss+xml; charset=utf-8",
        "site-tag RSS content type"
    );

    // User-tag surface exercises the UserTag canonical_url arm and the
    // window_user_tag storage query.
    let user_tag = render_feed(
        Arc::clone(&env.publisher()),
        Arc::clone(&env.posts()),
        fp(&format!("/~{}/tags/rust/feed.rss", user.username)),
    )
    .await;
    assert_eq!(
        user_tag.representation().content_type(),
        "application/rss+xml; charset=utf-8",
        "user-tag RSS content type"
    );
}

#[apply(backends)]
#[tokio::test]
async fn render_each_format(#[case] backend: Backend) {
    let env = backend.setup().await;

    // Create a user with one post
    let user = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await;

    SeedRawPost::new(user.user_id)
        .seed(std::sync::Arc::clone(&env.posts()), env.write_scope())
        .await;

    // Test each format
    let formats = [
        (
            format!("/~{}/feed.rss", user.username),
            "application/rss+xml; charset=utf-8",
        ),
        (
            format!("/~{}/feed.atom", user.username),
            "application/atom+xml; charset=utf-8",
        ),
        (
            format!("/~{}/feed.json", user.username),
            "application/feed+json",
        ),
    ];

    for (feed_url, expected_content_type) in &formats {
        let row = render_feed(
            Arc::clone(&env.publisher()),
            Arc::clone(&env.posts()),
            fp(feed_url),
        )
        .await;
        assert_eq!(
            row.representation().content_type(),
            *expected_content_type,
            "content_type for {feed_url}"
        );
        assert!(
            !row.representation().body().is_empty(),
            "body not empty for {feed_url}"
        );
    }
}

#[apply(backends)]
#[tokio::test]
async fn feed_descriptions_follow_site_tagline_surfaces_and_serializers(#[case] backend: Backend) {
    let env = backend.setup().await;
    let publisher = PublisherService::new(
        env.base.path().to_path_buf(),
        Arc::clone(&env.publisher()),
        env.write_scope(),
    );
    let user = SeedUser::new()
        .seed(Arc::clone(&env.users()), env.write_scope())
        .await;

    // The configured/absent cases audit scope across every surface. Other valid
    // parser representatives below exercise each wire serializer once instead of
    // multiplying the same scope assertion across the input matrix.
    for (tagline, markup_is_escaped) in [
        (None, false),
        (Some("Configured Local description"), false),
        (Some("<local & tagline>"), true),
    ] {
        set_tagline(&env, &publisher, tagline).await;
        for (path, describes_site) in [
            ("/feed", true),
            ("/tags/rust/feed", true),
            ("/~user/feed", false),
            ("/~user/tags/rust/feed", false),
        ] {
            for extension in ["rss", "atom", "json"] {
                let path = path.replace("user", user.username.as_ref());
                let row = render_feed(
                    Arc::clone(&env.publisher()),
                    Arc::clone(&env.posts()),
                    fp(&format!("{path}.{extension}")),
                )
                .await;
                assert_description(
                    &row,
                    describes_site.then_some(tagline).flatten(),
                    markup_is_escaped && describes_site,
                );
            }
        }
    }

    // These valid representatives close the feed/protocol matrix without repeating
    // User/UserTag omission already asserted above.
    for tagline in [
        "x".repeat(280),
        "Interior  whitespace".to_owned(),
        "Привет 🌍".to_owned(),
    ] {
        set_tagline(&env, &publisher, Some(&tagline)).await;
        for extension in ["rss", "atom", "json"] {
            let row = render_feed(
                Arc::clone(&env.publisher()),
                Arc::clone(&env.posts()),
                fp(&format!("/feed.{extension}")),
            )
            .await;
            assert_description(&row, Some(&tagline), false);
        }
    }
}

/// A raw legacy row bypasses typed writes. Both the publisher snapshot and feed
/// regeneration must treat the malformed Site Tagline as absent, not only storage's
/// direct identity read.
#[apply(backends)]
#[tokio::test]
async fn malformed_persisted_tagline_is_absent_during_feed_regeneration(#[case] backend: Backend) {
    let env = backend.setup().await;
    env.inject_invalid_site_config(host::config_key::SiteConfigKey::SiteTagline, "bad\nrow")
        .await
        .expect("inject malformed legacy tagline");

    for extension in ["rss", "atom", "json"] {
        let row = render_feed(
            Arc::clone(&env.publisher()),
            Arc::clone(&env.posts()),
            fp(&format!("/feed.{extension}")),
        )
        .await;
        assert_description(&row, None, false);
    }
}

#[apply(backends)]
#[tokio::test]
async fn identity_invalidation_regenerates_site_feed_with_new_etag(#[case] backend: Backend) {
    let env = backend.setup().await;
    let publisher = PublisherService::new(
        env.base.path().to_path_buf(),
        Arc::clone(&env.publisher()),
        env.write_scope(),
    );
    let feed_path = fp("/feed.rss");

    let before = render_and_commit(
        Arc::clone(&env.posts()),
        &publisher,
        feed_path.clone(),
        fixed_instant(1),
    )
    .await;
    set_tagline(&env, &publisher, Some("Changed Local description")).await;
    assert!(
        env.feed_cache()
            .get(&feed_path)
            .await
            .expect("read invalidated cache")
            .is_none(),
        "identity mutation invalidates cached feeds"
    );

    let after = render_and_commit(
        Arc::clone(&env.posts()),
        &publisher,
        feed_path,
        fixed_instant(2),
    )
    .await;
    assert_ne!(
        before.semantic_fingerprint(),
        after.semantic_fingerprint(),
        "site tagline changes feed semantic identity"
    );
    assert_ne!(before.etag, after.etag, "site tagline changes feed ETag");
    assert_description(&after, Some("Changed Local description"), false);
}

/// Published feeds are public-only: [`render`] resolves posts as an
/// anonymous viewer, so a mix of Public / Subscribers / Private posts emits ONLY
/// the Public one. This locks the `ViewerIdentity::Anonymous` intent in
/// [`render`] — if a non-anonymous viewer ever leaked in, the
/// Subscribers/Private titles would appear and this test would fail.
#[apply(backends)]
#[tokio::test]
async fn feed_contains_only_public_posts(#[case] backend: Backend) {
    let env = backend.setup().await;

    let user = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await;

    let public = SeedRawPost::new(user.user_id)
        .audiences(vec![AudienceTarget::Public])
        .seed(std::sync::Arc::clone(&env.posts()), env.write_scope())
        .await;
    let subscribers = SeedRawPost::new(user.user_id)
        .audiences(vec![AudienceTarget::Subscribers])
        .seed(std::sync::Arc::clone(&env.posts()), env.write_scope())
        .await;
    // Private = no audience rows.
    let private = SeedRawPost::new(user.user_id)
        .audiences(vec![])
        .seed(std::sync::Arc::clone(&env.posts()), env.write_scope())
        .await;

    let row = render_feed(
        Arc::clone(&env.publisher()),
        Arc::clone(&env.posts()),
        fp(&format!("/~{}/feed.rss", user.username)),
    )
    .await;

    let body = row.representation().body();
    assert!(
        body.contains(public.title.as_ref()),
        "Public post must appear in the feed: {body}",
    );
    assert!(
        !body.contains(subscribers.title.as_ref()),
        "Subscribers post must NOT appear in the public feed: {body}",
    );
    assert!(
        !body.contains(private.title.as_ref()),
        "Private post must NOT appear in the public feed: {body}",
    );
}

/// Effective summaries are metadata only: Atom and JSON Feed expose the authored
/// summary or rendered-body fallback, while RSS remains a complete-body surface.
#[apply(backends)]
#[tokio::test]
async fn regenerated_feeds_project_effective_summaries_without_changing_complete_bodies(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let authored_summary: PostSummary = "Authored  summary wins!".parse().expect("valid summary");
    let authored_body: PostBody = "Authored rendered body remains complete."
        .parse()
        .expect("valid body");
    let derived_body: PostBody = "Derived fallback. The rendered body remains complete."
        .parse()
        .expect("valid body");

    for (summary, body, expected_summary) in [
        (
            Some(authored_summary.clone()),
            authored_body.clone(),
            authored_summary.to_string(),
        ),
        (None, derived_body.clone(), "Derived fallback.".to_owned()),
    ] {
        let user = SeedUser::new()
            .seed(Arc::clone(&env.users()), env.write_scope())
            .await;
        let mut post = SeedRawPost::new(user.user_id).body(body);
        if let Some(summary) = summary {
            post = post.summary(summary);
        }
        let post = post.seed(Arc::clone(&env.posts()), env.write_scope()).await;

        for extension in ["rss", "atom", "json"] {
            let row = render_feed(
                Arc::clone(&env.publisher()),
                Arc::clone(&env.posts()),
                fp(&format!("/~{}/feed.{extension}", user.username)),
            )
            .await;
            let body = row.representation().body();
            let complete_body = post.rendered_html.as_ref();

            match extension {
                "atom" => {
                    assert!(
                        body.contains(&format!("<summary>{expected_summary}</summary>")),
                        "Atom projects the effective summary: {body}"
                    );
                    assert!(
                        body.contains(&xml_text(complete_body)),
                        "Atom retains the complete rendered body: {body}"
                    );
                }
                "json" => {
                    let value: serde_json::Value =
                        serde_json::from_str(body).expect("JSON Feed parses");
                    assert_eq!(value["items"][0]["summary"], expected_summary);
                    assert_eq!(value["items"][0]["content_html"], complete_body);
                }
                "rss" => {
                    assert!(
                        body.contains(complete_body),
                        "RSS description remains the complete rendered body: {body}"
                    );
                    assert!(
                        !body.contains("Authored  summary wins!"),
                        "RSS does not gain summary metadata: {body}"
                    );
                }
                _ => unreachable!("fixed feed extension"),
            }
        }
    }
}

/// Public Syndication Feeds use the same sanitized Org projection as Post views,
/// including code blocks whose source looks like markup.
#[apply(backends)]
#[tokio::test]
async fn regenerated_feeds_preserve_org_source_block_html(#[case] backend: Backend) {
    let env = backend.setup().await;
    let user = SeedUser::new()
        .seed(Arc::clone(&env.users()), env.write_scope())
        .await;
    let post = SeedRawPost::new(user.user_id)
        .format(PostFormat::Org)
        .body(parse_post_body(
            "#+begin_src rust\n    println!(\"<script>alert(1)</script>\");\n#+end_src",
        ))
        .seed(Arc::clone(&env.posts()), env.write_scope())
        .await;
    let html = post.rendered_html.as_ref();
    assert!(
        html.contains("<pre><code"),
        "published source block: {html}"
    );
    assert!(html.contains("&lt;script&gt;"), "escaped source: {html}");

    for extension in ["atom", "rss", "json"] {
        let row = render_feed(
            Arc::clone(&env.publisher()),
            Arc::clone(&env.posts()),
            fp(&format!("/~{}/feed.{extension}", user.username)),
        )
        .await;
        let body = row.representation().body();
        match extension {
            "atom" => assert!(
                body.contains(&xml_text(html).replace('"', "&quot;")),
                "Atom: {body}"
            ),
            "rss" => assert!(body.contains(html), "RSS: {body}"),
            "json" => {
                let feed: serde_json::Value = serde_json::from_str(body).expect("JSON Feed");
                assert_eq!(feed["items"][0]["content_html"], html);
            }
            _ => unreachable!("fixed Syndication Feed extension"),
        }
    }
}

/// Feed regeneration resolves the current User-wide rights state without changing
/// authored title, summary, or rendered body projections.
#[apply(backends)]
#[tokio::test]
async fn regenerated_feeds_use_current_rights_and_preserve_content_projection(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let user = SeedUser::new()
        .seed(Arc::clone(&env.users()), env.write_scope())
        .await;
    let post = SeedRawPost::new(user.user_id)
        .title("Rights title")
        .summary("Rights summary".parse().expect("valid summary"))
        .body(parse_post_body("Rights body remains unchanged."))
        .published_at(fixed_instant(1))
        .seed(Arc::clone(&env.posts()), env.write_scope())
        .await;

    let paths = ["rss", "atom", "json"];
    let mut before = Vec::new();
    for extension in paths {
        before.push(
            render_feed(
                Arc::clone(&env.publisher()),
                Arc::clone(&env.posts()),
                fp(&format!("/~{}/feed.{extension}", user.username)),
            )
            .await
            .representation()
            .body()
            .to_owned(),
        );
    }

    for (extension, body) in paths.iter().zip(&before) {
        if *extension == "json" {
            let feed: serde_json::Value = serde_json::from_str(body).expect("baseline JSON");
            assert_eq!(
                feed["items"][0]["_jaunder"]["copyright"],
                format!("© 2024 {}", user.username),
                "JSON falls back to Username"
            );
        } else {
            assert!(
                body.contains(&format!("© 2024 {} · All Rights Reserved", user.username)),
                "{extension} falls back to Username: {body}"
            );
        }
    }

    let display_name: DisplayName = "Current Author".parse().expect("valid display name");
    let users = Arc::clone(&env.users());
    let outcome = env
        .write_scope()
        .run(move |transaction| {
            Box::pin(async move {
                users
                    .update_profile(
                        transaction,
                        user.user_id,
                        &ProfileUpdate {
                            display_name: Some(&display_name),
                            bio: None,
                        },
                    )
                    .await
            })
        })
        .await
        .expect("update display name");
    confirmed_for(outcome, "update display name");

    let config = Arc::clone(&env.user_config());
    let outcome = env
        .write_scope()
        .run(move |transaction| {
            Box::pin(async move {
                config
                    .set(
                        transaction,
                        user.user_id,
                        host::config_key::UserConfigKey::ContentLicense,
                        ContentLicense::CcBySa4_0.as_ref(),
                    )
                    .await
            })
        })
        .await
        .expect("update content license");
    confirmed_for(outcome, "update content license");

    for (extension, before) in paths.iter().zip(before) {
        let after = render_feed(
            Arc::clone(&env.publisher()),
            Arc::clone(&env.posts()),
            fp(&format!("/~{}/feed.{extension}", user.username)),
        )
        .await;
        let body = after.representation().body();
        if *extension != "json" {
            assert!(
                body.contains("© 2024 Current Author · CC BY-SA 4.0"),
                "{extension} resolves current declaration: {body}"
            );
        }
        match *extension {
            "rss" => {
                assert!(
                    before.contains(post.title.as_ref()),
                    "baseline RSS retains title: {before}"
                );
                assert!(
                    body.contains(post.title.as_ref()),
                    "updated RSS retains title: {body}"
                );
                assert!(
                    before.contains(post.rendered_html.as_ref()),
                    "baseline RSS retains body: {before}"
                );
                assert!(
                    body.contains(post.rendered_html.as_ref()),
                    "updated RSS retains body: {body}"
                );
                assert!(
                    !body.contains("Rights summary"),
                    "RSS remains a complete-body surface rather than gaining summary metadata: {body}"
                );
            }
            "atom" => {
                assert!(
                    body.contains(&xml_text(post.rendered_title.as_ref())),
                    "Atom retains title: {body}"
                );
                assert!(
                    body.contains("<summary>Rights summary</summary>"),
                    "Atom retains summary: {body}"
                );
                assert!(
                    body.contains(&xml_text(post.rendered_html.as_ref())),
                    "Atom retains body: {body}"
                );
            }
            "json" => {
                let before: serde_json::Value =
                    serde_json::from_str(&before).expect("baseline JSON");
                let after: serde_json::Value = serde_json::from_str(body).expect("updated JSON");
                assert_eq!(
                    after["items"][0]["_jaunder"]["copyright"],
                    format!("© 2024 Current Author")
                );
                assert_eq!(after["items"][0]["_jaunder"]["rights"], "CC BY-SA 4.0");
                assert_eq!(
                    after["items"][0]["_jaunder"]["license"]["spdx_id"],
                    "CC-BY-SA-4.0"
                );
                for key in ["title", "summary", "content_html"] {
                    assert_eq!(
                        after["items"][0][key], before["items"][0][key],
                        "JSON {key}"
                    );
                }
            }
            _ => unreachable!("fixed extensions"),
        }
    }
}

/// #772: the feed reads tags off the records `list_published_in_window` already
/// returned instead of issuing one per-post tag query. This pins the observable
/// contract that must survive that switch — tags still reach the body, slug-ordered
/// even when written in the opposite order.
///
/// JSON is deliberate. RSS renders no tags at all (`common/src/feed/rss.rs` never
/// reads `item.tags`), and Atom's `<category term=…>` would force a substring-index
/// comparison; JSON Feed's `tags` is an array that takes an exact vector assertion.
#[apply(backends)]
#[tokio::test]
async fn regenerated_json_feed_carries_slug_ordered_tags(#[case] backend: Backend) {
    let env = backend.setup().await;

    let user = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await;
    // Applied in reverse-slug order: an unordered read would surface "web" first.
    SeedRawPost::new(user.user_id)
        .tags(["web", "Rust"])
        .seed(std::sync::Arc::clone(&env.posts()), env.write_scope())
        .await;

    let row = render_feed(
        Arc::clone(&env.publisher()),
        Arc::clone(&env.posts()),
        fp(&format!("/~{}/feed.json", user.username)),
    )
    .await;

    let body = row.representation().body();
    let v: serde_json::Value = serde_json::from_str(body).expect("feed body is JSON");
    assert_eq!(
        v["items"].as_array().map(Vec::len),
        Some(1),
        "one published post in the feed: {body}",
    );
    // Ordered by slug (rust < web); the *display* casing the author supplied is
    // what the feed emits.
    assert_eq!(
        v["items"][0]["tags"],
        serde_json::json!(["Rust", "web"]),
        "tags slug-ordered in the JSON feed body: {body}",
    );
}

#[apply(backends)]
#[tokio::test]
async fn regeneration_preserves_identity_only_for_byte_identical_cached_representations(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let base = &env.base;
    let publisher = PublisherService::new(
        base.path().to_path_buf(),
        Arc::clone(&env.publisher()),
        env.write_scope(),
    );
    let user = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await;
    let feed_path = fp(&format!("/~{}/feed.rss", user.username));

    let empty = render_and_commit(
        Arc::clone(&env.posts()),
        &publisher,
        feed_path.clone(),
        fixed_instant(1),
    )
    .await;
    let empty_no_op = render_and_commit(
        Arc::clone(&env.posts()),
        &publisher,
        feed_path.clone(),
        fixed_instant(2),
    )
    .await;
    assert_eq!(
        empty_no_op.representation().body(),
        empty.representation().body(),
        "empty-feed regeneration preserves the stored body",
    );
    assert_eq!(empty_no_op.etag, empty.etag, "empty-feed ETag is stable");
    assert_eq!(
        empty_no_op.representation_modified_at, empty.representation_modified_at,
        "empty-feed representation time is stable",
    );
    assert_eq!(
        empty_no_op.generated_at,
        fixed_instant(2),
        "no-op regeneration advances generated_at through the fenced commit",
    );

    let hub: HubUrl = "https://hub.example.test/".parse().expect("valid hub URL");
    confirmed_for(
        publisher
            .mutate_hub_with_feedback(Some(&hub))
            .await
            .expect("set WebSub hub"),
        "set WebSub hub",
    );
    let metadata_changed = render_and_commit(
        Arc::clone(&env.posts()),
        &publisher,
        feed_path.clone(),
        fixed_instant(3),
    )
    .await;
    assert_ne!(
        metadata_changed.representation().body(),
        empty.representation().body(),
        "metadata-only hub change replaces the serialized representation",
    );
    assert_ne!(
        metadata_changed.etag, empty.etag,
        "metadata-only hub change replaces representation identity",
    );

    let first = SeedRawPost::new(user.user_id)
        .seed(std::sync::Arc::clone(&env.posts()), env.write_scope())
        .await;
    let from_empty = render_and_commit(
        Arc::clone(&env.posts()),
        &publisher,
        feed_path.clone(),
        fixed_instant(4),
    )
    .await;
    assert_ne!(
        from_empty.representation().body(),
        metadata_changed.representation().body(),
        "adding the first item transitions from an empty feed",
    );
    assert_ne!(
        from_empty.etag, metadata_changed.etag,
        "transition from empty changes representation identity",
    );

    let second = SeedRawPost::new(user.user_id)
        .seed(std::sync::Arc::clone(&env.posts()), env.write_scope())
        .await;

    let two_items = render_and_commit(
        Arc::clone(&env.posts()),
        &publisher,
        feed_path.clone(),
        fixed_instant(5),
    )
    .await;
    delete_post(
        Arc::clone(&env.posts()),
        env.write_scope(),
        second.post_id,
        user.user_id,
        fixed_instant(6),
    )
    .await;
    let one_item = render_and_commit(
        Arc::clone(&env.posts()),
        &publisher,
        feed_path.clone(),
        fixed_instant(7),
    )
    .await;
    assert_ne!(
        one_item.representation().body(),
        two_items.representation().body(),
        "removing one item replaces the cached representation",
    );
    assert_ne!(
        one_item.etag, two_items.etag,
        "removing one item changes representation identity",
    );
    assert!(
        one_item
            .representation()
            .body()
            .contains(first.title.as_ref()),
        "the remaining item survives a removal",
    );
    assert!(
        !one_item
            .representation()
            .body()
            .contains(second.title.as_ref()),
        "the removed item leaves the representation",
    );

    delete_post(
        Arc::clone(&env.posts()),
        env.write_scope(),
        first.post_id,
        user.user_id,
        fixed_instant(8),
    )
    .await;
    let to_empty = render_and_commit(
        Arc::clone(&env.posts()),
        &publisher,
        feed_path,
        fixed_instant(9),
    )
    .await;
    assert_ne!(
        to_empty.representation().body(),
        one_item.representation().body(),
        "removing the final item transitions to an empty feed",
    );
    assert_ne!(
        to_empty.etag, one_item.etag,
        "transition to empty changes representation identity",
    );
    assert!(
        !to_empty
            .representation()
            .body()
            .contains(first.title.as_ref()),
        "empty feed has no residual item",
    );
}
/// Two cache-miss renders can reach the generation fence together. The first
/// statement inserts; the other takes the matching-fingerprint conflict path.
#[apply(backends)]
#[tokio::test]
async fn concurrent_cold_cache_regeneration_returns_the_effective_stored_row(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let user = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await;
    let feed_path = fp(&format!("/~{}/feed.rss", user.username));
    assert!(
        env.feed_cache()
            .get(&feed_path)
            .await
            .expect("read empty cache")
            .is_none(),
        "the race begins with no cache row",
    );

    let snapshot = env
        .publisher()
        .snapshot()
        .await
        .expect("publisher snapshot");
    let posts = Arc::clone(&env.posts());
    let (first_candidate, second_candidate) = tokio::join!(
        render(&snapshot, posts.as_ref(), feed_path.clone()),
        render(&snapshot, posts.as_ref(), feed_path.clone()),
    );
    let first_candidate = with_generated_at(
        &first_candidate.expect("first rendered candidate"),
        fixed_instant(1),
    );
    let second_candidate = with_generated_at(
        &second_candidate.expect("second rendered candidate"),
        fixed_instant(2),
    );
    assert_eq!(
        first_candidate.semantic_fingerprint(),
        second_candidate.semantic_fingerprint(),
        "independent renders have the same cache identity",
    );

    let barrier = Arc::new(Barrier::new(2));
    let (first_effective, second_effective) = tokio::join!(
        commit_after_barrier(
            Arc::clone(&env.publisher()),
            env.write_scope(),
            snapshot.generation,
            first_candidate,
            Arc::clone(&barrier),
        ),
        commit_after_barrier(
            Arc::clone(&env.publisher()),
            env.write_scope(),
            snapshot.generation,
            second_candidate,
            barrier,
        ),
    );
    let persisted = env
        .feed_cache()
        .get(&feed_path)
        .await
        .expect("read committed cache")
        .expect("cold-cache race inserts a row");

    for effective in [&first_effective, &second_effective] {
        assert_eq!(
            effective.representation().body(),
            persisted.representation().body(),
            "each committer receives the stored body",
        );
        assert_eq!(
            effective.etag, persisted.etag,
            "each committer receives the stored ETag",
        );
        assert_eq!(
            effective.representation_modified_at, persisted.representation_modified_at,
            "each committer receives the stored representation modification time",
        );
        assert!(
            effective.generated_at <= persisted.generated_at,
            "generated_at never regresses after the concurrent commit",
        );
    }
    assert_eq!(
        persisted.generated_at,
        fixed_instant(2),
        "the matching-fingerprint conflict preserves monotonically newer generation time",
    );
}
