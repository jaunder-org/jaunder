//! Public post records and persistence bridge values.

use sqlx::{Decode, Result, Row, Type};
use thiserror::Error;

use crate::helpers::SerializedPostTags;
use crate::posts::cursors::PostRevisionCursor;
use crate::posts::tags::PostTag;
use common::display_name::DisplayName;
use common::etag::ETag;
use common::idempotency_key::IdempotencyKey;
use common::ids::{PostId, RevisionId, UserId};
use common::media::MediaReference;
use common::org::PublicationState;
use common::permalink_route::canonical_permalink_path;
use common::post_body::PostBody;
use common::post_summary::PostSummary;
use common::post_title::PostTitle;
pub use common::render::{InvalidPostFormat, PostFormat, RenderedHtml, RenderedPostTitle};
use common::root_relative_url::RootRelativeUrl;
use common::slug::Slug;
use common::tag::{Tag, TagLabel};
use common::time::{PublicationTimezone, UtcInstant};
use common::username::Username;
use common::visibility::AudienceTarget;
use host::etag::PostContentEtag;
use host::render::PostRenderOutput;

/// ISO calendar text used by the permalink-date SQL comparison.
#[derive(Debug, macros::SqlxBridge)]
pub(crate) struct PermalinkDateText(String);

impl From<PermalinkDate> for PermalinkDateText {
    fn from(date: PermalinkDate) -> Self {
        Self(date.to_string())
    }
}

/// The validated calendar date of a public permalink lookup key. Re-exported from
/// `common::time` so storage callers and the trait method name the domain type
/// directly (an impossible date is unrepresentable by construction — #583).
pub use common::time::PermalinkDate;

/// A post record returned by [`PostStorage`] queries.
///
/// `tags` is populated by the same query that loads the rest of the row via
/// a JSON-aggregating subquery, so post and tag state are always read from
/// the same statement-level snapshot. `author_username` and
/// `author_display_name` are sourced from the `users` table in the same query
/// (via JOIN or correlated subquery), so callers never need a second author lookup.
#[derive(Clone, Debug)]
pub struct PostRecord {
    /// Latest supported editing zone; never changes the publication instant.
    pub timezone: PublicationTimezone,
    /// Unique internal identifier.
    pub post_id: PostId,
    /// ID of the user who owns the post.
    pub user_id: UserId,
    /// Username of the author
    pub author_username: Username,
    /// Current optional display name of the author.
    pub author_display_name: Option<DisplayName>,
    /// Optional title.
    pub title: Option<PostTitle>,
    /// Persisted inline-only HTML derivative of `title`; absent only when title is absent.
    pub rendered_title: Option<RenderedPostTitle>,
    /// Unique slug (per user, per day).
    pub slug: Slug,
    /// Raw source body (Markdown or Org).
    pub body: PostBody,
    /// Format of the `body`.
    pub format: PostFormat,
    /// HTML produced by `render()` from the `body`, sanitized at that mint point —
    /// safe to emit unescaped (#445).
    pub rendered_html: RenderedHtml,
    /// When the post was first created.
    pub created_at: UtcInstant,
    /// When the post was last updated.
    pub updated_at: UtcInstant,
    /// When the post was published (None if it is a draft).
    pub published_at: Option<UtcInstant>,
    /// When the post was soft-deleted (None if active).
    pub deleted_at: Option<UtcInstant>,
    /// Optional summary/excerpt of the post.
    pub summary: Option<PostSummary>,
    /// The post's tags, ordered by `tag_slug` ascending (byte order).
    ///
    /// Populated by the same query that loaded the rest of the row — every post
    /// SELECT projects [`PostDialect::TAGS_SUBQUERY`] — so reading tags off a
    /// `PostRecord` costs no extra round-trip. The ordering is pinned in that
    /// subquery on both backends (#772); do not rely on insertion order.
    pub tags: Vec<PostTag>,
}

/// Portable scalar projection shared by dynamic `PostRecord` queries.
///
/// Tags remain dialect-owned because their aggregate subquery differs by backend.
pub(crate) const POST_RECORD_COLUMNS: &str = "p.post_id, p.user_id, u.username, u.display_name, p.title, p.rendered_title, p.slug, p.body, p.format, p.rendered_html, p.created_at, p.updated_at, p.published_at, p.deleted_at, p.summary, p.timezone";

