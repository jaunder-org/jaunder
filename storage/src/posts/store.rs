//! Generic storage implementation for posts.

use std::collections::BTreeSet;

use futures_util::TryStreamExt;

use async_trait::async_trait;
use sqlx::{AssertSqlSafe, Database, Decode, Encode, Executor, Pool, QueryBuilder, Result, Type};

use crate::InstanceId;
use crate::backend::Backend;
use crate::media_ownership::ProvenLocalMediaRefs;
use crate::posts::BulkPostMutationEvidence;
use crate::posts::cursors::{
    CollectionCursor, DraftPostCursor, PostRevisionCursor, PublishedPageRequest,
    ScheduledPostCursor,
};
use crate::posts::errors::{CreatePostError, ListByTagError, TaggingError, UpdatePostError};
use crate::posts::lifecycle;
use crate::posts::lifecycle::{DecodeRawRow, RevisionDetailRow, RevisionMetadataRow};
use crate::posts::management::{
    BulkPostMutationError, BulkPostOperation, BulkSelectionTarget, ManagedPostRow,
    ManagementSelectionSnapshot, PostManagementAudienceFilter, PostManagementPage,
    PostManagementRequest, PostManagementStateFilter, PostSelectionIntent,
    ResolvePostSelectionError, StoredPostSearchPattern,
};
use crate::posts::media;
use crate::posts::media::{
    MediaReferenceEvidence, MediaReferenceSnapshot, PersistedMediaReference, PersistedMediaSubject,
};
use crate::posts::models::{
    CreatePostInput, CreatedPost, CurrentPostRevisionSummary, POST_RECORD_COLUMNS, PermalinkDate,
    PermalinkDateText, PostMutation, PostRecord, PostRevisionDetail, PostRevisionPage,
    PostRevisionRecord, PostRevisionTag, UpdatePostInput,
};
use crate::posts::public_presentation::{CONTENT_LICENSE_COLUMN, PublicPresentationPostRecord};
use crate::posts::search::{PostMutationVersion, PostSearchBackfillCandidate};
use crate::posts::syndication::{self, FeedAffectingPostTags, GoLivePost};
use crate::posts::tags;
use crate::posts::tags::{PostTag, TagRecord};
use crate::posts::visibility;
use crate::sql::{Exists, QueryBuilderStorageExt, QueryStorageExt, RowCount};
use crate::write_scope::WriteTransaction;
use common::idempotency_key::IdempotencyKey;
use common::ids::{AudienceId, ChannelId, PostId, RevisionId, UserId};
use common::media::{
    ContentHash, Filename, MediaRef, MediaReferenceForm, MediaReferenceKind, MediaSource,
};
use common::pagination::{PageSize, RowLimit};
use common::permalink_route::PermalinkRoute;
use common::post_summary::PostSummary;
use common::post_title::PostTitle;
use common::render::PostFormat;
use common::render::RenderedPostTitle;
use common::slug::Slug;
use common::tag::{Tag, TagLabel};
use common::time::{PublicationTimezone, UtcInstant};
use common::username::Username;
use common::visibility::{AudienceTarget, SubscriberRef, TargetKind, ViewerIdentity};

use host::{
    error::{InternalError, InternalResult},
    feed::FeedPath,
};

// ---------------------------------------------------------------------------
// Cursor + effectful post orchestration
//
// Cursor (de)serialization plus the effectful read/tag helpers shared by
// `web`'s `#[server]` bodies and the `server` crate's public projector. They
// take `&dyn PostStorage`/`PostRecord`/`PublishedPageRequest` — storage abstractions the
// `host` floor cannot name — so they home here in `storage`, returning
// `host::error::InternalError` where fallible.
// ---------------------------------------------------------------------------

/// The shared public-permalink lookup used by both the `get_post` server fn and
/// the non-reactive public projector.
///
/// Validates the date, then does the visibility-filtered store lookup for
/// `viewer`. The caller maps the record to an `AuthoredPost` with its own
/// `is_author` (the projector always anonymous → `false`; the server fn derives
/// it from the session), so there is one query and no drift between the two
/// public surfaces.
///
/// # Errors
///
/// Returns a storage error if the permalink lookup fails. The date is already a
/// valid calendar date by construction ([`PermalinkDate`]), so there is no
/// in-function date guard.
pub async fn fetch_post_record(
    posts: &dyn PostStorage,
    viewer: &ViewerIdentity,
    username: &Username,
    date: PermalinkDate,
    slug: &Slug,
    now: UtcInstant,
) -> InternalResult<Option<PublicPresentationPostRecord>> {
    posts
        .get_post_by_permalink(username, date, slug, viewer, now)
        .await
        .map_err(InternalError::storage)
}

/// Applies the `TagNotFound → empty` business rule to a by-tag listing result:
/// a missing tag yields an empty page (not an error), while a real storage
/// failure propagates.
///
/// # Errors
///
/// Returns a storage error if the underlying listing failed for any reason
/// other than a missing tag.
pub fn list_by_tag_rows(
    result: Result<Vec<PublicPresentationPostRecord>, ListByTagError>,
) -> InternalResult<Vec<PublicPresentationPostRecord>> {
    match result {
        Ok(rows) => Ok(rows),
        Err(ListByTagError::TagNotFound) => Ok(Vec::new()),
        Err(ListByTagError::Internal(e)) => Err(InternalError::storage(e)),
    }
}

/// The bounded result of resolving a User-omitting Post permalink alias.
///
/// A bare date-and-slug identity is only unique within one User. The resolver
/// therefore returns the Username only when exactly one active Post visible to
/// an anonymous viewer qualifies; it never exposes candidate rows for an
/// ambiguous alias.
#[derive(Debug)]
pub enum PostPermalinkAliasMatch {
    /// No anonymously visible active Post has the requested date and slug.
    Missing,
    /// The Username of the exactly one anonymously visible active Post with the requested date and slug.
    Unique(Username),
    /// More than one anonymously visible active Post has the requested date and slug.
    Ambiguous,
}

#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
#[async_trait]
pub trait PostStorage: Send + Sync {
    /// Reserves a durable numeric ID for rendering before a Post write starts.
    /// A failed create may leave an unused ID, just like a rolled-back sequence.
    async fn reserve_post_id(&self, transaction: &mut WriteTransaction) -> Result<PostId>;

    /// Reserves a bounded batch in one short transaction before rendering.
    /// No rendering occurs while this transaction holds a write lock.
    async fn reserve_post_ids(
        &self,
        transaction: &mut WriteTransaction,
        count: usize,
    ) -> Result<Vec<PostId>> {
        if count > 256 {
            return Err(sqlx::Error::Protocol(
                "Post ID reservation batch exceeds 256".to_owned(),
            ));
        }
        let mut ids = Vec::with_capacity(count);
        for _ in 0..count {
            ids.push(self.reserve_post_id(transaction).await?);
        }
        Ok(ids)
    }

    /// Creates a new post at `now`.
    ///
    /// A keyed create uses `now` both to retire an expired mapping in this
    /// transaction and to establish the replacement mapping's replay window.
    /// The returned expiry observation is not telemetry until the caller's
    /// transaction has been confirmed committed.
    async fn create_post(
        &self,
        transaction: &mut WriteTransaction,
        input: &CreatePostInput,
        now: UtcInstant,
    ) -> Result<CreatedPost, CreatePostError>;

    /// Creates a post and materializes its author's resolver-proven local media
    /// records within the same transaction.
    async fn create_post_with_proven_local_media(
        &self,
        transaction: &mut WriteTransaction,
        input: &CreatePostInput,
        now: UtcInstant,
        local_media: &ProvenLocalMediaRefs,
    ) -> Result<CreatedPost, CreatePostError>;

    /// Creates `inputs.len()` posts in an existing write transaction, returning their new
    /// ids in input order. All-or-nothing: any failure (e.g. a slug conflict on
    /// one row) rolls the whole batch back and nothing persists. An empty slice
    /// is a no-op.
    async fn create_posts(
        &self,
        transaction: &mut WriteTransaction,
        inputs: &[CreatePostInput],
    ) -> Result<Vec<PostId>, CreatePostError>;

    /// Returns the `post_id` a durable `(user_id, key)` idempotency pair maps to.
    async fn post_id_for_idempotency_key(
        &self,
        user_id: UserId,
        key: &IdempotencyKey,
    ) -> Result<Option<PostId>, sqlx::Error>;

    /// Fetches a post by its ID, applying the viewer-resolution filter: the post
    /// is returned only if `viewer` is the author or a targeted audience admits
    /// them. See ADR-0020.
    async fn get_post_by_id(
        &self,
        post_id: PostId,
        viewer: &ViewerIdentity,
    ) -> Result<Option<PostRecord>>;

    /// Lists immutable owner history across every owned Post, newest revision ID
    /// first. The owner bind is part of the storage query so this cannot become a
    /// web-only authorization check.
    async fn list_owned_revision_history(
        &self,
        user_id: UserId,
        cursor: Option<PostRevisionCursor>,
        page_size: PageSize,
    ) -> Result<PostRevisionPage>;

    /// Lists immutable owner history for one Post, including a Deleted Post.
    /// A missing or foreign Post returns `None`; callers deliberately map that
    /// absence to the same public error as a missing revision.
    async fn list_post_revision_history(
        &self,
        user_id: UserId,
        post_id: PostId,
        cursor: Option<PostRevisionCursor>,
        page_size: PageSize,
    ) -> Result<Option<PostRevisionPage>>;

    /// Returns the current owner-visible history heading, including a Deleted
    /// Post. Lifecycle is derived against the supplied request clock.
    async fn get_current_revision_summary(
        &self,
        user_id: UserId,
        post_id: PostId,
        now: UtcInstant,
    ) -> Result<Option<CurrentPostRevisionSummary>>;

    /// Returns one complete immutable snapshot only when both the Post and
    /// revision belong to `user_id`. The exact triple is bound in SQL.
    async fn get_post_revision_detail(
        &self,
        user_id: UserId,
        post_id: PostId,
        revision_id: RevisionId,
    ) -> Result<Option<PostRevisionDetail>>;

    /// Lists one bounded owner-only management page with all filters applied in storage.
    async fn list_managed_posts(
        &self,
        user_id: UserId,
        request: &PostManagementRequest,
    ) -> Result<PostManagementPage>;

    /// Resolves explicit IDs or every currently matching row into an immutable snapshot.
    async fn resolve_post_selection(
        &self,
        user_id: UserId,
        intent: &PostSelectionIntent,
    ) -> std::result::Result<ManagementSelectionSnapshot, ResolvePostSelectionError>;

    /// Applies one exact snapshot in the caller's write transaction.
    async fn bulk_mutate_posts(
        &self,
        transaction: &mut WriteTransaction,
        user_id: UserId,
        snapshot: &ManagementSelectionSnapshot,
        operation: &BulkPostOperation,
        now: UtcInstant,
    ) -> std::result::Result<BulkPostMutationEvidence, BulkPostMutationError>;

    /// Fetches a post by its public permalink components, applying the
    /// viewer-resolution filter. See ADR-0020.
    ///
    /// `now` gates scheduled posts: a post with `published_at > now` is
    /// future-dated and stays invisible on this public surface until its time.
    async fn get_post_by_permalink(
        &self,
        username: &Username,
        date: PermalinkDate,
        slug: &Slug,
        viewer: &ViewerIdentity,
        now: UtcInstant,
    ) -> Result<Option<PublicPresentationPostRecord>>;

    /// Resolves a stored historical User-qualified permalink to the target
    /// Post's current canonical route, applying anonymous public visibility.
    async fn resolve_historical_post_permalink_alias(
        &self,
        username: &Username,
        date: PermalinkDate,
        slug: &Slug,
        now: UtcInstant,
    ) -> Result<Option<PermalinkRoute>>;

    /// Resolves a User-omitting public permalink alias across all Users.
    ///
    /// This lookup is intrinsically anonymous: it applies the same active
    /// lifecycle and [`ViewerIdentity::Anonymous`] audience predicates as a
    /// public permalink lookup, then distinguishes no qualifying row, exactly
    /// one row, and multiple rows. Implementations query at most two rows, so
    /// ambiguity never depends on storage ordering or exposes an unbounded
    /// candidate collection.
    async fn resolve_post_permalink_alias(
        &self,
        date: PermalinkDate,
        slug: &Slug,
        now: UtcInstant,
    ) -> Result<PostPermalinkAliasMatch>;

    /// Fetches an author's own not-yet-live post by its canonical permalink.
    ///
    /// True drafts match the UTC date of `created_at`; scheduled posts match
    /// the UTC date of `published_at`. `now` separates scheduled posts
    /// (`published_at > now`) from posts already live on the public surface.
    async fn get_unpublished_post_by_permalink(
        &self,
        user_id: UserId,
        date: PermalinkDate,
        slug: &Slug,
        now: UtcInstant,
    ) -> Result<Option<PostRecord>>;

    /// Updates a post and creates a new revision.
    ///
    /// # Errors
    ///
    /// Returns [`UpdatePostError::NotFound`] if the post doesn't exist, or
    /// [`UpdatePostError::Unauthorized`] if the editor isn't the owner.
    async fn update_post(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        editor_user_id: UserId,
        input: &UpdatePostInput,
    ) -> Result<PostMutation, UpdatePostError>;

    /// Updates a post and materializes its editor's resolver-proven local media
    /// records within the same transaction.
    async fn update_post_with_proven_local_media(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        editor_user_id: UserId,
        input: &UpdatePostInput,
        local_media: &ProvenLocalMediaRefs,
    ) -> Result<PostMutation, UpdatePostError>;

    /// Publishes a draft through the owner-checked revision transaction,
    /// returning locked old/new mutation evidence. A post that is already
    /// published is returned unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`UpdatePostError::NotFound`] if the post does not exist or is
    /// soft-deleted, or [`UpdatePostError::Unauthorized`] if `user_id` does not
    /// own it.
    async fn publish_post(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<PostMutation, UpdatePostError>;

    /// Marks an owned live post as deleted through the revision transaction,
    /// returning locked old/new mutation evidence.
    ///
    /// # Errors
    ///
    /// Returns [`UpdatePostError::NotFound`] if the post does not exist or is
    /// already soft-deleted, or [`UpdatePostError::Unauthorized`] if `user_id`
    /// does not own it.
    async fn soft_delete_post(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<PostMutation, UpdatePostError>;

    /// Reverts a live post owned by `user_id` to draft status, returning locked
    /// old/new mutation evidence.
    ///
    /// # Errors
    ///
    /// Returns [`UpdatePostError::NotFound`] if the post does not exist or is
    /// soft-deleted, or [`UpdatePostError::Unauthorized`] if `user_id` does not
    /// own its live row.
    async fn unpublish_post(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<PostMutation, UpdatePostError>;

    /// Lists published posts for a specific user in the requested publication chronology,
    /// applying the viewer-resolution filter. See ADR-0020.
    ///
    /// `now` gates scheduled posts (`published_at > now`) off this public
    /// surface until their time.
    // Explicit `'a` for `mockall::automock` — see `list_published_by_user`.
    async fn list_published_by_user<'a>(
        &self,
        username: &Username,
        page: PublishedPageRequest<'a>,
        viewer: &ViewerIdentity,
        now: UtcInstant,
    ) -> Result<Vec<PublicPresentationPostRecord>>;

    /// Lists all published posts across the entire site in the requested
    /// publication chronology, applying the viewer-resolution filter.
    async fn list_published<'a>(
        &self,
        page: PublishedPageRequest<'a>,
        viewer: &ViewerIdentity,
        now: UtcInstant,
    ) -> Result<Vec<PublicPresentationPostRecord>>;

    /// Lists draft posts for a specific user.
    ///
    /// This is the author's "not-yet-live" surface: it returns true drafts
    /// (`published_at IS NULL`) **and** scheduled posts (`published_at > now`),
    /// so a future-dated post — invisible on every public surface until its
    /// time — stays visible to its own author. `now` gates which posts count
    /// as not-yet-live.
    // Explicit `'a` for `mockall::automock` — see `list_published_by_user`.
    async fn list_drafts_by_user<'a>(
        &self,
        user_id: UserId,
        cursor: Option<&'a DraftPostCursor>,
        limit: RowLimit,
        now: UtcInstant,
    ) -> Result<Vec<PostRecord>>;

    /// Lists the authenticated author's scheduled posts only.
    ///
    /// Scheduled posts have a non-NULL `published_at` strictly greater than
    /// explicit `now`. True drafts, live posts, soft-deleted posts, and posts
    /// owned by other users are excluded. Results are ordered by
    /// `published_at ASC, post_id ASC`.
    // Explicit `'a` for `mockall::automock` — see `list_published_by_user`.
    async fn list_scheduled_by_user<'a>(
        &self,
        user_id: UserId,
        cursor: Option<&'a ScheduledPostCursor>,
        limit: RowLimit,
        now: UtcInstant,
    ) -> Result<Vec<PostRecord>>;

    /// Lists all of a user's non-soft-deleted posts (drafts + published)
    /// ordered by `updated_at DESC, post_id DESC` for the `AtomPub` Collection
    /// surface. Tags are hydrated.
    // Explicit `'a` for `mockall::automock` — see `list_published_by_user`.
    async fn list_collection_by_user<'a>(
        &self,
        user_id: UserId,
        cursor: Option<&'a CollectionCursor>,
        limit: RowLimit,
    ) -> Result<Vec<PostRecord>>;

    /// Makes the post's tags equal `desired`, in one transaction (#771, ADR-0092).
    ///
    /// The read, the diff and the writes all happen under a single write-lock
    /// acquisition, so a fan-out of N tags costs one acquisition rather than N.
    /// Tags already present with the same slug are left physically untouched, so
    /// the stored `tag_display` casing is preserved; an unchanged set writes
    /// nothing at all.
    ///
    /// An empty `desired` **clears** the post's tags — it is not a no-op.
    ///
    /// `desired` is **unbounded at this layer**: storage stays policy-free, so
    /// the per-post tag cap lives in `common::tag` with the rest of tag policy
    /// rather than being re-asserted here. ADR-0092's "capped by construction"
    /// is therefore enforced at the callers — both production front-ends, web
    /// and `AtomPub`, route their input through `parse_and_validate_tags`, so
    /// no production path can hand this method an unbounded set. A larger set
    /// is executed faithfully; it is simply not reachable outside tests.
    ///
    /// [`TaggingError::PostNotFound`] if the post does not exist or is
    /// soft-deleted, and [`TaggingError::Unauthorized`] if `user_id` does not
    /// own it.
    async fn set_post_tags(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        desired: &[TagLabel],
    ) -> Result<(), TaggingError>;

    /// Lists published posts carrying a tag in the requested publication chronology.
    async fn list_posts_by_tag<'a>(
        &self,
        tag_slug: &Tag,
        page: PublishedPageRequest<'a>,
        viewer: &ViewerIdentity,
        now: UtcInstant,
    ) -> Result<Vec<PublicPresentationPostRecord>, ListByTagError>;

    /// Lists published posts for a user carrying a tag in the requested
    /// publication chronology.
    async fn list_user_posts_by_tag<'a>(
        &self,
        user_id: UserId,
        tag_slug: &Tag,
        page: PublishedPageRequest<'a>,
        viewer: &ViewerIdentity,
        now: UtcInstant,
    ) -> Result<Vec<PublicPresentationPostRecord>, ListByTagError>;

    /// Returns tag records whose slug begins with `prefix` (case-insensitive
    /// on the slug). An empty / `None` prefix returns all tags, alphabetically,
    /// up to `limit`.
    // Explicit `'a` for `mockall::automock` — see `list_published_by_user`.
    async fn list_tags<'a>(
        &self,
        prefix: Option<&'a str>,
        limit: RowLimit,
    ) -> Result<Vec<TagRecord>>;

    /// Lists published posts matching `surface`, applying the
    /// [`HybridWindow`](host::feed::HybridWindow) selection rule (union of
    /// "the most recent `min_items` items" and "all items published within the
    /// last `min_days`"). Results are ordered by `published_at DESC`.
    ///
    /// `now` is passed in so callers can supply a deterministic clock in
    /// tests. Posts with `published_at > now` (future-dated) are excluded.
    async fn list_published_in_window(
        &self,
        surface: &common::feed::FeedSurface,
        window: &host::feed::HybridWindow,
        now: UtcInstant,
        viewer: &ViewerIdentity,
    ) -> Result<Vec<syndication::SyndicationPostRecord>>;

    /// Returns the complete tag union for all currently feed-visible Posts by one User.
    async fn feed_affecting_post_tags_for_user(
        &self,
        transaction: &mut WriteTransaction,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<Option<FeedAffectingPostTags>>;

    /// Lists posts that crossed into "live" within the window `(after, upto]`
    /// (exclusive lower, inclusive upper): `published_at > after AND
    /// published_at <= upto AND deleted_at IS NULL`. Each [`GoLivePost`] carries
    /// its author username and tag slugs so the feed worker can fan out to the
    /// affected feed surfaces. Drives the steady-state go-live pass.
    async fn list_posts_gone_live_between(
        &self,
        after: UtcInstant,
        upto: UtcInstant,
    ) -> Result<Vec<GoLivePost>>;

    /// Returns the URLs of cached feeds whose surface has a live post
    /// (`published_at <= now`, not deleted) strictly newer than the feed's own
    /// `generated_at` — i.e. cached feeds that missed a go-live while the worker
    /// was down. Drives the feed-relative startup catch-up.
    async fn feed_urls_needing_catchup(&self, now: UtcInstant) -> Result<Vec<FeedPath>>;

    /// Reads a post's audience targeting as a [`Vec<AudienceTarget>`], for
    /// pre-selecting the editor's audience picker.
    ///
    /// Owner-only: this performs no viewer resolution and is intended to be
    /// called for a post the caller already owns. Maps each `post_audiences`
    /// row back to its [`AudienceTarget`] (`public` → [`AudienceTarget::Public`],
    /// `subscribers` → [`AudienceTarget::Subscribers`], `named` →
    /// [`AudienceTarget::Named`]); a post with no rows yields an empty vec
    /// (equivalent to [`AudienceTarget::Private`]). See ADR-0020.
    async fn get_post_audiences(&self, post_id: PostId) -> Result<Vec<AudienceTarget>>;

    /// Loads a bounded exact-reference snapshot for a media identity.
    ///
    /// `has_unexamined_references` reports the sentinel row, which remains live
    /// because it receives no foreign evidence.
    async fn list_media_references(&self, media: &MediaRef) -> Result<MediaReferenceSnapshot>;

    async fn list_posts_referencing_media(
        &self,
        user_id: UserId,
        media: &MediaRef,
        current_instance_id: &InstanceId,
        evidence: &MediaReferenceEvidence,
    ) -> Result<Vec<PostId>>;
}
/// Backend-specific divergence for [`PostStore`].
///
/// SQL fragments and transaction hooks isolate the backend differences:
/// [`TAGS_SUBQUERY`][PostDialect::TAGS_SUBQUERY] (`SQLite`
/// `json_group_array` vs Postgres `json_agg`/`::text`), canonical and alias
/// permalink-date predicates (`SQLite` `date(COALESCE(...))` vs Postgres
/// `date(COALESCE(...) AT TIME ZONE 'UTC') = $n::date`), and lifecycle row
/// locking/media serialization. Shared lifecycle policy and portable SQL stay
/// on this module rather than being copied into both dialects.
///
/// The transaction-bearing update and tag mutations remain monomorphised per
/// backend because their transaction/locking shapes diverge (ADR-0019,
/// ADR-0021). Everything else is shared on [`PostStore`].
#[async_trait]
pub trait PostDialect: Backend {
    /// Atomic reservation outside a content write. `SQLite` uses a one-row
    /// allocator; `PostgreSQL` uses the existing `posts.post_id` sequence.
    const RESERVE_POST_ID_SQL: &'static str;
    /// Correlated JSON tag-aggregation subquery (on `p.post_id`) spelled in
    /// this backend's JSON dialect, yielding a `text` column.
    ///
    /// Both dialects order the aggregate by `t.tag_slug`, which is what makes
    /// [`PostRecord::tags`] slug-ordered (#772). Postgres spells it
    /// `ORDER BY t.tag_slug COLLATE "C"`: its default collation comes from the
    /// cluster locale and disagrees with `SQLite`'s BINARY on the hyphens and
    /// digits in the slug alphabet, so the `COLLATE` is what makes the two
    /// backends agree. Keep the two constants in sync — asserted by
    /// `tags_subquery_pins_slug_ordering_on_both_dialects`.
    const TAGS_SUBQUERY: &'static str;

    /// Correlated JSON aggregate of complete audience targets for one management row.
    const MANAGED_AUDIENCES_SUBQUERY: &'static str;

    /// Backend suffix that establishes the bulk snapshot writer lock.
    const BULK_LOCK_SUFFIX: &'static str;

    /// Predicate matching a post's canonical UTC permalink date —
    /// `COALESCE(published_at, created_at)` — against the bound `YYYY-MM-DD`
    /// string (`$3`), in this backend's date dialect.
    const PERMALINK_DATE_CLAUSE: &'static str;

    /// Predicate matching a post's canonical UTC permalink date against the
    /// alias query's `YYYY-MM-DD` bind (`$2`), in this backend's date dialect.
    ///
    /// The alias has no User bind, unlike [`Self::PERMALINK_DATE_CLAUSE`], so
    /// its date occupies a different placeholder position.
    const PERMALINK_ALIAS_DATE_CLAUSE: &'static str;

    /// Predicate matching a stored Historical Post Permalink Alias date against
    /// its `$3` canonical `YYYY-MM-DD` bind.
    const HISTORICAL_PERMALINK_DATE_CLAUSE: &'static str;

    /// Compares a current Post's canonical date with a Historical Post
    /// Permalink Alias source date when checking canonical precedence.
    const HISTORICAL_ALIAS_SHADOW_DATE_CLAUSE: &'static str;

