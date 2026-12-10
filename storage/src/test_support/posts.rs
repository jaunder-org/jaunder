//! Post fixture builders and batch seed helpers. It owns direct storage-layer inputs
//! and production-rendered seed records; service-path fixtures live in [`super::post_service`].

use super::{confirmed_for, fixture_media_content_locks};
use crate::posts::{
    errors::CreatePostError,
    models::{
        CreatePostInput, PostBookkeepingExpectation, PostFormat, PostRecord, PublishUpdate,
        UpdatePostInput,
    },
};
use crate::{FeedEventStorage, PostStorage, WriteScope};

use common::ids::{PostId, UserId};
use common::post_body::PostBody;
use common::post_summary::PostSummary;
use common::post_title::PostTitle;
use common::render::RenderedHtml;
use common::slug::Slug;
use common::tag::TagLabel;
use common::test_support::{parse_post_body, parse_post_title, parse_slug, parse_tag_label};
use common::time::UtcInstant;
use common::visibility::AudienceTarget;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

/// `published == true` sets `published_at = now` so list/timeline endpoints
/// return them; `false` leaves them as drafts. Returns ids in creation order.
///
/// # Panics
///
/// If a slug fails to parse or a post fails to persist.
pub async fn seed_posts(
    posts: Arc<dyn PostStorage>,
    write_scope: WriteScope,
    user_id: UserId,
    count: usize,
    published: bool,
) -> Vec<PostId> {
    let inputs: Vec<_> = (0..count)
        .map(|i| {
            crate::seed_post_input(
                user_id,
                parse_slug(&format!("seed-{i}")),
                parse_post_body(&format!("# Post {i}\n\nbody")),
                published,
            )
        })
        .collect();
    let outcome = write_scope
        .run(move |transaction| {
            Box::pin(async move { posts.create_posts(transaction, &inputs).await })
        })
        .await
        .expect("seed posts should be created");
    confirmed_for(outcome, "seed posts")
}

/// Creates supplied storage-layer inputs through one state-owned write capability.
///
/// # Panics
///
/// Fixture writes require a confirmed commit.
pub async fn create_posts_confirmed(
    posts: Arc<dyn PostStorage>,
    write_scope: WriteScope,
    inputs: Vec<CreatePostInput>,
) -> Vec<PostId> {
    let outcome = write_scope
        .run(move |transaction| {
            Box::pin(async move { posts.create_posts(transaction, &inputs).await })
        })
        .await
        .expect("create post fixture should succeed");
    confirmed_for(outcome, "create post fixture")
}

/// A single seeded post, built the real [`perform_post_creation`](crate::perform_post_creation)
/// way — the same service-layer path production uses (renders the body, generates a
/// unique slug via collision-retry, re-reads the row). Aggressively defaulted: a
/// **published, public, Markdown** post with a fixed non-empty body, so the
/// overwhelming majority of call sites pass their exact post, feed-event, and
/// write-scope dependencies to a bare `SeedPost::new(user_id).seed(...)`; a
/// setter appears only where a test asserts on (or requires) that field — the
/// [`SeedUser`](super::SeedUser) discipline.
///
/// Distinct from [`seed_posts`] (batch, generic `seed-{i}` posts) and from the
/// `create_post`-layer literals the storage-contract tests hand-roll (#656): those seed
/// *below* `perform_post_creation` and control `rendered_html`/slug explicitly, which
/// this builder deliberately does not.
///
/// Repeated bare seeds get **distinct** slugs: a title-less post derives its slug from
/// the fixed body, and `perform_post_creation`'s collision-suffix retry disambiguates
/// (`seeded-post-body`, `seeded-post-body-2`, …).
pub struct SeedPost {
    user_id: UserId,
    title: Option<PostTitle>,
    body: PostBody,
    audiences: Vec<AudienceTarget>,
}