/// Rejects a title and derivative pair that cannot represent a persisted Rendered Title.
/// Empty canonical fragments remain present derivatives, distinct from `NULL`.
pub(crate) fn validate_rendered_title_presence(
    title: Option<&PostTitle>,
    rendered_title: Option<&RenderedPostTitle>,
) -> Result<()> {
    if title.is_some() == rendered_title.is_some() {
        Ok(())
    } else {
        Err(sqlx::Error::Protocol(
            "post title and rendered title presence must match".to_owned(),
        ))
    }
}

impl PostRecord {
    /// Returns the canonical permalink for this post as a [`RootRelativeUrl`].
    /// Uses the publication timestamp if published; otherwise falls back to the creation timestamp.
    #[must_use]
    pub fn permalink(&self) -> RootRelativeUrl {
        let date = jiff::tz::TimeZone::UTC
            .to_datetime(self.published_at.unwrap_or(self.created_at).value())
            .date()
            .into();
        canonical_permalink_path(&self.author_username, date, &self.slug)
    }

    /// The Post's canonical content validator over this record and its stored
    /// audience targets.
    ///
    /// Every ingress that issues or checks a `PostContentEtag` computes it here,
    /// so the under-lock check, the `AtomPub` `ETag`, the editor load and the
    /// update result cannot drift apart (#2316).
    #[must_use]
    pub fn content_etag(&self, audiences: &[AudienceTarget]) -> ETag {
        PostContentEtag {
            timezone: &self.timezone,
            title: self.title.as_ref(),
            slug: &self.slug,
            body: &self.body,
            format: self.format,
            summary: self.summary.as_ref(),
            tags: self.tags.iter().map(|tag| &tag.tag_display).collect(),
            audiences: audiences.to_vec(),
            published_at: self.published_at,
        }
        .etag()
    }
}

/// Decodes the shared post projection directly into its public storage record.
///
/// Every column except the JSON aggregate arrives as its domain type through its `SQLx`
/// bridge. `tags` remains an aggregate boundary: its text is parsed after the post id is
/// available to attach to each decoded tag.
impl<'r, R> sqlx::FromRow<'r, R> for PostRecord
where
    R: Row,
    &'r str: sqlx::ColumnIndex<R>,
    PostId: Decode<'r, R::Database> + Type<R::Database>,
    UserId: Decode<'r, R::Database> + Type<R::Database>,
    Username: Decode<'r, R::Database> + Type<R::Database>,
    DisplayName: Decode<'r, R::Database> + Type<R::Database>,
    PostTitle: Decode<'r, R::Database> + Type<R::Database>,
    Slug: Decode<'r, R::Database> + Type<R::Database>,
    PostBody: Decode<'r, R::Database> + Type<R::Database>,
    PostFormat: Decode<'r, R::Database> + Type<R::Database>,
    RenderedHtml: Decode<'r, R::Database> + Type<R::Database>,
    RenderedPostTitle: Decode<'r, R::Database> + Type<R::Database>,
    UtcInstant: Decode<'r, R::Database> + Type<R::Database>,
    PostSummary: Decode<'r, R::Database> + Type<R::Database>,
    PublicationTimezone: Decode<'r, R::Database> + Type<R::Database>,
    SerializedPostTags: Decode<'r, R::Database> + Type<R::Database>,
{
    fn from_row(row: &'r R) -> Result<Self> {
        let post_id = row.try_get::<PostId, _>("post_id")?;
        let user_id = row.try_get::<UserId, _>("user_id")?;
        let author_username = row.try_get::<Username, _>("username")?;
        let author_display_name = row.try_get::<Option<DisplayName>, _>("display_name")?;
        let title = row.try_get::<Option<PostTitle>, _>("title")?;
        let rendered_title = row.try_get::<Option<RenderedPostTitle>, _>("rendered_title")?;
        let () = validate_rendered_title_presence(title.as_ref(), rendered_title.as_ref())?;
        let slug = row.try_get::<Slug, _>("slug")?;
        let body = row.try_get::<PostBody, _>("body")?;
        let format = row.try_get::<PostFormat, _>("format")?;
        let rendered_html = row.try_get::<RenderedHtml, _>("rendered_html")?;
        let created_at = row.try_get::<UtcInstant, _>("created_at")?;
        let updated_at = row.try_get::<UtcInstant, _>("updated_at")?;
        let published_at = row.try_get::<Option<UtcInstant>, _>("published_at")?;
        let deleted_at = row.try_get::<Option<UtcInstant>, _>("deleted_at")?;
        let summary = row.try_get::<Option<PostSummary>, _>("summary")?;
        let tags_json = row.try_get::<SerializedPostTags, _>("tags")?;
        let tags = tags_json.into_tags(post_id);
        let timezone = row.try_get::<PublicationTimezone, _>("timezone")?;

        Ok(Self {
            timezone,
            post_id,
            user_id,
            author_username,
            author_display_name,
            title,
            rendered_title,
            slug,
            body,
            format,
            rendered_html,
            created_at,
            updated_at,
            published_at,
            deleted_at,
            summary,
            tags,
        })
    }
}