    /// Deletes every `post_audiences` row for a post. Bind order: `post_id`.
    const DELETE_POST_AUDIENCES: &'static str;
    /// Inserts one `post_audiences` row, resolving the target-kind name to its
    /// `kind_id` via a subquery. Bind order: `post_id, audience_id, kind_name`.
    const INSERT_POST_AUDIENCE: &'static str;

    /// Loads the lifecycle state under this backend's writer discipline.
    ///
    /// `PostgreSQL` locks the row explicitly; `SQLite`'s write scope already holds
    /// its `BEGIN IMMEDIATE` writer lock.
    const LIFECYCLE_STATE_SQL: &'static str;

    /// Locks the single versioned projection-refresh checkpoint (`PostgreSQL`),
    /// or reads it under `SQLite`'s already-held `BEGIN IMMEDIATE` writer lock.
    const PROJECTION_REFRESH_PROGRESS_SQL: &'static str;

    /// Returns the complete post projection used as lifecycle mutation evidence.
    async fn fetch_lifecycle_post(
        conn: &mut Self::Connection,
        post_id: PostId,
    ) -> Result<PostRecord>;

    /// Serializes lifecycle revision capture with media deletion/reclamation.
    ///
    /// `SQLite`'s writer lock is sufficient. `PostgreSQL` locks the current media
    /// identities before revision rows copy those references.
    async fn lock_lifecycle_media_references(
        conn: &mut Self::Connection,
        post_id: PostId,
    ) -> Result<()>;

    /// Acquires the backend's transaction-scoped media locks in the stable order
    /// represented by `media`. `SQLite` already holds its single writer lock.
    async fn lock_media_references(
        conn: &mut Self::Connection,
        media: &BTreeSet<MediaRef>,
    ) -> Result<()>;

    /// Materializes `user_id`'s records from canonical source rows while the
    /// caller holds every identity's media lock. This SQL is portable; dialects
    /// supply only the locking discipline that establishes that precondition.
    async fn materialize_proven_local_media(
        conn: &mut Self::Connection,
        user_id: UserId,
        local_media: &ProvenLocalMediaRefs,
    ) -> Result<()>
    where
        for<'q> i64: Encode<'q, Self> + Type<Self>,
        for<'q> MediaSource: Encode<'q, Self> + Type<Self>,
        for<'q> &'q ContentHash: Encode<'q, Self> + Type<Self>,
        for<'q> &'q Filename: Encode<'q, Self> + Type<Self>,
        for<'c> &'c mut Self::Connection: Executor<'c, Database = Self>,
        Self::Arguments: sqlx::IntoArguments<Self>,
    {
        for media in local_media.media() {
            sqlx::query(
                "INSERT INTO media
                     (user_id, sha256, filename, source, content_type, size_bytes, source_url, created_at)
                 SELECT $1, m.sha256, m.filename, m.source, m.content_type, m.size_bytes,
                        m.source_url, m.created_at
                 FROM media m
                 WHERE m.source = $2 AND m.sha256 = $3 AND m.filename = $4
                 ORDER BY m.created_at, m.user_id
                 LIMIT 1
                 ON CONFLICT DO NOTHING",
            )
            .bind_storage(user_id)
            .bind_storage(media.source)
            .bind_storage(&media.sha256)
            .bind_storage(&media.filename)
            .execute(&mut *conn)
            .await?;
        }
        Ok(())
    }

    /// Serializes this `(user_id, key)` with competing creates and returns its
    /// durable mapping under a row lock. `SQLite` already holds its writer lock;
    /// `PostgreSQL` additionally takes a transaction-scoped advisory lock so an
    /// absent mapping is serialized too.
    async fn lock_idempotency_mapping(
        conn: &mut Self::Connection,
        user_id: UserId,
        key: &IdempotencyKey,
    ) -> sqlx::Result<Option<PostId>>;

    /// Deletes every `post_media` row for a post. Bind order: `post_id`.
    const DELETE_POST_MEDIA: &'static str;

    /// Updates a post and records a revision, returning locked old/new mutation
    /// evidence for its owning transaction.
    async fn update_post(
        transaction: &mut WriteTransaction,
        post_id: PostId,
        editor_user_id: UserId,
        input: &UpdatePostInput,
    ) -> Result<PostMutation, UpdatePostError>;