impl SeedPost {
    /// A published, public, Markdown post owned by `user_id`, with a fixed non-empty
    /// body and no explicit title. Deviate from a default only where a test requires
    /// it. Only the three fields real call sites vary — title, body, audiences — are
    /// settable; the rest (Markdown, published-now, no slug/summary/idempotency) are
    /// fixed defaults, mirroring how `SeedUser` exposes only the setters its callers use.
    #[must_use]
    pub fn new(user_id: UserId) -> Self {
        Self {
            user_id,
            title: None,
            body: parse_post_body("Seeded post body"),
            audiences: vec![AudienceTarget::Public],
        }
    }

    /// Set an explicit title — for the permalink/listing tests that assert on it.
    #[must_use]
    pub fn title(mut self, title: PostTitle) -> Self {
        self.title = Some(title);
        self
    }

    /// Override the default body.
    #[must_use]
    pub fn body(mut self, body: PostBody) -> Self {
        self.body = body;
        self
    }

    /// Replace the default `[Public]` audience targeting.
    #[must_use]
    pub fn audiences(mut self, audiences: Vec<AudienceTarget>) -> Self {
        self.audiences = audiences;
        self
    }

    /// Persist via [`perform_post_creation`](crate::perform_post_creation)
    /// (`max_attempts = 100`) and return the re-read [`PostRecord`] (carries `post_id`
    /// and `slug`).
    ///
    /// # Panics
    ///
    /// If the post cannot be created — happy-path setup only, like [`SeedUser::seed`](super::SeedUser::seed).
    pub async fn seed(
        self,
        posts: Arc<dyn PostStorage>,
        feed_events: Arc<dyn FeedEventStorage>,
        write_scope: WriteScope,
    ) -> PostRecord {
        let outcome = crate::perform_post_creation(
            &write_scope,
            &fixture_media_content_locks(),
            posts,
            feed_events,
            crate::PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id: self.user_id,
                body: self.body,
                title: self.title.as_ref(),
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: Some(UtcInstant::now()),
                max_attempts: 100,
                summary: None,
                audiences: self.audiences,
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .expect("seed post should be created");
        confirmed_for(outcome, "seed post")
    }
}

/// A post seeded by [`SeedRawPost`] — its id plus the values a test reads back instead of
/// hardcoding a literal (mirrors [`SeededUser`](super::SeededUser)). `body` is never read back, so it is not
/// carried here; `rendered_html` is the resolved `render(body)` (one page-render assertion
/// site embeds it); `published_at` is `None` for a `.draft()`.
#[derive(Debug)]
pub struct SeededPost {
    pub post_id: PostId,
    pub slug: Slug,
    pub title: PostTitle,
    pub published_at: Option<UtcInstant>,
    pub rendered_html: RenderedHtml,
    pub rendered_title: common::render::RenderedPostTitle,
}

/// Monotonic sequence behind [`SeedRawPost`]'s autogenerated slug + title. Private and
/// per-process; correctness rests on the same fresh-DB-per-test invariant [`SeedUser`](super::SeedUser)
/// documents (nextest runs process-per-test, so one counter serves one DB and the
/// `(user, slug, day)` uniqueness never trips on an accidental collision).
static RAW_POST_SEQ: AtomicU64 = AtomicU64::new(0);

/// Builder that seeds a post **directly through the `create_post` storage layer** — no
/// slug-retry, no service-layer massaging — a sibling to the service-layer post seeder
/// and distinct from the batch [`seed_posts`]. It defaults every field (autogenerated
/// unique slug `post-{n}` + title `"Post {n}"`, a fixed non-empty Markdown body,
/// `render(body)` HTML, published-now, Public); a call site overrides only what it varies.
///
/// `.seed`/`.create` return a [`SeededPost`] so a test reads back the autogenerated
/// slug/title (etc.) rather than owning a literal; `.seed` `expect()`s success like
/// [`SeedUser::seed`](super::SeedUser::seed), while `.create` hands back the `Result` for the conflict/FK tests
/// that assert the `Err`. `.build` yields the raw [`CreatePostInput`] for the batch tests.
///
/// There is deliberately no `.idempotency_key` or `.rendered_html` setter: no
/// adopting site supplies an idempotency key or rendered HTML — the builder derives both
/// rendered fields from the authored source with the production renderer.
pub struct SeedRawPost {
    timezone: common::time::PublicationTimezone,
    user_id: UserId,
    slug: Option<Slug>,
    title: Option<PostTitle>,
    body: PostBody,
    format: PostFormat,
    published_at: Option<UtcInstant>,
    summary: Option<PostSummary>,
    audiences: Vec<AudienceTarget>,
    tags: Vec<TagLabel>,
}

impl SeedRawPost {
    /// A published, Public, Markdown post owned by `user_id`, with an autogenerated unique
    /// slug + title and a fixed non-empty body.
    #[must_use]
    pub fn new(user_id: UserId) -> Self {
        Self {
            user_id,
            slug: None,
            title: None,
            timezone: common::time::PublicationTimezone::utc(),
            body: parse_post_body("seed body"),
            format: PostFormat::Markdown,
            published_at: Some(UtcInstant::now()),
            summary: None,
            audiences: vec![AudienceTarget::Public],
            tags: Vec::new(),
        }
    }