/// An immutable complete prior-state snapshot of a Post.
///
/// This read model intentionally has no mutators: product storage creates it as
/// part of a top-level Post mutation, while backup/restore is the only other
/// legitimate whole-store writer (ADR-0136).
#[derive(Clone, Debug)]
pub struct PostRevisionRecord {
    /// Editing zone of the immutable prior state.
    pub timezone: PublicationTimezone,
    /// Unique identifier for this snapshot.
    pub revision_id: RevisionId,
    /// Durable identity of the Post whose prior state was captured.
    pub post_id: PostId,
    /// Owner copied from the Post at capture time.
    pub user_id: UserId,
    /// Authored title at capture time.
    pub title: Option<PostTitle>,
    /// Persisted inline-only HTML derivative at capture time.
    pub rendered_title: Option<RenderedPostTitle>,
    /// Authored permalink slug at capture time.
    pub slug: Slug,
    /// Authored source at capture time.
    pub body: PostBody,
    /// Interpretation of the authored source at capture time.
    pub format: PostFormat,
    /// Sanitized rendered representation produced from the captured source.
    pub rendered_html: RenderedHtml,
    /// Optional authored summary at capture time.
    pub summary: Option<PostSummary>,
    /// Original Post creation time, not the capture time.
    pub created_at: UtcInstant,
    /// Prior Post modification time.
    pub updated_at: UtcInstant,
    /// Prior publication time, if the captured state was published or scheduled.
    pub published_at: Option<UtcInstant>,
    /// Prior deletion tombstone time, if the captured state was Deleted.
    pub deleted_at: Option<UtcInstant>,
    /// Time this immutable snapshot was captured.
    pub captured_at: UtcInstant,
    /// Normalized tag state at capture time.
    pub tags: Vec<PostRevisionTag>,
    /// Audience state at capture time.
    pub audiences: Vec<AudienceTarget>,
    /// Exact rendered-media references at capture time.
    pub media: Vec<MediaReference>,
}

/// One normalized tag value belonging to an immutable Post Revision.
#[derive(Clone, Debug)]
pub struct PostRevisionTag {
    /// Normalized slug copied at capture time rather than linked to mutable tags.
    pub tag: Tag,
    /// Display spelling captured with the revision.
    pub display: TagLabel,
}

/// Lifecycle derived from a Post state at the supplied clock, never persisted as
/// a separate mutable flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostLifecycle {
    Draft,
    Scheduled,
    Published,
    Deleted,
}

/// One immutable revision row in a history list.
#[derive(Clone, Debug)]
pub struct PostRevisionMetadata {
    pub revision_id: RevisionId,
    pub post_id: PostId,
    pub title: Option<PostTitle>,
    pub slug: Slug,
    pub captured_at: UtcInstant,
    /// Lifecycle derived against `captured_at`, so it remains stable.
    pub snapshot_lifecycle: PostLifecycle,
    /// Whether the current durable Post is now Deleted.
    pub current_deleted: bool,
}

/// The non-revision current state heading a per-Post history page.
#[derive(Clone, Debug)]
pub struct CurrentPostRevisionSummary {
    pub timezone: PublicationTimezone,
    pub post_id: PostId,
    pub title: Option<PostTitle>,
    pub slug: Slug,
    pub format: PostFormat,
    pub created_at: UtcInstant,
    pub updated_at: UtcInstant,
    pub published_at: Option<UtcInstant>,
    pub deleted_at: Option<UtcInstant>,
    /// Lifecycle derived at request time.
    pub lifecycle: PostLifecycle,
}

/// One owner-only history page.
#[derive(Clone, Debug)]
pub struct PostRevisionPage {
    pub revisions: Vec<PostRevisionMetadata>,
    pub next_cursor: Option<PostRevisionCursor>,
}