    /// Publishes a live owner's post, returning locked old/new mutation evidence.
    /// A matching current state is returned unchanged.
    async fn publish_post(
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<Option<PostMutation>, sqlx::Error>;

    /// Soft-deletes a live owner's row, returning locked old/new mutation
    /// evidence. `None` means ownership or liveness did not match.
    async fn soft_delete_post(
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<Option<PostMutation>, sqlx::Error>;

    /// Applies one exact bulk snapshot through fixed-count set-based writes.
    async fn bulk_mutate_posts(
        transaction: &mut WriteTransaction,
        user_id: UserId,
        snapshot: &ManagementSelectionSnapshot,
        operation: &BulkPostOperation,
        now: UtcInstant,
    ) -> std::result::Result<BulkPostMutationEvidence, BulkPostMutationError>;

    /// Reverts a live owner's publication state, returning locked old/new
    /// mutation evidence. A draft is returned unchanged.
    async fn unpublish_post(
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<Option<PostMutation>, sqlx::Error>;

    /// Reconcile an active owner's post tags to `desired` in one transaction.
    /// Monomorphised because the **serialization** differs: `SQLite` opens
    /// `BEGIN IMMEDIATE`, `PostgreSQL` locks the post row with `FOR UPDATE`
    /// (ADR-0019, ADR-0021). The statements it issues are shared, not
    /// per-dialect (#876).
    async fn set_post_tags(
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        desired: &[TagLabel],
    ) -> Result<(), TaggingError>;
    /// Reads one bounded legacy batch after `cursor` for search derivation.
    async fn list_post_search_backfill_candidates(
        pool: &Pool<Self>,
        cursor: Option<PostId>,
        limit: RowLimit,
    ) -> Result<Vec<(PostId, Option<PostTitle>, Slug, PostMutationVersion)>>;

    /// Applies one search-projection batch only where the observed mutation version is current.
    async fn apply_post_search_backfill(
        pool: &Pool<Self>,
        candidates: &[PostSearchBackfillCandidate],
    ) -> Result<()>;

    /// Inserts a deduplicated `post_media` batch in one statement.
    async fn insert_post_media_rows(
        conn: &mut Self::Connection,
        rows: BTreeSet<(PostId, MediaRef, MediaReferenceKind, MediaReferenceForm)>,
    ) -> Result<()>;
    /// Lists the owner's retained references after excluding evidence proved foreign for
    /// `current_instance_id`. Dynamic evidence binds require a concrete `SQLx` dialect.
    async fn list_posts_referencing_media(
        pool: &Pool<Self>,
        user_id: UserId,
        media: &MediaRef,
        current_instance_id: &InstanceId,
        evidence: &MediaReferenceEvidence,
    ) -> Result<Vec<PostId>>;
}

/// Generic [`PostStorage`] backed by any [`PostDialect`] database.
///
/// Every read and the non-transactional shared mutations live here, splicing
/// [`PostDialect::TAGS_SUBQUERY`], [`PostDialect::PERMALINK_DATE_CLAUSE`], and
/// [`PostDialect::PERMALINK_ALIAS_DATE_CLAUSE`] into otherwise-identical SQL;
/// the transaction-bearing mutations delegate to [`PostDialect`]. See
/// ADR-0019.
pub struct PostStore<DB: Database> {
    pool: Pool<DB>,
}

impl<DB: Database> PostStore<DB> {
    #[must_use]
    pub fn new(pool: Pool<DB>) -> Self {
        Self { pool }
    }
}

fn push_management_audience_target<DB>(
    query: &mut QueryBuilder<DB>,
    kind: TargetKind,
    audience_id: Option<AudienceId>,
) where
    DB: Database,
    for<'q> TargetKind: Encode<'q, DB> + Type<DB>,
    for<'q> AudienceId: Encode<'q, DB> + Type<DB>,
{
    query
        .push(" AND EXISTS (SELECT 1 FROM post_audiences pa JOIN target_kinds tk ON tk.kind_id = pa.target_kind_id WHERE pa.post_id = p.post_id AND tk.name = ")
        .push_storage_bind(kind);
    if let Some(audience_id) = audience_id {
        query
            .push(" AND pa.audience_id = ")
            .push_storage_bind(audience_id);
    } else {
        query.push(" AND pa.audience_id IS NULL");
    }
    query.push(")");
}

fn push_management_predicates<DB>(
    query: &mut QueryBuilder<DB>,
    user_id: UserId,
    request: &PostManagementRequest,
    include_cursor: bool,
) where
    DB: Database,
    for<'q> UserId: Encode<'q, DB> + Type<DB>,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'q> PostId: Encode<'q, DB> + Type<DB>,
    for<'q> TargetKind: Encode<'q, DB> + Type<DB>,
    for<'q> AudienceId: Encode<'q, DB> + Type<DB>,
    for<'q> StoredPostSearchPattern: Encode<'q, DB> + Type<DB>,
{
    query
        .push("p.user_id = ")
        .push_storage_bind(user_id)
        .push(" AND p.deleted_at IS NULL");
    match request.state {
        PostManagementStateFilter::All => {}
        PostManagementStateFilter::Draft => {
            query.push(" AND p.published_at IS NULL");
        }
        PostManagementStateFilter::Scheduled => {
            query
                .push(" AND p.published_at > ")
                .push_storage_bind(request.now);
        }
        PostManagementStateFilter::Published => {
            query
                .push(" AND p.published_at IS NOT NULL AND p.published_at <= ")
                .push_storage_bind(request.now);
        }
    }
    match request.audience {
        PostManagementAudienceFilter::All => {}
        PostManagementAudienceFilter::Private => {
            query.push(
                " AND NOT EXISTS (SELECT 1 FROM post_audiences pa WHERE pa.post_id = p.post_id)",
            );
        }
        PostManagementAudienceFilter::Public => {
            push_management_audience_target(query, TargetKind::Public, None);
        }
        PostManagementAudienceFilter::Subscribers => {
            push_management_audience_target(query, TargetKind::Subscribers, None);
        }
        PostManagementAudienceFilter::Named(audience_id) => {
            push_management_audience_target(query, TargetKind::Named, Some(audience_id));
        }
    }
    if let Some(search) = request.search.as_ref() {
        query
            .push(" AND p.search_text LIKE ")
            .push_storage_bind(StoredPostSearchPattern::from_search(search))
            .push(" ESCAPE '\\'");
    }
    if include_cursor && let Some(cursor) = request.cursor {
        query
            .push(" AND (p.updated_at < ")
            .push_storage_bind(cursor.updated_at)
            .push(" OR (p.updated_at = ")
            .push_storage_bind(cursor.updated_at)
            .push(" AND p.post_id < ")
            .push_storage_bind(cursor.post_id)
            .push("))");
    }
}

#[async_trait]
impl<DB> PostStorage for PostStore<DB>
where
    DB: PostDialect,
    for<'q> &'q PublicationTimezone: Encode<'q, DB> + Type<DB>,
    PostRecord: for<'r> sqlx::FromRow<'r, DB::Row>,
    ManagedPostRow: for<'r> sqlx::FromRow<'r, DB::Row>,
    (PostId, PostMutationVersion): for<'r> sqlx::FromRow<'r, DB::Row>,
    (Username,): for<'r> sqlx::FromRow<'r, DB::Row>,
    (Exists,): for<'r> sqlx::FromRow<'r, DB::Row>,
    PostTag: for<'r> sqlx::FromRow<'r, DB::Row>,
    TagRecord: for<'r> sqlx::FromRow<'r, DB::Row>,
    (TargetKind, Option<AudienceId>): for<'r> sqlx::FromRow<'r, DB::Row>,
    (UtcInstant,): for<'r> sqlx::FromRow<'r, DB::Row>,
    RevisionDetailRow: DecodeRawRow<DB>,
    (Tag, TagLabel): for<'r> sqlx::FromRow<'r, DB::Row>,
    (
        MediaSource,
        ContentHash,
        Filename,
        MediaReferenceKind,
        MediaReferenceForm,
    ): for<'r> sqlx::FromRow<'r, DB::Row>,
    (
        PostId,
        Option<PostTitle>,
        Slug,
        PostFormat,
        UtcInstant,
        UtcInstant,
        Option<UtcInstant>,
        Option<UtcInstant>,
        PublicationTimezone,
    ): for<'r> sqlx::FromRow<'r, DB::Row>,
    RevisionMetadataRow: DecodeRawRow<DB>,
    // `feed_urls_needing_catchup` reads `feed_cache` a row at a time (a bad `feed_url`
    // must not fail the scan), so it needs the column-decode bounds directly rather than
    // a `FromRow` tuple. `FeedPath` decodes as itself via the ADR-0071 bridge.
    for<'r> FeedPath: Decode<'r, DB> + Type<DB>,
    for<'r> UtcInstant: Decode<'r, DB> + Type<DB>,
    for<'r> &'r str: sqlx::ColumnIndex<DB::Row>,
    usize: sqlx::ColumnIndex<DB::Row>,
    // Every post-media column decodes as its domain type through ADR-0071's
    // bridge; this tuple keeps the reference form typed at the SQL boundary.
    (
        ContentHash,
        Filename,
        MediaReferenceKind,
        MediaReferenceForm,
    ): for<'r> sqlx::FromRow<'r, DB::Row>,
    (
        PostId,
        UserId,
        MediaSource,
        ContentHash,
        Filename,
        MediaReferenceKind,
        MediaReferenceForm,
    ): for<'r> sqlx::FromRow<'r, DB::Row>,
    (
        PostId,
        UserId,
        RevisionId,
        MediaSource,
        ContentHash,
        Filename,
        MediaReferenceKind,
        MediaReferenceForm,
    ): for<'r> sqlx::FromRow<'r, DB::Row>,
    for<'q> MediaReferenceKind: Encode<'q, DB> + Type<DB>,
    for<'q> MediaSource: Encode<'q, DB> + Type<DB>,
    for<'q> &'q ContentHash: Encode<'q, DB> + Type<DB>,
    for<'q> &'q Filename: Encode<'q, DB> + Type<DB>,
    for<'q> MediaReferenceForm: Encode<'q, DB> + Type<DB>,
    // makes every id newtype bind on a generic backend.
    for<'q> i64: Decode<'q, DB> + Encode<'q, DB> + Type<DB>,
    for<'q> RowCount: Decode<'q, DB> + Type<DB>,
    for<'q> &'q str: Decode<'q, DB> + Encode<'q, DB> + Type<DB>,
    for<'q> Option<&'q str>: Encode<'q, DB> + Type<DB>,
    for<'q> Option<String>: Encode<'q, DB> + Type<DB>,
    // The viewer-resolution binds are NULL-able (`ResolutionBinds::bind_onto`).
    for<'q> Option<UserId>: Encode<'q, DB> + Type<DB>,
    for<'q> Option<ChannelId>: Encode<'q, DB> + Type<DB>,
    for<'q> &'q SubscriberRef: Encode<'q, DB> + Type<DB>,
    for<'q> Option<&'q SubscriberRef>: Encode<'q, DB> + Type<DB>,
    // `Slug`/`Tag`/`Username` bind and decode as themselves via the ADR-0071 sqlx
    // into their newtypes). The `Option<&PostTitle>` bound is the nullable `title`
    // bind, forwarded from `write_post_in_tx` (create paths).
    String: Type<DB>,
    for<'q> String: Encode<'q, DB>,
    for<'q> &'q IdempotencyKey: Encode<'q, DB> + Type<DB>,
    for<'q> Option<&'q PostTitle>: Encode<'q, DB> + Type<DB>,
    for<'q> Option<&'q RenderedPostTitle>: Encode<'q, DB> + Type<DB>,
    // `summary` binds as `Option<&PostSummary>` via the ADR-0071 sqlx bridge on
    // the create paths, mirroring the `Option<&PostTitle>` bound above.
    for<'q> Option<&'q PostSummary>: Encode<'q, DB> + Type<DB>,
    for<'q> Option<AudienceId>: Encode<'q, DB> + Type<DB>,
    for<'q> StoredPostSearchPattern: Encode<'q, DB> + Type<DB>,
    // `RowLimit` binds as itself via the ADR-0071 sqlx bridge (delegates to `i64`) —
    // every listing's `LIMIT` placeholder (#696).
    for<'q> RowLimit: Encode<'q, DB> + Type<DB>,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'q> Option<UtcInstant>: Encode<'q, DB> + Type<DB>,
    for<'c> &'c Pool<DB>: Executor<'c, Database = DB>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
    usize: sqlx::ColumnIndex<DB::Row>,
{
    async fn reserve_post_id(&self, transaction: &mut WriteTransaction) -> Result<PostId> {
        let conn = DB::write_connection(transaction)?;
        sqlx::query_scalar::<_, PostId>(DB::RESERVE_POST_ID_SQL)
            .fetch_one(&mut *conn)
            .await
    }

    #[tracing::instrument(
        name = "storage.posts.create",
        skip(self, transaction, input),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn create_post(
        &self,
        transaction: &mut WriteTransaction,
        input: &CreatePostInput,
        now: UtcInstant,
    ) -> Result<CreatedPost, CreatePostError> {
        let connection = DB::write_connection(transaction)?;
        let post_id = lifecycle::write_post_in_tx::<DB>(connection, input, now).await?;
        let sql = format!(
            "SELECT {POST_RECORD_COLUMNS}, {tags} AS tags
             FROM posts p JOIN users u ON p.user_id = u.user_id WHERE p.post_id = $1",
            tags = DB::TAGS_SUBQUERY,
        );
        let record = sqlx::query_as::<_, PostRecord>(AssertSqlSafe(sql))
            .bind_storage(post_id)
            .fetch_one(connection)
            .await?;
        Ok(CreatedPost { record })
    }

    async fn create_post_with_proven_local_media(
        &self,
        transaction: &mut WriteTransaction,
        input: &CreatePostInput,
        now: UtcInstant,
        local_media: &ProvenLocalMediaRefs,
    ) -> Result<CreatedPost, CreatePostError> {
        let connection = DB::write_connection(transaction)?;
        let post_id = lifecycle::write_post_in_tx::<DB>(connection, input, now).await?;
        DB::materialize_proven_local_media(connection, input.user_id, local_media).await?;
        let sql = format!(
            "SELECT {POST_RECORD_COLUMNS}, {tags} AS tags
             FROM posts p JOIN users u ON p.user_id = u.user_id WHERE p.post_id = $1",
            tags = DB::TAGS_SUBQUERY,
        );
        let record = sqlx::query_as::<_, PostRecord>(AssertSqlSafe(sql))
            .bind_storage(post_id)
            .fetch_one(connection)
            .await?;
        Ok(CreatedPost { record })
    }

    #[tracing::instrument(
        name = "storage.posts.create_batch",
        skip(self, transaction, inputs),
        fields(db.system = DB::DB_SYSTEM, count = inputs.len())
    )]
    async fn create_posts(
        &self,
        transaction: &mut WriteTransaction,
        inputs: &[CreatePostInput],
    ) -> Result<Vec<PostId>, CreatePostError> {
        let connection = DB::write_connection(transaction)?;
        let media = inputs
            .iter()
            .flat_map(|input| {
                input
                    .rendered
                    .media()
                    .iter()
                    .map(|reference| reference.media().clone())
            })
            .collect();
        DB::lock_media_references(connection, &media).await?;
        let mut ids = Vec::with_capacity(inputs.len());
        for input in inputs {
            let post_id =
                lifecycle::write_post_in_tx::<DB>(connection, input, UtcInstant::now()).await?;
            ids.push(post_id);
        }
        Ok(ids)
    }

    #[tracing::instrument(
        name = "storage.posts.post_id_for_idempotency_key",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn post_id_for_idempotency_key(
        &self,
        user_id: UserId,
        key: &IdempotencyKey,
    ) -> Result<Option<PostId>, sqlx::Error> {
        sqlx::query_scalar::<_, PostId>(
            "SELECT post_id FROM idempotency_keys WHERE user_id = $1 AND key = $2",
        )
        .bind_storage(user_id)
        .bind_storage(key)
        .fetch_optional(&self.pool)
        .await
    }

    #[tracing::instrument(
        name = "storage.posts.get_by_id",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn get_post_by_id(
        &self,
        post_id: PostId,
        viewer: &ViewerIdentity,
    ) -> Result<Option<PostRecord>> {
        let (resolution, binds, _) = visibility::resolution_where(viewer, 2);
        let sql = format!(
            "SELECT {POST_RECORD_COLUMNS}, {tags} AS tags
             FROM posts p
             JOIN users u ON p.user_id = u.user_id
             WHERE p.post_id = $1
               AND {resolution}",
            tags = DB::TAGS_SUBQUERY,
        );
        let query = sqlx::query_as::<_, PostRecord>(AssertSqlSafe(sql)).bind_storage(post_id);
        Ok(binds.bind_onto(query).fetch_optional(&self.pool).await?)
    }

    #[tracing::instrument(name = "storage.posts.list_owned_revision_history", skip(self))]
    async fn list_owned_revision_history(
        &self,
        user_id: UserId,
        cursor: Option<PostRevisionCursor>,
        page_size: PageSize,
    ) -> Result<PostRevisionPage> {
        let rows = lifecycle::revision_metadata_rows(
            &self.pool,
            user_id,
            None,
            cursor,
            page_size.fetch_limit(),
        )
        .await?;
        Ok(lifecycle::revision_page(rows, page_size))
    }

    #[tracing::instrument(name = "storage.posts.list_post_revision_history", skip(self))]
    async fn list_post_revision_history(
        &self,
        user_id: UserId,
        post_id: PostId,
        cursor: Option<PostRevisionCursor>,
        page_size: PageSize,
    ) -> Result<Option<PostRevisionPage>> {
        let owned = sqlx::query_scalar::<_, PostId>(
            "SELECT post_id FROM posts WHERE post_id = $1 AND user_id = $2",
        )
        .bind_storage(post_id)
        .bind_storage(user_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(_) = owned else {
            return Ok(None);
        };
        let rows = lifecycle::revision_metadata_rows(
            &self.pool,
            user_id,
            Some(post_id),
            cursor,
            page_size.fetch_limit(),
        )
        .await?;
        Ok(Some(lifecycle::revision_page(rows, page_size)))
    }

    #[tracing::instrument(name = "storage.posts.get_current_revision_summary", skip(self))]
    async fn get_current_revision_summary(
        &self,
        user_id: UserId,
        post_id: PostId,
        now: UtcInstant,
    ) -> Result<Option<CurrentPostRevisionSummary>> {
        let row: Option<(
            PostId,
            Option<PostTitle>,
            Slug,
            PostFormat,
            UtcInstant,
            UtcInstant,
            Option<UtcInstant>,
            Option<UtcInstant>,
            PublicationTimezone,
        )> = sqlx::query_as(
            "SELECT post_id, title, slug, format, created_at, updated_at, published_at, deleted_at, timezone
             FROM posts WHERE post_id = $1 AND user_id = $2",
        )
        .bind_storage(post_id)
        .bind_storage(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(
                post_id,
                title,
                slug,
                format,
                created_at,
                updated_at,
                published_at,
                deleted_at,
                timezone,
            )| {
                CurrentPostRevisionSummary {
                    timezone,
                    post_id,
                    title,
                    slug,
                    format,
                    created_at,
                    updated_at,
                    published_at,
                    deleted_at,
                    lifecycle: lifecycle::post_lifecycle(deleted_at, published_at, now),
                }
            },
        ))
    }

    #[tracing::instrument(name = "storage.posts.get_post_revision_detail", skip(self))]
    async fn get_post_revision_detail(
        &self,
        user_id: UserId,
        post_id: PostId,
        revision_id: RevisionId,
    ) -> Result<Option<PostRevisionDetail>> {
        let row = sqlx::query(
            "SELECT revision_id, post_id, user_id, title, rendered_title, slug, body, format, rendered_html,
                    summary, created_at, updated_at, published_at, deleted_at, timezone, captured_at
             FROM post_revisions
             WHERE revision_id = $1 AND post_id = $2 AND user_id = $3",
        )
        .bind_storage(revision_id)
        .bind_storage(post_id)
        .bind_storage(user_id)
        .fetch_optional(&self.pool)
        .await?
        .map(lifecycle::RevisionDetailRow::decode)
        .transpose()?;
        let Some(lifecycle::RevisionDetailRow {
            timezone,
            revision_id,
            post_id,
            user_id,
            title,
            rendered_title,
            slug,
            body,
            format,
            rendered_html,
            summary,
            created_at,
            updated_at,
            published_at,
            deleted_at,
            captured_at,
        }) = row
        else {
            return Ok(None);
        };

        let tags: Vec<(Tag, TagLabel)> = sqlx::query_as(
            "SELECT tag_slug, tag_display FROM post_revision_tags
             WHERE revision_id = $1 ORDER BY tag_slug",
        )
        .bind_storage(revision_id)
        .fetch_all(&self.pool)
        .await?;
        let audiences: Vec<(TargetKind, Option<AudienceId>)> = sqlx::query_as(
            "SELECT target_kind, audience_id FROM post_revision_audiences
             WHERE revision_id = $1 ORDER BY target_kind, audience_id",
        )
        .bind_storage(revision_id)
        .fetch_all(&self.pool)
        .await?;
        let media: Vec<(
            MediaSource,
            ContentHash,
            Filename,
            MediaReferenceKind,
            MediaReferenceForm,
        )> = sqlx::query_as(
            "SELECT source, sha256, filename, reference_kind, reference_form
             FROM post_media
             WHERE post_id = $1 AND subject_kind = 'revision' AND revision_id = $2
             ORDER BY source, sha256, filename, reference_kind, reference_form",
        )
        .bind_storage(post_id)
        .bind_storage(revision_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(Some(PostRevisionDetail {
            revision: PostRevisionRecord {
                timezone,
                revision_id,
                post_id,
                user_id,
                title,
                rendered_title,
                slug,
                body,
                format,
                rendered_html,
                summary,
                created_at,
                updated_at,
                published_at,
                deleted_at,
                captured_at,
                tags: tags
                    .into_iter()
                    .map(|(tag, display)| PostRevisionTag { tag, display })
                    .collect(),
                audiences: audiences
                    .into_iter()
                    .filter_map(|(kind, audience_id)| {
                        visibility::audience_target_from_row(kind, audience_id)
                    })
                    .collect(),
                media: media
                    .into_iter()
                    .map(|(_, _, _, _, form)| {
                        let Some(reference) = common::media::parse_media_url(form.as_ref()) else {
                            unreachable!("MediaReferenceForm decodes only exact parser output");
                        };
                        reference
                    })
                    .collect(),
            },
        }))
    }

    #[tracing::instrument(
        name = "storage.posts.get_audiences",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn get_post_audiences(&self, post_id: PostId) -> Result<Vec<AudienceTarget>> {
        // Owner-only: no viewer resolution. `ORDER BY` makes the result
        // deterministic so callers can compare vecs directly.
        let rows: Vec<(TargetKind, Option<AudienceId>)> = sqlx::query_as(
            "SELECT tk.name, pa.audience_id \
             FROM post_audiences pa \
             JOIN target_kinds tk ON tk.kind_id = pa.target_kind_id \
             WHERE pa.post_id = $1 \
             ORDER BY tk.name, pa.audience_id",
        )
        .bind_storage(post_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(kind, audience_id)| {
                visibility::audience_target_from_row(kind, audience_id)
            })
            .collect())
    }

    #[tracing::instrument(
        name = "storage.posts.list_media_references",
        skip(self, media),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn list_media_references(&self, media: &MediaRef) -> Result<MediaReferenceSnapshot> {
        let mut rows: Vec<(
            PostId,
            UserId,
            RevisionId,
            MediaSource,
            ContentHash,
            Filename,
            MediaReferenceKind,

            MediaReferenceForm,
        )> = sqlx::query_as(
            "SELECT pm.post_id, p.user_id, pm.revision_id, pm.source, pm.sha256, pm.filename, \
                    pm.reference_kind, pm.reference_form
             FROM post_media pm
             JOIN posts p ON p.post_id = pm.post_id
             WHERE pm.source = $1 AND pm.sha256 = $2 AND pm.filename = $3
             ORDER BY pm.post_id, pm.subject_kind, pm.revision_id, pm.reference_kind, pm.reference_form
             LIMIT $4",
        )
        .bind_storage(media.source)
        .bind_storage(&media.sha256)
        .bind_storage(&media.filename)
        .bind_storage(media::MEDIA_REFERENCE_SNAPSHOT_QUERY_LIMIT)
        .fetch_all(&self.pool)
        .await?;
        let has_unexamined_references = rows.len() > media::MAX_MEDIA_REFERENCE_SNAPSHOT;
        rows.truncate(media::MAX_MEDIA_REFERENCE_SNAPSHOT);
        Ok(MediaReferenceSnapshot::new(
            rows.into_iter()
                .map(
                    |(
                        post_id,
                        owner_id,
                        revision_id,
                        source,
                        sha256,
                        filename,
                        kind,
                        reference_form,
                    )| {
                        let subject = if revision_id == RevisionId::from(0) {
                            PersistedMediaSubject::Current
                        } else {
                            PersistedMediaSubject::Revision(revision_id)
                        };
                        PersistedMediaReference::for_subject(
                            post_id,
                            subject,
                            MediaRef {
                                source,
                                sha256,
                                filename,
                            },
                            kind,
                            reference_form,
                        )
                        .with_owner(owner_id)
                    },
                )
                .collect(),
            has_unexamined_references,
        ))
    }

    #[tracing::instrument(
        name = "storage.posts.list_referencing_media",
        skip(self, media, evidence),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn list_posts_referencing_media(
        &self,
        user_id: UserId,
        media: &MediaRef,
        current_instance_id: &InstanceId,
        evidence: &MediaReferenceEvidence,
    ) -> Result<Vec<PostId>> {
        DB::list_posts_referencing_media(&self.pool, user_id, media, current_instance_id, evidence)
            .await
    }

    #[tracing::instrument(name = "storage.posts.list_managed", skip(self, request))]
    async fn list_managed_posts(
        &self,
        user_id: UserId,
        request: &PostManagementRequest,
    ) -> Result<PostManagementPage> {
        let sql = format!(
            "SELECT p.post_id, p.mutation_version, p.title, p.slug, p.rendered_html,
                    p.summary, p.updated_at, p.published_at, {audiences} AS audiences
             FROM posts p WHERE ",
            audiences = DB::MANAGED_AUDIENCES_SUBQUERY,
        );
        let mut query = QueryBuilder::<DB>::new(sql);
        push_management_predicates(&mut query, user_id, request, true);
        query
            .push(" ORDER BY p.updated_at DESC, p.post_id DESC LIMIT ")
            .push_storage_bind(request.page_size.fetch_limit());
        let mut rows = query
            .build_query_as::<ManagedPostRow>()
            .fetch_all(&self.pool)
            .await?;
        let has_more = request.page_size.has_more(rows.len());
        rows.truncate(request.page_size.page_len());
        let next_cursor = has_more.then(|| {
            rows.last().map(|row| CollectionCursor {
                updated_at: row.updated_at,
                post_id: row.post_id,
            })
        });
        Ok(PostManagementPage {
            posts: rows
                .into_iter()
                .map(|row| row.into_record(request.now))
                .collect(),
            next_cursor: next_cursor.flatten(),
        })
    }

    #[tracing::instrument(name = "storage.posts.resolve_selection", skip(self, intent))]
    async fn resolve_post_selection(
        &self,
        user_id: UserId,
        intent: &PostSelectionIntent,
    ) -> std::result::Result<ManagementSelectionSnapshot, ResolvePostSelectionError> {
        let rows = match intent {
            PostSelectionIntent::Explicit(post_ids) => {
                let post_ids = post_ids.iter().copied().collect::<BTreeSet<_>>();
                if post_ids.is_empty() {
                    return Ok(ManagementSelectionSnapshot {
                        targets: Vec::new(),
                    });
                }
                let post_ids = post_ids.into_iter().collect::<Vec<_>>();
                let mut rows = Vec::with_capacity(post_ids.len());
                for post_ids in post_ids.chunks(crate::sql::SET_OPERATION_BIND_BATCH) {
                    let mut query = QueryBuilder::<DB>::new(
                        "SELECT p.post_id, p.mutation_version FROM posts p WHERE p.user_id = ",
                    );
                    query
                        .push_storage_bind(user_id)
                        .push(" AND p.deleted_at IS NULL AND p.post_id IN (");
                    {
                        let mut separated = query.separated(", ");
                        for post_id in post_ids {
                            separated.push_storage_bind(*post_id);
                        }
                    }
                    query.push(") ORDER BY p.post_id");
                    rows.extend(
                        query
                            .build_query_as::<(PostId, PostMutationVersion)>()
                            .fetch_all(&self.pool)
                            .await?,
                    );
                }
                if rows.len() != post_ids.len() {
                    return Err(ResolvePostSelectionError::Unavailable);
                }
                rows
            }
            PostSelectionIntent::AllMatching(request) => {
                let mut query = QueryBuilder::<DB>::new(
                    "SELECT p.post_id, p.mutation_version FROM posts p WHERE ",
                );
                push_management_predicates(&mut query, user_id, request, false);
                query.push(" ORDER BY p.post_id");
                query
                    .build_query_as::<(PostId, PostMutationVersion)>()
                    .fetch_all(&self.pool)
                    .await?
            }
        };
        Ok(ManagementSelectionSnapshot {
            targets: rows
                .into_iter()
                .map(|(post_id, mutation_version)| BulkSelectionTarget {
                    post_id,
                    mutation_version,
                })
                .collect(),
        })
    }

    async fn bulk_mutate_posts(
        &self,
        transaction: &mut WriteTransaction,
        user_id: UserId,
        snapshot: &ManagementSelectionSnapshot,
        operation: &BulkPostOperation,
        now: UtcInstant,
    ) -> std::result::Result<BulkPostMutationEvidence, BulkPostMutationError> {
        DB::bulk_mutate_posts(transaction, user_id, snapshot, operation, now).await
    }

    #[tracing::instrument(
        name = "storage.posts.get_by_permalink",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn get_post_by_permalink(
        &self,
        username: &Username,
        date: PermalinkDate,
        slug: &Slug,
        viewer: &ViewerIdentity,
        now: UtcInstant,
    ) -> Result<Option<PublicPresentationPostRecord>> {
        let date_text = PermalinkDateText::from(date);
        let (resolution, binds, _) = visibility::resolution_where(viewer, 5);
        // `published_at <= $4` hides scheduled (future-dated) posts until due.
        let sql = format!(
            "SELECT {POST_RECORD_COLUMNS}, {CONTENT_LICENSE_COLUMN}, {tags} AS tags
             FROM posts p
             JOIN users u ON p.user_id = u.user_id
             WHERE u.username = $1
               AND p.slug = $2
               AND p.published_at IS NOT NULL
               AND p.published_at <= $4
               AND p.deleted_at IS NULL
               AND {date_clause}
               AND {resolution}",
            tags = DB::TAGS_SUBQUERY,
            date_clause = DB::PERMALINK_DATE_CLAUSE,
        );
        let query = sqlx::query_as::<_, PublicPresentationPostRecord>(AssertSqlSafe(sql))
            .bind_storage(username)
            .bind_storage(slug)
            .bind_storage(date_text)
            .bind_storage(now);
        Ok(binds.bind_onto(query).fetch_optional(&self.pool).await?)
    }

    #[tracing::instrument(
        name = "storage.posts.resolve_historical_permalink_alias",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn resolve_historical_post_permalink_alias(
        &self,
        username: &Username,
        date: PermalinkDate,
        slug: &Slug,
        now: UtcInstant,
    ) -> Result<Option<PermalinkRoute>> {
        let date_text = PermalinkDateText::from(date);
        let (resolution, binds, _) = visibility::resolution_where(&ViewerIdentity::Anonymous, 5);
        let sql = format!(
            "SELECT {POST_RECORD_COLUMNS}, {tags} AS tags
             FROM post_permalink_aliases alias
             JOIN posts p ON p.post_id = alias.post_id AND p.user_id = alias.user_id
             JOIN users u ON u.user_id = alias.user_id
             WHERE u.username = $1
               AND alias.slug = $2
               AND {date_clause}
               AND NOT EXISTS (
                   SELECT 1 FROM posts shadow
                   WHERE shadow.user_id = alias.user_id
                     AND shadow.slug = alias.slug
                     AND shadow.deleted_at IS NULL
                     AND {shadow_date_clause}
               )
               AND p.published_at IS NOT NULL
               AND p.published_at <= $4
               AND p.deleted_at IS NULL
               AND {resolution}",
            tags = DB::TAGS_SUBQUERY,
            date_clause = DB::HISTORICAL_PERMALINK_DATE_CLAUSE,
            shadow_date_clause = DB::HISTORICAL_ALIAS_SHADOW_DATE_CLAUSE,
        );
        let query = sqlx::query_as::<_, PostRecord>(AssertSqlSafe(sql))
            .bind_storage(username)
            .bind_storage(slug)
            .bind_storage(date_text)
            .bind_storage(now);
        let Some(record) = binds.bind_onto(query).fetch_optional(&self.pool).await? else {
            return Ok(None);
        };
        let target_date = jiff::tz::TimeZone::UTC
            .to_datetime(record.published_at.unwrap_or(record.created_at).value())
            .date()
            .into();
        Ok(Some(PermalinkRoute {
            username: record.author_username,
            date: target_date,
            slug: record.slug,
        }))
    }

    #[tracing::instrument(
        name = "storage.posts.resolve_permalink_alias",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn resolve_post_permalink_alias(
        &self,
        date: PermalinkDate,
        slug: &Slug,
        now: UtcInstant,
    ) -> Result<PostPermalinkAliasMatch> {
        let date_text = PermalinkDateText::from(date);
        let (resolution, binds, limit) =
            visibility::resolution_where(&ViewerIdentity::Anonymous, 4);
        // A two-row cap distinguishes a unique alias from an ambiguous one
        // without selecting an arbitrary storage-ordered candidate.
        let sql = format!(
            "SELECT u.username
             FROM posts p
             JOIN users u ON p.user_id = u.user_id
             WHERE p.slug = $1
               AND p.published_at IS NOT NULL
               AND p.published_at <= $3
               AND p.deleted_at IS NULL
               AND {date_clause}
               AND {resolution}
             LIMIT ${limit}",
            date_clause = DB::PERMALINK_ALIAS_DATE_CLAUSE,
        );
        let mut rows = binds
            .bind_onto(
                sqlx::query_as::<_, (Username,)>(AssertSqlSafe(sql))
                    .bind_storage(slug)
                    .bind_storage(date_text)
                    .bind_storage(now),
            )
            .bind_storage(RowLimit::at_most(2))
            .fetch(&self.pool);
        Ok(match rows.try_next().await? {
            None => PostPermalinkAliasMatch::Missing,
            Some((username,)) => match rows.try_next().await? {
                None => PostPermalinkAliasMatch::Unique(username),
                Some(_) => PostPermalinkAliasMatch::Ambiguous,
            },
        })
    }

    #[tracing::instrument(
        name = "storage.posts.get_unpublished_by_permalink",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn get_unpublished_post_by_permalink(
        &self,
        user_id: UserId,
        date: PermalinkDate,
        slug: &Slug,
        now: UtcInstant,
    ) -> Result<Option<PostRecord>> {
        let tags = DB::TAGS_SUBQUERY;
        let date_clause = DB::PERMALINK_DATE_CLAUSE;
        let date_text = PermalinkDateText::from(date);
        let sql = format!(
            "SELECT {POST_RECORD_COLUMNS}, {tags} AS tags
             FROM posts p
             JOIN users u ON p.user_id = u.user_id
             WHERE p.user_id = $1
               AND p.slug = $2
               AND {date_clause}
               AND (p.published_at IS NULL OR p.published_at > $4)
               AND p.deleted_at IS NULL",
        );
        let row = sqlx::query_as::<_, PostRecord>(AssertSqlSafe(sql))
            .bind_storage(user_id)
            .bind_storage(slug)
            .bind_storage(date_text)
            .bind_storage(now)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    #[tracing::instrument(
        name = "storage.posts.update",
        skip(self, transaction, input),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn update_post(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        editor_user_id: UserId,
        input: &UpdatePostInput,
    ) -> Result<PostMutation, UpdatePostError> {
        DB::update_post(transaction, post_id, editor_user_id, input).await
    }

    async fn update_post_with_proven_local_media(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        editor_user_id: UserId,
        input: &UpdatePostInput,
        local_media: &ProvenLocalMediaRefs,
    ) -> Result<PostMutation, UpdatePostError> {
        let mutation = DB::update_post(transaction, post_id, editor_user_id, input).await?;
        if mutation.changed {
            let connection = DB::write_connection(transaction)?;
            DB::materialize_proven_local_media(connection, editor_user_id, local_media).await?;
        }
        Ok(mutation)
    }

    #[tracing::instrument(
        name = "storage.posts.publish",
        skip(self, transaction),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn publish_post(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<PostMutation, UpdatePostError> {
        if let Some(mutation) = DB::publish_post(transaction, post_id, user_id, now).await? {
            return Ok(mutation);
        }
        let connection = DB::write_connection(transaction)?;
        let live = sqlx::query_scalar::<_, PostId>(
            "SELECT post_id FROM posts WHERE post_id = $1 AND deleted_at IS NULL",
        )
        .bind_storage(post_id)
        .fetch_optional(&mut *connection)
        .await?;
        Err(if live.is_some() {
            UpdatePostError::Unauthorized
        } else {
            UpdatePostError::NotFound
        })
    }

    #[tracing::instrument(
        name = "storage.posts.soft_delete",
        skip(self, transaction),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn soft_delete_post(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<PostMutation, UpdatePostError> {
        if let Some(mutation) = DB::soft_delete_post(transaction, post_id, user_id, now).await? {
            return Ok(mutation);
        }
        let connection = DB::write_connection(transaction)?;
        let live = sqlx::query_scalar::<_, PostId>(
            "SELECT post_id FROM posts WHERE post_id = $1 AND deleted_at IS NULL",
        )
        .bind_storage(post_id)
        .fetch_optional(&mut *connection)
        .await?;
        Err(if live.is_some() {
            UpdatePostError::Unauthorized
        } else {
            UpdatePostError::NotFound
        })
    }

    #[tracing::instrument(
        name = "storage.posts.unpublish",
        skip(self, transaction),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn unpublish_post(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<PostMutation, UpdatePostError> {
        if let Some(mutation) = DB::unpublish_post(transaction, post_id, user_id, now).await? {
            return Ok(mutation);
        }
        let connection = DB::write_connection(transaction)?;
        let live = sqlx::query_scalar::<_, PostId>(
            "SELECT post_id FROM posts WHERE post_id = $1 AND deleted_at IS NULL",
        )
        .bind_storage(post_id)
        .fetch_optional(&mut *connection)
        .await?;
        Err(if live.is_some() {
            UpdatePostError::Unauthorized
        } else {
            UpdatePostError::NotFound
        })
    }

    #[tracing::instrument(
        name = "storage.posts.list_published_by_user",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn list_published_by_user<'a>(
        &self,
        username: &Username,
        page: PublishedPageRequest<'a>,
        viewer: &ViewerIdentity,
        now: UtcInstant,
    ) -> Result<Vec<PublicPresentationPostRecord>> {
        let (cursor, order, limit) = page.into_parts();
        let tags = DB::TAGS_SUBQUERY;
        let (cursor_clause, order_by) = match order {
            common::seed::TimelineOrder::Newest => (
                "p.published_at < $2 OR (p.published_at = $3 AND p.post_id < $4)",
                "p.published_at DESC, p.post_id DESC",
            ),
            common::seed::TimelineOrder::Oldest => (
                "p.published_at > $2 OR (p.published_at = $3 AND p.post_id > $4)",
                "p.published_at ASC, p.post_id ASC",
            ),
        };
        let rows = if let Some(cursor) = cursor {
            // Binds: $1 username, $2/$3 cursor, $4 post_id, $5 now, then the
            // resolution fragment from $6 — 3 or 5 placeholders depending on the
            // viewer variant — and the limit at the returned `limit_idx`.
            let (resolution, binds, limit_idx) = visibility::resolution_where(viewer, 6);
            // `published_at <= $5` hides scheduled (future-dated) posts.
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {CONTENT_LICENSE_COLUMN}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 WHERE u.username = $1
                   AND p.published_at IS NOT NULL
                   AND p.published_at <= $5
                   AND p.deleted_at IS NULL
                   AND ({cursor_clause})
                   AND {resolution}
                 ORDER BY {order_by}
                 LIMIT ${limit_idx}"
            );
            let query = sqlx::query_as::<_, PublicPresentationPostRecord>(AssertSqlSafe(sql))
                .bind_storage(username)
                .bind_storage(cursor.published_at)
                .bind_storage(cursor.published_at)
                .bind_storage(cursor.post_id)
                .bind_storage(now);
            binds
                .bind_onto(query)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        } else {
            // Binds: $1 username, $2 now, then the variant-sized resolution
            // fragment from $3 and the limit at the returned `limit_idx`.
            let (resolution, binds, limit_idx) = visibility::resolution_where(viewer, 3);
            // `published_at <= $2` hides scheduled (future-dated) posts.
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {CONTENT_LICENSE_COLUMN}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 WHERE u.username = $1
                   AND p.published_at IS NOT NULL
                   AND p.published_at <= $2
                   AND p.deleted_at IS NULL
                   AND {resolution}
                 ORDER BY {order_by}
                 LIMIT ${limit_idx}"
            );
            let query = sqlx::query_as::<_, PublicPresentationPostRecord>(AssertSqlSafe(sql))
                .bind_storage(username)
                .bind_storage(now);
            binds
                .bind_onto(query)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        };
        Ok(rows)
    }

    #[tracing::instrument(
        name = "storage.posts.list_published",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn list_published<'a>(
        &self,
        page: PublishedPageRequest<'a>,
        viewer: &ViewerIdentity,
        now: UtcInstant,
    ) -> Result<Vec<PublicPresentationPostRecord>> {
        let (cursor, order, limit) = page.into_parts();
        let tags = DB::TAGS_SUBQUERY;
        let (cursor_clause, order_by) = match order {
            common::seed::TimelineOrder::Newest => (
                "p.published_at < $1 OR (p.published_at = $2 AND p.post_id < $3)",
                "p.published_at DESC, p.post_id DESC",
            ),
            common::seed::TimelineOrder::Oldest => (
                "p.published_at > $1 OR (p.published_at = $2 AND p.post_id > $3)",
                "p.published_at ASC, p.post_id ASC",
            ),
        };
        let rows = if let Some(cursor) = cursor {
            // Binds: $1/$2 cursor, $3 post_id, $4 now, then the variant-sized
            // resolution fragment from $5 and the limit at `limit_idx`.
            let (resolution, binds, limit_idx) = visibility::resolution_where(viewer, 5);
            // `published_at <= $4` hides scheduled (future-dated) posts.
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {CONTENT_LICENSE_COLUMN}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 WHERE p.published_at IS NOT NULL
                   AND p.published_at <= $4
                   AND p.deleted_at IS NULL
                   AND ({cursor_clause})
                   AND {resolution}
                 ORDER BY {order_by}
                 LIMIT ${limit_idx}"
            );
            let query = sqlx::query_as::<_, PublicPresentationPostRecord>(AssertSqlSafe(sql))
                .bind_storage(cursor.published_at)
                .bind_storage(cursor.published_at)
                .bind_storage(cursor.post_id)
                .bind_storage(now);
            binds
                .bind_onto(query)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        } else {
            // Binds: $1 now, then the variant-sized resolution fragment from $2
            // and the limit at the returned `limit_idx`.
            let (resolution, binds, limit_idx) = visibility::resolution_where(viewer, 2);
            // `published_at <= $1` hides scheduled (future-dated) posts.
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {CONTENT_LICENSE_COLUMN}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 WHERE p.published_at IS NOT NULL
                   AND p.published_at <= $1
                   AND p.deleted_at IS NULL
                   AND {resolution}
                 ORDER BY {order_by}
                 LIMIT ${limit_idx}"
            );
            let query = sqlx::query_as::<_, PublicPresentationPostRecord>(AssertSqlSafe(sql))
                .bind_storage(now);
            binds
                .bind_onto(query)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        };
        Ok(rows)
    }

    #[tracing::instrument(
        name = "storage.posts.list_drafts_by_user",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn list_drafts_by_user<'a>(
        &self,
        user_id: UserId,
        cursor: Option<&'a DraftPostCursor>,
        limit: RowLimit,
        now: UtcInstant,
    ) -> Result<Vec<PostRecord>> {
        let tags = DB::TAGS_SUBQUERY;
        let rows = if let Some(cursor) = cursor {
            // `published_at IS NULL OR published_at > $5` surfaces both true
            // drafts and scheduled (future-dated) posts to the author.
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 WHERE p.user_id = $1
                   AND (p.published_at IS NULL OR p.published_at > $5)
                   AND p.deleted_at IS NULL
                   AND (p.created_at < $2 OR (p.created_at = $3 AND p.post_id < $4))
                 ORDER BY p.created_at DESC, p.post_id DESC
                 LIMIT $6",
            );
            sqlx::query_as::<_, PostRecord>(AssertSqlSafe(sql))
                .bind_storage(user_id)
                .bind_storage(cursor.created_at)
                .bind_storage(cursor.created_at)
                .bind_storage(cursor.post_id)
                .bind_storage(now)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        } else {
            // `published_at IS NULL OR published_at > $2` surfaces both true
            // drafts and scheduled (future-dated) posts to the author.
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 WHERE p.user_id = $1
                   AND (p.published_at IS NULL OR p.published_at > $2)
                   AND p.deleted_at IS NULL
                 ORDER BY p.created_at DESC, p.post_id DESC
                 LIMIT $3",
            );
            sqlx::query_as::<_, PostRecord>(AssertSqlSafe(sql))
                .bind_storage(user_id)
                .bind_storage(now)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        };
        Ok(rows)
    }

    #[tracing::instrument(
        name = "storage.posts.list_scheduled_by_user",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn list_scheduled_by_user<'a>(
        &self,
        user_id: UserId,
        cursor: Option<&'a ScheduledPostCursor>,
        limit: RowLimit,
        now: UtcInstant,
    ) -> Result<Vec<PostRecord>> {
        let tags = DB::TAGS_SUBQUERY;
        let rows = if let Some(cursor) = cursor {
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 WHERE p.user_id = $1
                   AND p.published_at IS NOT NULL
                   AND p.published_at > $5
                   AND p.deleted_at IS NULL
                   AND (p.published_at > $2 OR (p.published_at = $3 AND p.post_id > $4))
                 ORDER BY p.published_at ASC, p.post_id ASC
                 LIMIT $6",
            );
            sqlx::query_as::<_, PostRecord>(AssertSqlSafe(sql))
                .bind_storage(user_id)
                .bind_storage(cursor.published_at)
                .bind_storage(cursor.published_at)
                .bind_storage(cursor.post_id)
                .bind_storage(now)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        } else {
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 WHERE p.user_id = $1
                   AND p.published_at IS NOT NULL
                   AND p.published_at > $2
                   AND p.deleted_at IS NULL
                 ORDER BY p.published_at ASC, p.post_id ASC
                 LIMIT $3",
            );
            sqlx::query_as::<_, PostRecord>(AssertSqlSafe(sql))
                .bind_storage(user_id)
                .bind_storage(now)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        };
        Ok(rows)
    }

    #[tracing::instrument(
        name = "storage.posts.list_collection_by_user",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn list_collection_by_user<'a>(
        &self,
        user_id: UserId,
        cursor: Option<&'a CollectionCursor>,
        limit: RowLimit,
    ) -> Result<Vec<PostRecord>> {
        let tags = DB::TAGS_SUBQUERY;
        let rows = if let Some(cursor) = cursor {
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 WHERE p.user_id = $1
                   AND p.deleted_at IS NULL
                   AND (p.updated_at, p.post_id) < ($2, $3)
                 ORDER BY p.updated_at DESC, p.post_id DESC
                 LIMIT $4",
            );
            sqlx::query_as::<_, PostRecord>(AssertSqlSafe(sql))
                .bind_storage(user_id)
                .bind_storage(cursor.updated_at)
                .bind_storage(cursor.post_id)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        } else {
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 WHERE p.user_id = $1
                   AND p.deleted_at IS NULL
                 ORDER BY p.updated_at DESC, p.post_id DESC
                 LIMIT $2",
            );
            sqlx::query_as::<_, PostRecord>(AssertSqlSafe(sql))
                .bind_storage(user_id)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        };
        Ok(rows)
    }

    #[tracing::instrument(
        name = "storage.posts.set_post_tags",
        skip(self, transaction, desired),
        fields(db.system = DB::DB_SYSTEM, tag_count = desired.len())
    )]
    async fn set_post_tags(
        &self,
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        desired: &[TagLabel],
    ) -> Result<(), TaggingError> {
        DB::set_post_tags(transaction, post_id, user_id, desired).await
    }

    #[tracing::instrument(name = "storage.posts.list_posts_by_tag", skip(self), fields(db.system = DB::DB_SYSTEM))]
    async fn list_posts_by_tag<'a>(
        &self,
        tag_slug: &Tag,
        page: PublishedPageRequest<'a>,
        viewer: &ViewerIdentity,
        now: UtcInstant,
    ) -> Result<Vec<PublicPresentationPostRecord>, ListByTagError> {
        let (cursor, order, limit) = page.into_parts();
        let tag_exists = sqlx::query_scalar::<_, Exists>(tags::TAG_EXISTS_SQL)
            .bind_storage(tag_slug)
            .fetch_one(&self.pool)
            .await?
            .into_bool();
        if !tag_exists {
            return Err(ListByTagError::TagNotFound);
        }
        let (cursor_clause, order_by) = match order {
            common::seed::TimelineOrder::Newest => (
                "p.published_at < $2 OR (p.published_at = $3 AND p.post_id < $4)",
                "p.published_at DESC, p.post_id DESC",
            ),
            common::seed::TimelineOrder::Oldest => (
                "p.published_at > $2 OR (p.published_at = $3 AND p.post_id > $4)",
                "p.published_at ASC, p.post_id ASC",
            ),
        };
        let tags = DB::TAGS_SUBQUERY;
        let rows = if let Some(cursor) = cursor {
            let (resolution, binds, limit_idx) = visibility::resolution_where(viewer, 6);
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {CONTENT_LICENSE_COLUMN}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 JOIN post_tags pt ON p.post_id = pt.post_id
                 JOIN tags t ON pt.tag_id = t.tag_id
                 WHERE t.tag_slug = $1
                   AND p.published_at IS NOT NULL
                   AND p.published_at <= $5
                   AND p.deleted_at IS NULL
                   AND ({cursor_clause})
                   AND {resolution}
                 ORDER BY {order_by}
                 LIMIT ${limit_idx}"
            );
            let query = sqlx::query_as::<_, PublicPresentationPostRecord>(AssertSqlSafe(sql))
                .bind_storage(tag_slug)
                .bind_storage(cursor.published_at)
                .bind_storage(cursor.published_at)
                .bind_storage(cursor.post_id)
                .bind_storage(now);
            binds
                .bind_onto(query)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        } else {
            let (resolution, binds, limit_idx) = visibility::resolution_where(viewer, 3);
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {CONTENT_LICENSE_COLUMN}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 JOIN post_tags pt ON p.post_id = pt.post_id
                 JOIN tags t ON pt.tag_id = t.tag_id
                 WHERE t.tag_slug = $1
                   AND p.published_at IS NOT NULL
                   AND p.published_at <= $2
                   AND p.deleted_at IS NULL
                   AND {resolution}
                 ORDER BY {order_by}
                 LIMIT ${limit_idx}"
            );
            let query = sqlx::query_as::<_, PublicPresentationPostRecord>(AssertSqlSafe(sql))
                .bind_storage(tag_slug)
                .bind_storage(now);
            binds
                .bind_onto(query)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        };
        Ok(rows)
    }

    #[tracing::instrument(name = "storage.posts.list_user_posts_by_tag", skip(self), fields(db.system = DB::DB_SYSTEM))]
    async fn list_user_posts_by_tag<'a>(
        &self,
        user_id: UserId,
        tag_slug: &Tag,
        page: PublishedPageRequest<'a>,
        viewer: &ViewerIdentity,
        now: UtcInstant,
    ) -> Result<Vec<PublicPresentationPostRecord>, ListByTagError> {
        let (cursor, order, limit) = page.into_parts();
        let tag_exists = sqlx::query_scalar::<_, Exists>(tags::TAG_EXISTS_SQL)
            .bind_storage(tag_slug)
            .fetch_one(&self.pool)
            .await?
            .into_bool();
        if !tag_exists {
            return Err(ListByTagError::TagNotFound);
        }
        let (cursor_clause, order_by) = match order {
            common::seed::TimelineOrder::Newest => (
                "p.published_at < $3 OR (p.published_at = $4 AND p.post_id < $5)",
                "p.published_at DESC, p.post_id DESC",
            ),
            common::seed::TimelineOrder::Oldest => (
                "p.published_at > $3 OR (p.published_at = $4 AND p.post_id > $5)",
                "p.published_at ASC, p.post_id ASC",
            ),
        };
        let tags = DB::TAGS_SUBQUERY;
        let rows = if let Some(cursor) = cursor {
            let (resolution, binds, limit_idx) = visibility::resolution_where(viewer, 7);
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {CONTENT_LICENSE_COLUMN}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 JOIN post_tags pt ON p.post_id = pt.post_id
                 JOIN tags t ON pt.tag_id = t.tag_id
                 WHERE p.user_id = $1
                   AND t.tag_slug = $2
                   AND p.published_at IS NOT NULL
                   AND p.published_at <= $6
                   AND p.deleted_at IS NULL
                   AND ({cursor_clause})
                   AND {resolution}
                 ORDER BY {order_by}
                 LIMIT ${limit_idx}"
            );
            let query = sqlx::query_as::<_, PublicPresentationPostRecord>(AssertSqlSafe(sql))
                .bind_storage(user_id)
                .bind_storage(tag_slug)
                .bind_storage(cursor.published_at)
                .bind_storage(cursor.published_at)
                .bind_storage(cursor.post_id)
                .bind_storage(now);
            binds
                .bind_onto(query)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        } else {
            let (resolution, binds, limit_idx) = visibility::resolution_where(viewer, 4);
            let sql = format!(
                "SELECT {POST_RECORD_COLUMNS}, {CONTENT_LICENSE_COLUMN}, {tags} AS tags
                 FROM posts p
                 JOIN users u ON p.user_id = u.user_id
                 JOIN post_tags pt ON p.post_id = pt.post_id
                 JOIN tags t ON pt.tag_id = t.tag_id
                 WHERE p.user_id = $1
                   AND t.tag_slug = $2
                   AND p.published_at IS NOT NULL
                   AND p.published_at <= $3
                   AND p.deleted_at IS NULL
                   AND {resolution}
                 ORDER BY {order_by}
                 LIMIT ${limit_idx}"
            );
            let query = sqlx::query_as::<_, PublicPresentationPostRecord>(AssertSqlSafe(sql))
                .bind_storage(user_id)
                .bind_storage(tag_slug)
                .bind_storage(now);
            binds
                .bind_onto(query)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await?
        };
        Ok(rows)
    }

    #[tracing::instrument(
        name = "storage.posts.list_tags",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn list_tags<'a>(
        &self,
        prefix: Option<&'a str>,
        limit: RowLimit,
    ) -> Result<Vec<TagRecord>> {
        let normalized = prefix
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_ascii_lowercase);
        let pattern = normalized
            .as_deref()
            .map(tags::TagSlugPrefixPattern::from_normalized_prefix);

        // `tag_slug` decodes straight into `Tag` via the sqlx bridge (#438), so a
        // malformed stored value is rejected as a column-decode error above.
        match &pattern {
            Some(like) => {
                sqlx::query_as::<_, TagRecord>(
                    "SELECT tag_id, tag_slug FROM tags
                     WHERE tag_slug LIKE $1
                     ORDER BY tag_slug
                     LIMIT $2",
                )
                .bind_storage(like)
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await
            }
            None => {
                sqlx::query_as::<_, TagRecord>(
                    "SELECT tag_id, tag_slug FROM tags
                     ORDER BY tag_slug
                     LIMIT $1",
                )
                .bind_storage(limit)
                .fetch_all(&self.pool)
                .await
            }
        }
    }

    #[tracing::instrument(
        name = "storage.posts.list_published_in_window",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn list_published_in_window(
        &self,
        surface: &common::feed::FeedSurface,
        window: &host::feed::HybridWindow,
        now: UtcInstant,
        viewer: &ViewerIdentity,
    ) -> Result<Vec<syndication::SyndicationPostRecord>> {
        let cutoff = window.cutoff_date(now);
        syndication::list_published_in_window_rows::<DB>(
            &self.pool,
            surface,
            now,
            cutoff,
            window.min_items,
            viewer,
        )
        .await
    }

    async fn feed_affecting_post_tags_for_user(
        &self,
        transaction: &mut WriteTransaction,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<Option<FeedAffectingPostTags>> {
        syndication::feed_affecting_post_tags_for_user::<DB>(transaction, user_id, now).await
    }

    #[tracing::instrument(
        name = "storage.posts.list_posts_gone_live_between",
        skip(self),
        fields(db.system = DB::DB_SYSTEM)
    )]
    async fn list_posts_gone_live_between(
        &self,
        after: UtcInstant,
        upto: UtcInstant,
    ) -> Result<Vec<GoLivePost>> {
        syndication::list_posts_gone_live_between::<DB>(&self.pool, after, upto).await
    }

    async fn feed_urls_needing_catchup(&self, now: UtcInstant) -> Result<Vec<FeedPath>> {
        syndication::feed_urls_needing_catchup::<DB>(&self.pool, now).await
    }
}