    /// Select the exact supported zone spelling exercised by a persistence test.
    #[must_use]
    pub fn timezone(mut self, timezone: common::time::PublicationTimezone) -> Self {
        self.timezone = timezone;
        self
    }

    /// Force a specific slug — for conflict *sameness* (`.slug(other.slug.as_ref())`) or a
    /// slug a test lists / looks up by.
    #[must_use]
    pub fn slug(mut self, slug: impl AsRef<str>) -> Self {
        self.slug = Some(parse_slug(slug.as_ref()));
        self
    }

    /// Override the authored title. The Rendered Title re-derives with the body.
    #[must_use]
    pub fn title(mut self, title: &str) -> Self {
        self.title = Some(parse_post_title(title));
        self
    }

    /// Override the body (e.g. embed a media URL). The rendered HTML re-derives from it.
    #[must_use]
    pub fn body(mut self, body: PostBody) -> Self {
        self.body = body;
        self
    }

    /// Override the markup format (the rendered HTML re-derives accordingly).
    #[must_use]
    pub fn format(mut self, format: PostFormat) -> Self {
        self.format = format;
        self
    }

    /// Attach a summary/excerpt.
    #[must_use]
    pub fn summary(mut self, summary: PostSummary) -> Self {
        self.summary = Some(summary);
        self
    }

    /// Replace the audience targeting (default `[Public]`).
    #[must_use]
    pub fn audiences(mut self, audiences: Vec<AudienceTarget>) -> Self {
        self.audiences = audiences;
        self
    }

    /// Seed as a draft (`published_at = None`).
    #[must_use]
    pub fn draft(mut self) -> Self {
        self.published_at = None;
        self
    }

    /// Seed with an exact publication instant (scheduled / backdated / go-live-window).
    #[must_use]
    pub fn published_at(mut self, at: UtcInstant) -> Self {
        self.published_at = Some(at);
        self
    }

    /// Tags attached atomically by the creation transaction.
    #[must_use]
    pub fn tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.tags = tags
            .into_iter()
            .map(|tag| parse_tag_label(tag.as_ref()))
            .collect();
        self
    }

    /// Resolve the autogenerated slug/title and rendered HTML into a [`CreatePostInput`]
    /// without writing. Org fixtures instead use `.seed`/`.create` to reserve
    /// an identity before rendering.
    ///
    /// # Panics
    /// Panics if called for Org without a reserved identity.
    #[must_use]
    pub fn build(self) -> CreatePostInput {
        self.into_input(None)
    }