/// An owner-only revision detail with its current Post context where applicable.
#[derive(Clone, Debug)]
pub struct PostRevisionDetail {
    pub revision: PostRevisionRecord,
}

/// Non-authoritative metadata an Org ingress expects the stored post to match.
///
/// Storage evaluates this inside the write transaction: create compares after its
/// successful unique-index insert, while update compares the locked pre-write row
/// and its tag projection before creating a revision.
#[derive(Clone, Debug, Default)]
pub struct PostBookkeepingExpectation {
    /// Final collision-resolved slug.
    pub slug: Option<Slug>,
    /// Final stored markup format.
    pub format: Option<PostFormat>,
    /// Final stored publication instant; `Some(None)` expects a draft.
    pub published_at: Option<Option<UtcInstant>>,
    /// Target identity for an update.
    pub post_id: Option<PostId>,
    /// Current pre-write content validator for an update.
    pub content_etag: Option<ETag>,
}

/// An ingress's content validator disagreed with the one already expected for
/// the same update.
#[derive(Debug, Error)]
#[error("the request's content validators disagree")]
pub struct ConflictingContentEtag;

impl PostBookkeepingExpectation {
    /// Installs an ingress's content validator (an `If-Match`, an editor's loaded
    /// etag) beside any Org `JAUNDER_SYNCED` marker already expected.
    ///
    /// Both name the state the client last saw, so they must agree: a
    /// disagreement means one of them is stale, and is refused rather than
    /// letting either silently win.
    ///
    /// # Errors
    ///
    /// Returns [`ConflictingContentEtag`] when a different validator is already
    /// expected; the expectation is left unchanged.
    pub fn expect_content_etag(&mut self, etag: ETag) -> Result<(), ConflictingContentEtag> {
        if self
            .content_etag
            .as_ref()
            .is_some_and(|present| present != &etag)
        {
            return Err(ConflictingContentEtag);
        }
        self.content_etag = Some(etag);
        Ok(())
    }
}

/// Converts normalized Org bookkeeping into the persistence checks that must run
/// inside the post write transaction.
impl From<common::org::OrgBookkeeping> for PostBookkeepingExpectation {
    fn from(bookkeeping: common::org::OrgBookkeeping) -> Self {
        Self {
            slug: bookkeeping.slug,
            format: bookkeeping.format,
            published_at: bookkeeping.date_utc.map(Some),
            post_id: bookkeeping.post_id,
            content_etag: bookkeeping.synced,
        }
    }
}

/// The result of a successful post creation before its enclosing transaction
/// has committed.
pub struct CreatedPost {
    pub record: PostRecord,
}

/// The old/new state evidence a Post mutation supplies to its owning service.
///
/// Both projections are observed while the backend's mutation lock is held, so
/// callers never need a stale pre-transaction read to decide feed work.
#[derive(Clone, Debug)]
pub struct PostMutation {
    /// Post state after the requested mutation.
    pub record: PostRecord,
    /// Post state captured under the mutation lock before any write.
    pub previous: PostRecord,
    /// Whether the locked prior state had a Public audience.
    pub previous_has_public_audience: bool,
    /// Whether the request changed durable Post state.
    pub changed: bool,
}

/// A Post update's mutation evidence plus the post-write state a client needs
/// for its next conditional write.
///
/// The audiences and validator are read under the same write lock as
/// `mutation.record`, so `content_etag` is exactly what the next under-lock
/// check computes. A read after commit could return a later writer's
/// validator and let a stale save through (#2316).
#[derive(Clone, Debug)]
pub struct PostUpdateMutation {
    pub mutation: PostMutation,
    /// Stored audience targets after the update.
    pub audiences: Vec<AudienceTarget>,
    /// Content validator of `mutation.record` with `audiences`.
    pub content_etag: ETag,
}