/// Deliberately malformed value for the `tags.tag_slug` decode fixture.
#[cfg(test)]
#[derive(macros::SqlxBridge)]
pub(crate) struct CorruptTagSlug(String);

/// Deliberately malformed value for the `posts.slug` decode fixture.
#[cfg(test)]
#[derive(macros::SqlxBridge)]
pub(crate) struct CorruptPostSlug(String);

/// Deliberately malformed value for the `posts.format` decode fixture.
#[cfg(test)]
#[derive(macros::SqlxBridge)]
pub(crate) struct CorruptPostFormat(String);
/// Test-only invalid `posts.summary` column value.
#[cfg(test)]
#[derive(macros::SqlxBridge)]
pub(crate) struct CorruptPostSummary(String);

/// Test-only invalid `posts.title` column value.
#[cfg(test)]
#[derive(macros::SqlxBridge)]
pub(crate) struct CorruptPostTitle(String);

/// Test-only invalid `posts.body` column value.
#[cfg(test)]
#[derive(macros::SqlxBridge)]
pub(crate) struct CorruptPostBody(String);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::posts::media::PersistedMediaSubjectKind;
    use crate::posts::models::PostBookkeepingExpectation;
    use crate::posts::search::{PostMutationVersion, StoredPostSearchText};
    use crate::test_support::{
        Backend, MEDIA_TEST_SHA256, RawPostRevision, SeedFeedCache, SeedRawPost, SeedUser, TestEnv,
        UpdateRawPost, backends, create_draft_via_service, create_post_via_service,
        create_posts_confirmed, fp, media_ref_for, media_row_exists, media_url_for, seed_media,
        seed_users, set_post_tags_confirmed, update_post_body_via_service,
    };

    use common::audience::AudienceName;
    use common::render::PostFormat;
    use common::test_support::{
        parse_audience_name, parse_etag, parse_post_body, parse_post_summary, parse_post_title,
        parse_row_limit, parse_slug, parse_tag_label, parse_utc_instant,
    };
    use common::time::UtcInstant;
    use rstest::*;
    use rstest_reuse::*;
    use std::{collections::HashSet, sync::Arc, time::Duration};
    use tokio::sync::Barrier;

    async fn management_projection(
        env: &TestEnv,
        post_id: PostId,
    ) -> (String, PostMutationVersion) {
        crate::with_closeable_pool!(env.base.pool(), pool, {
            let (search_text, version) =
                sqlx::query_as::<_, (StoredPostSearchText, PostMutationVersion)>(
                    "SELECT search_text, mutation_version FROM posts WHERE post_id = $1",
                )
                .bind_storage(post_id)
                .fetch_one(pool)
                .await
                .expect("management projection loads");
            (search_text.as_str().to_owned(), version)
        })
    }

    async fn create_audience_confirmed(
        env: &TestEnv,
        author_user_id: UserId,
        name: &AudienceName,
    ) -> AudienceId {
        let audiences = Arc::clone(&env.audiences());
        let name = name.clone();
        crate::test_support::confirmed_for(
            env.write_scope()
                .run(move |transaction| {
                    Box::pin(async move {
                        audiences
                            .create_audience(transaction, author_user_id, &name)
                            .await
                    })
                })
                .await
                .expect("audience creation succeeds"),
            "management audience fixture",
        )
    }

    async fn seed_management_post(env: &TestEnv, post: SeedRawPost) -> PostId {
        post.seed(Arc::clone(&env.posts()), env.write_scope().clone())
            .await
            .post_id
    }

    struct ManagementCorpus {
        owner: UserId,
        other: PostId,
        draft: PostId,
        scheduled: PostId,
        published_private: PostId,
        published_named: PostId,
        deleted: PostId,
        named_audience: AudienceId,
    }

    async fn seed_management_corpus(env: &TestEnv) -> ManagementCorpus {
        let [owner, other_user] =
            seed_users::<2>(Arc::clone(&env.users()), env.write_scope().clone()).await;
        let named_audience =
            create_audience_confirmed(env, owner, &parse_audience_name("Review Circle")).await;
        let draft = seed_management_post(
            env,
            SeedRawPost::new(owner)
                .slug("alpha-draft")
                .title("Alpha\u{a0}Draft")
                .body(parse_post_body(&format!(
                    "<img src=\"{}\">",
                    media_url_for("bulk-management.png")
                )))
                .draft(),
        )
        .await;
        let scheduled = seed_management_post(
            env,
            SeedRawPost::new(owner)
                .slug("scheduled-post")
                .title("Scheduled")
                .published_at(parse_utc_instant("2099-01-01T00:00:00Z"))
                .audiences(vec![AudienceTarget::Subscribers]),
        )
        .await;
        let published_private = seed_management_post(
            env,
            SeedRawPost::new(owner)
                .slug("private-post")
                .title("Private")
                .published_at(parse_utc_instant("2020-01-01T00:00:00Z"))
                .audiences(Vec::new()),
        )
        .await;
        let published_named = seed_management_post(
            env,
            SeedRawPost::new(owner)
                .slug("named-post")
                .title("Named")
                .published_at(parse_utc_instant("2020-01-02T00:00:00Z"))
                .audiences(vec![AudienceTarget::Named(named_audience)]),
        )
        .await;
        let other =
            seed_management_post(env, SeedRawPost::new(other_user).slug("foreign-post")).await;
        let deleted = seed_management_post(env, SeedRawPost::new(owner).slug("deleted-post")).await;
        soft_delete_post_confirmed(
            Arc::clone(&env.posts()),
            env.write_scope().clone(),
            deleted,
            owner,
        )
        .await;
        ManagementCorpus {
            owner,
            other,
            draft,
            scheduled,
            published_private,
            published_named,
            deleted,
            named_audience,
        }
    }

    fn management_request(
        state: PostManagementStateFilter,
        audience: PostManagementAudienceFilter,
        search: &str,
        cursor: Option<CollectionCursor>,
        page_size: u32,
    ) -> PostManagementRequest {
        PostManagementRequest::new(
            state,
            audience,
            search,
            cursor,
            page_size.to_string().parse().expect("valid page size"),
            parse_utc_instant("2026-09-23T12:00:00Z"),
        )
    }

    async fn bulk_mutate_confirmed(
        env: &TestEnv,
        user_id: UserId,
        snapshot: ManagementSelectionSnapshot,
        operation: BulkPostOperation,
    ) -> std::result::Result<BulkPostMutationEvidence, BulkPostMutationError> {
        let posts = Arc::clone(&env.posts());
        let outcome = env
            .write_scope()
            .run(move |transaction| {
                Box::pin(async move {
                    posts
                        .bulk_mutate_posts(
                            transaction,
                            user_id,
                            &snapshot,
                            &operation,
                            parse_utc_instant("2026-09-23T12:00:00Z"),
                        )
                        .await
                })
            })
            .await
            .map_err(|error| match error {
                crate::WriteScopeError::Operation(error) => error,
                crate::WriteScopeError::Begin(error) => BulkPostMutationError::Db(error), // cov:ignore: test backends cannot induce transaction-begin failure
            })?;
        Ok(crate::test_support::confirmed_for(outcome, "bulk mutation"))
    }

    async fn update_post_scoped(
        posts: Arc<dyn PostStorage>,
        write_scope: crate::WriteScope,
        post_id: PostId,
        editor_user_id: UserId,
        input: UpdatePostInput,
    ) -> Result<common::MutationOutcome<PostRecord>, crate::WriteScopeError<UpdatePostError>> {
        write_scope
            .run(move |transaction| {
                Box::pin(async move {
                    posts
                        .update_post(transaction, post_id, editor_user_id, &input)
                        .await
                        .map(|mutation| mutation.record)
                })
            })
            .await
    }

    async fn update_post_confirmed(
        posts: Arc<dyn PostStorage>,
        write_scope: crate::WriteScope,
        post_id: PostId,
        editor_user_id: UserId,
        input: UpdatePostInput,
    ) -> PostRecord {
        crate::test_support::confirmed_for(
            update_post_scoped(posts, write_scope, post_id, editor_user_id, input)
                .await
                .expect("post update succeeds"),
            "post update fixture",
        )
    }

    async fn create_post_confirmed(
        posts: Arc<dyn PostStorage>,
        write_scope: crate::WriteScope,
        input: CreatePostInput,
    ) -> PostRecord {
        crate::test_support::confirmed_for(
            write_scope
                .run(move |transaction| {
                    Box::pin(async move {
                        posts
                            .create_post(transaction, &input, UtcInstant::now())
                            .await
                    })
                })
                .await
                .expect("post creation succeeds"),
            "post creation fixture",
        )
        .record
    }

    async fn publish_post_scoped(
        posts: Arc<dyn PostStorage>,
        write_scope: crate::WriteScope,
        post_id: PostId,
        user_id: UserId,
    ) -> Result<common::MutationOutcome<PostRecord>, crate::WriteScopeError<UpdatePostError>> {
        write_scope
            .run(move |transaction| {
                Box::pin(async move {
                    posts
                        .publish_post(transaction, post_id, user_id, UtcInstant::now())
                        .await
                        .map(|mutation| mutation.record)
                })
            })
            .await
    }

    async fn publish_post_confirmed(
        posts: Arc<dyn PostStorage>,
        write_scope: crate::WriteScope,
        post_id: PostId,
        user_id: UserId,
    ) -> PostRecord {
        crate::test_support::confirmed_for(
            publish_post_scoped(posts, write_scope, post_id, user_id)
                .await
                .expect("post publication succeeds"),
            "post publication fixture",
        )
    }

    async fn unpublish_post_scoped(
        posts: Arc<dyn PostStorage>,
        write_scope: crate::WriteScope,
        post_id: PostId,
        user_id: UserId,
    ) -> Result<common::MutationOutcome<PostRecord>, crate::WriteScopeError<UpdatePostError>> {
        write_scope
            .run(move |transaction| {
                Box::pin(async move {
                    posts
                        .unpublish_post(transaction, post_id, user_id, UtcInstant::now())
                        .await
                        .map(|mutation| mutation.record)
                })
            })
            .await
    }

    async fn unpublish_post_confirmed(
        posts: Arc<dyn PostStorage>,
        write_scope: crate::WriteScope,
        post_id: PostId,
        user_id: UserId,
    ) -> PostRecord {
        crate::test_support::confirmed_for(
            unpublish_post_scoped(posts, write_scope, post_id, user_id)
                .await
                .expect("post unpublication succeeds"),
            "post unpublication fixture",
        )
    }

    async fn soft_delete_post_scoped(
        posts: Arc<dyn PostStorage>,
        write_scope: crate::WriteScope,
        post_id: PostId,
        user_id: UserId,
    ) -> Result<common::MutationOutcome<()>, crate::WriteScopeError<UpdatePostError>> {
        write_scope
            .run(move |transaction| {
                Box::pin(async move {
                    posts
                        .soft_delete_post(transaction, post_id, user_id, UtcInstant::now())
                        .await
                        .map(|_| ())
                })
            })
            .await
    }

    async fn soft_delete_post_confirmed(
        posts: Arc<dyn PostStorage>,
        write_scope: crate::WriteScope,
        post_id: PostId,
        user_id: UserId,
    ) {
        crate::test_support::confirmed_for(
            soft_delete_post_scoped(posts, write_scope, post_id, user_id)
                .await
                .expect("post deletion succeeds"),
            "post deletion fixture",
        );
    }

    /// Guards the two dialect constants against drifting apart — the failure mode
    /// where one is edited and the other forgotten (#772; the rationale for the
    /// Postgres `COLLATE "C"` lives on [`PostDialect::TAGS_SUBQUERY`]).
    ///
    /// Deliberately a *sync* check, not a semantic one: it proves both constants
    /// carry the clause, not that either is positioned correctly inside the
    /// aggregate. Placement is proven behaviourally, on both backends, by
    /// `post_record_carries_tags` and
    /// `regenerated_json_feed_carries_slug_ordered_tags`.
    #[test]
    fn tags_subquery_pins_slug_ordering_on_both_dialects() {
        let sqlite = <sqlx::Sqlite as PostDialect>::TAGS_SUBQUERY;
        let postgres = <sqlx::Postgres as PostDialect>::TAGS_SUBQUERY;
        assert!(
            sqlite.contains("ORDER BY t.tag_slug"),
            "sqlite TAGS_SUBQUERY must order by slug: {sqlite}"
        );
        assert!(
            postgres.contains("ORDER BY t.tag_slug COLLATE \"C\""),
            "postgres TAGS_SUBQUERY must order by slug under C collation: {postgres}"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn post_record_decodes_required_and_nullable_instants_at_microsecond_precision(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let post_id = SeedRawPost::new(user.user_id)
            .published_at(parse_utc_instant("2026-04-12T08:30:00.123456Z"))
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        env.base
            .pool()
            .execute(
                "UPDATE posts SET
                   created_at = '2026-04-10T01:02:03.123456000Z',
                   updated_at = '2026-04-11T04:05:06.654321000Z',
                   deleted_at = '2026-04-13T07:08:09.999999000Z'",
            )
            .await
            .unwrap();

        let record = env
            .posts()
            .get_post_by_id(
                post_id,
                &ViewerIdentity::Local {
                    user_id: user.user_id,
                },
            )
            .await
            .unwrap()
            .expect("owner can decode a post record");

        assert_eq!(
            record.created_at,
            parse_utc_instant("2026-04-10T01:02:03.123456Z")
        );
        assert_eq!(
            record.updated_at,
            parse_utc_instant("2026-04-11T04:05:06.654321Z")
        );
        assert_eq!(
            record.published_at,
            Some(parse_utc_instant("2026-04-12T08:30:00.123456Z"))
        );
        assert_eq!(
            record.deleted_at,
            Some(parse_utc_instant("2026-04-13T07:08:09.999999Z"))
        );

        let draft_id = SeedRawPost::new(user.user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;
        let draft = env
            .posts()
            .get_post_by_id(
                draft_id,
                &ViewerIdentity::Local {
                    user_id: user.user_id,
                },
            )
            .await
            .unwrap()
            .expect("owner can decode a draft record");
        assert_eq!(draft.published_at, None);
        assert_eq!(draft.deleted_at, None);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn draft_update_rejects_another_active_posts_slug_without_partial_state(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let owner = SeedRawPost::new(user)
            .slug("occupied-update-slug")
            .draft()
            .seed(env.posts(), env.write_scope())
            .await;
        let edited = SeedRawPost::new(user)
            .slug("unchanged-update-slug")
            .draft()
            .seed(env.posts(), env.write_scope())
            .await;

        let result = update_post_scoped(
            env.posts(),
            env.write_scope(),
            edited.post_id,
            user,
            UpdateRawPost::new(owner.slug.as_ref())
                .unpublish()
                .body(parse_post_body("must roll back"))
                .build(),
        )
        .await;

        assert!(matches!(
            result,
            Err(crate::WriteScopeError::Operation(
                UpdatePostError::SlugConflict
            ))
        ));
        let retained = env
            .posts()
            .get_post_by_id(edited.post_id, &ViewerIdentity::Local { user_id: user })
            .await
            .unwrap()
            .expect("the losing draft remains readable");
        assert_eq!(retained.slug, edited.slug);
        assert_ne!(retained.body, parse_post_body("must roll back"));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn concurrent_draft_updates_arbitrate_one_free_slug_atomically(#[case] backend: Backend) {
        let env = backend.setup().await;
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let first = SeedRawPost::new(user)
            .slug("first-racing-draft")
            .draft()
            .seed(env.posts(), env.write_scope())
            .await;
        let second = SeedRawPost::new(user)
            .slug("second-racing-draft")
            .draft()
            .seed(env.posts(), env.write_scope())
            .await;
        let viewer = ViewerIdentity::Local { user_id: user };
        let first_before = env
            .posts()
            .get_post_by_id(first.post_id, &viewer)
            .await
            .unwrap()
            .unwrap();
        let second_before = env
            .posts()
            .get_post_by_id(second.post_id, &viewer)
            .await
            .unwrap()
            .unwrap();

        let barrier = Arc::new(Barrier::new(3));
        let first_update = tokio::spawn({
            let posts = env.posts();
            let write_scope = env.write_scope();
            let barrier = Arc::clone(&barrier);
            async move {
                barrier.wait().await;
                update_post_scoped(
                    posts,
                    write_scope,
                    first.post_id,
                    user,
                    UpdateRawPost::new("racing-draft-slug")
                        .unpublish()
                        .body(parse_post_body("first race winner"))
                        .build(),
                )
                .await
            }
        });
        let second_update = tokio::spawn({
            let posts = env.posts();
            let write_scope = env.write_scope();
            let barrier = Arc::clone(&barrier);
            async move {
                barrier.wait().await;
                update_post_scoped(
                    posts,
                    write_scope,
                    second.post_id,
                    user,
                    UpdateRawPost::new("racing-draft-slug")
                        .unpublish()
                        .body(parse_post_body("second race winner"))
                        .build(),
                )
                .await
            }
        });
        barrier.wait().await;
        let first_result = first_update
            .await
            .expect("first update task does not panic");
        let second_result = second_update
            .await
            .expect("second update task does not panic");
        let results = [&first_result, &second_result];
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(
                    result,
                    Err(crate::WriteScopeError::Operation(
                        UpdatePostError::SlugConflict
                    ))
                ))
                .count(),
            1
        );

        let first_after = env
            .posts()
            .get_post_by_id(first_before.post_id, &viewer)
            .await
            .unwrap()
            .unwrap();
        let second_after = env
            .posts()
            .get_post_by_id(second_before.post_id, &viewer)
            .await
            .unwrap()
            .unwrap();
        let (loser_before, loser_after) = if first_result.is_err() {
            (&first_before, &first_after)
        } else {
            (&second_before, &second_after)
        };
        assert_eq!(loser_after.post_id, loser_before.post_id);
        assert_eq!(loser_after.slug, loser_before.slug);
        assert_eq!(loser_after.body, loser_before.body);
        assert_eq!(loser_after.updated_at, loser_before.updated_at);
        assert_eq!(
            [first_after, second_after]
                .iter()
                .filter(|record| record.slug == "racing-draft-slug")
                .count(),
            1
        );
    }

    /// Two independent edits whose old/new media sets are reversed must complete:
    /// `PostgreSQL` acquires their common advisory keys in one order, while `SQLite`
    /// serializes both writers through its immediate transaction.
    #[apply(backends)]
    #[tokio::test]
    async fn opposite_media_updates_complete_without_deadlock(#[case] backend: Backend) {
        let env = backend.setup().await;
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let first = media_url_for("first-lock.jpg");
        let second = media_url_for("second-lock.jpg");
        let first_post = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            user,
            parse_post_body(&format!("<img src=\"{first}\">")),
        )
        .await;
        let second_post = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            user,
            parse_post_body(&format!("<img src=\"{second}\">")),
        )
        .await;

        let barrier = Arc::new(Barrier::new(3));
        let first_update = tokio::spawn({
            let posts = env.posts();
            let feed_events = env.feed_events();
            let write_scope = env.write_scope();
            let barrier = Arc::clone(&barrier);
            let body = parse_post_body(&format!("<img src=\"{second}\">"));
            async move {
                barrier.wait().await;
                update_post_body_via_service(
                    posts,
                    feed_events,
                    write_scope,
                    first_post,
                    user,
                    body,
                )
                .await;
            }
        });
        let second_update = tokio::spawn({
            let posts = env.posts();
            let feed_events = env.feed_events();
            let write_scope = env.write_scope();
            let barrier = Arc::clone(&barrier);
            let body = parse_post_body(&format!("<img src=\"{first}\">"));
            async move {
                barrier.wait().await;
                update_post_body_via_service(
                    posts,
                    feed_events,
                    write_scope,
                    second_post,
                    user,
                    body,
                )
                .await;
            }
        });
        barrier.wait().await;

        tokio::time::timeout(Duration::from_secs(5), async {
            first_update
                .await
                .expect("first update task does not panic");
            second_update
                .await
                .expect("second update task does not panic");
        })
        .await
        .expect("opposite media updates must not deadlock");

        assert_eq!(
            env.current_post_media(first_post).await[0].0,
            media_ref_for("second-lock.jpg"),
            "the first post completed its reversed update"
        );
        assert_eq!(
            env.current_post_media(second_post).await[0].0,
            media_ref_for("first-lock.jpg"),
            "the second post completed its reversed update"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn reversed_media_batches_complete_without_deadlock(#[case] backend: Backend) {
        let env = backend.setup().await;
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let first = media_url_for("batch-first-lock.jpg");
        let second = media_url_for("batch-second-lock.jpg");
        let forward = [
            SeedRawPost::new(user)
                .body(parse_post_body(&format!("<img src=\"{first}\">")))
                .build(),
            SeedRawPost::new(user)
                .body(parse_post_body(&format!("<img src=\"{second}\">")))
                .build(),
        ];
        let reverse = [
            SeedRawPost::new(user)
                .body(parse_post_body(&format!("<img src=\"{second}\">")))
                .build(),
            SeedRawPost::new(user)
                .body(parse_post_body(&format!("<img src=\"{first}\">")))
                .build(),
        ];
        let forward_media: BTreeSet<_> = forward
            .iter()
            .flat_map(|input| input.rendered.media())
            .map(|reference| reference.media().clone())
            .collect();
        let reverse_media: BTreeSet<_> = reverse
            .iter()
            .flat_map(|input| input.rendered.media())
            .map(|reference| reference.media().clone())
            .collect();
        assert_eq!(
            forward_media, reverse_media,
            "each batch prelocks the full media union before writing either post"
        );

        let barrier = Arc::new(Barrier::new(3));
        let forward_create = tokio::spawn({
            let posts = env.posts();
            let write_scope = env.write_scope();
            let barrier = Arc::clone(&barrier);
            async move {
                barrier.wait().await;
                create_posts_confirmed(posts, write_scope, forward.to_vec()).await
            }
        });
        let reverse_create = tokio::spawn({
            let posts = env.posts();
            let write_scope = env.write_scope();
            let barrier = Arc::clone(&barrier);
            async move {
                barrier.wait().await;
                create_posts_confirmed(posts, write_scope, reverse.to_vec()).await
            }
        });
        barrier.wait().await;

        let (forward_ids, reverse_ids) = tokio::time::timeout(Duration::from_secs(5), async {
            (
                forward_create
                    .await
                    .expect("forward batch task does not panic"),
                reverse_create
                    .await
                    .expect("reverse batch task does not panic"),
            )
        })
        .await
        .expect("reversed batch transactions must not deadlock");
        assert_eq!(forward_ids.len(), 2);
        assert_eq!(reverse_ids.len(), 2);
    }

    /// The post's tag slugs, slug-ordered, read through the normal post read path.
    async fn slugs_of(posts: &dyn PostStorage, post_id: PostId) -> Vec<String> {
        posts
            .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
            .await
            .expect("read post")
            .expect("post exists")
            .tags
            .iter()
            .map(|tag| tag.tag_slug.to_string())
            .collect()
    }

    async fn owner_slugs_of(
        posts: &dyn PostStorage,
        post_id: PostId,
        user_id: UserId,
    ) -> Vec<String> {
        posts
            .get_post_by_id(post_id, &ViewerIdentity::Local { user_id })
            .await
            .expect("read owner post")
            .expect("owner post exists")
            .tags
            .iter()
            .map(|tag| tag.tag_slug.to_string())
            .collect()
    }

    struct CapturedPriorRevision {
        count: i64,
        revision: RawPostRevision,
        tags: Vec<(String, String)>,
        audiences: Vec<(String, String)>,
        media: Vec<(MediaRef, MediaReferenceKind, MediaReferenceForm)>,
    }

    fn assert_complete_prior_revision(
        captured: CapturedPriorRevision,
        prior: &PostRecord,
        prior_audiences: &[AudienceTarget],
        prior_media: &[(MediaRef, MediaReferenceKind, MediaReferenceForm)],
        captured_at: UtcInstant,
    ) -> RevisionId {
        let CapturedPriorRevision {
            count,
            revision,
            tags,
            audiences,
            media,
        } = captured;
        assert_eq!(
            count, 1,
            "one meaningful mutation creates exactly one revision"
        );
        let revision_id = revision.revision_id;
        assert_eq!(revision.post_id, prior.post_id);
        assert_eq!(revision.user_id, prior.user_id);
        assert_eq!(revision.title, prior.title);
        assert_eq!(revision.rendered_title, prior.rendered_title);
        assert_eq!(revision.slug, prior.slug);
        assert_eq!(revision.body, prior.body);
        assert_eq!(revision.format, prior.format);
        assert_eq!(revision.rendered_html, prior.rendered_html);
        assert_eq!(revision.summary, prior.summary);
        assert_eq!(revision.created_at, prior.created_at);
        assert_eq!(revision.updated_at, prior.updated_at);
        assert_eq!(revision.published_at, prior.published_at);
        assert_eq!(revision.deleted_at, prior.deleted_at);
        assert_eq!(revision.captured_at, captured_at);
        assert_eq!(
            tags,
            prior
                .tags
                .iter()
                .map(|tag| (tag.tag_slug.to_string(), tag.tag_display.to_string()))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            audiences,
            prior_audiences
                .iter()
                .filter_map(visibility::audience_target_row)
                .map(|(kind, audience_id)| {
                    (
                        kind.as_ref().to_owned(),
                        audience_id.map_or_else(String::new, |id| i64::from(id).to_string()),
                    )
                })
                .collect::<Vec<_>>()
        );
        assert_eq!(
            media, prior_media,
            "a revision copies the exact current media references rather than extracting anew"
        );
        revision_id
    }

    #[apply(backends)]
    #[tokio::test]
    async fn set_post_tags_adds_removes_and_clears(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let post = SeedRawPost::new(user)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;
        let posts = &*env.posts();

        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &[parse_tag_label("rust"), parse_tag_label("web")],
        )
        .await
        .expect("set initial tags");
        assert_eq!(slugs_of(posts, post).await, vec!["rust", "web"]);

        // Reconcile: "web" drops, "nix" arrives, "rust" stays.
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &[parse_tag_label("rust"), parse_tag_label("nix")],
        )
        .await
        .expect("reconcile tags");
        assert_eq!(slugs_of(posts, post).await, vec!["nix", "rust"]);

        // An empty desired set clears; it is deliberately NOT a no-op, unlike
        // `enqueue_many`'s empty-input early return (#771).
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &[],
        )
        .await
        .expect("clear tags");
        assert!(slugs_of(posts, post).await.is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn set_post_tags_preserves_existing_display_casing(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let post = SeedRawPost::new(user)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;
        let posts = &*env.posts();

        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &[parse_tag_label("Rust")],
        )
        .await
        .expect("initial casing");
        // Same slug, different casing: the stored row is left untouched, so the
        // original casing survives.
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &[parse_tag_label("rUsT")],
        )
        .await
        .expect("re-apply with new casing");

        let record = posts
            .get_post_by_id(post, &ViewerIdentity::Anonymous)
            .await
            .expect("read post")
            .expect("post exists");
        assert_eq!(record.tags.len(), 1);
        assert_eq!(record.tags[0].tag_display, "Rust");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn set_post_tags_is_idempotent_and_absorbs_duplicate_slugs(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let post = SeedRawPost::new(user)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;
        let posts = &*env.posts();

        let desired = [parse_tag_label("rust"), parse_tag_label("web")];
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &desired,
        )
        .await
        .expect("first");
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &desired,
        )
        .await
        .expect("second");
        assert_eq!(slugs_of(posts, post).await, vec!["rust", "web"]);

        // `post_tag_diff` does not dedupe its input, so two labels sharing a slug
        // both reach the insert; the conflict-tolerant insert absorbs the second
        // and the first occurrence's casing wins.
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &[parse_tag_label("Nix"), parse_tag_label("nix")],
        )
        .await
        .expect("duplicate slug in desired");
        let record = posts
            .get_post_by_id(post, &ViewerIdentity::Anonymous)
            .await
            .expect("read post")
            .expect("post exists");
        assert_eq!(record.tags.len(), 1);
        assert_eq!(record.tags[0].tag_display, "Nix");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn set_post_tags_requires_an_active_owner(#[case] backend: Backend) {
        let env = backend.setup().await;
        let owner = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let other = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let post = SeedRawPost::new(owner)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        let missing = set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            PostId::from(999_999),
            owner,
            &[parse_tag_label("rust")],
        )
        .await
        .expect_err("missing post must be rejected");
        assert!(matches!(
            missing,
            crate::WriteScopeError::Operation(TaggingError::PostNotFound)
        ));

        let unauthorized = set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            other,
            &[parse_tag_label("rust")],
        )
        .await
        .expect_err("another owner must be rejected");
        assert!(matches!(
            unauthorized,
            crate::WriteScopeError::Operation(TaggingError::Unauthorized)
        ));

        soft_delete_post_confirmed(env.posts().clone(), env.write_scope().clone(), post, owner)
            .await;
        let deleted = set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            owner,
            &[parse_tag_label("rust")],
        )
        .await
        .expect_err("deleted post must be masked as absent");
        assert!(matches!(
            deleted,
            crate::WriteScopeError::Operation(TaggingError::PostNotFound)
        ));
    }

    /// #339: `set_post_tags` must take its write lock **before** snapshotting the
    /// tags it diffs against, and hold it through the writes — so two writers on
    /// one post serialize and the committed result is exactly the desired set.
    ///
    /// The interleave is forced, not raced: the test holds the same lock
    /// `set_post_tags` takes and acts as a rival writer. A hopeful two-task race
    /// would pass or fail on scheduling and prove nothing.
    #[apply(backends)]
    #[tokio::test]
    async fn set_post_tags_locks_before_snapshotting(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let post = SeedRawPost::new(user)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &[parse_tag_label("alpha")],
        )
        .await
        .expect("seed tags");

        // The rival writer: holds the post write lock and adds "beta", uncommitted.
        let mut rival = env
            .base
            .pool()
            .lock_post_for_write(post)
            .await
            .expect("take post write lock");
        rival
            .add_tag(&parse_tag_label("beta"))
            .await
            .expect("rival adds a tag");

        // Two pooled connections are live at once — this one and the spawned
        // call's — so the pool must allow >= 2. sqlx's default max_connections is
        // 10 and neither backend overrides it; at 1 this would deadlock, not fail.
        //
        // This is also safe under the current-thread runtime `#[tokio::test]`
        // defaults to: sqlx-sqlite runs each connection on its own OS thread
        // (docs/adr/0126-sqlx-sqlite-busy-handler-threading.md).
        let posts = Arc::clone(&env.posts());
        let write_scope = env.write_scope().clone();
        let mut racer = tokio::spawn(async move {
            set_post_tags_confirmed(&write_scope, posts, post, user, &[parse_tag_label("gamma")])
                .await
        });

        // PRECONDITION, not the regression guard: this proves mutual exclusion
        // exists at all. A read-then-lock implementation still blocks here on its
        // writes, so this assertion alone does not catch it — the final one does.
        //
        // 300ms sits well inside SQLite's 5s busy_timeout
        // (storage/src/sqlite/mod.rs), so a correct implementation is still
        // retrying — not failing with SQLITE_BUSY — when the lock is released below.
        assert!(
            tokio::time::timeout(Duration::from_millis(300), &mut racer)
                .await
                .is_err(),
            "set_post_tags completed while another writer held the post write lock; \
             its read-diff-write is not serialized (#339)"
        );

        rival.commit().await.expect("rival commits");
        racer
            .await
            .expect("racer task panicked")
            .expect("set_post_tags failed");

        // THE REGRESSION GUARD. A correct implementation snapshots after the lock
        // is granted, so it sees {alpha, beta}, puts both in `to_remove`, and
        // leaves exactly {gamma}. A read-then-lock implementation snapshots
        // {alpha} before the rival commits, never removes "beta", and leaves
        // {beta, gamma}.
        assert_eq!(slugs_of(&*env.posts(), post).await, vec!["gamma"]);
    }

    /// An abandoned test lock must have the same rollback and reuse behavior on
    /// both backends: its writes stay uncommitted, and it cannot poison the
    /// pooled connection for the next writer.
    #[apply(backends)]
    #[tokio::test]
    async fn dropping_post_write_lock_rolls_back_and_leaves_writer_usable(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let post = SeedRawPost::new(user)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        let mut abandoned = env
            .base
            .pool()
            .lock_post_for_write(post)
            .await
            .expect("take post write lock");
        abandoned
            .add_tag(&parse_tag_label("uncommitted"))
            .await
            .expect("write through held lock");
        drop(abandoned);

        assert_eq!(slugs_of(&*env.posts(), post).await, Vec::<String>::new());

        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &[parse_tag_label("committed")],
        )
        .await
        .expect("subsequent writer succeeds");
        assert_eq!(slugs_of(&*env.posts(), post).await, vec!["committed"]);
    }

    /// #883: the upsert returns the tag id on its **conflict** path, not just when
    /// it inserts. A `DO UPDATE` → `DO NOTHING` regression makes `RETURNING` emit
    /// no row, so `fetch_one` fails — and this is the test that says why.
    ///
    /// Cross-post deliberately: the second post's tag already exists in `tags`, so
    /// the upsert can only take the conflict path.
    #[apply(backends)]
    #[tokio::test]
    async fn set_post_tags_reuses_an_existing_tag_across_posts(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let first = SeedRawPost::new(user)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;
        let second = SeedRawPost::new(user)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;
        let posts = &*env.posts();

        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            first,
            user,
            &[parse_tag_label("rust")],
        )
        .await
        .expect("first post takes the insert path");
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            second,
            user,
            &[parse_tag_label("rust")],
        )
        .await
        .expect("second post takes the conflict path");

        assert_eq!(slugs_of(posts, first).await, vec!["rust"]);
        assert_eq!(slugs_of(posts, second).await, vec!["rust"]);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn set_post_tags_with_unchanged_set_writes_nothing(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let post = SeedRawPost::new(user)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        let desired = [parse_tag_label("rust"), parse_tag_label("web")];
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &desired,
        )
        .await
        .expect("seed tags");

        // Decoy: seeded second, so on SQLite its post_tags rows occupy HIGHER
        // rowids. Without it, `max(rowid)+1` would hand the target's rows their
        // original rowids back after a delete-and-reinsert and this test would
        // pass against the very implementation it exists to reject.
        let decoy = SeedRawPost::new(user)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            decoy,
            user,
            &[parse_tag_label("decoy-a"), parse_tag_label("decoy-b")],
        )
        .await
        .expect("seed decoy");

        let before = env.physical_post_tag_row_ids(post).await;
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post,
            user,
            &desired,
        )
        .await
        .expect("re-apply the identical set");
        let after = env.physical_post_tag_row_ids(post).await;

        assert_eq!(
            before, after,
            "rows were rewritten; set_post_tags must leave unchanged tags physically untouched"
        );
    }
    #[apply(backends)]
    #[tokio::test]
    async fn manage_posts_is_owner_scoped_state_filtered_and_keyset_paginated(
        #[case] backend: Backend,
    ) {
        // The page boundary must be storage-bounded and stable even when timestamps tie;
        // Deleted and foreign Posts never enter the owner's management result.
        let env = backend.setup().await;
        let corpus = seed_management_corpus(&env).await;
        let request = management_request(
            PostManagementStateFilter::All,
            PostManagementAudienceFilter::All,
            "",
            None,
            2,
        );
        let first = env
            .posts()
            .list_managed_posts(corpus.owner, &request)
            .await
            .unwrap();
        assert_eq!(first.posts.len(), 2);
        let cursor = first.next_cursor.expect("four rows have a second page");
        let second = env
            .posts()
            .list_managed_posts(
                corpus.owner,
                &management_request(
                    PostManagementStateFilter::All,
                    PostManagementAudienceFilter::All,
                    "",
                    Some(cursor),
                    2,
                ),
            )
            .await
            .unwrap();
        assert!(second.next_cursor.is_none());
        let mut ids = first
            .posts
            .into_iter()
            .chain(second.posts)
            .map(|post| post.post_id)
            .collect::<Vec<_>>();
        ids.sort_unstable();
        let mut expected = vec![
            corpus.draft,
            corpus.scheduled,
            corpus.published_private,
            corpus.published_named,
        ];
        expected.sort_unstable();
        assert_eq!(ids, expected);
        assert!(!ids.contains(&corpus.other));
        assert!(!ids.contains(&corpus.deleted));

        for (state, expected_ids) in [
            (PostManagementStateFilter::Draft, vec![corpus.draft]),
            (PostManagementStateFilter::Scheduled, vec![corpus.scheduled]),
            (
                PostManagementStateFilter::Published,
                vec![corpus.published_private, corpus.published_named],
            ),
        ] {
            let page = env
                .posts()
                .list_managed_posts(
                    corpus.owner,
                    &management_request(state, PostManagementAudienceFilter::All, "", None, 10),
                )
                .await
                .unwrap();
            let mut found = page
                .posts
                .into_iter()
                .map(|post| post.post_id)
                .collect::<Vec<_>>();
            found.sort_unstable();
            let mut expected_ids = expected_ids;
            expected_ids.sort_unstable();
            assert_eq!(found, expected_ids);
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn manage_posts_filters_complete_audiences_and_normalized_literal_search(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let corpus = seed_management_corpus(&env).await;
        for (audience, expected) in [
            (PostManagementAudienceFilter::Public, corpus.draft),
            (PostManagementAudienceFilter::Subscribers, corpus.scheduled),
            (
                PostManagementAudienceFilter::Private,
                corpus.published_private,
            ),
            (
                PostManagementAudienceFilter::Named(corpus.named_audience),
                corpus.published_named,
            ),
        ] {
            let page = env
                .posts()
                .list_managed_posts(
                    corpus.owner,
                    &management_request(PostManagementStateFilter::All, audience, "", None, 10),
                )
                .await
                .unwrap();
            assert_eq!(page.posts.len(), 1);
            assert_eq!(page.posts[0].post_id, expected);
        }
        let named = env
            .posts()
            .list_managed_posts(
                corpus.owner,
                &management_request(
                    PostManagementStateFilter::All,
                    PostManagementAudienceFilter::Named(corpus.named_audience),
                    "named-post",
                    None,
                    10,
                ),
            )
            .await
            .unwrap();
        assert_eq!(
            named.posts[0].audiences,
            vec![AudienceTarget::Named(corpus.named_audience)]
        );
        let normalized = env
            .posts()
            .list_managed_posts(
                corpus.owner,
                &management_request(
                    PostManagementStateFilter::All,
                    PostManagementAudienceFilter::All,
                    "  ALPHA\tDRAFT  ",
                    None,
                    10,
                ),
            )
            .await
            .unwrap();
        assert_eq!(normalized.posts[0].post_id, corpus.draft);
        let literal_wildcard = env
            .posts()
            .list_managed_posts(
                corpus.owner,
                &management_request(
                    PostManagementStateFilter::All,
                    PostManagementAudienceFilter::All,
                    "%_",
                    None,
                    10,
                ),
            )
            .await
            .unwrap();
        assert!(literal_wildcard.posts.is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn management_selection_resolves_exact_owner_scoped_snapshots(#[case] backend: Backend) {
        // Explicit targets may span pages, while all-matching captures exactly the rows
        // present now. Missing, foreign, and Deleted IDs reject instead of narrowing.
        let env = backend.setup().await;
        let corpus = seed_management_corpus(&env).await;
        let explicit = env
            .posts()
            .resolve_post_selection(
                corpus.owner,
                &PostSelectionIntent::Explicit(vec![
                    corpus.published_named,
                    corpus.draft,
                    corpus.draft,
                ]),
            )
            .await
            .unwrap();
        assert_eq!(explicit.selected_count(), 2);
        assert!(explicit.targets[0].post_id < explicit.targets[1].post_id);

        let published_filter = management_request(
            PostManagementStateFilter::Published,
            PostManagementAudienceFilter::All,
            "",
            None,
            1,
        );
        let snapshot = env
            .posts()
            .resolve_post_selection(
                corpus.owner,
                &PostSelectionIntent::AllMatching(published_filter),
            )
            .await
            .unwrap();
        assert_eq!(
            snapshot.selected_count(),
            2,
            "page size cannot cap a snapshot"
        );
        assert_eq!(
            snapshot
                .targets
                .iter()
                .map(|target| target.post_id)
                .collect::<Vec<_>>(),
            vec![corpus.published_private, corpus.published_named]
        );

        for unavailable in [corpus.other, corpus.deleted, PostId::from(999_999)] {
            let error = env
                .posts()
                .resolve_post_selection(
                    corpus.owner,
                    &PostSelectionIntent::Explicit(vec![corpus.draft, unavailable]),
                )
                .await
                .unwrap_err();
            assert!(matches!(error, ResolvePostSelectionError::Unavailable));
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn empty_bulk_snapshot_is_a_no_op(#[case] backend: Backend) {
        let env = backend.setup().await;
        let [owner] = seed_users::<1>(Arc::clone(&env.users()), env.write_scope().clone()).await;
        let evidence = bulk_mutate_confirmed(
            &env,
            owner,
            ManagementSelectionSnapshot {
                targets: Vec::new(),
            },
            BulkPostOperation::Delete,
        )
        .await
        .unwrap();
        assert_eq!(evidence.result.selected_count, 0);
        assert_eq!(evidence.result.changed_count, 0);
        assert!(evidence.feed_paths.is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn bulk_audience_change_is_atomic_set_based_and_skips_noops(#[case] backend: Backend) {
        let env = backend.setup().await;
        let corpus = seed_management_corpus(&env).await;
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            corpus.draft,
            corpus.owner,
            &[parse_tag_label("bulk-tag")],
        )
        .await
        .unwrap();
        let snapshot = env
            .posts()
            .resolve_post_selection(
                corpus.owner,
                &PostSelectionIntent::Explicit(vec![corpus.draft, corpus.scheduled]),
            )
            .await
            .unwrap();
        let evidence = bulk_mutate_confirmed(
            &env,
            corpus.owner,
            snapshot,
            BulkPostOperation::ChangeAudience(vec![AudienceTarget::Subscribers]),
        )
        .await
        .unwrap();
        assert_eq!(evidence.result.selected_count, 2);
        assert_eq!(evidence.result.changed_count, 1);

        let page = env
            .posts()
            .list_managed_posts(
                corpus.owner,
                &management_request(
                    PostManagementStateFilter::All,
                    PostManagementAudienceFilter::Subscribers,
                    "",
                    None,
                    10,
                ),
            )
            .await
            .unwrap();
        let found = page
            .posts
            .into_iter()
            .map(|post| post.post_id)
            .collect::<HashSet<_>>();
        assert_eq!(found, HashSet::from([corpus.draft, corpus.scheduled]));

        let history = env
            .posts()
            .list_post_revision_history(corpus.owner, corpus.draft, None, "10".parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(history.revisions.len(), 2);
        let detail = env
            .posts()
            .get_post_revision_detail(corpus.owner, corpus.draft, history.revisions[0].revision_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.revision.audiences, vec![AudienceTarget::Public]);
        assert_eq!(detail.revision.tags.len(), 1);
        assert_eq!(detail.revision.tags[0].tag.as_ref(), "bulk-tag");

        let scheduled_history = env
            .posts()
            .list_post_revision_history(corpus.owner, corpus.scheduled, None, "10".parse().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert!(scheduled_history.revisions.is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn stale_bulk_snapshot_rolls_back_every_target(#[case] backend: Backend) {
        let env = backend.setup().await;
        let corpus = seed_management_corpus(&env).await;
        let snapshot = env
            .posts()
            .resolve_post_selection(
                corpus.owner,
                &PostSelectionIntent::Explicit(vec![corpus.draft, corpus.published_private]),
            )
            .await
            .unwrap();
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            corpus.draft,
            corpus.owner,
            &[parse_tag_label("changed")],
        )
        .await
        .unwrap();

        let error = bulk_mutate_confirmed(
            &env,
            corpus.owner,
            snapshot,
            BulkPostOperation::ChangeAudience(vec![AudienceTarget::Subscribers]),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, BulkPostMutationError::SnapshotConflict));

        let private = env
            .posts()
            .list_managed_posts(
                corpus.owner,
                &management_request(
                    PostManagementStateFilter::All,
                    PostManagementAudienceFilter::Private,
                    "",
                    None,
                    10,
                ),
            )
            .await
            .unwrap();
        assert!(
            private
                .posts
                .iter()
                .any(|post| post.post_id == corpus.published_private)
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn bulk_delete_preserves_deleted_history(#[case] backend: Backend) {
        let env = backend.setup().await;
        let corpus = seed_management_corpus(&env).await;
        let snapshot = env
            .posts()
            .resolve_post_selection(
                corpus.owner,
                &PostSelectionIntent::Explicit(vec![corpus.draft, corpus.published_private]),
            )
            .await
            .unwrap();
        let evidence =
            bulk_mutate_confirmed(&env, corpus.owner, snapshot, BulkPostOperation::Delete)
                .await
                .unwrap();
        assert_eq!(evidence.result.selected_count, 2);
        assert_eq!(evidence.result.changed_count, 2);

        let active = env
            .posts()
            .resolve_post_selection(
                corpus.owner,
                &PostSelectionIntent::Explicit(vec![corpus.draft]),
            )
            .await;
        assert!(matches!(
            active,
            Err(ResolvePostSelectionError::Unavailable)
        ));
        let history = env
            .posts()
            .list_post_revision_history(
                corpus.owner,
                corpus.published_private,
                None,
                "10".parse().unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(history.revisions.len(), 1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn uncapped_bulk_delete_partitions_backend_bind_batches(#[case] backend: Backend) {
        let env = backend.setup().await;
        let [owner] = seed_users::<1>(Arc::clone(&env.users()), env.write_scope().clone()).await;
        let inputs = (0..=crate::sql::SET_OPERATION_BIND_BATCH)
            .map(|index| {
                SeedRawPost::new(owner)
                    .slug(format!("bulk-bind-{index}"))
                    .build()
            })
            .collect();
        let ids =
            create_posts_confirmed(env.posts().clone(), env.write_scope().clone(), inputs).await;
        let snapshot = env
            .posts()
            .resolve_post_selection(owner, &PostSelectionIntent::Explicit(ids.clone()))
            .await
            .unwrap();
        assert_eq!(snapshot.targets.len(), ids.len());

        let evidence = bulk_mutate_confirmed(&env, owner, snapshot, BulkPostOperation::Delete)
            .await
            .unwrap();
        assert_eq!(evidence.result.selected_count, ids.len());
        assert_eq!(evidence.result.changed_count, ids.len());
        assert!(matches!(
            env.posts()
                .resolve_post_selection(owner, &PostSelectionIntent::Explicit(vec![ids[0]]))
                .await,
            Err(ResolvePostSelectionError::Unavailable)
        ));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn post_management_projection_tracks_meaningful_mutations(#[case] backend: Backend) {
        // Exact snapshots rely on this token moving for every durable Post mutation while
        // semantic no-ops retain the same token and search projection.
        let env = backend.setup().await;
        let [user] = seed_users::<1>(Arc::clone(&env.users()), env.write_scope().clone()).await;
        let post_id = SeedRawPost::new(user)
            .slug("first-slug")
            .title("Straße  Post")
            .draft()
            .seed(Arc::clone(&env.posts()), env.write_scope().clone())
            .await
            .post_id;
        assert_eq!(
            management_projection(&env, post_id).await,
            (
                "strasse post first-slug".to_owned(),
                PostMutationVersion::initial()
            )
        );

        let edit = || {
            UpdateRawPost::new("changed-slug")
                .title("SECOND\tTITLE")
                .unpublish()
                .build()
        };
        update_post_confirmed(
            Arc::clone(&env.posts()),
            env.write_scope().clone(),
            post_id,
            user,
            edit(),
        )
        .await;
        let (search_text, version) = management_projection(&env, post_id).await;
        assert_eq!(search_text, "second title changed-slug");
        assert_eq!(version.value(), 2);

        update_post_confirmed(
            Arc::clone(&env.posts()),
            env.write_scope().clone(),
            post_id,
            user,
            edit(),
        )
        .await;
        assert_eq!(management_projection(&env, post_id).await.1.value(), 2);

        publish_post_confirmed(
            Arc::clone(&env.posts()),
            env.write_scope().clone(),
            post_id,
            user,
        )
        .await;
        assert_eq!(management_projection(&env, post_id).await.1.value(), 3);
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post_id,
            user,
            &[parse_tag_label("rust")],
        )
        .await
        .expect("tag mutation succeeds");
        assert_eq!(management_projection(&env, post_id).await.1.value(), 4);
        soft_delete_post_confirmed(
            Arc::clone(&env.posts()),
            env.write_scope().clone(),
            post_id,
            user,
        )
        .await;
        assert_eq!(management_projection(&env, post_id).await.1.value(), 5);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn update_post_semantic_no_op_keeps_timestamp_and_revision_count(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let owner = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let post = SeedRawPost::new(owner)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;
        let input = UpdateRawPost::new("semantic-no-op").build();

        let first = update_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post,
            owner,
            input.clone(),
        )
        .await;
        let revision_count = env
            .count_post_revisions(post)
            .await
            .expect("count revisions");

        let unchanged = update_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post,
            owner,
            input,
        )
        .await;

        assert_eq!(unchanged.updated_at, first.updated_at);
        assert_eq!(
            env.count_post_revisions(post)
                .await
                .expect("count revisions after no-op"),
            revision_count,
            "a canonical full-state no-op must not create a revision"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn update_post_without_audiences_compares_and_archives_the_current_set(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let owner = SeedUser::new()
            .seed(env.users(), env.write_scope())
            .await
            .user_id;
        let post = SeedRawPost::new(owner)
            .audiences(vec![AudienceTarget::Subscribers])
            .seed(env.posts(), env.write_scope())
            .await
            .post_id;
        let input = UpdateRawPost::new("audiences-omitted").audiences_omitted();
        let update = |input: UpdateRawPost| {
            update_post_confirmed(env.posts(), env.write_scope(), post, owner, input.build())
        };

        let first = update(input.clone()).await;
        let revisions = env.count_post_revisions(post).await.unwrap();
        assert_eq!(revisions, 1);
        let revision = env.single_post_revision(post).await;
        assert_eq!(
            env.post_revision_audiences(revision.revision_id).await,
            vec![("subscribers".to_string(), String::new())]
        );

        let unchanged = update(input).await;
        assert_eq!(unchanged.updated_at, first.updated_at);
        assert_eq!(env.count_post_revisions(post).await.unwrap(), revisions);
        assert_eq!(
            env.posts().get_post_audiences(post).await.unwrap(),
            vec![AudienceTarget::Subscribers]
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn update_post_archives_complete_prior_state_in_single_revision(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let owner = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let old_media = seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            owner,
            "revision-prior.jpg",
        )
        .await;
        let new_media = seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            owner,
            "revision-current.jpg",
        )
        .await;
        let prior_body = parse_post_body(&format!(
            "<img src=\"{}\">",
            media_url_for("revision-prior.jpg")
        ));
        let seed = SeedRawPost::new(owner)
            .draft()
            .slug("revision-prior-slug")
            .body(prior_body)
            .format(PostFormat::Html)
            .summary(parse_post_summary("prior summary"))
            .audiences(vec![AudienceTarget::Subscribers])
            .tags(["PriorTag", "AnotherTag"])
            .build();
        let post_id = create_post_confirmed(env.posts().clone(), env.write_scope().clone(), seed)
            .await
            .post_id;
        let prior = env
            .posts()
            .get_post_by_id(post_id, &ViewerIdentity::Local { user_id: owner })
            .await
            .expect("read prior post")
            .expect("prior post exists");
        let prior_audiences = env
            .posts()
            .get_post_audiences(post_id)
            .await
            .expect("read prior audiences");
        let prior_media = env
            .post_media_for_subject(
                post_id,
                PersistedMediaSubjectKind::Current,
                RevisionId::from(0),
            )
            .await;
        assert_eq!(
            prior_media,
            vec![(
                old_media.clone(),
                MediaReferenceKind::Local,
                media_url_for("revision-prior.jpg")
                    .parse()
                    .expect("valid prior media form"),
            )],
            "the prior current row retains the exact parsed reference form"
        );
        let capture_clock = parse_utc_instant("2026-08-27T12:00:00Z");

        let updated = update_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            owner,
            UpdateRawPost::new("revision-current-slug")
                .title("Current title")
                .body(parse_post_body(&format!(
                    "<p><img src=\"{}\"></p>",
                    media_url_for("revision-current.jpg")
                )))
                .format(PostFormat::Markdown)
                .summary(parse_post_summary("current summary"))
                .audiences(vec![AudienceTarget::Public])
                .tags(["CurrentTag"])
                .request_clock(capture_clock)
                .build(),
        )
        .await;

        let revision_count = env
            .count_post_revisions(post_id)
            .await
            .expect("count post revisions");
        let revision = env.single_post_revision(post_id).await;
        let revision_id = revision.revision_id;
        let revision_tags = env.post_revision_tags(revision_id).await;
        let revision_audiences = env.post_revision_audiences(revision_id).await;
        let revision_media = env
            .post_media_for_subject(post_id, PersistedMediaSubjectKind::Revision, revision_id)
            .await;
        let revision_id = assert_complete_prior_revision(
            CapturedPriorRevision {
                count: revision_count,
                revision,
                tags: revision_tags,
                audiences: revision_audiences,
                media: revision_media,
            },
            &prior,
            &prior_audiences,
            &prior_media,
            capture_clock,
        );
        assert_eq!(
            env.post_media_for_subject(
                post_id,
                PersistedMediaSubjectKind::Current,
                RevisionId::from(0),
            )
            .await,
            vec![(
                new_media,
                MediaReferenceKind::Local,
                media_url_for("revision-current.jpg")
                    .parse()
                    .expect("valid current media form"),
            )],
            "the current subject is replaced while the revision retains the prior form"
        );
        assert_eq!(
            env.count_post_media_for_subject(
                post_id,
                PersistedMediaSubjectKind::Revision,
                revision_id,
            )
            .await,
            1,
            "the copied row carries the revision subject key"
        );
        assert_eq!(updated.title, Some(parse_post_title("Current title")));
        assert_eq!(old_media, media_ref_for("revision-prior.jpg"));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn update_post_with_only_tags_changed_archives_complete_prior_state(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let owner = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            owner,
            "tag-only.jpg",
        )
        .await;
        let body = parse_post_body(&format!("<img src=\"{}\">", media_url_for("tag-only.jpg")));
        let post_id = SeedRawPost::new(owner)
            .draft()
            .slug("tag-only")
            .body(body.clone())
            .audiences(vec![AudienceTarget::Subscribers])
            .tags(["OldTag"])
            .seed(env.posts().clone(), env.write_scope().clone())
            .await
            .post_id;
        let prior = env
            .posts()
            .get_post_by_id(post_id, &ViewerIdentity::Local { user_id: owner })
            .await
            .unwrap()
            .unwrap();
        let audiences = env.posts().get_post_audiences(post_id).await.unwrap();
        let media = env
            .post_media_for_subject(
                post_id,
                PersistedMediaSubjectKind::Current,
                RevisionId::from(0),
            )
            .await;
        let clock = parse_utc_instant("2026-08-27T12:01:00Z");

        update_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            owner,
            UpdateRawPost::new("tag-only")
                .title(prior.title.as_ref().unwrap().as_ref())
                .body(body)
                .format(prior.format)
                .summary(prior.summary.clone())
                .audiences(audiences.clone())
                .tags(["NewTag"])
                .request_clock(clock)
                .build(),
        )
        .await;

        let revision_count = env
            .count_post_revisions(post_id)
            .await
            .expect("count post revisions");
        let revision = env.single_post_revision(post_id).await;
        let revision_id = revision.revision_id;
        let revision_tags = env.post_revision_tags(revision_id).await;
        let revision_audiences = env.post_revision_audiences(revision_id).await;
        let revision_media = env
            .post_media_for_subject(post_id, PersistedMediaSubjectKind::Revision, revision_id)
            .await;
        assert_complete_prior_revision(
            CapturedPriorRevision {
                count: revision_count,
                revision,
                tags: revision_tags,
                audiences: revision_audiences,
                media: revision_media,
            },
            &prior,
            &audiences,
            &media,
            clock,
        );
        assert_eq!(
            owner_slugs_of(&*env.posts(), post_id, owner).await,
            vec!["newtag"]
        );
        assert_eq!(
            env.posts().get_post_audiences(post_id).await.unwrap(),
            audiences
        );
        assert_eq!(
            env.post_media_for_subject(
                post_id,
                PersistedMediaSubjectKind::Current,
                RevisionId::from(0),
            )
            .await,
            media
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn update_post_with_only_audiences_changed_archives_complete_prior_state(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let owner = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            owner,
            "audience-only.jpg",
        )
        .await;
        let body = parse_post_body(&format!(
            "<img src=\"{}\">",
            media_url_for("audience-only.jpg")
        ));
        let post_id = SeedRawPost::new(owner)
            .draft()
            .slug("audience-only")
            .body(body.clone())
            .audiences(vec![AudienceTarget::Subscribers])
            .tags(["KeptTag"])
            .seed(env.posts().clone(), env.write_scope().clone())
            .await
            .post_id;
        let prior = env
            .posts()
            .get_post_by_id(post_id, &ViewerIdentity::Local { user_id: owner })
            .await
            .unwrap()
            .unwrap();
        let audiences = env.posts().get_post_audiences(post_id).await.unwrap();
        let media = env
            .post_media_for_subject(
                post_id,
                PersistedMediaSubjectKind::Current,
                RevisionId::from(0),
            )
            .await;
        let clock = parse_utc_instant("2026-08-27T12:02:00Z");

        update_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            owner,
            UpdateRawPost::new("audience-only")
                .title(prior.title.as_ref().unwrap().as_ref())
                .body(body)
                .format(prior.format)
                .summary(prior.summary.clone())
                .audiences(vec![AudienceTarget::Public])
                .tags(["KeptTag"])
                .request_clock(clock)
                .build(),
        )
        .await;

        let revision_count = env
            .count_post_revisions(post_id)
            .await
            .expect("count post revisions");
        let revision = env.single_post_revision(post_id).await;
        let revision_id = revision.revision_id;
        let revision_tags = env.post_revision_tags(revision_id).await;
        let revision_audiences = env.post_revision_audiences(revision_id).await;
        let revision_media = env
            .post_media_for_subject(post_id, PersistedMediaSubjectKind::Revision, revision_id)
            .await;
        assert_complete_prior_revision(
            CapturedPriorRevision {
                count: revision_count,
                revision,
                tags: revision_tags,
                audiences: revision_audiences,
                media: revision_media,
            },
            &prior,
            &audiences,
            &media,
            clock,
        );
        assert_eq!(
            owner_slugs_of(&*env.posts(), post_id, owner).await,
            vec!["kepttag"]
        );
        assert_eq!(
            env.posts().get_post_audiences(post_id).await.unwrap(),
            vec![AudienceTarget::Public]
        );
        assert_eq!(
            env.post_media_for_subject(
                post_id,
                PersistedMediaSubjectKind::Current,
                RevisionId::from(0),
            )
            .await,
            media
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn update_post_with_only_media_changed_archives_complete_prior_state(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let owner = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            owner,
            "media-only-prior.jpg",
        )
        .await;
        let current_media = seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            owner,
            "media-only-current.jpg",
        )
        .await;
        let prior_body = parse_post_body(&format!(
            "<img src=\"{}\">",
            media_url_for("media-only-prior.jpg")
        ));
        let post_id = SeedRawPost::new(owner)
            .draft()
            .slug("media-only")
            .body(prior_body)
            .audiences(vec![AudienceTarget::Subscribers])
            .tags(["KeptTag"])
            .seed(env.posts().clone(), env.write_scope().clone())
            .await
            .post_id;
        let prior = env
            .posts()
            .get_post_by_id(post_id, &ViewerIdentity::Local { user_id: owner })
            .await
            .unwrap()
            .unwrap();
        let audiences = env.posts().get_post_audiences(post_id).await.unwrap();
        let media = env
            .post_media_for_subject(
                post_id,
                PersistedMediaSubjectKind::Current,
                RevisionId::from(0),
            )
            .await;
        let clock = parse_utc_instant("2026-08-27T12:03:00Z");

        update_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            owner,
            UpdateRawPost::new("media-only")
                .title(prior.title.as_ref().unwrap().as_ref())
                .body(parse_post_body(&format!(
                    "<img src=\"{}\">",
                    media_url_for("media-only-current.jpg")
                )))
                .format(prior.format)
                .summary(prior.summary.clone())
                .audiences(audiences.clone())
                .tags(["KeptTag"])
                .request_clock(clock)
                .build(),
        )
        .await;

        let revision_count = env
            .count_post_revisions(post_id)
            .await
            .expect("count post revisions");
        let revision = env.single_post_revision(post_id).await;
        let revision_id = revision.revision_id;
        let revision_tags = env.post_revision_tags(revision_id).await;
        let revision_audiences = env.post_revision_audiences(revision_id).await;
        let revision_media = env
            .post_media_for_subject(post_id, PersistedMediaSubjectKind::Revision, revision_id)
            .await;
        assert_complete_prior_revision(
            CapturedPriorRevision {
                count: revision_count,
                revision,
                tags: revision_tags,
                audiences: revision_audiences,
                media: revision_media,
            },
            &prior,
            &audiences,
            &media,
            clock,
        );
        assert_eq!(
            owner_slugs_of(&*env.posts(), post_id, owner).await,
            vec!["kepttag"]
        );
        assert_eq!(
            env.posts().get_post_audiences(post_id).await.unwrap(),
            audiences
        );
        assert_eq!(
            env.post_media_for_subject(
                post_id,
                PersistedMediaSubjectKind::Current,
                RevisionId::from(0),
            )
            .await,
            vec![(
                current_media,
                MediaReferenceKind::Local,
                media_url_for("media-only-current.jpg")
                    .parse()
                    .expect("valid current media form"),
            )]
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn get_post_audiences_rejects_an_unknown_target_kind(#[case] backend: Backend) {
        // Decoding `tk.name` as `TargetKind` surfaces an unrecognised value as a query
        // error (#728). It must not be silently dropped — that would lose an audience
        // row with no error and no log.
        let env = backend.setup().await;
        let author = SeedUser::new()
            .seed(env.users(), env.write_scope())
            .await
            .user_id;
        let post = SeedRawPost::new(author)
            .audiences(vec![AudienceTarget::Public])
            .seed(env.posts(), env.write_scope())
            .await;
        assert_eq!(
            env.posts().get_post_audiences(post.post_id).await.unwrap(),
            vec![AudienceTarget::Public],
            "precondition: the audience reads back before tampering"
        );

        // Only reachable by DB tampering or a migration that renames a lookup row.
        env.base
            .pool()
            .execute("UPDATE target_kinds SET name = 'bogus' WHERE name = 'public'")
            .await
            .unwrap();

        let err = env
            .posts()
            .get_post_audiences(post.post_id)
            .await
            .unwrap_err();
        assert!(
            matches!(err, sqlx::Error::ColumnDecode { .. }),
            "an unrecognised kind must surface as a decode error, not a shorter list: {err:?}"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn continuation_reporting_feed_urls_needing_catchup_skips_a_row_whose_feed_url_no_longer_parses(
        #[case] backend: Backend,
    ) {
        // A `feed_url` that will not decode into a `FeedPath` must cost only its own
        // row (docs/adr/0122-one-bad-row-must-not-stop-the-scan.md).
        let env = backend.setup().await;
        let author = SeedUser::new()
            .seed(env.users(), env.write_scope())
            .await
            .user_id;
        let now = UtcInstant::now();
        SeedRawPost::new(author)
            .published_at(now)
            .seed(env.posts(), env.write_scope())
            .await;

        // Two stale cached feeds, both older than the post above, so both would need
        // catch-up if they were readable.
        let stale = UtcInstant::try_from(
            now.value()
                .checked_sub(Duration::from_hours(1))
                .expect("test instant remains representable"),
        )
        .expect("test instant is within application bounds");
        for url in ["/feed.rss", "/feed.atom"] {
            SeedFeedCache::new(fp(url))
                .body("<rss/>".to_owned())
                .etag(parse_etag("\"sha256-deadbeef\""))
                .representation_modified_at(stale)
                .generated_at(stale)
                .seed(env.feed_cache(), env.write_scope())
                .await;
        }
        // Only reachable by DB tampering or a row written under a looser grammar:
        // `FeedPath`'s validating bridge rejects this on read.
        env.base
            .pool()
            .execute(
                "UPDATE feed_cache SET feed_url = 'not-a-feed-path' WHERE feed_url = '/feed.atom'",
            )
            .await
            .unwrap();
        env.base
            .pool()
            .execute(
                "INSERT INTO feed_cache \
                 (feed_url, body, etag, content_type, representation_modified_at, generated_at, semantic_fingerprint) \
                 SELECT 'also-not-a-feed-path', body, etag, content_type, representation_modified_at, generated_at, semantic_fingerprint \
                 FROM feed_cache WHERE feed_url = 'not-a-feed-path'",
            )
            .await
            .unwrap();

        let posts = env.posts();
        let (needing, trace) =
            crate::helpers::swallowed_test::capture_async(posts.feed_urls_needing_catchup(now))
                .await;
        let needing = needing.unwrap();

        assert_eq!(
            needing,
            vec![fp("/feed.rss")],
            "the readable stale feed is still reported, and the corrupt row is skipped \
             rather than failing the whole scan"
        );
        crate::helpers::swallowed_test::assert_one_report(
            &trace,
            "storage.feed_cache.decode_feed_path",
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn lifecycle_decode_failure_rolls_back_revision_and_state(#[case] backend: Backend) {
        let env = backend.setup().await;
        let owner = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let post_id = SeedRawPost::new(owner)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post_id,
            owner,
            &[parse_tag_label("Rust")],
        )
        .await
        .expect("seed tag");
        crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query(
                "UPDATE tags SET tag_slug = $1
                 WHERE tag_id = (SELECT tag_id FROM post_tags WHERE post_id = $2)",
            )
            .bind_storage(CorruptTagSlug("not a slug".to_owned()))
            .bind_storage(post_id)
            .execute(pool)
            .await
            .expect("corrupt tag slug");
        });

        let error = publish_post_scoped(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            owner,
        )
        .await
        .expect_err("malformed aggregate must reject publication");
        assert!(
            matches!(
                &error,
                crate::WriteScopeError::Operation(UpdatePostError::Internal(
                    sqlx::Error::ColumnDecode { index, .. }
                )) if index == "\"tags\""
            ),
            "{error:?}"
        );
        assert_eq!(
            crate::with_closeable_pool!(env.base.pool(), pool, {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM posts WHERE post_id = $1 AND published_at IS NULL",
                )
                .bind_storage(post_id)
                .fetch_one(pool)
                .await
            })
            .expect("read publication state"),
            1
        );
        assert_eq!(
            crate::with_closeable_pool!(env.base.pool(), pool, {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM post_revisions WHERE post_id = $1",
                )
                .bind_storage(post_id)
                .fetch_one(pool)
                .await
            })
            .expect("count rolled-back revisions"),
            1
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn create_post_persists_summary(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(user_id)
            .draft()
            .summary(parse_post_summary("the summary"))
            .seed(env.posts().clone(), env.write_scope().clone())
            .await
            .post_id;
        let post = posts
            .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(post.summary, Some(parse_post_summary("the summary")));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn update_post_persists_and_clears_summary(#[case] backend: Backend) {
        // `update_post` writes the `summary` column — omitting it from the SET clause
        // would silently drop an edited summary. An edit replaces the value; `None`
        // clears it. The returned record reflects the RETURNING row.
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;

        // Seed with an initial summary so the first edit exercises replace-an-existing
        // value (not set-from-none); the second edit then clears it.
        let post_id = SeedRawPost::new(user_id)
            .draft()
            .summary(parse_post_summary("original summary"))
            .seed(env.posts().clone(), env.write_scope().clone())
            .await
            .post_id;

        let update = |summary: Option<PostSummary>| {
            UpdateRawPost::new("summary-edit")
                .title("Test Title")
                .body(parse_post_body("Test body"))
                .summary(summary)
                .build()
        };

        // An edit replaces the summary.
        let changed = update_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            user_id,
            update(Some(parse_post_summary("edited summary"))),
        )
        .await;
        assert_eq!(changed.summary, Some(parse_post_summary("edited summary")));

        // `None` clears it.
        let cleared = update_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            user_id,
            update(None),
        )
        .await;
        assert_eq!(cleared.summary, None);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn publish_post_captures_complete_prior_state(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let posts = &*env.posts();
        let seeded = SeedRawPost::new(user.user_id)
            .draft()
            .summary(parse_post_summary("the summary"))
            .tags(["Rust"])
            .seed(env.posts().clone(), env.write_scope().clone())
            .await;
        let before = posts
            .get_post_by_id(seeded.post_id, &ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .unwrap();
        let audiences_before = posts.get_post_audiences(seeded.post_id).await.unwrap();
        let revisions_before = env
            .base
            .pool()
            .scalar_i64("SELECT COUNT(*) FROM post_revisions")
            .await
            .unwrap();

        let after = publish_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            seeded.post_id,
            user.user_id,
        )
        .await;

        assert!(after.published_at.is_some());
        assert_eq!(after.title, before.title);
        assert_eq!(after.slug, before.slug);
        assert_eq!(after.body, before.body);
        assert_eq!(after.format, before.format);
        assert_eq!(after.rendered_html, before.rendered_html);
        assert_eq!(after.summary, before.summary);
        assert_eq!(after.created_at, before.created_at);
        assert_eq!(
            posts.get_post_audiences(seeded.post_id).await.unwrap(),
            audiences_before
        );
        assert_eq!(
            env.base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM post_revisions")
                .await
                .unwrap(),
            revisions_before + 1
        );
        let revision = env.single_post_revision(seeded.post_id).await;
        assert_eq!(revision.title, before.title);
        assert_eq!(revision.slug, before.slug);
        assert_eq!(revision.body, before.body);
        assert_eq!(revision.format, before.format);
        assert_eq!(revision.rendered_html, before.rendered_html);
        assert_eq!(revision.summary, before.summary);
        assert_eq!(revision.created_at, before.created_at);
        assert_eq!(revision.updated_at, before.updated_at);
        assert_eq!(revision.published_at, before.published_at);
        assert_eq!(revision.deleted_at, before.deleted_at);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn publish_post_keeps_an_already_published_timestamp(#[case] backend: Backend) {
        // COALESCE, not overwrite: the permalink is derived from `published_at`, so
        // re-publishing must not restamp it.
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let post_id = SeedRawPost::new(user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        let first = publish_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            user_id,
        )
        .await;
        let second = publish_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            user_id,
        )
        .await;

        assert!(first.published_at.is_some());
        assert_eq!(first.published_at, second.published_at);
        assert_eq!(first.updated_at, second.updated_at);
        assert_eq!(
            env.base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM post_revisions")
                .await
                .unwrap(),
            1,
            "repeated publish is a semantic no-op"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn publish_post_rejects_a_missing_foreign_or_deleted_post(#[case] backend: Backend) {
        // The ownership/liveness guard `update_post` applies, applied to publication:
        // a post that is gone reads as NotFound, someone else's live post as
        // Unauthorized (both mask as a 404 at the web boundary).
        let env = backend.setup().await;
        let [owner, stranger] = seed_users::<2>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(owner)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        assert!(matches!(
            publish_post_scoped(
                env.posts().clone(),
                env.write_scope().clone(),
                PostId::from(999_999),
                owner,
            )
            .await,
            Err(crate::WriteScopeError::Operation(UpdatePostError::NotFound))
        ));
        assert!(matches!(
            publish_post_scoped(
                env.posts().clone(),
                env.write_scope().clone(),
                post_id,
                stranger,
            )
            .await,
            Err(crate::WriteScopeError::Operation(
                UpdatePostError::Unauthorized
            ))
        ));
        // The rejected publish wrote nothing: the post is still a draft.
        assert!(
            posts
                .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
                .await
                .unwrap()
                .unwrap()
                .published_at
                .is_none()
        );

        soft_delete_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            owner,
        )
        .await;
        assert!(matches!(
            publish_post_scoped(
                env.posts().clone(),
                env.write_scope().clone(),
                post_id,
                owner,
            )
            .await,
            Err(crate::WriteScopeError::Operation(UpdatePostError::NotFound))
        ));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn unpublish_post_captures_complete_prior_state(#[case] backend: Backend) {
        // Unpublish changes lifecycle state while preserving current content and
        // recording that complete prior state.
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let posts = &*env.posts();
        let seeded = SeedRawPost::new(user.user_id)
            .slug("unpublish-complete-row")
            .summary(parse_post_summary("the summary"))
            .tags(["Zed", "alpha", "beta"])
            .seed(env.posts().clone(), env.write_scope().clone())
            .await;
        let before = posts
            .get_post_by_id(seeded.post_id, &ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .unwrap();
        let revisions_before = env
            .base
            .pool()
            .scalar_i64("SELECT COUNT(*) FROM post_revisions")
            .await
            .unwrap();

        let updated = unpublish_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            seeded.post_id,
            user.user_id,
        )
        .await;

        assert_eq!(updated.post_id, before.post_id);
        assert_eq!(updated.user_id, before.user_id);
        assert_eq!(updated.author_username, user.username);
        assert_eq!(updated.title, before.title);
        assert_eq!(updated.slug, before.slug);
        assert_eq!(updated.body, before.body);
        assert_eq!(updated.format, before.format);
        assert_eq!(updated.rendered_html, before.rendered_html);
        assert_eq!(updated.created_at, before.created_at);
        assert!(updated.updated_at >= before.updated_at);
        assert_eq!(updated.deleted_at, before.deleted_at);
        assert_eq!(updated.summary, before.summary);
        assert!(
            updated.published_at.is_none(),
            "the returned row is a draft"
        );
        assert_eq!(
            updated
                .tags
                .iter()
                .map(|tag| tag.tag_slug.as_ref())
                .collect::<Vec<_>>(),
            vec!["alpha", "beta", "zed"],
            "RETURNING preserves the canonical slug order"
        );
        for (returned, original) in updated.tags.iter().zip(&before.tags) {
            assert_eq!(returned.post_id, original.post_id);
            assert_eq!(returned.tag_id, original.tag_id);
            assert_eq!(returned.tag_slug, original.tag_slug);
            assert_eq!(returned.tag_display, original.tag_display);
        }
        assert_eq!(
            env.base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM post_revisions")
                .await
                .unwrap(),
            revisions_before + 1
        );
        let revision = env.single_post_revision(seeded.post_id).await;
        assert_eq!(revision.title, before.title);
        assert_eq!(revision.slug, before.slug);
        assert_eq!(revision.body, before.body);
        assert_eq!(revision.format, before.format);
        assert_eq!(revision.rendered_html, before.rendered_html);
        assert_eq!(revision.summary, before.summary);
        assert_eq!(revision.created_at, before.created_at);
        assert_eq!(revision.updated_at, before.updated_at);
        assert_eq!(revision.published_at, before.published_at);
        assert_eq!(revision.deleted_at, before.deleted_at);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn soft_delete_captures_prior_state_and_rejects_repeats(#[case] backend: Backend) {
        let env = backend.setup().await;
        let [owner, stranger] = seed_users::<2>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(owner)
            .draft()
            .summary(parse_post_summary("the summary"))
            .tags(["Rust"])
            .seed(env.posts().clone(), env.write_scope().clone())
            .await
            .post_id;
        let before = posts
            .get_post_by_id(post_id, &ViewerIdentity::Local { user_id: owner })
            .await
            .unwrap()
            .unwrap();
        let revisions_before = env
            .base
            .pool()
            .scalar_i64("SELECT COUNT(*) FROM post_revisions")
            .await
            .unwrap();

        assert!(matches!(
            soft_delete_post_scoped(
                env.posts().clone(),
                env.write_scope().clone(),
                PostId::from(999_999),
                owner,
            )
            .await,
            Err(crate::WriteScopeError::Operation(UpdatePostError::NotFound))
        ));
        assert!(matches!(
            soft_delete_post_scoped(
                env.posts().clone(),
                env.write_scope().clone(),
                post_id,
                stranger,
            )
            .await,
            Err(crate::WriteScopeError::Operation(
                UpdatePostError::Unauthorized
            ))
        ));
        soft_delete_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            owner,
        )
        .await;
        assert_eq!(
            env.base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM post_revisions")
                .await
                .unwrap(),
            revisions_before + 1
        );
        let revision = env.single_post_revision(post_id).await;
        assert_eq!(revision.title, before.title);
        assert_eq!(revision.slug, before.slug);
        assert_eq!(revision.body, before.body);
        assert_eq!(revision.format, before.format);
        assert_eq!(revision.rendered_html, before.rendered_html);
        assert_eq!(revision.summary, before.summary);
        assert_eq!(revision.created_at, before.created_at);
        assert_eq!(revision.updated_at, before.updated_at);
        assert_eq!(revision.published_at, before.published_at);
        assert_eq!(revision.deleted_at, before.deleted_at);
        assert!(matches!(
            soft_delete_post_scoped(
                env.posts().clone(),
                env.write_scope().clone(),
                post_id,
                owner,
            )
            .await,
            Err(crate::WriteScopeError::Operation(UpdatePostError::NotFound))
        ));
        assert_eq!(
            env.base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM post_revisions")
                .await
                .unwrap(),
            revisions_before + 1,
            "repeated soft-delete is a no-op"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn unpublish_draft_is_a_semantic_no_op(#[case] backend: Backend) {
        let env = backend.setup().await;
        let owner = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(owner)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;
        let before = posts
            .get_post_by_id(post_id, &ViewerIdentity::Local { user_id: owner })
            .await
            .unwrap()
            .unwrap();
        let after = unpublish_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            owner,
        )
        .await;
        assert_eq!(after.published_at, None);
        assert_eq!(after.updated_at, before.updated_at);
        assert_eq!(
            env.base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM post_revisions")
                .await
                .unwrap(),
            0
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn unpublish_post_rejects_missing_foreign_and_deleted_rows_without_writing(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let [owner, stranger] = seed_users::<2>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(owner)
            .slug("guarded-unpublish")
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        assert!(matches!(
            unpublish_post_scoped(
                env.posts().clone(),
                env.write_scope().clone(),
                PostId::from(999_999),
                owner,
            )
            .await,
            Err(crate::WriteScopeError::Operation(UpdatePostError::NotFound))
        ));
        assert!(matches!(
            unpublish_post_scoped(
                env.posts().clone(),
                env.write_scope().clone(),
                post_id,
                stranger,
            )
            .await,
            Err(crate::WriteScopeError::Operation(
                UpdatePostError::Unauthorized
            ))
        ));
        assert!(
            posts
                .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
                .await
                .unwrap()
                .unwrap()
                .published_at
                .is_some(),
            "the foreign rejection must not clear publication"
        );

        soft_delete_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            owner,
        )
        .await;
        assert!(matches!(
            unpublish_post_scoped(
                env.posts().clone(),
                env.write_scope().clone(),
                post_id,
                owner,
            )
            .await,
            Err(crate::WriteScopeError::Operation(UpdatePostError::NotFound))
        ));
        let publication_rows = crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM posts WHERE post_id = $1 AND published_at IS NOT NULL",
            )
            .bind_storage(post_id)
            .fetch_one(pool)
            .await
            .unwrap()
        });
        assert_eq!(
            publication_rows, 1,
            "the deleted rejection must not clear publication"
        );
    }
    #[apply(backends)]
    #[tokio::test]
    async fn publish_post_with_closed_pool_returns_error(#[case] backend: Backend) {
        let env = backend.setup().await;
        env.base.close_pool().await;
        let result = publish_post_scoped(
            env.posts().clone(),
            env.write_scope().clone(),
            PostId::from(1),
            UserId::from(1),
        )
        .await;
        assert!(matches!(result, Err(crate::WriteScopeError::Begin(_))));
    }

    // -----------------------------------------------------------------------
    // post_media: what a post's rendered HTML points a reader at (#711)
    // -----------------------------------------------------------------------

    #[apply(backends)]
    #[tokio::test]
    async fn post_media_create_post_writes_its_media_rows(#[case] backend: Backend) {
        // A11, and the web half of A14: `create_post_via_service` is the entry point
        // `web::posts::create` uses, so this drives render -> extract -> write through
        // the product's own path rather than a synthetic input.
        let env = backend.setup().await;
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let uploaded = seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            user,
            "photo.jpg",
        )
        .await;
        let body = format!("<img src=\"{}\">", media_url_for("photo.jpg"));

        let post_id = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            user,
            parse_post_body(&body),
        )
        .await;

        assert_eq!(
            env.current_post_media(post_id).await,
            vec![(
                media_ref_for("photo.jpg"),
                MediaReferenceKind::Local,
                media_url_for("photo.jpg")
                    .parse()
                    .expect("valid media reference form"),
            )]
        );
        // The recorded triple names the entry the `media` table holds — the join a
        // reference guard reads in the other direction.
        assert!(media_row_exists(env.media().clone(), user, &uploaded).await);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn create_post_records_a_raw_filename_and_a_member_url(#[case] backend: Backend) {
        // A2, A3 at the persistence level — the issue's two headline spellings become
        // rows: a URL bearing the name a person types resolves to the stored encoded
        // spelling, and the AtomPub member layout (which carries no source segment)
        // is recognised too.
        let env = backend.setup().await;
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let raw = media_url_for("my photo.jpg").replace("%20", " ");
        let member = format!("/atompub/alice/media/{MEDIA_TEST_SHA256}/photo.jpg");
        let body = format!("<img src=\"{raw}\"><a href=\"{member}\">doc</a>");

        let post_id = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            user,
            parse_post_body(&body),
        )
        .await;

        let names: Vec<String> = env
            .current_post_media(post_id)
            .await
            .into_iter()
            .map(|(media, _, _)| media.filename.to_string())
            .collect();
        assert!(
            names.contains(&"my%20photo.jpg".to_owned()),
            "raw spelling must be canonicalised: {names:?}"
        );
        assert!(
            names.contains(&"photo.jpg".to_owned()),
            "member URL must be recorded: {names:?}"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn a_post_referencing_nothing_writes_no_media_rows(#[case] backend: Backend) {
        // A13 — no false positives: prose that names no file writes no rows.
        let env = backend.setup().await;
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;

        let post_id = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            user,
            parse_post_body("just some prose"),
        )
        .await;

        assert!(env.current_post_media(post_id).await.is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn updating_a_post_replaces_its_media_rows(#[case] backend: Backend) {
        // A12, both directions — an edit that swaps one embed for another removes the
        // old row and adds the new one, and an edit that removes every embed empties
        // the set. This is why `replace_post_media` deletes before inserting.
        let env = backend.setup().await;
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let a = media_url_for("a.jpg");
        let b = media_url_for("b.jpg");
        let post_id = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            user,
            parse_post_body(&format!("<img src=\"{a}\">")),
        )
        .await;

        update_post_body_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            post_id,
            user,
            parse_post_body(&format!("<img src=\"{b}\">")),
        )
        .await;

        let rows = env.current_post_media(post_id).await;
        assert_eq!(rows.len(), 1, "the removed reference is gone: {rows:?}");
        assert_eq!(
            rows[0],
            (
                media_ref_for("b.jpg"),
                MediaReferenceKind::Local,
                media_url_for("b.jpg")
                    .parse()
                    .expect("valid media reference form"),
            ),
            "the added reference is present"
        );

        update_post_body_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            post_id,
            user,
            parse_post_body("no media at all"),
        )
        .await;

        assert!(env.current_post_media(post_id).await.is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn publishing_a_draft_preserves_its_media_rows(#[case] backend: Backend) {
        // A15 and the row half of A15b — publication is not an edit, so it must leave
        // the child rows alone. This fails against any design that routes publication
        // through `update_post`, which would rewrite them from whatever input the
        // publish call happened to carry. It lives here rather than beside the other
        // `publish_post` tests because it needs `post_media` to exist.
        let env = backend.setup().await;
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let body = format!("<img src=\"{}\">", media_url_for("photo.jpg"));
        let post_id = create_draft_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            user,
            parse_post_body(&body),
        )
        .await;
        let before = env.current_post_media(post_id).await;
        assert_eq!(
            before.len(),
            1,
            "precondition: the draft records its reference"
        );

        publish_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            post_id,
            user,
        )
        .await;

        assert_eq!(
            env.current_post_media(post_id).await,
            before,
            "rows survive publication"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn list_posts_referencing_media_scopes_and_orders(#[case] backend: Backend) {
        // A16.
        let env = backend.setup().await;
        let [owner, stranger] = seed_users::<2>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let evidence = MediaReferenceEvidence::new(env.base.instance_id().clone());
        let embed = format!("<img src=\"{}\">", media_url_for("photo.jpg"));

        let first = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            owner,
            parse_post_body(&embed),
        )
        .await;
        let second = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            owner,
            parse_post_body(&embed),
        )
        .await;
        let deleted = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            owner,
            parse_post_body(&embed),
        )
        .await;
        let foreign = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            stranger,
            parse_post_body(&embed),
        )
        .await;
        let unrelated = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            owner,
            parse_post_body("no media"),
        )
        .await;
        soft_delete_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            deleted,
            owner,
        )
        .await;

        let found = env
            .posts()
            .list_posts_referencing_media(
                owner,
                &media_ref_for("photo.jpg"),
                env.base.instance_id(),
                &evidence,
            )
            .await
            .expect("listing succeeds");

        assert_eq!(
            found,
            vec![first, second, deleted],
            "owner current and retained history references are ascending"
        );
        assert!(
            found.contains(&deleted),
            "a Deleted Post's retained current/revision state remains protected"
        );
        assert!(
            !found.contains(&foreign),
            "another user's post is not reported (spec D9)"
        );
        assert!(!found.contains(&unrelated));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn list_posts_referencing_media_reports_a_post_once_for_local_and_foreign_spellings(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let evidence = MediaReferenceEvidence::new(env.base.instance_id().clone());
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let media = seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            user,
            "mixed-origin.jpg",
        )
        .await;
        let media_url = media_url_for("mixed-origin.jpg");
        let post_id = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            user,
            parse_post_body(&format!(
                "<img src=\"{media_url}\"><img src=\"https://foreign.example{media_url}\">"
            )),
        )
        .await;

        assert_eq!(
            env.current_post_media(post_id).await.len(),
            2,
            "both persisted URL spellings retain their distinct exact forms"
        );
        assert_eq!(
            env.posts()
                .list_posts_referencing_media(user, &media, env.base.instance_id(), &evidence)
                .await
                .expect("listing succeeds"),
            vec![post_id],
            "one post ID is reported even though the Post has multiple persisted spellings"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn list_posts_referencing_media_reports_every_reference_past_the_old_scan_window(
        #[case] backend: Backend,
    ) {
        // A17 — the truncation half. The old code paged the user's posts at
        // `RowLimit::at_most(1000)` and scanned their bodies, so a reference in post
        // 1001 went unseen and its media stayed silently deletable.
        //
        // Every seeded post embeds the *same* media, which is stronger than seeding
        // 1200 unrelated fillers plus one needle: with only one matching row a `LIMIT
        // 1000` on the new join would pass unnoticed, since the filter runs first.
        // Here the cap has 1201 rows to truncate, so the absence of a limit is what
        // the assertions actually rest on.
        let env = backend.setup().await;
        let evidence = MediaReferenceEvidence::new(env.base.instance_id().clone());
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let body = parse_post_body(&format!("<img src=\"{}\">", media_url_for("needle.jpg")));

        // One batched transaction, not 1201 round trips. `create_posts` shares
        // `write_post_in_tx` with `create_post`, so each row's `post_media` is written
        // too, and the ids come back in input order.
        let inputs: Vec<CreatePostInput> = (0..1201)
            .map(|_| SeedRawPost::new(user).body(body.clone()).build())
            .collect();
        let ids =
            create_posts_confirmed(env.posts().clone(), env.write_scope().clone(), inputs).await;

        let found = env
            .posts()
            .list_posts_referencing_media(
                user,
                &media_ref_for("needle.jpg"),
                env.base.instance_id(),
                &evidence,
            )
            .await
            .expect("listing succeeds");

        assert!(
            found == ids,
            "every reference, ascending and untruncated: got {} of {}",
            found.len(),
            ids.len()
        );
        assert_eq!(
            found.last(),
            ids.last(),
            "the reference past the old 1000-row window is returned"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn list_media_references_returns_a_bounded_snapshot_with_a_sentinel(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let media = media_ref_for("bounded-snapshot.jpg");
        let body = parse_post_body(&format!(
            "<img src=\"{}\">",
            media_url_for("bounded-snapshot.jpg")
        ));
        let inputs: Vec<CreatePostInput> = (0..=media::MAX_MEDIA_REFERENCE_SNAPSHOT)
            .map(|_| SeedRawPost::new(user).body(body.clone()).build())
            .collect();
        create_posts_confirmed(env.posts().clone(), env.write_scope().clone(), inputs).await;

        let snapshot = env.posts().list_media_references(&media).await.unwrap();

        assert_eq!(
            snapshot.references().len(),
            media::MAX_MEDIA_REFERENCE_SNAPSHOT
        );
        assert!(
            snapshot.has_unexamined_references(),
            "the extra row is a fail-closed sentinel, not an unbounded allocation"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn list_posts_referencing_media_returns_empty_for_unreferenced_media(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let [user] = seed_users::<1>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let evidence = MediaReferenceEvidence::new(env.base.instance_id().clone());
        create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            user,
            parse_post_body("no media"),
        )
        .await;

        let found = env
            .posts()
            .list_posts_referencing_media(
                user,
                &media_ref_for("absent.jpg"),
                env.base.instance_id(),
                &evidence,
            )
            .await
            .expect("listing succeeds");

        assert!(found.is_empty());
    }
    #[apply(backends)]
    #[tokio::test]
    async fn reading_post_with_overlong_summary_in_db_errors(#[case] backend: Backend) {
        // A pre-existing row whose summary exceeds MAX_POST_SUMMARY_CHARS (the
        // column is unbounded TEXT) must surface as an error at the strict read
        // boundary — never a panic — because the validating sqlx `Decode` fails
        // closed through `PostSummary`'s `FromStr`. The over-cap value is
        // unconstructible via the newtype, so it is forced in with raw SQL.
        // Mirrors `users.rs`'s overlong-display-name fail-closed test.
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        let overlong = "a".repeat(common::post_summary::MAX_POST_SUMMARY_CHARS + 1);
        crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query("UPDATE posts SET summary = $1 WHERE post_id = $2")
                .bind_storage(CorruptPostSummary(overlong))
                .bind_storage(post_id)
                .execute(pool)
                .await
                .unwrap();
        });

        let result = posts
            .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
            .await;
        assert!(result.is_err());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn reading_post_with_blank_title_in_db_errors(#[case] backend: Backend) {
        // The title column is nullable TEXT with no CHECK, so a blank row is
        // representable in the database even though `PostTitle` can no longer
        // construct one (#830). It must fail closed at the strict read boundary
        // through the validating `Decode`, never decode to an empty title. Forced in
        // with raw SQL for the same reason as the overlong-summary test above.
        //
        // This also pins that `PostTitle` is on the *validating* sqlx bridge at all:
        // a blank row can only fail here if `Decode` routes through `FromStr`. That
        // bridge decodes a borrowed `&'r str` without allocating (`macros`'
        // `validating_bridge_decodes_a_borrowed_str_without_allocating`, #758).
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query("UPDATE posts SET title = $1 WHERE post_id = $2")
                .bind_storage(CorruptPostTitle(String::new()))
                .bind_storage(post_id)
                .execute(pool)
                .await
                .unwrap();
        });

        let result = posts
            .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
            .await;
        assert!(result.is_err());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn reading_post_with_blank_body_in_db_errors(#[case] backend: Backend) {
        // ADR-0105 §1 claims a blank body is "unrepresentable" partly because a blank
        // one already in the database fails to *decode*. The serde half of that claim
        // is pinned by `post_body_deserialize_rejects_blank`; this is the sqlx half.
        // The body column is plain TEXT with no CHECK, so the row is representable at
        // the database level — it is forced past `PostBody` with raw SQL, exactly as
        // the blank-title test above does. Whitespace (not "") is used deliberately:
        // it pins the newtype's *blank* rule rather than a mere emptiness check.
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query("UPDATE posts SET body = $1 WHERE post_id = $2")
                .bind_storage(CorruptPostBody("   ".to_owned()))
                .bind_storage(post_id)
                .execute(pool)
                .await
                .unwrap();
        });

        let result = posts
            .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
            .await;
        assert!(result.is_err());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn create_post_with_closed_pool_returns_error(#[case] backend: Backend) {
        let env = backend.setup().await;
        env.base.close_pool().await;
        let result = SeedRawPost::new(UserId::from(1))
            .draft()
            .create(env.posts().clone(), env.write_scope().clone())
            .await;
        assert!(result.is_err());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn get_post_by_id_with_closed_pool_returns_error(#[case] backend: Backend) {
        let env = backend.setup().await;
        env.base.close_pool().await;
        let result = env
            .posts()
            .get_post_by_id(PostId::from(1), &ViewerIdentity::Anonymous)
            .await;
        assert!(result.is_err());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn list_published_with_closed_pool_returns_error(#[case] backend: Backend) {
        let env = backend.setup().await;
        env.base.close_pool().await;
        let result = env
            .posts()
            .list_published(
                PublishedPageRequest::first(
                    common::seed::TimelineOrder::Newest,
                    parse_row_limit("10"),
                ),
                &ViewerIdentity::Anonymous,
                UtcInstant::now(),
            )
            .await;
        assert!(result.is_err());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn set_post_tags_insert_error_returns_internal(#[case] backend: Backend) {
        let env = backend.setup().await;
        let uid = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let post_id = SeedRawPost::new(uid)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        // Break the post_tags statements inside the transaction (but not the
        // post-existence check, which reads `posts`) so they return a plain
        // Database error: exercises the catch-all Internal arm and the
        // BEGIN IMMEDIATE / FOR UPDATE rollback path on an unexpected failure.
        env.base
            .pool()
            .execute("ALTER TABLE post_tags RENAME COLUMN tag_display TO tag_display_x")
            .await
            .unwrap();

        let result = set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post_id,
            uid,
            &[parse_tag_label("rust")],
        )
        .await;
        assert!(matches!(
            result,
            Err(crate::WriteScopeError::Operation(TaggingError::Internal(_)))
        ));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn list_collection_by_user_orders_by_updated_at_desc_and_excludes_deleted(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let uid = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let now = UtcInstant::now();

        let mk = |slug: &str, published: bool| {
            let builder = SeedRawPost::new(uid).slug(slug);
            if published {
                builder.published_at(
                    UtcInstant::try_from(
                        now.value()
                            .checked_sub(Duration::from_mins(30))
                            .expect("test instant remains representable"),
                    )
                    .expect("test instant is within application bounds"),
                )
            } else {
                builder.draft()
            }
        };

        // Post 1: draft. Post 2: published. Post 3: soft-deleted (excluded).
        let post1_id = mk("draft-post", false)
            .seed(env.posts().clone(), env.write_scope().clone())
            .await
            .post_id;
        let post2_id = mk("published-post", true)
            .seed(env.posts().clone(), env.write_scope().clone())
            .await
            .post_id;
        let post3_id = mk("deleted-post", true)
            .seed(env.posts().clone(), env.write_scope().clone())
            .await
            .post_id;

        // Give distinct updated_at (post2 more recent than post1) and soft-delete post3.
        crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query("UPDATE posts SET updated_at = $1 WHERE post_id = $2")
                .bind_storage(
                    UtcInstant::try_from(
                        now.value()
                            .checked_sub(Duration::from_hours(2))
                            .expect("test instant remains representable"),
                    )
                    .expect("test instant is within application bounds"),
                )
                .bind_storage(post1_id)
                .execute(pool)
                .await
                .unwrap();
            sqlx::query("UPDATE posts SET updated_at = $1 WHERE post_id = $2")
                .bind_storage(
                    UtcInstant::try_from(
                        now.value()
                            .checked_sub(Duration::from_hours(1))
                            .expect("test instant remains representable"),
                    )
                    .expect("test instant is within application bounds"),
                )
                .bind_storage(post2_id)
                .execute(pool)
                .await
                .unwrap();
            sqlx::query("UPDATE posts SET deleted_at = $1 WHERE post_id = $2")
                .bind_storage(now)
                .bind_storage(post3_id)
                .execute(pool)
                .await
                .unwrap();
        });

        let results = env
            .posts()
            .list_collection_by_user(uid, None, parse_row_limit("10"))
            .await
            .unwrap();

        // The collection is the author's view: drafts and published in, deleted out,
        // ordered by updated_at DESC (post2 updated more recently).
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].post_id, post2_id);
        assert_eq!(results[1].post_id, post1_id);
        assert!(
            results
                .iter()
                .any(|p| p.post_id == post1_id && p.published_at.is_none())
        );
        assert!(
            results
                .iter()
                .any(|p| p.post_id == post2_id && p.published_at.is_some())
        );
        assert!(!results.iter().any(|p| p.post_id == post3_id));
    }

    #[test]
    fn list_by_tag_rows_maps_each_arm() {
        assert!(list_by_tag_rows(Ok(vec![])).is_ok());

        let tag_not_found = list_by_tag_rows(Err(ListByTagError::TagNotFound));
        assert!(matches!(tag_not_found, Ok(rows) if rows.is_empty()));

        let internal = list_by_tag_rows(Err(ListByTagError::Internal(sqlx::Error::PoolClosed)));
        assert!(internal.is_err());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn fetch_post_record_returns_seeded_post_and_none_for_missing(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let posts = &*env.posts();
        let ids = crate::test_support::seed_posts(
            env.posts().clone(),
            env.write_scope().clone(),
            user_id,
            1,
            true,
        )
        .await;
        let record = posts
            .get_post_by_id(ids[0], &ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .unwrap();
        let date = PermalinkDate::from(
            jiff::tz::Offset::UTC
                .to_datetime(record.created_at.value())
                .date(),
        );

        // A published, public post is visible to an anonymous viewer at its permalink.
        let found = fetch_post_record(
            posts,
            &ViewerIdentity::Anonymous,
            &record.author_username,
            date,
            &record.slug,
            UtcInstant::now(),
        )
        .await
        .unwrap();
        assert_eq!(found.map(|p| p.post_id), Some(record.post_id));

        // A permalink with no matching post resolves to None (not an error).
        let missing = fetch_post_record(
            posts,
            &ViewerIdentity::Anonymous,
            &record.author_username,
            date,
            &parse_slug("no-such-slug"),
            UtcInstant::now(),
        )
        .await
        .unwrap();
        assert!(missing.is_none());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn public_post_projections_include_current_content_license_and_reject_invalid_values(
        #[case] backend: Backend,
    ) {
        use common::content_license::ContentLicense;

        use host::config_key::UserConfigKey;

        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let record = SeedRawPost::new(user.user_id)
            .tags(["rights"])
            .seed(env.posts().clone(), env.write_scope().clone())
            .await;
        let posts = &*env.posts();
        let now = UtcInstant::now();
        let page = || {
            PublishedPageRequest::first(common::seed::TimelineOrder::Newest, parse_row_limit("10"))
        };
        assert_eq!(
            posts
                .list_published(page(), &ViewerIdentity::Anonymous, now)
                .await
                .unwrap()[0]
                .content_license,
            ContentLicense::AllRightsReserved,
            "an absent content license row defaults in the public projection"
        );

        let license = ContentLicense::CcBySa4_0;
        let config = env.user_config().clone();
        let config_for_write = config.clone();
        crate::test_support::confirmed_for(
            env.write_scope()
                .run(move |transaction| {
                    Box::pin(async move {
                        config_for_write
                            .set(
                                transaction,
                                user.user_id,
                                UserConfigKey::ContentLicense,
                                license.as_ref(),
                            )
                            .await
                    })
                })
                .await
                .expect("content license update succeeds"),
            "content license update fixture",
        );

        let tag = "rights".parse().expect("valid tag");
        let date = PermalinkDate::from(
            jiff::tz::Offset::UTC
                .to_datetime(record.published_at.expect("seed is published").value())
                .date(),
        );

        assert_eq!(
            fetch_post_record(
                posts,
                &ViewerIdentity::Anonymous,
                &user.username,
                date,
                &record.slug,
                now,
            )
            .await
            .unwrap()
            .expect("permalink record")
            .content_license,
            license
        );
        assert_eq!(
            posts
                .list_published_by_user(&user.username, page(), &ViewerIdentity::Anonymous, now)
                .await
                .unwrap()[0]
                .content_license,
            license
        );
        assert_eq!(
            posts
                .list_published(page(), &ViewerIdentity::Anonymous, now)
                .await
                .unwrap()[0]
                .content_license,
            license
        );
        assert_eq!(
            posts
                .list_posts_by_tag(&tag, page(), &ViewerIdentity::Anonymous, now)
                .await
                .unwrap()[0]
                .content_license,
            license
        );
        assert_eq!(
            posts
                .list_user_posts_by_tag(
                    user.user_id,
                    &tag,
                    page(),
                    &ViewerIdentity::Anonymous,
                    now,
                )
                .await
                .unwrap()[0]
                .content_license,
            license
        );

        let config_for_invalid_write = config.clone();
        crate::test_support::confirmed_for(
            env.write_scope()
                .run(move |transaction| {
                    Box::pin(async move {
                        config_for_invalid_write
                            .set(
                                transaction,
                                user.user_id,
                                UserConfigKey::ContentLicense,
                                "invalid-license",
                            )
                            .await
                    })
                })
                .await
                .expect("invalid content license fixture update succeeds"),
            "invalid content license fixture",
        );
        assert!(
            posts
                .list_published(page(), &ViewerIdentity::Anonymous, now)
                .await
                .is_err(),
            "an explicit invalid license must fail public projection decode"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn historical_permalink_alias_follows_current_canonical_state_and_visibility(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let now = parse_utc_instant("2026-08-01T12:00:00Z");
        let source_date = PermalinkDate::from_ymd(2025, 7, 3).unwrap();
        let source_slug = parse_slug("historical-source");
        let target = SeedRawPost::new(user.user_id)
            .slug("current-target")
            .published_at(now)
            .seed(env.posts(), env.write_scope().clone())
            .await;
        match env.base.pool() {
            crate::test_support::CloseablePool::Sqlite(pool) => {
                sqlx::query(
                    "INSERT INTO post_permalink_aliases
                     (post_id, user_id, permalink_date, slug) VALUES ($1, $2, $3, $4)",
                )
                .bind_storage(target.post_id)
                .bind_storage(user.user_id)
                .bind_storage(PermalinkDateText::from(source_date))
                .bind_storage(&source_slug)
                .execute(pool)
                .await
                .expect("seed SQLite Historical Post Permalink Alias");
            }
            crate::test_support::CloseablePool::Postgres(pool) => {
                sqlx::query(
                    "INSERT INTO post_permalink_aliases
                     (post_id, user_id, permalink_date, slug) VALUES ($1, $2, $3::date, $4)",
                )
                .bind_storage(target.post_id)
                .bind_storage(user.user_id)
                .bind_storage(PermalinkDateText::from(source_date))
                .bind_storage(&source_slug)
                .execute(pool)
                .await
                .expect("seed PostgreSQL Historical Post Permalink Alias");
            }
        }

        let resolved = env
            .posts()
            .resolve_historical_post_permalink_alias(&user.username, source_date, &source_slug, now)
            .await
            .unwrap()
            .expect("public alias resolves");
        assert_eq!(resolved.username, user.username);
        assert_eq!(resolved.slug, target.slug);

        let later_slug = parse_slug("later-canonical-target");
        crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query("UPDATE posts SET slug = $1 WHERE post_id = $2")
                .bind_storage(&later_slug)
                .bind_storage(target.post_id)
                .execute(pool)
                .await
                .expect("change target canonical slug");
        });
        let resolved = env
            .posts()
            .resolve_historical_post_permalink_alias(&user.username, source_date, &source_slug, now)
            .await
            .unwrap()
            .expect("alias follows the current canonical identity");
        assert_eq!(resolved.slug, later_slug);

        soft_delete_post_confirmed(env.posts(), env.write_scope(), target.post_id, user.user_id)
            .await;
        assert!(
            env.posts()
                .resolve_historical_post_permalink_alias(
                    &user.username,
                    source_date,
                    &source_slug,
                    now,
                )
                .await
                .unwrap()
                .is_none(),
            "a Historical Post Permalink Alias never broadens current visibility"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn historical_permalink_alias_excludes_hidden_and_future_targets(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let now = parse_utc_instant("2026-08-01T12:00:00Z");
        let future = UtcInstant::try_from(
            now.value()
                .checked_add(Duration::from_hours(1))
                .expect("future fixture remains representable"),
        )
        .expect("test instant is within application bounds");
        let private = SeedRawPost::new(user.user_id)
            .slug("historical-private-target")
            .published_at(now)
            .audiences(vec![AudienceTarget::Private])
            .seed(env.posts(), env.write_scope().clone())
            .await;
        let scheduled = SeedRawPost::new(user.user_id)
            .slug("historical-future-target")
            .published_at(future)
            .seed(env.posts(), env.write_scope().clone())
            .await;
        let private_source = parse_slug("historical-private-source");
        let future_source = parse_slug("historical-future-source");
        crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query(
                "INSERT INTO post_permalink_aliases
                 (post_id, user_id, permalink_date, slug) VALUES
                 ($1, $2, '2025-07-01', $3),
                 ($4, $5, '2025-07-02', $6)",
            )
            .bind_storage(private.post_id)
            .bind_storage(user.user_id)
            .bind_storage(&private_source)
            .bind_storage(scheduled.post_id)
            .bind_storage(user.user_id)
            .bind_storage(&future_source)
            .execute(pool)
            .await
            .expect("seed hidden Historical Post Permalink Aliases");
        });

        for (date, slug) in [
            (PermalinkDate::from_ymd(2025, 7, 1).unwrap(), private_source),
            (PermalinkDate::from_ymd(2025, 7, 2).unwrap(), future_source),
        ] {
            assert!(
                env.posts()
                    .resolve_historical_post_permalink_alias(&user.username, date, &slug, now)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn resolve_post_permalink_alias_distinguishes_unique_missing_and_ambiguous(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let first_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let first_username = first_user.username.clone();
        let first_user = first_user.user_id;
        let second_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let now = parse_utc_instant("2026-08-01T12:00:00Z");
        let date = PermalinkDate::from(jiff::tz::Offset::UTC.to_datetime(now.value()).date());

        let unique = SeedRawPost::new(first_user)
            .slug("alias-unique")
            .published_at(now)
            .seed(env.posts(), env.write_scope().clone())
            .await;
        let unique_match = env
            .posts()
            .resolve_post_permalink_alias(date, &unique.slug, now)
            .await
            .expect("alias lookup succeeds");
        assert!(matches!(
            unique_match,
            PostPermalinkAliasMatch::Unique(username) if username == first_username
        ));

        let missing = env
            .posts()
            .resolve_post_permalink_alias(date, &parse_slug("alias-missing"), now)
            .await
            .expect("alias lookup succeeds");
        assert!(matches!(missing, PostPermalinkAliasMatch::Missing));

        let ambiguous_slug = parse_slug("alias-ambiguous");
        SeedRawPost::new(first_user)
            .slug(&ambiguous_slug)
            .published_at(now)
            .seed(env.posts(), env.write_scope().clone())
            .await;
        SeedRawPost::new(second_user)
            .slug(&ambiguous_slug)
            .published_at(now)
            .seed(env.posts(), env.write_scope().clone())
            .await;
        let ambiguous = env
            .posts()
            .resolve_post_permalink_alias(date, &ambiguous_slug, now)
            .await
            .expect("alias lookup succeeds");
        assert!(matches!(ambiguous, PostPermalinkAliasMatch::Ambiguous));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn resolve_post_permalink_alias_excludes_anonymous_hidden_and_inactive_posts(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let now = parse_utc_instant("2026-08-01T12:00:00Z");
        let date = PermalinkDate::from(jiff::tz::Offset::UTC.to_datetime(now.value()).date());
        let future = UtcInstant::try_from(
            now.value()
                .checked_add(Duration::from_hours(1))
                .expect("future fixture instant remains representable"),
        )
        .expect("test instant is within application bounds");

        let private = SeedRawPost::new(user_id)
            .slug("alias-private")
            .published_at(now)
            .audiences(vec![AudienceTarget::Private])
            .seed(env.posts(), env.write_scope().clone())
            .await;
        let subscribers = SeedRawPost::new(user_id)
            .slug("alias-subscribers")
            .published_at(now)
            .audiences(vec![AudienceTarget::Subscribers])
            .seed(env.posts(), env.write_scope().clone())
            .await;
        let draft = SeedRawPost::new(user_id)
            .slug("alias-draft")
            .draft()
            .seed(env.posts(), env.write_scope().clone())
            .await;
        let scheduled = SeedRawPost::new(user_id)
            .slug("alias-scheduled")
            .published_at(future)
            .seed(env.posts(), env.write_scope().clone())
            .await;
        let deleted = SeedRawPost::new(user_id)
            .slug("alias-deleted")
            .published_at(now)
            .seed(env.posts(), env.write_scope().clone())
            .await;
        soft_delete_post_confirmed(
            env.posts(),
            env.write_scope().clone(),
            deleted.post_id,
            user_id,
        )
        .await;
        crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query("UPDATE posts SET created_at = $1 WHERE post_id = $2")
                .bind_storage(now)
                .bind_storage(draft.post_id)
                .execute(pool)
                .await
                .expect("set draft permalink date");
        });

        for slug in [
            &private.slug,
            &subscribers.slug,
            &draft.slug,
            &scheduled.slug,
            &deleted.slug,
        ] {
            let result = env
                .posts()
                .resolve_post_permalink_alias(date, slug, now)
                .await
                .expect("alias lookup succeeds");
            assert!(matches!(result, PostPermalinkAliasMatch::Missing));
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn set_post_tags_round_trips_slug_and_label(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        // Tagging with a case-preserving label stores the canonical slug and the
        // author's casing; both read back intact on either backend.
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post_id,
            user_id,
            &[parse_tag_label("Rust")],
        )
        .await
        .unwrap();

        let tags = posts
            .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
            .await
            .expect("get_post_by_id failed")
            .expect("post exists")
            .tags;
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].tag_slug, "rust"); // canonical slug (lowercased)
        assert_eq!(tags[0].tag_display, "Rust"); // author casing preserved
    }

    #[apply(backends)]
    #[tokio::test]
    async fn post_round_trips_slug_title_body_username_and_tag(#[case] backend: Backend) {
        // Keep the whole `TestEnv` bound: dropping `base` unlinks the SQLite file
        // (ADR-0053 TempDir hazard).
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = user.user_id;
        let posts = &*env.posts();

        // `create_post` binds a typed `Slug`, `Option<&PostTitle>`, and `&PostBody`;
        // `set_post_tags` binds a `TagLabel`. The read decodes the `slug`/`title`/`body`/
        // author-`username` columns and the JSON `tag_slug`/`tag_display` straight
        // back into their newtypes — exercising both bridge directions (#438).
        let body = parse_post_body("the round-trip body");
        let post = SeedRawPost::new(user_id)
            .draft()
            .body(body.clone())
            .seed(env.posts().clone(), env.write_scope().clone())
            .await;
        let post_id = post.post_id;
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post_id,
            user_id,
            &[parse_tag_label("Rust")],
        )
        .await
        .unwrap();

        let record = posts
            .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.slug, post.slug);
        assert_eq!(record.title, Some(post.title));
        assert_eq!(record.body, body);
        assert_eq!(record.author_username, user.username);
        assert_eq!(record.tags.len(), 1);
        assert_eq!(record.tags[0].tag_slug, "rust");
        assert_eq!(record.tags[0].tag_display, "Rust");

        // A post with no title exercises the `None` decode path for
        // `Option<PostTitle>`.
        let untitled_body = parse_post_body("body");
        let untitled_id = create_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            CreatePostInput {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                reserved_post_id: None,
                slug: parse_slug("no-title"),
                rendered: host::render::render_post(
                    None,
                    untitled_body.clone(),
                    PostFormat::Markdown,
                )
                .unwrap(),
                published_at: None,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                expectations: PostBookkeepingExpectation::default(),
                idempotency_key: None,
            },
        )
        .await
        .post_id;
        let untitled = posts
            .get_post_by_id(untitled_id, &ViewerIdentity::Anonymous)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(untitled.title, None);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn get_post_rejects_malformed_aggregated_tags_as_decode_error(#[case] backend: Backend) {
        // Keep the whole `TestEnv` bound: dropping `base` unlinks the SQLite file
        // (ADR-0053 TempDir hazard).
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;
        set_post_tags_confirmed(
            &env.write_scope(),
            Arc::clone(&env.posts()),
            post_id,
            user_id,
            &[parse_tag_label("Rust")],
        )
        .await
        .expect("seed tag");

        // The tags aggregate reads `tag_slug` from `tags`. Land a value the `Tag`
        // serde bridge rejects with a column-specific corruption role, because a
        // typed domain bind cannot create it.
        let sql = "UPDATE tags SET tag_slug = $1
                   WHERE tag_id = (SELECT tag_id FROM post_tags WHERE post_id = $2)";
        crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query(sql)
                .bind_storage(CorruptTagSlug("not a slug".to_owned()))
                .bind_storage(post_id)
                .execute(pool)
                .await
                .expect("corrupt tag slug");
        });

        // Exercise the public read boundary: malformed aggregate state must become
        // the decode error from PostRecord's JSON aggregate decoder.
        let err = posts
            .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
            .await
            .expect_err("malformed aggregated tag must fail the read");
        assert!(
            matches!(&err, sqlx::Error::ColumnDecode { index, .. } if index == "\"tags\""),
            "expected a tags column-decode error, got: {err:?}"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn get_post_rejects_a_malformed_slug_column(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        // Overwrite the `slug` column with a value `Slug::from_str` rejects (a space
        // is not a valid slug character), binding it through the column-specific
        // corruption role so the bad value actually lands in the column.
        let sql = "UPDATE posts SET slug = $1 WHERE post_id = $2";
        crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query(sql)
                .bind_storage(CorruptPostSlug("not a slug".to_owned()))
                .bind_storage(post_id)
                .execute(pool)
                .await
                .unwrap();
        });

        // The read decodes the `slug` column into `Slug` via the sqlx bridge, which
        // validates through `FromStr`; the malformed value surfaces as a
        // column-decode error rather than being silently admitted (covers the
        // bridge's `Decode` error arm).
        let err = posts
            .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
            .await
            .unwrap_err();
        assert!(
            matches!(err, sqlx::Error::ColumnDecode { .. }),
            "expected a column-decode error, got: {err:?}"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn post_format_column_round_trips_all_variants(#[case] backend: Backend) {
        // Keep the whole `TestEnv` bound (ADR-0053 TempDir hazard).
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let posts = &*env.posts();

        // Org and Html exercise the `PostFormat` bridge Encode (write) + Decode (read)
        // for the non-default variants; Markdown is covered by the round-trip tests.
        for fmt in [PostFormat::Org, PostFormat::Html] {
            let post_id = SeedRawPost::new(user_id)
                .draft()
                .format(fmt)
                .seed(env.posts().clone(), env.write_scope().clone())
                .await
                .post_id;
            let record = posts
                .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(record.format, fmt);
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn get_post_rejects_a_malformed_format_column(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let posts = &*env.posts();
        let post_id = SeedRawPost::new(user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await
            .post_id;

        // Land a bogus token in `format` via its column-specific corruption role,
        // then assert the read fails at column-decode — the bridge's `Decode` error
        // arm (`parse()` → `InvalidPostFormat`).
        let sql = "UPDATE posts SET format = $1 WHERE post_id = $2";
        crate::with_closeable_pool!(env.base.pool(), pool, {
            sqlx::query(sql)
                .bind_storage(CorruptPostFormat("bogus".to_owned()))
                .bind_storage(post_id)
                .execute(pool)
                .await
                .unwrap();
        });
        let err = posts
            .get_post_by_id(post_id, &ViewerIdentity::Anonymous)
            .await
            .unwrap_err();
        assert!(
            matches!(err, sqlx::Error::ColumnDecode { .. }),
            "expected a column-decode error, got: {err:?}"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn get_unpublished_post_by_permalink_matches_canonical_date_and_scope(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let posts = &*env.posts();
        let now = UtcInstant::now();
        let scheduled_at = UtcInstant::try_from(
            now.value()
                .checked_add(Duration::from_hours(720))
                .expect("test instant remains representable"),
        )
        .expect("test instant is within application bounds");
        let author = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let other = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;

        let draft = SeedRawPost::new(author)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await;
        let scheduled = SeedRawPost::new(author)
            .published_at(scheduled_at)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await;
        let live_at_boundary = SeedRawPost::new(author)
            .published_at(now)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await;
        let deleted = SeedRawPost::new(author)
            .published_at(scheduled_at)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await;
        soft_delete_post_confirmed(
            env.posts().clone(),
            env.write_scope().clone(),
            deleted.post_id,
            author,
        )
        .await;

        let draft_record = posts
            .get_post_by_id(draft.post_id, &ViewerIdentity::Local { user_id: author })
            .await
            .unwrap()
            .expect("author can read seeded draft");
        let draft_date = PermalinkDate::from(
            jiff::tz::Offset::UTC
                .to_datetime(draft_record.created_at.value())
                .date(),
        );
        let scheduled_date = PermalinkDate::from(
            jiff::tz::Offset::UTC
                .to_datetime(scheduled_at.value())
                .date(),
        );

        let found_draft = posts
            .get_unpublished_post_by_permalink(author, draft_date, &draft.slug, now)
            .await
            .unwrap();
        assert_eq!(found_draft.map(|post| post.post_id), Some(draft.post_id));

        let found_scheduled = posts
            .get_unpublished_post_by_permalink(author, scheduled_date, &scheduled.slug, now)
            .await
            .unwrap();
        assert_eq!(
            found_scheduled.map(|post| post.post_id),
            Some(scheduled.post_id)
        );

        let missing = parse_slug("missing");
        for (user_id, date, slug) in [
            (other, scheduled_date, &scheduled.slug),
            (author, scheduled_date, &missing),
            (
                author,
                PermalinkDate::from(jiff::tz::Offset::UTC.to_datetime(now.value()).date()),
                &live_at_boundary.slug,
            ),
            (author, scheduled_date, &deleted.slug),
        ] {
            assert!(
                posts
                    .get_unpublished_post_by_permalink(user_id, date, slug, now)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }
}