    fn into_input(self, reserved_post_id: Option<PostId>) -> CreatePostInput {
        let n = RAW_POST_SEQ.fetch_add(1, Ordering::Relaxed);
        let slug = self
            .slug
            .unwrap_or_else(|| parse_slug(&format!("post-{n}")));
        let title = self
            .title
            .unwrap_or_else(|| parse_post_title(&format!("Post {n}")));
        assert!(
            self.format != PostFormat::Org || reserved_post_id.is_some(),
            "Org fixtures require an identity before rendering"
        );
        let rendered = if let Some(post_id) = reserved_post_id {
            host::render::render_post_scoped(post_id, Some(title), self.body, self.format)
        } else {
            host::render::render_post(Some(title), self.body, self.format)
        }
        .expect("fixture Post rendering must succeed");
        CreatePostInput {
            timezone: self.timezone,
            user_id: self.user_id,
            reserved_post_id,
            slug,
            rendered,
            published_at: self.published_at,
            summary: self.summary,
            audiences: self.audiences,
            tags: self.tags,
            expectations: PostBookkeepingExpectation::default(),
            idempotency_key: None,
        }
    }

    /// Write via `create_post` and return the [`SeededPost`].
    ///
    /// # Errors
    ///
    /// Propagates ID reservation or [`CreatePostError`] from `create_post`.
    ///
    /// # Panics
    ///
    /// Panics only if `SeedRawPost`'s invariant that it always generates a title
    /// is violated.
    pub async fn create(
        self,
        posts: Arc<dyn PostStorage>,
        write_scope: WriteScope,
    ) -> Result<SeededPost, CreatePostError> {
        let reserved_post_id = if self.format == PostFormat::Org {
            Some(crate::reserve_post_id(&write_scope, Arc::clone(&posts)).await?)
        } else {
            None
        };
        let input = self.into_input(reserved_post_id);
        let slug = input.slug.clone();
        let title = input
            .rendered
            .title()
            .cloned()
            .expect("SeedRawPost always autogenerates a title");
        let published_at = input.published_at;
        let rendered_html = input.rendered.clone().into_rendered_html();
        let rendered_title = input
            .rendered
            .rendered_title()
            .cloned()
            .expect("SeedRawPost always autogenerates a title");
        let outcome = write_scope
            .run(move |transaction| {
                Box::pin(async move {
                    posts
                        .create_post(transaction, &input, UtcInstant::now())
                        .await
                })
            })
            .await
            .map_err(|error| match error {
                crate::WriteScopeError::Operation(error) => error,
                crate::WriteScopeError::Begin(error) => CreatePostError::Internal(error),
            })?;
        let post_id = confirmed_for(outcome, "seed raw post").record.post_id;
        Ok(SeededPost {
            post_id,
            slug,
            title,
            published_at,
            rendered_html,
            rendered_title,
        })
    }

    /// Happy-path seed: `create` + `expect`, like [`SeedUser::seed`](super::SeedUser::seed).
    ///
    /// # Panics
    ///
    /// If the post cannot be created.
    pub async fn seed(self, posts: Arc<dyn PostStorage>, write_scope: WriteScope) -> SeededPost {
        self.create(posts, write_scope)
            .await
            .expect("seed raw post should be created")
    }
}

/// Builder for an [`UpdatePostInput`] — the edit-side sibling of [`SeedRawPost`], with the
/// same defaults-plus-overrides shape. An update test typically varies one or two fields;
/// this builder defaults the rest so a test overrides only what it means.
///
/// Defaults: title `"Updated Title"`, body `"updated body"`, Markdown, no summary, `[Public]`,
/// and [`PublishUpdate::Publish`] without an explicit timestamp, which keeps an existing
/// publication timestamp or stamps `now` for a previously-unpublished Post. A test that
/// unpublishes says so with [`unpublish`][Self::unpublish]. The slug is the one required
/// argument because an update's slug is what collides (or does not) with a sibling Post, so
/// no default could be right.
///
/// `rendered` has no setter: [`build`][Self::build] derives it from `body`/`format` with the
/// production [`host::render::with_media`], exactly as `SeedRawPost` does, so no call
/// site re-spells the render and no input can carry a reference set that disagrees with its HTML
/// (#711).
///
/// `Clone` is load-bearing: the audience tests vary one field off a shared base via
/// `..base.clone()` struct-update spreads.
#[derive(Clone)]
pub struct UpdateRawPost {
    title: Option<PostTitle>,
    slug: Slug,
    body: PostBody,
    format: PostFormat,
    publish: PublishUpdate,
    summary: Option<PostSummary>,
    audiences: Option<Vec<AudienceTarget>>,
    tags: Vec<TagLabel>,
    request_clock: UtcInstant,
}