/// Input for creating a new post.
#[derive(Clone)]
pub struct CreatePostInput {
    /// Required validated zone; legacy callers explicitly select UTC.
    pub timezone: PublicationTimezone,
    pub user_id: UserId,
    /// ID reserved before rendering; Org creates must carry this identity.
    pub reserved_post_id: Option<PostId>,
    pub slug: Slug,
    /// Authored source and every derivative. Private fields on [`PostRenderOutput`]
    /// make title/body/format mismatches impossible at the storage boundary.
    pub rendered: PostRenderOutput,
    /// If Some, the post is created in a published state.
    pub published_at: Option<UtcInstant>,
    /// Optional summary/excerpt of the post.
    pub summary: Option<PostSummary>,
    /// Audience targeting for the post. Each entry becomes a `post_audiences`
    /// row; `Private` and an empty vec produce no rows (the post is private).
    pub audiences: Vec<AudienceTarget>,
    /// Tags attached atomically with the new post. Creation has no prior state,
    /// so this never creates a revision.
    pub tags: Vec<TagLabel>,
    /// Non-authoritative Org bookkeeping to compare after the successful row insert.
    pub expectations: PostBookkeepingExpectation,
    /// If `Some`, atomically replay its live `(user_id, key)` mapping or
    /// register the key against the new post. A replay returns
    /// [`CreatePostError::IdempotencyConflict`] carrying the selected Post.
    pub idempotency_key: Option<IdempotencyKey>,
}

/// What an update does to a Post's publication state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishUpdate {
    /// Clear `published_at` back to NULL (draft / unschedule).
    Unpublish,
    /// Publish. `at = Some(t)` sets `published_at = t` (future = scheduled,
    /// past = backdated-live). `at = None` keeps an existing timestamp or
    /// stamps `now` for a previously-unpublished Post.
    Publish { at: Option<UtcInstant> },
}

impl From<PublicationState> for PublishUpdate {
    fn from(state: PublicationState) -> Self {
        match state {
            PublicationState::Draft => Self::Unpublish,
            PublicationState::Scheduled(at) | PublicationState::Published(at) => {
                Self::Publish { at: Some(at) }
            }
        }
    }
}

/// Input for updating an existing post.
#[derive(Clone)]
pub struct UpdatePostInput {
    /// Omission preserves the zone of the locked current Post.
    pub timezone: Option<PublicationTimezone>,
    /// The new slug. Note: Slugs are typically immutable once published.
    pub slug: Slug,
    /// Authored source and every derivative, assembled only by host rendering.
    pub rendered: PostRenderOutput,
    /// What this update does to the Post's publication state.
    pub publish: PublishUpdate,
    /// Optional summary/excerpt of the post.
    pub summary: Option<PostSummary>,
    /// Audience targeting replacing the current set; `Private` and an empty vec
    /// make the Post private. `None` preserves the locked Post's audiences, so
    /// an omission cannot undo a concurrent narrowing.
    pub audiences: Option<Vec<AudienceTarget>>,
    /// Tags replacing the current set inside this content mutation transaction.
    /// `None` preserves the currently locked tag set; `Some` replaces it.
    pub tags: Option<Vec<TagLabel>>,
    /// The single request clock used when publishing a previously-draft post now.
    pub request_clock: UtcInstant,
    /// Non-authoritative Org bookkeeping to compare under the owner lock.
    pub expectations: PostBookkeepingExpectation,
}