impl UpdateRawPost {
    /// A titled, Public, Markdown edit at `slug` that leaves publication alone.
    #[must_use]
    pub fn new(slug: impl AsRef<str>) -> Self {
        Self {
            title: Some(parse_post_title("Updated Title")),
            slug: parse_slug(slug.as_ref()),
            body: parse_post_body("updated body"),
            format: PostFormat::Markdown,
            publish: PublishUpdate::Publish { at: None },
            summary: None,
            request_clock: UtcInstant::now(),
            audiences: Some(vec![AudienceTarget::Public]),
            tags: Vec::new(),
        }
    }

    /// Override the title a test reads back.
    #[must_use]
    pub fn title(mut self, title: &str) -> Self {
        self.title = Some(parse_post_title(title));
        self
    }

    /// Remove the authored title and its Rendered Title.
    #[must_use]
    pub fn titleless(mut self) -> Self {
        self.title = None;
        self
    }

    /// Override the body (the rendered HTML and its media references re-derive from it).
    #[must_use]
    pub fn body(mut self, body: PostBody) -> Self {
        self.body = body;
        self
    }

    /// Override the markup format (the rendered HTML re-derives accordingly).
    #[must_use]
    pub fn format(mut self, format: PostFormat) -> Self {
        self.format = format;
        self
    }

    /// Clear `published_at` back to NULL (draft / unschedule).
    #[must_use]
    pub fn unpublish(mut self) -> Self {
        self.publish = PublishUpdate::Unpublish;
        self
    }

    /// Set — or, with `None`, clear — the summary/excerpt. Takes `impl Into<Option<_>>` so a
    /// test that only ever sets one reads like [`SeedRawPost::summary`], while the
    /// set-then-clear test passes its `Option` straight through.
    #[must_use]
    pub fn summary(mut self, summary: impl Into<Option<PostSummary>>) -> Self {
        self.summary = summary.into();
        self
    }

    /// Replace the audience targeting (default `[Public]`).
    #[must_use]
    pub fn audiences(mut self, audiences: Vec<AudienceTarget>) -> Self {
        self.audiences = Some(audiences);
        self
    }

    /// Leave the audience unstated, preserving the Post's current targeting.
    #[must_use]
    pub fn audiences_omitted(mut self) -> Self {
        self.audiences = None;
        self
    }

    /// Set the request clock for a deterministic update timestamp.
    #[must_use]
    pub fn request_clock(mut self, request_clock: UtcInstant) -> Self {
        self.request_clock = request_clock;
        self
    }

    /// Replace tags within the same update transaction.
    #[must_use]
    pub fn tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.tags = tags
            .into_iter()
            .map(|tag| parse_tag_label(tag.as_ref()))
            .collect();
        self
    }

    /// Resolve a non-Org fixture into an [`UpdatePostInput`] without an identity.
    /// Org fixtures must call [`Self::build_for_post`] instead.
    ///
    /// # Panics
    /// Panics for Org or if a fixture's Post body fails to render.
    #[must_use]
    pub fn build(self) -> UpdatePostInput {
        assert_ne!(
            self.format,
            PostFormat::Org,
            "Org requires the target Post ID"
        );
        self.build_with_identity(None)
    }

    /// Render an update using the existing Post's stable ID.
    ///
    /// # Panics
    /// Panics if a fixture's Post body fails to render.
    #[must_use]
    pub fn build_for_post(self, post_id: PostId) -> UpdatePostInput {
        self.build_with_identity(Some(post_id))
    }

    fn build_with_identity(self, post_id: Option<PostId>) -> UpdatePostInput {
        let rendered = if let Some(post_id) = post_id {
            host::render::render_post_scoped(post_id, self.title, self.body, self.format)
        } else {
            host::render::render_post(self.title, self.body, self.format)
        }
        .expect("fixture Post rendering must succeed");
        UpdatePostInput {
            timezone: None,
            slug: self.slug,
            rendered,
            publish: self.publish,
            summary: self.summary,
            audiences: self.audiences,
            tags: Some(self.tags),
            request_clock: self.request_clock,
            expectations: PostBookkeepingExpectation::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SeedPost, SeedRawPost, UpdateRawPost, confirmed_for, create_posts_confirmed};
    use crate::ProvenLocalMediaRefs;
    use crate::posts::{errors::CreatePostError, models::PostFormat};
    use crate::test_support::{Backend, SeedUser, backends, backends_matrix};

    use common::post_summary::PostSummary;
    use common::test_support::{parse_post_body, parse_post_title, parse_row_limit, parse_slug};
    use common::time::UtcInstant;
    use common::visibility::{AudienceTarget, ViewerIdentity};
    use host::render::render;
    use rstest::*;
    use rstest_reuse::*;

    #[test]
    #[should_panic(expected = "fixture Post title derivation failed")]
    fn shared_seed_rejects_invalid_derived_title() {
        let _ = crate::seed_post_input(
            common::ids::UserId::from(1),
            parse_slug("invalid-title"),
            parse_post_body("# Invalid\u{2028}title\n\nbody"),
            true,
        );
    }

    #[apply(backends_matrix)]
    #[case(
        "# Visual *Timeline* Post 0\n\nBody for Visual *Timeline* Post 0",
        Some("Visual *Timeline* Post 0"),
        Some("Visual <em>Timeline</em> Post 0")
    )]
    #[case("An intentionally untitled Post body", None, None)]
    #[tokio::test]
    async fn shared_seed_persists_title_projections_without_changing_fixture_identity(
        backend: Backend,
        #[case] body: &str,
        #[case] title: Option<&str>,
        #[case] rendered_title: Option<&str>,
        #[values(false, true)] published: bool,
    ) {
        let env = backend.setup().await;
        let user = SeedUser::new().seed(env.users(), env.write_scope()).await;
        let ids = create_posts_confirmed(
            env.posts(),
            env.write_scope(),
            vec![crate::seed_post_input(
                user.user_id,
                parse_slug("fixed-fixture-0"),
                parse_post_body(body),
                published,
            )],
        )
        .await;
        assert_eq!(ids.len(), 1);
        let post = env
            .posts()
            .get_post_by_id(ids[0], &ViewerIdentity::local(user.user_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(post.title.as_ref().map(AsRef::as_ref), title);
        assert_eq!(
            post.rendered_title.as_ref().map(AsRef::as_ref),
            rendered_title
        );
        assert_eq!(post.slug.as_ref(), "fixed-fixture-0");
        assert_eq!(post.body.as_ref(), body);
        assert_eq!(post.format, PostFormat::Markdown);
        assert_eq!(post.published_at.is_some(), published);
        assert_eq!(
            env.posts().get_post_audiences(post.post_id).await.unwrap(),
            vec![AudienceTarget::Public],
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn seed_post_builder_defaults_create_published_public_markdown(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new().seed(env.users(), env.write_scope()).await;
        let post = SeedPost::new(user.user_id)
            .seed(env.posts(), env.feed_events(), env.write_scope())
            .await;
        assert!(
            post.published_at.is_some(),
            "default post should be published"
        );
        assert!(!post.slug.as_ref().is_empty(), "post should have a slug");
        assert!(!post.body.as_ref().is_empty(), "post should have a body");
        assert_eq!(post.format, PostFormat::Markdown);
        assert!(post.title.is_none());
        assert!(post.rendered_title.is_none());
        let audiences = env.posts().get_post_audiences(post.post_id).await.unwrap();
        assert_eq!(audiences, vec![AudienceTarget::Public]);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn seed_post_builder_setters_apply(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new().seed(env.users(), env.write_scope()).await;
        let post = SeedPost::new(user.user_id)
            .title(parse_post_title("Custom Title"))
            .body(parse_post_body("Custom body text"))
            .audiences(vec![AudienceTarget::Public])
            .seed(env.posts(), env.feed_events(), env.write_scope())
            .await;
        assert_eq!(post.title.as_ref().map(AsRef::as_ref), Some("Custom Title"));
        assert!(post.body.as_ref().contains("Custom body text"));
        let audiences = env.posts().get_post_audiences(post.post_id).await.unwrap();
        assert_eq!(audiences, vec![AudienceTarget::Public]);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn seed_post_bare_repeated_seeds_get_distinct_slugs(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new().seed(env.users(), env.write_scope()).await;
        let a = SeedPost::new(user.user_id)
            .seed(env.posts(), env.feed_events(), env.write_scope())
            .await;
        let b = SeedPost::new(user.user_id)
            .seed(env.posts(), env.feed_events(), env.write_scope())
            .await;
        assert_ne!(a.slug, b.slug, "bare seeds should get distinct slugs");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn seed_raw_post_defaults_create_a_published_public_markdown_post(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let author = SeedUser::new()
            .seed(env.users(), env.write_scope())
            .await
            .user_id;
        let post = SeedRawPost::new(author)
            .seed(env.posts(), env.write_scope())
            .await;
        let record = env
            .posts()
            .get_post_by_id(post.post_id, &ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .expect("post exists");
        assert_eq!(record.slug, post.slug);
        assert_eq!(record.title, Some(post.title));
        assert_eq!(record.format, PostFormat::Markdown);
        assert!(record.published_at.is_some(), "default is published");
        assert_eq!(record.rendered_html, post.rendered_html);
        assert_eq!(
            record.rendered_html,
            render(&record.body, &record.format).unwrap(),
            "default rendered_html equals render(body)"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn seed_raw_post_autogenerates_distinct_slugs_and_titles(#[case] backend: Backend) {
        let env = backend.setup().await;
        let author = SeedUser::new()
            .seed(env.users(), env.write_scope())
            .await
            .user_id;
        let a = SeedRawPost::new(author)
            .seed(env.posts(), env.write_scope())
            .await;
        let b = SeedRawPost::new(author)
            .seed(env.posts(), env.write_scope())
            .await;
        assert_ne!(a.slug, b.slug, "each seed gets a fresh slug");
        assert_ne!(a.title, b.title, "each seed gets a fresh title");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn seed_raw_post_overrides_apply(#[case] backend: Backend) {
        let env = backend.setup().await;
        let author = SeedUser::new()
            .seed(env.users(), env.write_scope())
            .await
            .user_id;
        let post = SeedRawPost::new(author)
            .draft()
            .format(PostFormat::Org)
            .summary(PostSummary::from_title(&parse_post_title("excerpt")))
            .tags(["rust"])
            .seed(env.posts(), env.write_scope())
            .await;
        let record = env
            .posts()
            .get_post_by_id(post.post_id, &ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .expect("post exists");
        assert!(record.published_at.is_none(), "draft override applies");
        assert_eq!(record.format, PostFormat::Org);
        assert!(record.summary.is_some(), "summary override applies");
        assert_eq!(record.tags.len(), 1, "tag applied after insert");
        let targeted = SeedRawPost::new(author)
            .audiences(vec![AudienceTarget::Subscribers])
            .seed(env.posts(), env.write_scope())
            .await;
        let audiences = env
            .posts()
            .get_post_audiences(targeted.post_id)
            .await
            .unwrap();
        assert_eq!(audiences, vec![AudienceTarget::Subscribers]);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn seed_raw_post_create_surfaces_slug_conflict(#[case] backend: Backend) {
        let env = backend.setup().await;
        let author = SeedUser::new()
            .seed(env.users(), env.write_scope())
            .await
            .user_id;
        let first = SeedRawPost::new(author)
            .seed(env.posts(), env.write_scope())
            .await;
        let err = SeedRawPost::new(author)
            .slug(first.slug.as_ref())
            .published_at(first.published_at.expect("default is published"))
            .create(env.posts(), env.write_scope())
            .await
            .unwrap_err();
        assert!(matches!(err, CreatePostError::SlugConflict));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn seed_raw_post_body_override_is_persisted_and_rendered(#[case] backend: Backend) {
        let env = backend.setup().await;
        let author = SeedUser::new()
            .seed(env.users(), env.write_scope())
            .await
            .user_id;
        let post = SeedRawPost::new(author)
            .body(parse_post_body("custom body"))
            .seed(env.posts(), env.write_scope())
            .await;
        let record = env
            .posts()
            .get_post_by_id(post.post_id, &ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .expect("post exists");
        assert!(
            record.body.contains("custom body"),
            "body override persisted"
        );
        assert!(
            post.rendered_html.as_ref().contains("custom body"),
            "rendered HTML derives from the overridden body"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn org_fixture_create_and_update_keep_post_scoped_footnotes(#[case] backend: Backend) {
        let env = backend.setup().pristine().await;
        let author = SeedUser::new()
            .seed(env.users(), env.write_scope())
            .await
            .user_id;
        let post = SeedRawPost::new(author)
            .format(PostFormat::Org)
            .body(parse_post_body("First[fn:one]\n\n[fn:one] Original note."))
            .seed(env.posts(), env.write_scope())
            .await;
        let id = post.post_id;
        let target = format!("id=\"post-{id}-fn-1\"");
        assert!(post.rendered_html.contains(&target));
        let input = UpdateRawPost::new(post.slug.as_ref())
            .format(PostFormat::Org)
            .body(parse_post_body("Again[fn:one]\n\n[fn:one] Revised note."))
            .build_for_post(id);
        let posts = env.posts();
        let outcome = env
            .write_scope()
            .run(move |tx| {
                Box::pin(async move {
                    posts
                        .update_post(tx, id, author, &input, &ProvenLocalMediaRefs::default())
                        .await
                })
            })
            .await
            .unwrap();
        confirmed_for(outcome, "Org fixture update");
        let record = env
            .posts()
            .get_post_by_id(id, &ViewerIdentity::local(author))
            .await
            .unwrap()
            .unwrap();
        assert!(record.rendered_html.contains(&target));
        assert!(record.rendered_html.contains("Revised note"));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn seed_raw_post_build_yields_a_distinct_input_without_writing(#[case] backend: Backend) {
        let env = backend.setup().await;
        let author = SeedUser::new().seed(env.users(), env.write_scope()).await;
        let a = SeedRawPost::new(author.user_id).build();
        let b = SeedRawPost::new(author.user_id).build();
        assert!(a.rendered.title().is_some(), "build autogenerates a title");
        assert_ne!(a.slug, b.slug, "each build autogenerates a distinct slug");
        let published = env
            .posts()
            .list_published_by_user(
                &author.username,
                crate::PublishedPageRequest::first(
                    common::seed::TimelineOrder::Newest,
                    parse_row_limit("50"),
                ),
                &ViewerIdentity::Anonymous,
                UtcInstant::now(),
            )
            .await
            .unwrap();
        assert!(published.is_empty(), "build() does not persist");
    }
}