impl UpdatePostInput {
    /// Whether the updated Post has a Public audience, given whether the locked
    /// prior state had one.
    pub(crate) fn has_public_audience(&self, previous_has_public_audience: bool) -> bool {
        self.audiences
            .as_ref()
            .map_or(previous_has_public_audience, |audiences| {
                audiences.contains(&AudienceTarget::Public)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{PostRecord, PublishUpdate, validate_rendered_title_presence};
    use crate::ProvenLocalMediaRefs;
    use crate::posts::tags::PostTag;
    use crate::test_support::{Backend, SeedRawPost, SeedUser, backends, confirmed};
    use common::ids::{AudienceId, PostId, TagId, UserId};
    use common::org::PublicationState;
    use common::render::PostFormat;
    use common::test_support::{
        parse_post_body, parse_post_summary, parse_post_title, parse_slug, parse_tag_label,
        parse_username, parse_utc_instant, rendered_html, rendered_post_title,
    };
    use common::time::PublicationTimezone;
    use common::visibility::AudienceTarget;
    use rstest::*;
    use rstest_reuse::*;

    #[apply(backends)]
    #[tokio::test]
    async fn publication_timezone_zone_only_change_captures_prior_state(#[case] backend: Backend) {
        let env = backend.setup().await;
        let owner = SeedUser::new()
            .seed(env.users(), env.write_scope())
            .await
            .user_id;
        let mut input = SeedRawPost::new(owner).build();
        input.timezone = "US/Eastern".parse().unwrap();
        let posts = env.posts();
        let created = env
            .write_scope()
            .run(move |tx| {
                Box::pin(async move {
                    posts
                        .create_post(tx, &input, common::time::UtcInstant::now())
                        .await
                })
            })
            .await
            .unwrap();
        let old = confirmed(created).record;
        let earlier = SeedRawPost::new(owner)
            .published_at(parse_utc_instant("2020-01-01T00:00:00Z"))
            .seed(env.posts(), env.write_scope())
            .await;
        let update = super::UpdatePostInput {
            timezone: Some("Europe/London".parse().unwrap()),
            slug: old.slug.clone(),
            rendered: host::render::render_post(old.title.clone(), old.body.clone(), old.format)
                .unwrap(),
            publish: PublishUpdate::Publish {
                at: old.published_at,
            },
            summary: old.summary.clone(),
            audiences: Some(vec![common::visibility::AudienceTarget::Public]),
            tags: None,
            request_clock: common::time::UtcInstant::now(),
            expectations: super::PostBookkeepingExpectation::default(),
        };
        for (zone, changed) in [
            (update.timezone.clone(), true),
            (update.timezone.clone(), false),
            (None, false),
        ] {
            let mut update = update.clone();
            update.timezone = zone;
            let posts = env.posts();
            let post_id = old.post_id;
            let outcome = env
                .write_scope()
                .run(move |tx| {
                    Box::pin(async move {
                        posts
                            .update_post(
                                tx,
                                post_id,
                                owner,
                                &update,
                                &ProvenLocalMediaRefs::default(),
                            )
                            .await
                    })
                })
                .await
                .unwrap();
            let mutation = confirmed(outcome).mutation;
            assert_eq!(mutation.changed, changed);
            assert_eq!(mutation.record.timezone.as_ref(), "Europe/London");
            assert_eq!(mutation.record.published_at, old.published_at);
            assert_eq!(mutation.record.permalink(), old.permalink());
            let timeline = env
                .posts()
                .list_published(
                    crate::posts::PublishedPageRequest::first(
                        common::seed::TimelineOrder::Newest,
                        "20".parse().unwrap(),
                    ),
                    &common::visibility::ViewerIdentity::Anonymous,
                    common::time::UtcInstant::now(),
                )
                .await
                .unwrap();
            assert_eq!(
                timeline.iter().map(|row| row.post_id).collect::<Vec<_>>(),
                vec![old.post_id, earlier.post_id]
            );
        }
        let page = env
            .posts()
            .list_post_revision_history(owner, old.post_id, None, "20".parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(page.revisions.len(), 1);
        let detail = env
            .posts()
            .get_post_revision_detail(owner, old.post_id, page.revisions[0].revision_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.revision.timezone.as_ref(), "US/Eastern");
        assert_eq!(detail.revision.published_at, old.published_at);

        // Every independent revision producer must carry the locked zone snapshot.
        for action in 0..5 {
            let posts = env.posts();
            let post_id = old.post_id;
            let snapshot = posts
                .resolve_post_selection(
                    owner,
                    &crate::posts::PostSelectionIntent::Explicit(vec![post_id]),
                )
                .await
                .unwrap();
            confirmed(
                env.write_scope()
                    .run(move |tx| {
                        Box::pin(async move {
                            let now = common::time::UtcInstant::now();
                            match action {
                                0 => posts
                                    .set_post_tags(
                                        tx,
                                        post_id,
                                        owner,
                                        &["Timezone".parse().unwrap()],
                                    )
                                    .await
                                    .map_err(|e| sqlx::Error::Protocol(e.to_string())),
                                1 => posts
                                    .unpublish_post(tx, post_id, owner, now)
                                    .await
                                    .map(|_| ())
                                    .map_err(|e| sqlx::Error::Protocol(e.to_string())),
                                2 => posts
                                    .publish_post(tx, post_id, owner, now)
                                    .await
                                    .map(|_| ())
                                    .map_err(|e| sqlx::Error::Protocol(e.to_string())),
                                3 => posts
                                    .bulk_mutate_posts(
                                        tx,
                                        owner,
                                        &snapshot,
                                        &crate::posts::BulkPostOperation::ChangeAudience(vec![
                                            common::visibility::AudienceTarget::Subscribers,
                                        ]),
                                        now,
                                    )
                                    .await
                                    .map(|_| ())
                                    .map_err(|e| sqlx::Error::Protocol(e.to_string())),
                                _ => posts
                                    .soft_delete_post(tx, post_id, owner, now)
                                    .await
                                    .map(|_| ())
                                    .map_err(|e| sqlx::Error::Protocol(e.to_string())),
                            }
                        })
                    })
                    .await
                    .unwrap(),
            );
        }
        let page = env
            .posts()
            .list_post_revision_history(owner, old.post_id, None, "20".parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(page.revisions.len(), 6);
        for revision in &page.revisions[..5] {
            let snapshot = env
                .posts()
                .get_post_revision_detail(owner, old.post_id, revision.revision_id)
                .await
                .unwrap()
                .unwrap()
                .revision;
            assert_eq!(snapshot.timezone.as_ref(), "Europe/London");
        }
        let current = env
            .posts()
            .get_current_revision_summary(owner, old.post_id, common::time::UtcInstant::now())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.timezone.as_ref(), "Europe/London");

        let bulk_deleted = SeedRawPost::new(owner)
            .timezone("US/Eastern".parse().unwrap())
            .draft()
            .seed(env.posts(), env.write_scope())
            .await;
        let posts = env.posts();
        let snapshot = posts
            .resolve_post_selection(
                owner,
                &crate::posts::PostSelectionIntent::Explicit(vec![bulk_deleted.post_id]),
            )
            .await
            .unwrap();
        confirmed(
            env.write_scope()
                .run(move |tx| {
                    Box::pin(async move {
                        posts
                            .bulk_mutate_posts(
                                tx,
                                owner,
                                &snapshot,
                                &crate::posts::BulkPostOperation::Delete,
                                common::time::UtcInstant::now(),
                            )
                            .await
                    })
                })
                .await
                .unwrap(),
        );
        let history = env
            .posts()
            .list_post_revision_history(owner, bulk_deleted.post_id, None, "20".parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(history.revisions.len(), 1);
        let prior = env
            .posts()
            .get_post_revision_detail(
                owner,
                bulk_deleted.post_id,
                history.revisions[0].revision_id,
            )
            .await
            .unwrap()
            .unwrap()
            .revision;
        assert_eq!(prior.timezone.as_ref(), "US/Eastern");
        assert!(prior.published_at.is_none());
        assert!(prior.deleted_at.is_none());
    }

    #[test]
    fn rendered_title_presence_requires_exact_title_correspondence() {
        let title = Some(parse_post_title("title"));
        let rendered = Some(common::test_support::rendered_post_title("title"));

        assert!(validate_rendered_title_presence(title.as_ref(), rendered.as_ref()).is_ok());
        assert!(validate_rendered_title_presence(None, None).is_ok());
        assert!(validate_rendered_title_presence(title.as_ref(), None).is_err());
        assert!(validate_rendered_title_presence(None, rendered.as_ref()).is_err());
    }

    #[test]
    fn publication_state_projects_publish_update() {
        let at = parse_utc_instant("2026-11-01T05:30:00Z");

        for (state, expected) in [
            (PublicationState::Draft, PublishUpdate::Unpublish),
            (
                PublicationState::Scheduled(at),
                PublishUpdate::Publish { at: Some(at) },
            ),
            (
                PublicationState::Published(at),
                PublishUpdate::Publish { at: Some(at) },
            ),
        ] {
            assert_eq!(PublishUpdate::from(state), expected);
        }
    }

    #[test]
    fn permalink_formats_username_date_and_slug() {
        let post = PostRecord {
            timezone: common::time::PublicationTimezone::utc(),
            author_display_name: None,
            post_id: PostId::from(1),
            user_id: UserId::from(1),
            author_username: parse_username("author"),
            title: Some(parse_post_title("My Title")),
            rendered_title: None,
            slug: parse_slug("hello-world"),
            body: parse_post_body("My body"),
            format: PostFormat::Markdown,
            rendered_html: rendered_html("<p>My body</p>"),
            created_at: parse_utc_instant("2026-04-12T08:30:00Z"),
            updated_at: parse_utc_instant("2026-04-12T08:30:00Z"),
            published_at: Some(parse_utc_instant("2026-04-12T08:30:00Z")),
            deleted_at: None,
            summary: None,
            tags: vec![],
        };

        assert_eq!(post.permalink().as_ref(), "/~author/2026/04/12/hello-world");
    }

    fn mk_tag(post_id: PostId, tag_id: TagId, slug: &str, display: &str) -> PostTag {
        PostTag {
            post_id,
            tag_id,
            tag_slug: slug.parse().unwrap(),
            tag_display: parse_tag_label(display),
        }
    }

    fn etag_post() -> PostRecord {
        let t = parse_utc_instant("1970-01-12T13:46:40Z");
        PostRecord {
            timezone: PublicationTimezone::utc(),
            author_display_name: None,
            post_id: PostId::from(1),
            user_id: UserId::from(1),
            author_username: parse_username("alice"),
            title: Some(parse_post_title("Title")),
            rendered_title: Some(rendered_post_title("Title")),
            slug: parse_slug("my-post"),
            body: parse_post_body("Body text."),
            format: PostFormat::Org,
            rendered_html: rendered_html("<p>Body text.</p>"),
            created_at: t,
            updated_at: t,
            published_at: Some(t),
            deleted_at: None,
            summary: Some(parse_post_summary("Summary")),
            tags: vec![
                mk_tag(PostId::from(1), TagId::from(1), "rust", "Rust"),
                mk_tag(PostId::from(1), TagId::from(2), "emacs", "Emacs"),
            ],
        }
    }

    #[test]
    fn content_etag_is_quoted_sha256() {
        let e = etag_post().content_etag(&[]);
        let hex = e
            .strip_prefix("\"sha256-")
            .and_then(|s| s.strip_suffix('"'))
            .expect("etag is a quoted sha256- token");
        assert_eq!(hex.len(), 64);
        assert!(
            hex.chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        );
    }

    #[test]
    fn content_etag_is_deterministic() {
        assert_eq!(etag_post().content_etag(&[]), etag_post().content_etag(&[]));
    }

    #[test]
    fn content_etag_changes_with_audience_but_not_audience_order() {
        let post = etag_post();
        let union = [
            AudienceTarget::Subscribers,
            AudienceTarget::Named(AudienceId::from(7)),
            AudienceTarget::Public,
        ];
        let reordered = [
            AudienceTarget::Public,
            AudienceTarget::Subscribers,
            AudienceTarget::Named(AudienceId::from(7)),
        ];

        assert_ne!(
            post.content_etag(&[]),
            post.content_etag(&[AudienceTarget::Public])
        );
        assert_eq!(
            post.content_etag(&[]),
            post.content_etag(&[AudienceTarget::Private]),
            "the empty stored target set uses the wire's canonical private projection",
        );
        assert_eq!(post.content_etag(&union), post.content_etag(&reordered));
    }

    #[test]
    fn content_etag_ignores_noncanonical_identity_and_timestamps() {
        // Nothing outside the canonical content fields moves the validator.
        let e = etag_post().content_etag(&[]);
        let later = parse_utc_instant("1970-04-15T04:00:00Z");
        let mut p = etag_post();
        p.post_id = PostId::from(999);
        p.user_id = UserId::from(42);
        p.created_at = later;
        p.updated_at = later;
        p.rendered_html = rendered_html("<p>totally different</p>");
        p.tags = vec![
            mk_tag(PostId::from(999), TagId::from(55), "rust", "Rust"),
            mk_tag(PostId::from(999), TagId::from(56), "emacs", "Emacs"),
        ];
        assert_eq!(p.content_etag(&[]), e);
    }

    #[test]
    fn content_etag_changes_on_each_content_field() {
        let e = etag_post().content_etag(&[]);
        let flip = |f: &dyn Fn(&mut PostRecord)| {
            let mut p = etag_post();
            f(&mut p);
            p.content_etag(&[])
        };
        assert_ne!(flip(&|p| p.title = Some(parse_post_title("Other"))), e);
        assert_ne!(flip(&|p| p.title = None), e);
        assert_ne!(flip(&|p| p.slug = parse_slug("other-slug")), e);
        assert_ne!(flip(&|p| p.body = parse_post_body("Different body.")), e);
        assert_ne!(flip(&|p| p.summary = Some(parse_post_summary("Other"))), e);
        assert_ne!(flip(&|p| p.summary = None), e);
        assert_ne!(flip(&|p| p.format = PostFormat::Markdown), e);
        assert_ne!(
            flip(&|p| p.tags = vec![
                mk_tag(PostId::from(1), TagId::from(1), "rust", "Rust"),
                mk_tag(PostId::from(1), TagId::from(2), "lisp", "Lisp"),
            ]),
            e
        );
        assert_ne!(flip(&|p| p.published_at = None), e);
        // A reschedule between two non-draft instants is a content change (#2316).
        assert_ne!(
            flip(&|p| p.published_at = Some(parse_utc_instant("1970-04-15T04:00:00Z"))),
            e
        );
    }
}
