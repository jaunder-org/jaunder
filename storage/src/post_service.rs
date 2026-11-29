//! Post create/update orchestration over the [`PostStorage`] trait.
//!
//! Validates input, derives titles/slugs (via `common::render`), renders the
//! body, and performs the storage write with slug-collision retry. Shared by
//! the `web` and `server` `AtomPub` front-ends.

use std::collections::HashSet;
use std::sync::Arc;

use thiserror::Error;

use crate::{
    BulkPostMutationError, BulkPostMutationResult, BulkPostOperation, CreatePostError,
    CreatePostInput, CreatedPost, FeedEventStorage, ManagementSelectionSnapshot, MediaContentLocks,
    PostBookkeepingExpectation, PostFormat, PostMediaOwnership, PostMutation, PostRecord,
    PostStorage, PublishUpdate, UpdatePostError, UpdatePostInput, WriteScope, WriteScopeError,
    WriteTransaction,
};
use common::idempotency_key::IdempotencyKey;
use common::ids::{PostId, UserId};
use common::mutation::MutationOutcome;
use common::post_body::PostBody;
use common::post_summary::PostSummary;
use common::post_title::{InvalidPostTitle, PostTitle};
use common::slug::{InvalidSlug, Slug};
use common::time::UtcInstant;
use common::visibility::AudienceTarget;
use host::feed;

// ---------------------------------------------------------------------------
// Orchestration helpers
// ---------------------------------------------------------------------------

/// The raw, unrendered fields of a post to create. Bundles the create inputs so
/// [`create_rendered_post`] and [`render_post_input`] stay under the argument
/// limit and share one named shape at every call site.
pub struct RenderedPostContent {
    /// Latest editing zone, independent of the publication instant.
    pub timezone: common::time::PublicationTimezone,
    /// Author of the new post.
    pub user_id: UserId,
    /// Explicit title, or `None`.
    pub title: Option<PostTitle>,
    /// Slug for the new post.
    pub slug: Slug,
    /// Raw post body in `format`.
    pub body: PostBody,
    /// Markup format of `body`.
    pub format: PostFormat,
    /// Publication timestamp, or `None` for a draft.
    pub published_at: Option<UtcInstant>,
    /// Optional summary/excerpt.
    pub summary: Option<PostSummary>,
    /// Audience targeting for the new post.
    pub audiences: Vec<AudienceTarget>,
    /// Tags for the new post, persisted in the same creation transaction.
    pub tags: Vec<common::tag::TagLabel>,
    /// Owned idempotency key to register with the post, or `None`.
    pub idempotency_key: Option<IdempotencyKey>,
    /// Non-authoritative Org bookkeeping expected to match the final stored row.
    pub expectations: PostBookkeepingExpectation,
}

/// An ID reservation failed before a content write could begin.
#[derive(Debug, Error)]
pub enum ReservePostIdError {
    /// The short reservation scope could not complete.
    #[error(transparent)]
    Scope(#[from] WriteScopeError<sqlx::Error>),
    /// The allocator's commit may have succeeded, but was not acknowledged.
    #[error("Post ID reservation commit is indeterminate")]
    CommitIndeterminate,
    /// The storage implementation returned fewer IDs than requested.
    #[error("Post ID reservation returned {actual} IDs instead of {expected}")]
    CountMismatch { expected: usize, actual: usize },
}

/// Reserves a durable identity in its own short write scope, before Org rendering.
///
/// # Errors
/// Returns a scope or indeterminate-commit error; unused IDs are harmless.
pub async fn reserve_post_id(
    write_scope: &WriteScope,
    storage: Arc<dyn PostStorage>,
) -> Result<PostId, ReservePostIdError> {
    reserve_post_ids(write_scope, storage, 1)
        .await?
        .into_iter()
        .next()
        .ok_or(ReservePostIdError::CountMismatch {
            expected: 1,
            actual: 0,
        })
}

/// Reserves up to 256 IDs in one short write scope, never across rendering.
///
/// # Errors
/// Returns a scope or indeterminate-commit error; unused IDs are harmless.
pub async fn reserve_post_ids(
    write_scope: &WriteScope,
    storage: Arc<dyn PostStorage>,
    count: usize,
) -> Result<Vec<PostId>, ReservePostIdError> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let outcome = write_scope
        .run(move |transaction| {
            Box::pin(async move { storage.reserve_post_ids(transaction, count).await })
        })
        .await?;
    match outcome {
        MutationOutcome::Confirmed(ids) if ids.len() == count => Ok(ids),
        // cov:ignore-start: both storage backends return exactly the requested count or an error; this guards a broken PostStorage implementation
        MutationOutcome::Confirmed(ids) => Err(ReservePostIdError::CountMismatch {
            expected: count,
            actual: ids.len(),
        }),
        // cov:ignore-stop
        MutationOutcome::CommitIndeterminate(_) => Err(ReservePostIdError::CommitIndeterminate),
    }
}

/// Converts a post-creation write-scope failure into its public service error.
fn map_create_post_scope_error(error: WriteScopeError<CreatePostError>) -> CreatePostError {
    match error {
        WriteScopeError::Operation(error) => error,
        WriteScopeError::Begin(error) => CreatePostError::Internal(error),
    }
}
fn finish_post_creation(outcome: MutationOutcome<CreatedPost>) -> MutationOutcome<PostRecord> {
    match outcome {
        MutationOutcome::Confirmed(created) => MutationOutcome::Confirmed(created.record),
        MutationOutcome::CommitIndeterminate(created) => {
            MutationOutcome::CommitIndeterminate(created.record)
        }
    }
}

/// Converts a post-update write-scope failure into its public service error.
fn map_post_update_scope_error(error: WriteScopeError<UpdatePostError>) -> PerformUpdateError {
    match error {
        WriteScopeError::Operation(error) => error.into(),
        WriteScopeError::Begin(error) => PerformUpdateError::Storage(error),
    }
}

fn map_feed_event_create_error(error: crate::FeedEventError) -> CreatePostError {
    match error {
        crate::FeedEventError::Db(error) => CreatePostError::Internal(error),
    }
}

fn map_feed_event_update_error(error: crate::FeedEventError) -> UpdatePostError {
    match error {
        crate::FeedEventError::Db(error) => UpdatePostError::Internal(error),
    }
}

fn map_create_post_attempt_error(
    error: CreatePostError,
    is_expected_slug: bool,
) -> Result<(), PerformCreationError> {
    match error {
        CreatePostError::SlugConflict if is_expected_slug => {
            Err(PerformCreationError::BookkeepingMismatch)
        }
        CreatePostError::SlugConflict => Ok(()),
        CreatePostError::IdempotencyConflict(post_id) => {
            Err(PerformCreationError::IdempotencyConflict(post_id))
        }
        CreatePostError::BookkeepingMismatch => Err(PerformCreationError::BookkeepingMismatch),
        CreatePostError::Render(error) => Err(PerformCreationError::Render(error)),
        CreatePostError::Reservation(error) => Err(PerformCreationError::Reservation(error)),
        CreatePostError::Internal(error) => Err(PerformCreationError::Storage(error)),
    }
}

fn is_currently_public(record: &PostRecord, has_public_audience: bool, now: UtcInstant) -> bool {
    has_public_audience
        && record.deleted_at.is_none()
        && record
            .published_at
            .is_some_and(|published_at| published_at <= now)
}

pub(crate) fn affected_post_feed_paths(
    previous: Option<(&PostRecord, bool)>,
    current: (&PostRecord, bool),
    now: UtcInstant,
) -> Vec<host::feed::FeedPath> {
    let previous_is_public =
        previous.is_some_and(|(record, has_public)| is_currently_public(record, has_public, now));
    let current_is_public = is_currently_public(current.0, current.1, now);
    if !previous_is_public && !current_is_public {
        return Vec::new();
    }
    let record = current.0;
    let mut tags = HashSet::new();
    let tag_slugs = previous
        .into_iter()
        .flat_map(|(record, _)| record.tags.iter())
        .chain(current.0.tags.iter())
        .map(|tag| &tag.tag_slug)
        .filter(|tag| tags.insert(*tag));
    feed::affected_feed_urls(&record.author_username, tag_slugs)
}

async fn enqueue_lifecycle_feed_paths(
    transaction: &mut WriteTransaction,
    feed_events: &Arc<dyn FeedEventStorage>,
    mutation: &PostMutation,
    now: UtcInstant,
) -> Result<(), UpdatePostError> {
    if !mutation.changed {
        return Ok(());
    }
    let feed_paths = affected_post_feed_paths(
        Some((&mutation.previous, mutation.previous_has_public_audience)),
        (&mutation.record, mutation.previous_has_public_audience),
        now,
    );
    if !feed_paths.is_empty() {
        feed_events
            .enqueue_many(transaction, &feed_paths)
            .await
            .map_err(|error| match error {
                crate::FeedEventError::Db(error) => UpdatePostError::Internal(error),
            })?;
    }
    Ok(())
}

#[cfg(any(test, feature = "test-utils", feature = "test-support"))]
/// Renders `body` according to `format` and creates the post through one caller-owned
/// write scope.
///
/// # Errors
///
/// Returns the Post creation failure or a feed-event enqueue failure mapped to
/// [`CreatePostError::Internal`]. A scope acquisition failure is also mapped to
/// [`CreatePostError::Internal`].
pub async fn create_rendered_post(
    write_scope: &WriteScope,
    content_locks: &MediaContentLocks,
    storage: Arc<dyn PostStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    content: RenderedPostContent,
    now: UtcInstant,
) -> Result<MutationOutcome<PostRecord>, CreatePostError> {
    let input = render_post_input_for_create(write_scope, Arc::clone(&storage), content).await?;
    let _media_locks = content_locks
        .acquire(
            input
                .rendered
                .media()
                .iter()
                .map(common::media::MediaReference::media),
        )
        .await
        .map_err(|error| CreatePostError::Internal(sqlx::Error::Io(error)))?;
    let outcome = write_scope
        .run(move |transaction| {
            let storage = Arc::clone(&storage);
            let feed_events = Arc::clone(&feed_events);
            Box::pin(async move {
                let created = storage.create_post(transaction, &input, now).await?;
                let feed_paths = affected_post_feed_paths(
                    None,
                    (
                        &created.record,
                        input
                            .audiences
                            .iter()
                            .any(|audience| matches!(audience, AudienceTarget::Public)),
                    ),
                    now,
                );
                if !feed_paths.is_empty() {
                    feed_events
                        .enqueue_many(transaction, &feed_paths)
                        .await
                        .map_err(map_feed_event_create_error)?;
                }
                Ok(created)
            })
        })
        .await
        .map_err(map_create_post_scope_error)?;
    Ok(finish_post_creation(outcome))
}

/// Creates a rendered post after resolving its rendered media references into
/// the opaque ownership capability before storage locks are acquired.
///
/// # Errors
///
/// Returns [`CreatePostError`] when identity resolution, media locking, the
/// storage mutation, or its earned feed-event write fails.
pub async fn create_rendered_post_with_media_ownership(
    write_scope: &WriteScope,
    content_locks: &MediaContentLocks,
    storage: Arc<dyn PostStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    ownership: &PostMediaOwnership,
    content: RenderedPostContent,
    now: UtcInstant,
) -> Result<MutationOutcome<PostRecord>, CreatePostError> {
    let input = render_post_input_for_create(write_scope, Arc::clone(&storage), content).await?;
    let local_media = ownership
        .resolve(input.rendered.media())
        .await
        .map_err(CreatePostError::Internal)?;
    let _media_locks = content_locks
        .acquire(
            input
                .rendered
                .media()
                .iter()
                .map(common::media::MediaReference::media),
        )
        .await
        .map_err(|error| CreatePostError::Internal(sqlx::Error::Io(error)))?;
    #[cfg(any(test, feature = "test-utils"))]
    ownership.pause_after_media_lock_for_test().await;
    let outcome = write_scope
        .run(move |transaction| {
            let storage = Arc::clone(&storage);
            let feed_events = Arc::clone(&feed_events);
            Box::pin(async move {
                let created = storage
                    .create_post_with_proven_local_media(transaction, &input, now, &local_media)
                    .await?;
                let feed_paths = affected_post_feed_paths(
                    None,
                    (
                        &created.record,
                        input
                            .audiences
                            .iter()
                            .any(|audience| matches!(audience, AudienceTarget::Public)),
                    ),
                    now,
                );
                if !feed_paths.is_empty() {
                    feed_events
                        .enqueue_many(transaction, &feed_paths)
                        .await
                        .map_err(map_feed_event_create_error)?;
                }
                Ok(created)
            })
        })
        .await
        .map_err(map_create_post_scope_error)?;
    Ok(finish_post_creation(outcome))
}

/// Renders a Post input before its content write. Org creation reserves an ID
/// through a short write scope first; other formats need no reservation.
///
/// # Errors
/// Returns a reservation or highlighting error before any content write begins.
pub async fn render_post_input_for_create(
    write_scope: &WriteScope,
    storage: Arc<dyn PostStorage>,
    content: RenderedPostContent,
) -> Result<CreatePostInput, CreatePostError> {
    let reserved_id = if content.format == PostFormat::Org {
        Some(reserve_post_id(write_scope, storage).await?)
    } else {
        None
    };
    Ok(render_post_input_with_identity(content, reserved_id)?)
}

/// Prepares a bounded seed batch, reserving all Org Post identities in one
/// short write scope, then rendering every input without a write lock.
///
/// # Errors
/// Returns a reservation or highlighting error before any content write begins.
pub async fn render_post_inputs_for_create(
    write_scope: &WriteScope,
    storage: Arc<dyn PostStorage>,
    contents: Vec<RenderedPostContent>,
) -> Result<Vec<CreatePostInput>, CreatePostError> {
    let org_count = contents
        .iter()
        .filter(|content| content.format == PostFormat::Org)
        .count();
    let ids = reserve_post_ids(write_scope, storage, org_count).await?;
    let mut ids = ids.into_iter();
    contents
        .into_iter()
        .map(|content| {
            let id = if content.format == PostFormat::Org {
                Some(ids.next().unwrap_or_else(|| {
                    unreachable!("reserved one Post ID for every Org input in this batch")
                }))
            } else {
                None
            };
            Ok(render_post_input_with_identity(content, id)?)
        })
        .collect()
}

/// Renders only the non-Org seed inputs that do not need a Post ID.
#[cfg(any(test, feature = "seed-posts"))]
fn render_post_input(
    content: RenderedPostContent,
) -> Result<CreatePostInput, host::render::HighlightError> {
    assert_ne!(
        content.format,
        PostFormat::Org,
        "Org requires a reserved Post ID"
    );
    render_post_input_with_identity(content, None)
}

fn render_post_input_with_identity(
    content: RenderedPostContent,
    reserved_post_id: Option<PostId>,
) -> Result<CreatePostInput, host::render::HighlightError> {
    let RenderedPostContent {
        timezone,
        user_id,
        title,
        slug,
        body,
        format,
        published_at,
        summary,
        audiences,
        tags,
        idempotency_key,
        expectations,
    } = content;
    let rendered = if let Some(post_id) = reserved_post_id {
        host::render::render_post_scoped(post_id, title, body, format)?
    } else {
        host::render::render_post(title, body, format)?
    };
    Ok(CreatePostInput {
        timezone,
        user_id,
        reserved_post_id,
        slug,
        rendered,
        published_at,
        summary,
        audiences,
        tags,
        expectations,
        idempotency_key,
    })
}

/// The single definition of "a timeline-visible seeded post", as data: a public,
/// Markdown-rendered post, published now iff `published` — the Public audience
/// plus rendered HTML that make it timeline-visible. Returns the
/// [`CreatePostInput`] instead of writing it, so both seeders
/// (`storage::test_support::seed_posts` in-process and the `test-support`
/// binary's `seed_posts_for_user` out-of-process) build a `Vec` and write them
/// in one batched transaction via [`PostStorage::create_posts`]. Gated so a
/// normal `storage` build never compiles it, yet the `test-support` binary
/// reaches it via the lightweight `seed-posts` feature (no
/// `tempfile`/`rstest_reuse`). Title projections follow ordinary publishing's
/// derivation; the caller owns deterministic fixture slugs and authored bodies.
///
/// # Panics
/// Panics when a test fixture's Post title is invalid or its body fails to render.
#[cfg(any(test, feature = "seed-posts"))]
#[must_use]
pub fn seed_post_input(
    user_id: UserId,
    slug: Slug,
    body: PostBody,
    published: bool,
) -> CreatePostInput {
    let (title, _) = common::render::derive_post_naming(None, &body, &PostFormat::Markdown)
        .unwrap_or_else(|error| panic!("fixture Post title derivation failed: {error}"));
    render_post_input(RenderedPostContent {
        timezone: common::time::PublicationTimezone::utc(),
        user_id,
        title,
        slug,
        body,
        format: PostFormat::Markdown,
        published_at: published.then(UtcInstant::now),
        summary: None,
        audiences: vec![AudienceTarget::Public],
        tags: Vec::new(),
        idempotency_key: None,
        expectations: PostBookkeepingExpectation::default(),
    })
    .unwrap_or_else(|error| panic!("fixture Post rendering failed: {error}"))
}

// ---------------------------------------------------------------------------
// High-level post-update orchestration
// ---------------------------------------------------------------------------

/// Errors that can occur during a high-level post update.
#[derive(Debug, Error)]
pub enum PerformUpdateError {
    /// An authored heading would produce an invalid Post Title.
    #[error(transparent)]
    InvalidTitle(#[from] InvalidPostTitle),
    /// Reachable only through canonicalization (#811): a blank body cannot be
    /// built at all any more, so the sole way to arrive here is a body that
    /// *becomes* blank — an Org post whose title source is its entire content.
    #[error("post body is only its title, leaving nothing to store")]
    EmptyPost,
    #[error("post not found")]
    NotFound,
    #[error("not authorized")]
    Unauthorized,
    #[error("slug already taken for this user")]
    SlugConflict,
    #[error("post bookkeeping does not match the stored post")]
    BookkeepingMismatch,
    #[error("post content has changed")]
    StaleContent,
    #[error(transparent)]
    Render(#[from] host::render::HighlightError),
    #[error("storage error: {0}")]
    Storage(#[source] sqlx::Error),
}

impl From<UpdatePostError> for PerformUpdateError {
    fn from(e: UpdatePostError) -> Self {
        match e {
            UpdatePostError::NotFound => Self::NotFound,
            UpdatePostError::Unauthorized => Self::Unauthorized,
            UpdatePostError::SlugConflict => Self::SlugConflict,
            UpdatePostError::BookkeepingMismatch => Self::BookkeepingMismatch,
            UpdatePostError::StaleContent => Self::StaleContent,
            UpdatePostError::Render(e) => Self::Render(e),
            UpdatePostError::Internal(e) => Self::Storage(e),
        }
    }
}

impl From<PerformUpdateError> for host::error::InternalError {
    /// Reproduces the former `web::posts::server::perform_update_error`
    /// `(kind, class, public_message)`: the empty-post arm is a client validation
    /// error, not-found/unauthorized mask as a 404, storage is a masked storage
    /// failure. The validation arm carries the typed `PerformUpdateError` as the
    /// operator-side source instead of flattening it (A19).
    fn from(error: PerformUpdateError) -> Self {
        use host::error::InternalError;
        match error {
            PerformUpdateError::EmptyPost
            | PerformUpdateError::InvalidTitle(_)
            | PerformUpdateError::SlugConflict
            | PerformUpdateError::BookkeepingMismatch
            | PerformUpdateError::StaleContent => {
                InternalError::validation_source(error.to_string(), error)
            }
            PerformUpdateError::NotFound | PerformUpdateError::Unauthorized => {
                InternalError::not_found("Post")
            }
            PerformUpdateError::Render(e) => InternalError::server(e),
            PerformUpdateError::Storage(e) => InternalError::storage(e),
        }
    }
}

/// Raw, front-end-supplied inputs to [`perform_post_update`].
///
pub struct PostUpdate<'a> {
    /// Omission preserves the locked Post's saved editing zone.
    pub timezone: Option<common::time::PublicationTimezone>,
    /// Post being edited.
    pub post_id: PostId,
    /// User performing the edit (ownership is checked in storage).
    pub editor_user_id: UserId,
    /// Raw post body in `format`.
    pub body: PostBody,
    /// Explicit title, or `None` to derive one from the body.
    pub title: Option<&'a PostTitle>,
    /// Markup format of `body`.
    pub format: PostFormat,
    /// Explicit slug (already validated at the wire/CLI boundary), or `None` to
    /// derive one from the title/body.
    pub slug_override: Option<&'a Slug>,
    /// What this update does to the post's publication state.
    pub publish: PublishUpdate,
    /// Optional summary/excerpt.
    pub summary: Option<PostSummary>,
    /// Audiences replacing the current set (`Private` or empty makes the Post
    /// private), or `None` to preserve the locked state.
    pub audiences: Option<Vec<AudienceTarget>>,
    /// Tags replacing the current set, or `None` to preserve the locked state.
    pub tags: Option<Vec<common::tag::TagLabel>>,
    /// The request clock reused if this update publishes a draft without a date.
    pub request_clock: UtcInstant,
    /// Non-authoritative Org bookkeeping expected to match the locked row.
    pub expectations: PostBookkeepingExpectation,
}

#[cfg(any(test, feature = "test-utils", feature = "test-support"))]
/// Validates inputs, computes the slug, renders the body, and atomically
/// updates the post via storage.
///
/// The storage layer freezes the slug if the post is already published.
/// Ownership and deletion checks are also performed atomically in storage.
///
/// # Errors
///
/// Returns `Err(PerformUpdateError)` if rendering fails or the storage layer returns an error.
pub async fn perform_post_update(
    write_scope: &WriteScope,
    content_locks: &MediaContentLocks,
    storage: Arc<dyn PostStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    input: PostUpdate<'_>,
) -> Result<MutationOutcome<PostRecord>, PerformUpdateError> {
    let PostUpdate {
        timezone,
        post_id,
        editor_user_id,
        body,
        title,
        format,
        slug_override,
        publish,
        summary,
        audiences,
        tags,
        request_clock,
        expectations,
    } = input;
    let (title, derived_slug) = common::render::derive_post_naming(title, &body, &format)?;

    // Derive the naming from the *original* body above, then canonicalize what gets
    // stored. Web and AtomPub thus converge on one stored body. A title-only Org post
    // canonicalizes to nothing, which names no body (#811): there is nothing left to
    // store, so it earns the same rejection as an empty post.
    let body = common::render::canonicalize_body(&body, &format)
        .map_err(|_| PerformUpdateError::EmptyPost)?;

    let slug = match slug_override {
        // Pre-validated at the boundary (wire/CLI); updates keep the slug as-is,
        // no collision dedup.
        Some(slug) => slug.clone(),
        None => derived_slug,
    };

    let rendered = host::render::render_post_scoped(post_id, title, body, format)
        .map_err(PerformUpdateError::Render)?;
    let input = UpdatePostInput {
        timezone,
        slug,
        rendered,
        publish,
        summary,
        audiences,
        tags,
        request_clock,
        expectations,
    };
    let _media_locks = content_locks
        .acquire(
            input
                .rendered
                .media()
                .iter()
                .map(common::media::MediaReference::media),
        )
        .await
        .map_err(|error| PerformUpdateError::Storage(sqlx::Error::Io(error)))?;
    write_scope
        .run(move |transaction| {
            let storage = Arc::clone(&storage);
            let feed_events = Arc::clone(&feed_events);
            Box::pin(async move {
                let mutation = storage
                    .update_post(transaction, post_id, editor_user_id, &input)
                    .await?;
                if mutation.changed {
                    let current_has_public_audience =
                        input.has_public_audience(mutation.previous_has_public_audience);
                    let feed_paths = affected_post_feed_paths(
                        Some((&mutation.previous, mutation.previous_has_public_audience)),
                        (&mutation.record, current_has_public_audience),
                        input.request_clock,
                    );
                    if !feed_paths.is_empty() {
                        feed_events
                            .enqueue_many(transaction, &feed_paths)
                            .await
                            .map_err(map_feed_event_update_error)?;
                    }
                }
                Ok::<PostRecord, UpdatePostError>(mutation.record)
            })
        })
        .await
        .map_err(map_post_update_scope_error)
}

/// Updates a post after resolving rendered references before its storage write.
///
/// # Errors
///
/// Returns [`PerformUpdateError`] when canonicalization, media resolution or
/// locking, the storage mutation, or its earned feed-event write fails.
pub async fn perform_post_update_with_media_ownership(
    write_scope: &WriteScope,
    content_locks: &MediaContentLocks,
    storage: Arc<dyn PostStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    ownership: &PostMediaOwnership,
    input: PostUpdate<'_>,
) -> Result<MutationOutcome<PostRecord>, PerformUpdateError> {
    let PostUpdate {
        timezone,
        post_id,
        editor_user_id,
        body,
        title,
        format,
        slug_override,
        publish,
        summary,
        audiences,
        tags,
        request_clock,
        expectations,
    } = input;
    let (title, derived_slug) = common::render::derive_post_naming(title, &body, &format)?;
    let body = common::render::canonicalize_body(&body, &format)
        .map_err(|_| PerformUpdateError::EmptyPost)?;
    let slug = slug_override.cloned().unwrap_or(derived_slug);
    let rendered = host::render::render_post_scoped(post_id, title, body, format)
        .map_err(PerformUpdateError::Render)?;
    let local_media = ownership
        .resolve(rendered.media())
        .await
        .map_err(PerformUpdateError::Storage)?;
    let input = UpdatePostInput {
        timezone,
        slug,
        rendered,
        publish,
        summary,
        audiences,
        tags,
        request_clock,
        expectations,
    };
    let _media_locks = content_locks
        .acquire(
            input
                .rendered
                .media()
                .iter()
                .map(common::media::MediaReference::media),
        )
        .await
        .map_err(|error| PerformUpdateError::Storage(sqlx::Error::Io(error)))?;
    write_scope
        .run(move |transaction| {
            let storage = Arc::clone(&storage);
            let feed_events = Arc::clone(&feed_events);
            Box::pin(async move {
                let mutation = storage
                    .update_post_with_proven_local_media(
                        transaction,
                        post_id,
                        editor_user_id,
                        &input,
                        &local_media,
                    )
                    .await?;
                if mutation.changed {
                    let current_has_public_audience =
                        input.has_public_audience(mutation.previous_has_public_audience);
                    let feed_paths = affected_post_feed_paths(
                        Some((&mutation.previous, mutation.previous_has_public_audience)),
                        (&mutation.record, current_has_public_audience),
                        input.request_clock,
                    );
                    if !feed_paths.is_empty() {
                        feed_events
                            .enqueue_many(transaction, &feed_paths)
                            .await
                            .map_err(map_feed_event_update_error)?;
                    }
                }
                Ok::<PostRecord, UpdatePostError>(mutation.record)
            })
        })
        .await
        .map_err(map_post_update_scope_error)
}

/// Applies one exact owner snapshot and atomically queues its earned feed invalidations.
///
/// # Errors
///
/// Returns a snapshot conflict when any target changed or became unavailable, and a
/// storage failure when either the set-based mutation or feed enqueue fails.
pub async fn perform_bulk_post_mutation(
    write_scope: &WriteScope,
    storage: Arc<dyn PostStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    user_id: UserId,
    snapshot: ManagementSelectionSnapshot,
    operation: BulkPostOperation,
    now: UtcInstant,
) -> Result<MutationOutcome<BulkPostMutationResult>, BulkPostMutationError> {
    write_scope
        .run(move |transaction| {
            let storage = Arc::clone(&storage);
            let feed_events = Arc::clone(&feed_events);
            Box::pin(async move {
                let evidence = storage
                    .bulk_mutate_posts(transaction, user_id, &snapshot, &operation, now)
                    .await?;
                if !evidence.feed_paths.is_empty() {
                    feed_events
                        .enqueue_many(transaction, &evidence.feed_paths)
                        .await
                        .map_err(|error| match error {
                            crate::FeedEventError::Db(error) => BulkPostMutationError::Db(error),
                        })?;
                }
                Ok(evidence.result)
            })
        })
        .await
        .map_err(|error| match error {
            WriteScopeError::Operation(error) => error,
            WriteScopeError::Begin(error) => BulkPostMutationError::Db(error), // cov:ignore: test backends cannot induce transaction-begin failure
        })
}

/// Publishes an owned Post and atomically queues only its earned public feed
/// invalidation paths.
///
/// # Errors
///
/// Returns the underlying ownership, liveness, storage, or feed-event enqueue
/// failure as [`PerformUpdateError`].
pub async fn publish_post(
    write_scope: &WriteScope,
    storage: Arc<dyn PostStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    post_id: PostId,
    user_id: UserId,
    now: UtcInstant,
) -> Result<MutationOutcome<PostRecord>, PerformUpdateError> {
    write_scope
        .run(move |transaction| {
            let storage = Arc::clone(&storage);
            let feed_events = Arc::clone(&feed_events);
            Box::pin(async move {
                let mutation = storage
                    .publish_post(transaction, post_id, user_id, now)
                    .await?;
                enqueue_lifecycle_feed_paths(transaction, &feed_events, &mutation, now).await?;
                Ok::<PostRecord, UpdatePostError>(mutation.record)
            })
        })
        .await
        .map_err(map_post_update_scope_error)
}

/// Reverts an owned Post to draft status and atomically queues only its earned
/// public feed invalidation paths.
///
/// # Errors
///
/// Returns the underlying ownership, liveness, storage, or feed-event enqueue
/// failure as [`PerformUpdateError`].
pub async fn unpublish_post(
    write_scope: &WriteScope,
    storage: Arc<dyn PostStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    post_id: PostId,
    user_id: UserId,
    now: UtcInstant,
) -> Result<MutationOutcome<PostRecord>, PerformUpdateError> {
    write_scope
        .run(move |transaction| {
            let storage = Arc::clone(&storage);
            let feed_events = Arc::clone(&feed_events);
            Box::pin(async move {
                let mutation = storage
                    .unpublish_post(transaction, post_id, user_id, now)
                    .await?;
                enqueue_lifecycle_feed_paths(transaction, &feed_events, &mutation, now).await?;
                Ok::<PostRecord, UpdatePostError>(mutation.record)
            })
        })
        .await
        .map_err(map_post_update_scope_error)
}

/// Soft-deletes an owned Post and atomically queues only its earned public feed
/// invalidation paths.
///
/// # Errors
///
/// Returns the underlying ownership, liveness, storage, or feed-event enqueue
/// failure as [`PerformUpdateError`].
pub async fn soft_delete_post(
    write_scope: &WriteScope,
    storage: Arc<dyn PostStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    post_id: PostId,
    user_id: UserId,
    now: UtcInstant,
) -> Result<MutationOutcome<()>, PerformUpdateError> {
    write_scope
        .run(move |transaction| {
            let storage = Arc::clone(&storage);
            let feed_events = Arc::clone(&feed_events);
            Box::pin(async move {
                let mutation = storage
                    .soft_delete_post(transaction, post_id, user_id, now)
                    .await?;
                enqueue_lifecycle_feed_paths(transaction, &feed_events, &mutation, now).await?;
                Ok::<(), UpdatePostError>(())
            })
        })
        .await
        .map_err(map_post_update_scope_error)
}

// ---------------------------------------------------------------------------
// High-level post-creation orchestration
// ---------------------------------------------------------------------------

/// Errors that can occur during high-level post creation.
#[derive(Debug, Error)]
pub enum PerformCreationError {
    /// An authored heading would produce an invalid Post Title.
    #[error(transparent)]
    InvalidTitle(#[from] InvalidPostTitle),
    /// Reachable only through canonicalization (#811): a blank body cannot be
    /// built at all any more, so the sole way to arrive here is a body that
    /// *becomes* blank — an Org post whose title source is its entire content.
    #[error("post body is only its title, leaving nothing to store")]
    EmptyPost,
    #[error(transparent)]
    InvalidSlug(#[from] InvalidSlug),
    #[error("unable to allocate a unique slug after {0} attempts")]
    Exhausted(usize),
    #[error("created post not found")]
    CreatedNotFound,
    /// The idempotency key already maps to this Post. The mapping was chosen
    /// atomically with the rejected create.
    #[error("idempotency key already used for this user")]
    IdempotencyConflict(PostId),
    #[error("post bookkeeping does not match the stored post")]
    BookkeepingMismatch,
    #[error(transparent)]
    Render(#[from] host::render::HighlightError),
    #[error(transparent)]
    Reservation(#[from] ReservePostIdError),
    #[error("storage error: {0}")]
    Storage(#[source] sqlx::Error),
}

impl From<PerformCreationError> for host::error::InternalError {
    /// Reproduces the former `web::posts::server::perform_creation_error`
    /// `(kind, class, public_message)`. The invalid-slug arm carries the typed
    /// error as the operator-side source instead of flattening it (A19).
    fn from(error: PerformCreationError) -> Self {
        use host::error::InternalError;
        match error {
            // Single-sourced from the variant's `#[error]` so the public message
            PerformCreationError::EmptyPost
            | PerformCreationError::InvalidTitle(_)
            | PerformCreationError::BookkeepingMismatch => {
                InternalError::validation(error.to_string())
            }
            PerformCreationError::InvalidSlug(_) => {
                InternalError::validation_source(error.to_string(), error)
            }
            // Carry the typed error as the operator source (its `Display` renders the real
            // attempt count) rather than a hardcoded literal that lies when the retry bound
            // isn't 100. Wire projection is unchanged (kind `Internal` → "server operation failed").
            //
            // The AtomPub handler intercepts the replay decision and returns the
            // selected post as `200`; this conversion covers non-AtomPub misuse.
            PerformCreationError::Exhausted(_) | PerformCreationError::IdempotencyConflict(_) => {
                InternalError::server(error)
            }
            PerformCreationError::CreatedNotFound => {
                InternalError::server_message("created post not found")
            }
            PerformCreationError::Render(e) => InternalError::server(e),
            PerformCreationError::Reservation(e) => InternalError::server(e),
            PerformCreationError::Storage(e) => InternalError::storage(e),
        }
    }
}

/// Generates a unique slug attempt using a suffix for attempts > 0.
///
/// # Errors
///
/// Returns `Err(InvalidSlug)` if the suffixed candidate is not a valid `Slug`. By
/// construction the base is truncated to keep the candidate within
/// `MAX_SLUG_CHARS`, so this is not expected in practice; attempt 0 (the seed) is
/// always valid.
pub fn candidate_slug(slug_seed: &Slug, attempt: usize) -> Result<Slug, InvalidSlug> {
    if attempt == 0 {
        return Ok(slug_seed.clone()); // already a valid Slug (≤ MAX_SLUG_CHARS)
    }
    // Keep the suffixed candidate within the slug length cap: a seed already at
    // the cap plus "-{n}" would otherwise exceed it and be rejected by from_str.
    let suffix = format!("-{attempt}");
    let max_base = common::slug::MAX_SLUG_CHARS.saturating_sub(suffix.chars().count());
    let base: String = slug_seed.chars().take(max_base).collect();
    // Single validity chokepoint: funnel the suffixed candidate through from_str.
    format!("{}{suffix}", base.trim_end_matches('-')).parse()
}

/// Raw, front-end-supplied inputs to [`perform_post_creation`].
///
pub struct PostCreation<'a> {
    /// Latest editing zone, already resolved by the ingress.
    pub timezone: common::time::PublicationTimezone,
    /// Author of the new post.
    pub user_id: UserId,
    /// Raw post body in `format`.
    pub body: PostBody,
    /// Explicit title, or `None` to derive one from the body.
    pub title: Option<&'a PostTitle>,
    /// Markup format of `body`.
    pub format: PostFormat,
    /// Explicit slug (already validated at the wire/CLI boundary), or `None` to
    /// derive one from the title/body.
    pub slug_override: Option<&'a Slug>,
    /// Publication timestamp, or `None` to create as a draft.
    pub published_at: Option<UtcInstant>,
    /// Maximum slug-collision retries before giving up.
    pub max_attempts: usize,
    /// Optional summary/excerpt.
    pub summary: Option<PostSummary>,
    /// Audience targeting for the new post. An empty vec (or `[Private]`) makes
    /// the post author-only.
    pub audiences: Vec<AudienceTarget>,
    /// Tags for the new post.
    pub tags: Vec<common::tag::TagLabel>,
    /// Client-supplied idempotency key (already trimmed / non-empty), or `None`
    /// to create without deduplication.
    pub idempotency_key: Option<&'a IdempotencyKey>,
    /// Non-authoritative Org bookkeeping expected to match the collision winner.
    pub expectations: PostBookkeepingExpectation,
}

#[cfg(any(test, feature = "test-utils", feature = "test-support"))]
/// Validates inputs, computes the slug, renders the body, and atomically
/// creates the post in storage, retrying on slug collision.
///
/// # Errors
///
/// Returns `Err(PerformCreationError)` if slug validation fails, attempts to
/// find a unique slug are exhausted, or storage fails.
pub async fn perform_post_creation(
    write_scope: &WriteScope,
    content_locks: &MediaContentLocks,
    storage: Arc<dyn PostStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    input: PostCreation<'_>,
) -> Result<MutationOutcome<PostRecord>, PerformCreationError> {
    perform_post_creation_at(
        write_scope,
        content_locks,
        storage,
        feed_events,
        UtcInstant::now(),
        input,
    )
    .await
}

#[cfg(any(test, feature = "test-utils", feature = "test-support"))]
/// Performs post creation against one explicit request clock.
///
/// `AtomPub` supplies its request clock so an Idempotency Key mapping and its
/// replay cutoff cannot be extended by an implicit storage clock.
///
/// # Errors
///
/// Returns `Err(PerformCreationError)` if slug validation fails, attempts to
/// find a unique slug are exhausted, or storage fails.
pub async fn perform_post_creation_at(
    write_scope: &WriteScope,
    content_locks: &MediaContentLocks,
    storage: Arc<dyn PostStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    now: UtcInstant,
    input: PostCreation<'_>,
) -> Result<MutationOutcome<PostRecord>, PerformCreationError> {
    let PostCreation {
        timezone,
        user_id,
        body,
        title,
        format,
        slug_override,
        published_at,
        max_attempts,
        summary,
        audiences,
        tags,
        idempotency_key,
        expectations,
    } = input;
    let (title, derived_slug) = common::render::derive_post_naming(title, &body, &format)?;

    // Derive the naming from the *original* body above, then canonicalize what gets
    // stored. Web and AtomPub thus converge on one stored body. A title-only Org post
    // canonicalizes to nothing, which names no body (#811): there is nothing left to
    // store, so it earns the same rejection as an empty post.
    let body = common::render::canonicalize_body(&body, &format)
        .map_err(|_| PerformCreationError::EmptyPost)?;

    let slug_seed: Slug = match slug_override {
        // Pre-validated at the boundary (wire/CLI); a valid override is still fed
        // through the collision-suffix generator below for uniqueness.
        Some(slug) => slug.clone(),
        None => derived_slug,
    };

    for attempt in 0..max_attempts {
        let slug =
            candidate_slug(&slug_seed, attempt).map_err(PerformCreationError::InvalidSlug)?;
        let is_expected_slug = expectations
            .slug
            .as_ref()
            .is_some_and(|expected| expected == &slug);

        match create_rendered_post(
            write_scope,
            content_locks,
            Arc::clone(&storage),
            Arc::clone(&feed_events),
            RenderedPostContent {
                timezone: timezone.clone(),
                user_id,
                title: title.clone(),
                slug,
                body: body.clone(),
                format,
                published_at,
                summary: summary.clone(),
                audiences: audiences.clone(),
                idempotency_key: idempotency_key.cloned(),
                tags: tags.clone(),
                expectations: expectations.clone(),
            },
            now,
        )
        .await
        {
            Ok(outcome) => return Ok(outcome),
            Err(error) => map_create_post_attempt_error(error, is_expected_slug)?,
        }
    }

    Err(PerformCreationError::Exhausted(max_attempts))
}

/// Creates a post with resolver-proven local media materialization.
///
/// # Errors
///
/// Returns [`PerformCreationError`] when canonicalization, media resolution or
/// locking, slug selection, the storage mutation, or its earned feed-event
/// write fails.
pub async fn perform_post_creation_with_media_ownership(
    write_scope: &WriteScope,
    content_locks: &MediaContentLocks,
    storage: Arc<dyn PostStorage>,
    feed_events: Arc<dyn FeedEventStorage>,
    ownership: &PostMediaOwnership,
    now: UtcInstant,
    input: PostCreation<'_>,
) -> Result<MutationOutcome<PostRecord>, PerformCreationError> {
    let PostCreation {
        timezone,
        user_id,
        body,
        title,
        format,
        slug_override,
        published_at,
        max_attempts,
        summary,
        audiences,
        tags,
        idempotency_key,
        expectations,
    } = input;
    let (title, derived_slug) = common::render::derive_post_naming(title, &body, &format)?;
    let body = common::render::canonicalize_body(&body, &format)
        .map_err(|_| PerformCreationError::EmptyPost)?;
    let slug_seed = slug_override.cloned().unwrap_or(derived_slug);
    for attempt in 0..max_attempts {
        let slug =
            candidate_slug(&slug_seed, attempt).map_err(PerformCreationError::InvalidSlug)?;
        let is_expected_slug = expectations
            .slug
            .as_ref()
            .is_some_and(|expected| expected == &slug);
        match create_rendered_post_with_media_ownership(
            write_scope,
            content_locks,
            Arc::clone(&storage),
            Arc::clone(&feed_events),
            ownership,
            RenderedPostContent {
                timezone: timezone.clone(),
                user_id,
                title: title.clone(),
                slug,
                body: body.clone(),
                format,
                published_at,
                summary: summary.clone(),
                audiences: audiences.clone(),
                idempotency_key: idempotency_key.cloned(),
                tags: tags.clone(),
                expectations: expectations.clone(),
            },
            now,
        )
        .await
        {
            Ok(outcome) => return Ok(outcome),
            Err(error) => map_create_post_attempt_error(error, is_expected_slug)?,
        }
    }
    Err(PerformCreationError::Exhausted(max_attempts))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MediaRecord;
    use crate::test_support::{
        Backend, SeedUser, backends, confirmed, media_ref_for, media_url_for, seed_media,
        seed_users,
    };
    #[cfg(feature = "test-utils")]
    use crate::test_support::{SeedPost, fixture_post_media_ownership, mock_write_scope};
    #[cfg(feature = "test-utils")]
    use crate::{MockFeedEventStorage, MockPostStorage};
    use common::idempotency_key::IdempotencyKey;
    use common::media::{MediaReferenceForm, MediaReferenceKind};
    use common::test_support::{
        parse_byte_size, parse_content_type, parse_post_body, parse_post_title, parse_row_limit,
        parse_slug,
    };
    #[cfg(feature = "test-utils")]
    use common::test_support::{parse_tag, parse_tag_label};
    use jiff::ToSpan;
    #[cfg(feature = "test-utils")]
    use sqlx::Error as SqlxError;

    use rstest::*;

    struct LocalOnlyResolver;

    #[async_trait::async_trait]
    impl crate::MediaReferenceOwnershipResolver for LocalOnlyResolver {
        async fn resolve(
            &self,
            _references: &[crate::PersistedMediaReference],
            _instance_id: &crate::InstanceId,
            _base_url: Option<&common::tagged_url::BaseUrl>,
            foreign: crate::ForeignEvidenceSink,
        ) -> crate::MediaReferenceEvidence {
            foreign.finish()
        }

        async fn resolve_local(
            &self,
            references: &[common::media::MediaReference],
            _instance_id: &crate::InstanceId,
            _base_url: Option<&common::tagged_url::BaseUrl>,
            mut local: crate::LocalMediaSink,
        ) -> crate::ProvenLocalMediaRefs {
            for reference in references {
                if matches!(reference.kind(), common::media::MediaReferenceKind::Local) {
                    local.prove_local(reference.media().clone());
                }
            }
            local.finish()
        }
    }

    // guard:no-backend — the resolver's empty foreign-evidence behavior needs no storage.
    #[tokio::test]
    async fn local_only_resolver_returns_empty_foreign_evidence() {
        let instance_id = "123e4567-e89b-12d3-a456-426614174000"
            .parse()
            .expect("canonical test instance ID");

        let evidence =
            crate::resolve_media_reference_ownership(&LocalOnlyResolver, &[], &instance_id, None)
                .await;

        assert!(evidence.references().is_empty());
    }

    async fn create_media_record(
        media: Arc<dyn crate::MediaStorage>,
        write_scope: crate::WriteScope,
        record: MediaRecord,
    ) {
        let outcome = write_scope
            .run(move |transaction| {
                Box::pin(async move { media.create_media(transaction, &record).await })
            })
            .await
            .expect("media fixture write succeeds");
        confirmed(outcome);
    }
    use rstest_reuse::*;
    #[test]
    fn create_post_scope_error_maps_operation_and_begin() {
        assert!(matches!(
            map_create_post_scope_error(WriteScopeError::Operation(CreatePostError::SlugConflict)),
            CreatePostError::SlugConflict
        ));

        let error = map_create_post_scope_error(WriteScopeError::Begin(sqlx::Error::PoolClosed));
        let CreatePostError::Internal(source) = error else {
            unreachable!("scope_error maps scope begin failures to CreatePostError::Internal");
        };
        assert!(matches!(source, sqlx::Error::PoolClosed));
    }

    #[test]
    fn post_update_scope_error_maps_operation_and_begin() {
        assert!(matches!(
            map_post_update_scope_error(WriteScopeError::Operation(UpdatePostError::NotFound)),
            PerformUpdateError::NotFound
        ));

        let error = map_post_update_scope_error(WriteScopeError::Begin(sqlx::Error::PoolClosed));
        let PerformUpdateError::Storage(source) = error else {
            unreachable!("scope_error maps scope begin failures to PerformUpdateError::Storage");
        };
        assert!(matches!(source, sqlx::Error::PoolClosed));
    }

    // -- perform_post_creation tests --

    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_creation_success(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        let record = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("Hello, world!"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let record = confirmed(record);
        assert_eq!(record.user_id, user_id);
        assert_eq!(record.slug, "hello-world");
        // Canonicalized on write (#811): the stored body carries a terminating newline.
        assert_eq!(record.body, "Hello, world!\n");
        assert_eq!(record.format, PostFormat::Markdown);
        assert!(record.rendered_html.contains("<p>Hello, world!</p>"));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn invalid_derived_post_title_rejects_create_and_update_without_writing(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(Arc::clone(&env.users()), env.write_scope().clone())
            .await
            .user_id;
        let storage = Arc::clone(&env.posts());

        for (format, invalid, valid, slug) in [
            (
                PostFormat::Markdown,
                "# First\u{2028}Second\nChanged body",
                "# Valid Markdown\nOriginal body",
                parse_slug("one-line-markdown"),
            ),
            (
                PostFormat::Org,
                "* First\u{0085}Second\nChanged body",
                "* Valid Org\nOriginal body",
                parse_slug("one-line-org"),
            ),
        ] {
            let attempt = |body: &str| PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body(body),
                title: None,
                format,
                slug_override: Some(&slug),
                published_at: None,
                max_attempts: 1,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            };
            let rejected = perform_post_creation(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                attempt(invalid),
            )
            .await
            .expect_err("invalid derived title must reject create");
            assert!(matches!(rejected, PerformCreationError::InvalidTitle(_)));

            let created = perform_post_creation(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                attempt(valid),
            )
            .await
            .expect("valid title can use the exact slug after rejected create");
            let created = confirmed(created);
            assert_eq!(created.slug, slug);

            let rejected = perform_post_update(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                PostUpdate {
                    timezone: None,
                    post_id: created.post_id,
                    editor_user_id: user_id,
                    body: parse_post_body(invalid),
                    title: None,
                    format,
                    slug_override: None,
                    publish: PublishUpdate::Publish { at: None },
                    summary: None,
                    audiences: Some(vec![AudienceTarget::Public]),
                    tags: Some(Vec::new()),
                    request_clock: UtcInstant::now(),
                    expectations: PostBookkeepingExpectation::default(),
                },
            )
            .await
            .expect_err("invalid derived title must reject update");
            assert!(matches!(rejected, PerformUpdateError::InvalidTitle(_)));
            let retained = storage
                .get_post_by_id(
                    created.post_id,
                    &common::visibility::ViewerIdentity::local(user_id),
                )
                .await
                .expect("read after rejection")
                .expect("previous Post remains");
            assert_eq!(retained.title, created.title);
            assert_eq!(retained.body, created.body);
            assert_eq!(retained.slug, created.slug);
            assert_eq!(retained.published_at, created.published_at);
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_creation_returns_a_private_post(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        // No audience target at all: the post is visible to its author and to
        // nobody else. Every other create test targets Public, so this is the
        // only one that can observe that the post-create re-read resolves *as
        // the author* rather than incidentally as an anonymous reader.
        let title = parse_post_title("Private Note");
        let record = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("Private note."),
                title: Some(&title),
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let record = confirmed(record);
        assert_eq!(record.user_id, user_id);
        assert_eq!(record.slug, "private-note");

        // Guards the premise: if targeting ever started defaulting to public,
        // the assertion above would keep passing while proving nothing.
        assert!(
            storage
                .get_post_by_id(
                    record.post_id,
                    &common::visibility::ViewerIdentity::Anonymous
                )
                .await
                .unwrap()
                .is_none()
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_creation_uses_explicit_title(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        // The body has no heading, so any title must come from the explicit arg,
        // which also seeds the slug.
        let title = parse_post_title("Explicit Title");
        let record = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("Body without a heading."),
                title: Some(&title),
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let record = confirmed(record);
        assert_eq!(record.title.as_deref(), Some("Explicit Title"));
        assert_eq!(record.slug, "explicit-title");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_creation_slug_override(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        // The override arrives already validated as a `Slug` (the wire/CLI boundary
        // parses it); an invalid override cannot reach this layer — that rejection
        // lives at the boundary (web `field_error` + the serde bridge).
        let slug: Slug = parse_slug("my-custom-slug");
        let record = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                user_id,
                body: parse_post_body("Hello, world!"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: Some(&slug),
                published_at: None,
                timezone: common::time::PublicationTimezone::utc(),
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let record = confirmed(record);
        assert_eq!(record.slug, "my-custom-slug");
    }

    // guard:no-backend — injects a MockPostStorage whose create_post returns an
    // Internal error; no live database backend
    #[cfg(feature = "test-utils")]
    #[tokio::test]
    async fn test_perform_post_creation_storage_internal_error() {
        // A storage-layer `Internal` error from `create_post` (as opposed to the
        // retryable `SlugConflict`) short-circuits the slug-retry loop into
        // `PerformCreationError::Storage`.
        let mut storage = MockPostStorage::new();
        storage
            .expect_create_post_with_proven_local_media()
            .returning(|_, _, _, _| Err(CreatePostError::Internal(SqlxError::RowNotFound)));
        let write_scope = mock_write_scope();
        let feed_events = MockFeedEventStorage::new();
        let storage: Arc<dyn PostStorage> = Arc::new(storage);
        let feed_events: Arc<dyn FeedEventStorage> = Arc::new(feed_events);
        let temp = tempfile::tempdir().unwrap();
        let content_locks = MediaContentLocks::new(Arc::new(temp.path().to_path_buf()));
        let ownership = fixture_post_media_ownership();
        let err = perform_post_creation_with_media_ownership(
            &write_scope,
            &content_locks,
            Arc::clone(&storage),
            feed_events,
            &ownership,
            UtcInstant::now(),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id: UserId::from(1_i64),
                body: parse_post_body("Hello, world!"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 1,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap_err();

        assert!(matches!(err, PerformCreationError::Storage(_)));
    }
    #[cfg(feature = "test-utils")]
    #[apply(backends)]
    #[tokio::test]
    async fn feed_enqueue_failure_rolls_back_the_created_post(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let mut feed_events = crate::MockFeedEventStorage::new();
        feed_events
            .expect_enqueue_many()
            .returning(|_, _| Err(crate::FeedEventError::Db(sqlx::Error::RowNotFound)));
        let feed_events: Arc<dyn FeedEventStorage> = Arc::new(feed_events);
        let now = UtcInstant::now();

        let ownership = PostMediaOwnership::new(
            Arc::new(LocalOnlyResolver),
            env.base.instance_id().clone(),
            Arc::clone(&env.site_config()),
        );
        let error = perform_post_creation_with_media_ownership(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&env.posts()),
            feed_events,
            &ownership,
            now,
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id: seeded_user.user_id,
                body: parse_post_body("Post must not survive a failed feed enqueue."),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: Some(now),
                max_attempts: 1,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .expect_err("feed enqueue fails after the post insert");
        assert!(matches!(error, PerformCreationError::Storage(_)));
        assert!(
            env.posts()
                .list_collection_by_user(seeded_user.user_id, None, parse_row_limit("10"))
                .await
                .expect("post collection loads")
                .is_empty(),
            "the enclosing write scope must roll back the earlier post insert"
        );
    }

    #[cfg(feature = "test-utils")]
    #[apply(backends)]
    #[tokio::test]
    async fn lifecycle_services_enqueue_only_changed_public_transitions(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let post = SeedPost::new(user.user_id)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                std::sync::Arc::clone(&env.feed_events()),
                env.write_scope().clone(),
            )
            .await;
        let mut feed_events = MockFeedEventStorage::new();
        feed_events
            .expect_enqueue_many()
            .times(3)
            .returning(|_, _| Ok(()));
        let feed_events: Arc<dyn FeedEventStorage> = Arc::new(feed_events);
        let storage: Arc<dyn PostStorage> = Arc::clone(&env.posts()) as Arc<dyn PostStorage>;
        let now = UtcInstant::now();

        confirmed(
            unpublish_post(
                &env.write_scope(),
                Arc::clone(&storage),
                Arc::clone(&feed_events),
                post.post_id,
                user.user_id,
                now,
            )
            .await
            .expect("public unpublish succeeds"),
        );
        confirmed(
            unpublish_post(
                &env.write_scope(),
                Arc::clone(&storage),
                Arc::clone(&feed_events),
                post.post_id,
                user.user_id,
                now,
            )
            .await
            .expect("repeated unpublish is a no-op"),
        );
        confirmed(
            publish_post(
                &env.write_scope(),
                Arc::clone(&storage),
                Arc::clone(&feed_events),
                post.post_id,
                user.user_id,
                now,
            )
            .await
            .expect("public publish succeeds"),
        );
        confirmed(
            publish_post(
                &env.write_scope(),
                Arc::clone(&storage),
                Arc::clone(&feed_events),
                post.post_id,
                user.user_id,
                now,
            )
            .await
            .expect("repeated publish is a no-op"),
        );
        confirmed(
            soft_delete_post(
                &env.write_scope(),
                storage,
                feed_events,
                post.post_id,
                user.user_id,
                now,
            )
            .await
            .expect("public delete succeeds"),
        );
    }

    #[cfg(feature = "test-utils")]
    #[apply(backends)]
    #[tokio::test]
    async fn lifecycle_services_skip_nonpublic_transitions(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let post = SeedPost::new(user.user_id)
            .audiences(vec![AudienceTarget::Subscribers])
            .seed(
                std::sync::Arc::clone(&env.posts()),
                std::sync::Arc::clone(&env.feed_events()),
                env.write_scope().clone(),
            )
            .await;
        let mut feed_events = MockFeedEventStorage::new();
        feed_events.expect_enqueue_many().times(0);
        let feed_events: Arc<dyn FeedEventStorage> = Arc::new(feed_events);
        let storage: Arc<dyn PostStorage> = Arc::clone(&env.posts()) as Arc<dyn PostStorage>;
        let now = UtcInstant::now();

        confirmed(
            unpublish_post(
                &env.write_scope(),
                Arc::clone(&storage),
                Arc::clone(&feed_events),
                post.post_id,
                user.user_id,
                now,
            )
            .await
            .expect("non-public unpublish succeeds"),
        );
        confirmed(
            publish_post(
                &env.write_scope(),
                Arc::clone(&storage),
                Arc::clone(&feed_events),
                post.post_id,
                user.user_id,
                now,
            )
            .await
            .expect("non-public publish succeeds"),
        );
        confirmed(
            soft_delete_post(
                &env.write_scope(),
                storage,
                feed_events,
                post.post_id,
                user.user_id,
                now,
            )
            .await
            .expect("non-public delete succeeds"),
        );
    }

    #[cfg(feature = "test-utils")]
    #[apply(backends)]
    #[tokio::test]
    async fn lifecycle_enqueue_failure_rolls_back_the_post_transition(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let post = SeedPost::new(user.user_id)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                std::sync::Arc::clone(&env.feed_events()),
                env.write_scope().clone(),
            )
            .await;
        let mut feed_events = MockFeedEventStorage::new();
        feed_events
            .expect_enqueue_many()
            .times(1)
            .returning(|_, _| Err(crate::FeedEventError::Db(sqlx::Error::RowNotFound)));
        let error = unpublish_post(
            &env.write_scope(),
            Arc::clone(&env.posts()) as Arc<dyn PostStorage>,
            Arc::new(feed_events),
            post.post_id,
            user.user_id,
            UtcInstant::now(),
        )
        .await
        .expect_err("feed enqueue fails after lifecycle mutation");
        assert!(matches!(error, PerformUpdateError::Storage(_)));
        let retained = env
            .posts()
            .get_post_by_id(
                post.post_id,
                &common::visibility::ViewerIdentity::local(user.user_id),
            )
            .await
            .expect("post loads")
            .expect("post remains after rollback");
        assert!(
            retained.published_at.is_some(),
            "failed enqueue rolls back the unpublish"
        );
    }

    #[cfg(feature = "test-utils")]
    #[apply(backends)]
    #[tokio::test]
    async fn bulk_feed_enqueue_failure_rolls_back_every_post(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(Arc::clone(&env.users()), env.write_scope().clone())
            .await;
        let first = SeedPost::new(user.user_id)
            .seed(
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                env.write_scope().clone(),
            )
            .await;
        let second = SeedPost::new(user.user_id)
            .seed(
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                env.write_scope().clone(),
            )
            .await;
        let snapshot = env
            .posts()
            .resolve_post_selection(
                user.user_id,
                &crate::PostSelectionIntent::Explicit(vec![first.post_id, second.post_id]),
            )
            .await
            .unwrap();
        let mut feed_events = MockFeedEventStorage::new();
        feed_events
            .expect_enqueue_many()
            .times(1)
            .returning(|_, _| Err(crate::FeedEventError::Db(sqlx::Error::RowNotFound)));

        let error = perform_bulk_post_mutation(
            &env.write_scope(),
            Arc::clone(&env.posts()) as Arc<dyn PostStorage>,
            Arc::new(feed_events),
            user.user_id,
            snapshot,
            BulkPostOperation::Delete,
            UtcInstant::now(),
        )
        .await
        .expect_err("feed enqueue failure aborts the bulk delete");
        assert!(matches!(error, BulkPostMutationError::Db(_)));

        let retained = env
            .posts()
            .resolve_post_selection(
                user.user_id,
                &crate::PostSelectionIntent::Explicit(vec![first.post_id, second.post_id]),
            )
            .await
            .expect("both Posts remain active");
        assert_eq!(retained.selected_count(), 2);
    }

    #[cfg(feature = "test-utils")]
    #[apply(backends)]
    #[tokio::test]
    async fn update_enqueues_only_changes_touching_the_current_public_projection(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let now: UtcInstant = "2042-07-01T12:00:00Z".parse().unwrap();
        let future = UtcInstant::try_from(
            now.value()
                .checked_add(1.hour())
                .expect("test instant remains representable"),
        )
        .expect("test instant is within application bounds");
        let later_future = UtcInstant::try_from(
            now.value()
                .checked_add(2.hours())
                .expect("test instant remains representable"),
        )
        .expect("test instant is within application bounds");
        let post = crate::test_support::SeedRawPost::new(user.user_id)
            .published_at(
                UtcInstant::try_from(
                    now.value()
                        .checked_sub(1.hour())
                        .expect("test instant remains representable"),
                )
                .expect("test instant is within application bounds"),
            )
            .audiences(vec![AudienceTarget::Public])
            .tags(["rust"])
            .seed(env.posts().clone(), env.write_scope().clone())
            .await;
        let mut feed_events = MockFeedEventStorage::new();
        feed_events
            .expect_enqueue_many()
            .times(3)
            .withf(|_, paths| paths.len() == 12)
            .returning(|_, _| Ok(()));
        let feed_events: Arc<dyn FeedEventStorage> = Arc::new(feed_events);
        let update = |body: &str, publish, audiences| PostUpdate {
            timezone: None,
            post_id: post.post_id,
            editor_user_id: user.user_id,
            body: parse_post_body(body),
            title: None,
            format: PostFormat::Markdown,
            slug_override: None,
            publish,
            summary: None,
            audiences: Some(audiences),
            tags: Some(vec![parse_tag_label("rust")]),
            request_clock: now,
            expectations: PostBookkeepingExpectation::default(),
        };

        for input in [
            update("Private.", PublishUpdate::Publish { at: None }, vec![]),
            update(
                "Public again.",
                PublishUpdate::Publish { at: None },
                vec![AudienceTarget::Public],
            ),
            update(
                "Scheduled.",
                PublishUpdate::Publish { at: Some(future) },
                vec![AudienceTarget::Public],
            ),
            update(
                "Still scheduled.",
                PublishUpdate::Publish {
                    at: Some(later_future),
                },
                vec![AudienceTarget::Public],
            ),
            update(
                "Still scheduled.",
                PublishUpdate::Publish {
                    at: Some(later_future),
                },
                vec![AudienceTarget::Public],
            ),
        ] {
            confirmed(
                perform_post_update(
                    &env.write_scope(),
                    &env.media_content_locks(),
                    Arc::clone(&env.posts()),
                    Arc::clone(&feed_events),
                    input,
                )
                .await
                .expect("projection transition update succeeds"),
            );
        }
    }

    /// Publishing is where the current state alone decides: the prior draft
    /// earned no feed work, so an omitted audience must resolve correctly.
    #[cfg(feature = "test-utils")]
    #[apply(backends)]
    #[tokio::test]
    async fn publishing_without_an_audience_enqueues_feeds_only_for_a_public_post(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let ownership = PostMediaOwnership::new(
            Arc::new(LocalOnlyResolver),
            env.base.instance_id().clone(),
            Arc::clone(&env.site_config()),
        );
        for (audiences, enqueues_per_update) in [
            (vec![AudienceTarget::Public], 1),
            (vec![AudienceTarget::Subscribers], 0),
        ] {
            let post = crate::test_support::SeedRawPost::new(user.user_id)
                .draft()
                .audiences(audiences.clone())
                .seed(env.posts().clone(), env.write_scope().clone())
                .await;
            let mut feed_events = MockFeedEventStorage::new();
            // Publishing, then editing the published Post.
            feed_events
                .expect_enqueue_many()
                .times(2 * enqueues_per_update)
                .withf(|_, paths| !paths.is_empty())
                .returning(|_, _| Ok(()));
            let feed_events: Arc<dyn FeedEventStorage> = Arc::new(feed_events);
            for body in ["Published.", "Edited."] {
                confirmed(
                    perform_post_update_with_media_ownership(
                        &env.write_scope(),
                        &env.media_content_locks(),
                        Arc::clone(&env.posts()),
                        Arc::clone(&feed_events),
                        &ownership,
                        PostUpdate {
                            timezone: None,
                            post_id: post.post_id,
                            editor_user_id: user.user_id,
                            body: parse_post_body(body),
                            title: None,
                            format: PostFormat::Markdown,
                            slug_override: Some(&post.slug),
                            publish: PublishUpdate::Publish { at: None },
                            summary: None,
                            audiences: None,
                            tags: None,
                            request_clock: UtcInstant::now(),
                            expectations: PostBookkeepingExpectation::default(),
                        },
                    )
                    .await
                    .expect("update without an audience succeeds"),
                );
            }
            assert_eq!(
                env.posts().get_post_audiences(post.post_id).await.unwrap(),
                audiences
            );
        }
    }

    #[cfg(feature = "test-utils")]
    #[apply(backends)]
    #[tokio::test]
    async fn update_preserves_tags_without_a_transport_preread(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let post = crate::test_support::SeedRawPost::new(user.user_id)
            .tags(["rust"])
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await;

        confirmed(
            perform_post_update(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                PostUpdate {
                    timezone: None,
                    post_id: post.post_id,
                    editor_user_id: user.user_id,
                    body: parse_post_body("Changed body."),
                    title: None,
                    format: PostFormat::Markdown,
                    slug_override: None,
                    publish: PublishUpdate::Publish { at: None },
                    summary: None,
                    audiences: Some(vec![AudienceTarget::Public]),
                    tags: None,
                    request_clock: UtcInstant::now(),
                    expectations: PostBookkeepingExpectation::default(),
                },
            )
            .await
            .expect("update without replacement tags succeeds"),
        );

        let record = env
            .posts()
            .get_post_by_id(
                post.post_id,
                &common::visibility::ViewerIdentity::local(user.user_id),
            )
            .await
            .expect("post loads")
            .expect("post remains");
        assert_eq!(
            record
                .tags
                .into_iter()
                .map(|tag| tag.tag_slug)
                .collect::<Vec<_>>(),
            vec![parse_tag("rust")]
        );
    }

    #[cfg(feature = "test-utils")]
    #[apply(backends)]
    #[tokio::test]
    async fn feed_enqueue_failure_rolls_back_update_after_enqueuing_old_and_new_tag_feeds(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let expected_tag_slugs = [parse_tag("old"), parse_tag("shared"), parse_tag("new")];
        let expected_feed_paths =
            feed::affected_feed_urls(&seeded_user.username, expected_tag_slugs.iter());
        let mut feed_events = crate::MockFeedEventStorage::new();
        feed_events
            .expect_enqueue_many()
            .withf(move |_, feed_paths| feed_paths == expected_feed_paths)
            .returning(|_, _| Err(crate::FeedEventError::Db(sqlx::Error::RowNotFound)));
        let feed_events: Arc<dyn FeedEventStorage> = Arc::new(feed_events);
        let post = crate::test_support::SeedRawPost::new(seeded_user.user_id)
            .tags(["old", "shared"])
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await;

        let ownership = PostMediaOwnership::new(
            Arc::new(LocalOnlyResolver),
            env.base.instance_id().clone(),
            Arc::clone(&env.site_config()),
        );
        let error = perform_post_update_with_media_ownership(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&env.posts()),
            feed_events,
            &ownership,
            PostUpdate {
                timezone: None,
                post_id: post.post_id,
                editor_user_id: seeded_user.user_id,
                body: parse_post_body("Changed body."),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                publish: PublishUpdate::Publish { at: None },
                summary: None,
                audiences: Some(vec![AudienceTarget::Public]),
                tags: Some(vec![parse_tag_label("shared"), parse_tag_label("new")]),
                request_clock: UtcInstant::now(),
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .expect_err("feed enqueue fails after the post update");
        assert!(matches!(error, PerformUpdateError::Storage(_)));

        let post = env
            .posts()
            .get_post_by_id(
                post.post_id,
                &common::visibility::ViewerIdentity::local(seeded_user.user_id),
            )
            .await
            .expect("post loads")
            .expect("post remains");
        assert_eq!(post.body, "seed body");
        assert_eq!(
            post.tags
                .into_iter()
                .map(|tag| tag.tag_slug)
                .collect::<Vec<_>>(),
            vec![parse_tag("old"), parse_tag("shared")],
            "the enclosing write scope must roll back the earlier tag replacement"
        );
    }
    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_creation_symbol_only_title_falls_back_to_post(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        let record = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("!!!"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        // Never hard-fails: a title with no usable characters lands on the
        // synthetic `post` fallback rather than NoSlugFromPost.
        let record = confirmed(record);
        assert_eq!(record.slug, "post");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_creation_unicode_title_preserves_slug(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        let record = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("# 日本語\n\nbody"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let record = confirmed(record);
        assert_eq!(record.slug, "日本語");
    }

    #[test]
    fn candidate_slug_keeps_suffix_within_cap() {
        use common::slug::{MAX_SLUG_CHARS, Slug};
        // A seed already at the cap: the naive "{seed}-1" would be 82 chars and
        // be rejected by from_str; candidate_slug truncates the base to fit. The
        // seed is a valid Slug, so it is by construction ≤ MAX_SLUG_CHARS.
        let seed: Slug = parse_slug(&"a".repeat(MAX_SLUG_CHARS));
        // `unwrap` is itself the validity check: candidate_slug parses internally,
        // so a candidate exceeding the cap would fail here.
        let c = candidate_slug(&seed, 1).unwrap();
        assert!(c.chars().count() <= MAX_SLUG_CHARS);
        assert!(c.ends_with("-1"));

        // Truncation that would land on a '-' trims it so no "--" boundary forms:
        // an at-cap seed whose 78th char (the base cutoff for a "-1" suffix) is '-'.
        let seed2: Slug = parse_slug(&format!("{}-{}", "a".repeat(77), "b".repeat(2)));
        let c2 = candidate_slug(&seed2, 1).unwrap();
        assert!(c2.chars().count() <= MAX_SLUG_CHARS);
        assert!(!c2.contains("--"));

        // attempt 0 returns the seed unchanged.
        let hello: Slug = parse_slug("hello");
        assert_eq!(candidate_slug(&hello, 0).unwrap().as_ref(), "hello");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_creation_slug_conflict_retries(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());

        let r1 = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("Hello, world!"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let r2 = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("Hello, world!"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let r3 = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("Hello, world!"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        assert_eq!(confirmed(r1).slug, "hello-world");
        assert_eq!(confirmed(r2).slug, "hello-world-1");
        assert_eq!(confirmed(r3).slug, "hello-world-2");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn concurrent_creates_suffix_new_posts_without_moving_the_base_owner(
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
        let storage = env.posts();
        let create_input = move || PostCreation {
            timezone: common::time::PublicationTimezone::utc(),
            user_id,
            body: parse_post_body("Concurrent slug"),
            title: None,
            format: PostFormat::Markdown,
            slug_override: None,
            published_at: None,
            max_attempts: 100,
            summary: None,
            audiences: vec![AudienceTarget::Public],
            tags: Vec::new(),
            idempotency_key: None,
            expectations: PostBookkeepingExpectation::default(),
        };
        let base = confirmed(
            perform_post_creation(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                env.feed_events(),
                create_input(),
            )
            .await
            .unwrap(),
        );
        let base_id = base.post_id;

        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let first = tokio::spawn({
            let write_scope = env.write_scope();
            let content_locks = env.media_content_locks();
            let storage = Arc::clone(&storage);
            let feed_events = env.feed_events();
            let barrier = Arc::clone(&barrier);
            async move {
                barrier.wait().await;
                perform_post_creation(
                    &write_scope,
                    &content_locks,
                    storage,
                    feed_events,
                    create_input(),
                )
                .await
            }
        });
        let second = tokio::spawn({
            let write_scope = env.write_scope();
            let content_locks = env.media_content_locks();
            let storage = Arc::clone(&storage);
            let feed_events = env.feed_events();
            let barrier = Arc::clone(&barrier);
            async move {
                barrier.wait().await;
                perform_post_creation(
                    &write_scope,
                    &content_locks,
                    storage,
                    feed_events,
                    create_input(),
                )
                .await
            }
        });
        barrier.wait().await;
        let mut newcomers = [
            confirmed(first.await.unwrap().unwrap()),
            confirmed(second.await.unwrap().unwrap()),
        ];
        newcomers.sort_by(|left, right| left.slug.cmp(&right.slug));
        assert_eq!(newcomers[0].slug, "concurrent-slug-1");
        assert_eq!(newcomers[1].slug, "concurrent-slug-2");
        let retained = storage
            .get_post_by_id(
                base_id,
                &common::visibility::ViewerIdentity::Local { user_id },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.slug, "concurrent-slug");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn bookkeeping_creation_expectations_follow_the_slug_retry_matrix(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let storage = Arc::clone(&env.posts());
        let expected = parse_slug("expected");
        let expected_second = parse_slug("expected-1");

        let create = |user_id, expectations| PostCreation {
            timezone: common::time::PublicationTimezone::utc(),
            user_id,
            body: parse_post_body("Expected"),
            title: None,
            format: PostFormat::Markdown,
            slug_override: None,
            published_at: None,
            max_attempts: 10,
            summary: None,
            audiences: vec![AudienceTarget::Public],
            tags: Vec::new(),
            idempotency_key: None,
            expectations,
        };

        let first_free_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let first_free = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            create(
                first_free_user,
                PostBookkeepingExpectation {
                    slug: Some(expected.clone()),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();
        let first_free = confirmed(first_free);
        assert_eq!(first_free.slug, expected);

        let earlier_free_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        assert!(matches!(
            perform_post_creation(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                create(
                    earlier_free_user,
                    PostBookkeepingExpectation {
                        slug: Some(expected_second.clone()),
                        ..Default::default()
                    },
                ),
            )
            .await,
            Err(PerformCreationError::BookkeepingMismatch)
        ));
        assert!(
            storage
                .list_collection_by_user(earlier_free_user, None, parse_row_limit("10"))
                .await
                .unwrap()
                .is_empty()
        );

        let conflict_before_expected_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            create(
                conflict_before_expected_user,
                PostBookkeepingExpectation::default(),
            ),
        )
        .await
        .unwrap();
        let collision_winner = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            create(
                conflict_before_expected_user,
                PostBookkeepingExpectation {
                    slug: Some(expected_second.clone()),
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();
        let collision_winner = confirmed(collision_winner);
        assert_eq!(collision_winner.slug, expected_second);

        let occupied_expected_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            create(
                occupied_expected_user,
                PostBookkeepingExpectation::default(),
            ),
        )
        .await
        .unwrap();
        let ownership = PostMediaOwnership::new(
            Arc::new(LocalOnlyResolver),
            env.base.instance_id().clone(),
            Arc::clone(&env.site_config()),
        );

        assert!(matches!(
            perform_post_creation_with_media_ownership(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                &ownership,
                UtcInstant::now(),
                create(
                    occupied_expected_user,
                    PostBookkeepingExpectation {
                        slug: Some(expected),
                        ..Default::default()
                    },
                ),
            )
            .await,
            Err(PerformCreationError::BookkeepingMismatch)
        ));
        assert_eq!(
            storage
                .list_collection_by_user(occupied_expected_user, None, parse_row_limit("10"))
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn bookkeeping_creation_format_and_publication_mismatches_roll_back(
        #[case] backend: Backend,
    ) {
        use common::time::UtcInstant;

        let env = backend.setup().await;
        let storage = Arc::clone(&env.posts());

        let create = |user_id, expectations| PostCreation {
            timezone: common::time::PublicationTimezone::utc(),
            user_id,
            body: parse_post_body("Mismatch"),
            title: None,
            format: PostFormat::Markdown,
            slug_override: None,
            published_at: None,
            max_attempts: 10,
            summary: None,
            audiences: vec![AudienceTarget::Public],
            tags: Vec::new(),
            idempotency_key: None,
            expectations,
        };

        let format_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        assert!(matches!(
            perform_post_creation(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                create(
                    format_user,
                    PostBookkeepingExpectation {
                        format: Some(PostFormat::Org),
                        ..Default::default()
                    },
                ),
            )
            .await,
            Err(PerformCreationError::BookkeepingMismatch)
        ));
        assert!(
            storage
                .list_collection_by_user(format_user, None, parse_row_limit("10"))
                .await
                .unwrap()
                .is_empty()
        );

        let publication_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        assert!(matches!(
            perform_post_creation(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                create(
                    publication_user,
                    PostBookkeepingExpectation {
                        published_at: Some(Some(UtcInstant::now())),
                        ..Default::default()
                    },
                ),
            )
            .await,
            Err(PerformCreationError::BookkeepingMismatch)
        ));
        assert!(
            storage
                .list_collection_by_user(publication_user, None, parse_row_limit("10"))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn bookkeeping_update_uses_final_draft_or_published_slug(#[case] backend: Backend) {
        let env = backend.setup().await;
        let storage = Arc::clone(&env.posts());
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let draft = crate::test_support::SeedRawPost::new(user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await;
        let published = crate::test_support::SeedRawPost::new(user_id)
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await;
        let changed_slug = parse_slug("changed-slug");
        let update = |post_id, expected_slug| PostUpdate {
            timezone: None,
            post_id,
            editor_user_id: user_id,
            body: parse_post_body("updated body"),
            title: None,
            format: PostFormat::Markdown,
            slug_override: Some(&changed_slug),
            publish: PublishUpdate::Publish { at: None },
            summary: None,
            audiences: Some(vec![AudienceTarget::Public]),
            tags: Some(Vec::new()),
            request_clock: UtcInstant::now(),
            expectations: PostBookkeepingExpectation {
                slug: Some(expected_slug),
                ..Default::default()
            },
        };

        let updated_draft = perform_post_update(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            update(draft.post_id, changed_slug.clone()),
        )
        .await
        .unwrap();
        assert_eq!(confirmed(updated_draft).slug, changed_slug);

        let updated_published = perform_post_update(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            update(published.post_id, published.slug.clone()),
        )
        .await
        .unwrap();
        assert_eq!(confirmed(updated_published).slug, published.slug);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn bookkeeping_update_publishes_now_at_the_supplied_request_clock(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let storage = Arc::clone(&env.posts());
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let draft = crate::test_support::SeedRawPost::new(user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await;
        let clock: UtcInstant = "2042-07-01T12:00:00Z".parse().unwrap();
        let record = perform_post_update(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostUpdate {
                timezone: None,
                post_id: draft.post_id,
                editor_user_id: user_id,
                body: parse_post_body("updated body"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                publish: PublishUpdate::Publish { at: None },
                summary: None,
                audiences: Some(vec![AudienceTarget::Public]),
                tags: Some(Vec::new()),
                request_clock: clock,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(confirmed(record).published_at, Some(clock));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn bookkeeping_update_id_and_etag_mismatches_leave_the_post_unchanged(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let storage = Arc::clone(&env.posts());
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let post = crate::test_support::SeedRawPost::new(user_id)
            .draft()
            .seed(
                std::sync::Arc::clone(&env.posts()),
                env.write_scope().clone(),
            )
            .await;
        let viewer = common::visibility::ViewerIdentity::local(user_id);
        let original = storage
            .get_post_by_id(post.post_id, &viewer)
            .await
            .unwrap()
            .unwrap();
        let revision_count = env
            .base
            .pool()
            .scalar_i64("SELECT COUNT(*) FROM post_revisions")
            .await
            .unwrap();
        let update = |expectations| PostUpdate {
            timezone: None,
            post_id: post.post_id,
            editor_user_id: user_id,
            body: parse_post_body("changed body"),
            title: None,
            format: PostFormat::Markdown,
            slug_override: None,
            publish: PublishUpdate::Unpublish,
            summary: None,
            audiences: Some(vec![AudienceTarget::Public]),
            tags: Some(Vec::new()),
            request_clock: UtcInstant::now(),
            expectations,
        };

        assert!(matches!(
            perform_post_update(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                update(PostBookkeepingExpectation {
                    post_id: Some(PostId::from(999_999)),
                    ..Default::default()
                }),
            )
            .await,
            Err(PerformUpdateError::BookkeepingMismatch)
        ));
        assert!(matches!(
            perform_post_update(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                update(PostBookkeepingExpectation {
                    format: Some(PostFormat::Html),
                    ..Default::default()
                }),
            )
            .await,
            Err(PerformUpdateError::BookkeepingMismatch)
        ));
        assert!(matches!(
            perform_post_update(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                update(PostBookkeepingExpectation {
                    published_at: Some(Some("2026-08-26T12:00:00Z".parse().unwrap())),
                    ..Default::default()
                }),
            )
            .await,
            Err(PerformUpdateError::BookkeepingMismatch)
        ));
        assert!(matches!(
            perform_post_update(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                update(PostBookkeepingExpectation {
                    content_etag: Some(host::etag::sha256_of(b"stale")),
                    ..Default::default()
                }),
            )
            .await,
            Err(PerformUpdateError::StaleContent)
        ));
        let unchanged = storage
            .get_post_by_id(post.post_id, &viewer)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.body, original.body);
        assert_eq!(
            env.base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM post_revisions")
                .await
                .unwrap(),
            revision_count
        );
    }
    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_creation_slug_exhaustion(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());

        let r1 = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("Hello, world!"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 2,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let r2 = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("Hello, world!"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        assert_eq!(confirmed(r1).slug, "hello-world");
        assert_eq!(confirmed(r2).slug, "hello-world-1");

        let err = perform_post_creation_at(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            UtcInstant::now(),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("Hello, world!"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 2,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap_err();

        assert!(matches!(err, PerformCreationError::Exhausted(2)));
        let ownership = PostMediaOwnership::new(
            Arc::new(LocalOnlyResolver),
            env.base.instance_id().clone(),
            Arc::clone(&env.site_config()),
        );
        let err = perform_post_creation_with_media_ownership(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            &ownership,
            UtcInstant::now(),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("Hello, world!"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 2,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, PerformCreationError::Exhausted(2)));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_creation_canonicalizes_org_body(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        // Title is derived from the original body's #+TITLE:, then the stored body is
        // canonicalized: the #+TITLE: line is stripped while #+FOO: and content stay.
        let record = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("#+TITLE: Hi\n#+FOO: x\n\nHello"),
                title: None,
                format: PostFormat::Org,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let record = confirmed(record);
        assert_eq!(record.title.as_deref(), Some("Hi"));
        assert!(
            !record.body.contains("#+TITLE:"),
            "stored body still has the title header: {:?}",
            record.body
        );
        assert!(record.body.contains("#+FOO: x"), "body: {:?}", record.body);
        assert!(record.body.contains("Hello"), "body: {:?}", record.body);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn org_create_and_update_persist_post_scoped_footnotes(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(Arc::clone(&env.users()), env.write_scope().clone())
            .await
            .user_id;
        let mut created = Vec::new();
        for _ in 0..2 {
            let record = perform_post_creation(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                PostCreation {
                    timezone: common::time::PublicationTimezone::utc(),
                    user_id,
                    body: parse_post_body("First[fn:n]\n\n[fn:n] original note"),
                    title: None,
                    format: PostFormat::Org,
                    slug_override: None,
                    published_at: None,
                    max_attempts: 100,
                    summary: None,
                    audiences: vec![AudienceTarget::Public],
                    tags: Vec::new(),
                    idempotency_key: None,
                    expectations: PostBookkeepingExpectation::default(),
                },
            )
            .await
            .unwrap();
            let record = confirmed(record);
            let id = record.post_id;
            assert!(
                record
                    .rendered_html
                    .contains(&format!("id=\"post-{id}-fn-1\""))
            );
            created.push(record);
        }
        assert_ne!(created[0].rendered_html, created[1].rendered_html);
        let first_id = created[0].post_id;
        let updated = perform_post_update(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&env.posts()),
            Arc::clone(&env.feed_events()),
            PostUpdate {
                timezone: None,
                post_id: first_id,
                editor_user_id: user_id,
                body: parse_post_body("Changed[fn:n]\n\n[fn:n] revised note"),
                title: None,
                format: PostFormat::Org,
                slug_override: None,
                publish: PublishUpdate::Publish { at: None },
                summary: None,
                audiences: Some(vec![AudienceTarget::Public]),
                tags: Some(Vec::new()),
                request_clock: UtcInstant::now(),
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();
        let updated = confirmed(updated);
        assert!(
            updated
                .rendered_html
                .contains(&format!("id=\"post-{first_id}-fn-1\""))
        );
        assert!(updated.rendered_html.contains("revised note"));
        assert!(!updated.rendered_html.contains("original note"));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn post_id_reservation_batch_rejects_unbounded_requests(#[case] backend: Backend) {
        let env = backend.setup().pristine().await;
        let error = reserve_post_ids(&env.write_scope(), env.posts(), 257)
            .await
            .expect_err("batch must be bounded before rendering");
        assert!(matches!(
            error,
            ReservePostIdError::Scope(WriteScopeError::Operation(_))
        ));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn indeterminate_reservation_does_not_start_org_content_write(#[case] backend: Backend) {
        let env = backend.setup().pristine().await;
        let scope = env
            .write_scope()
            .with_commit_acknowledgement_loss_after_commit_for_test();
        let error = reserve_post_id(&scope, env.posts())
            .await
            .expect_err("unacknowledged reservation cannot be used for rendering");
        assert!(matches!(error, ReservePostIdError::CommitIndeterminate));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn reserved_org_identity_cannot_be_claimed_by_an_interleaved_markdown_create(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(Arc::clone(&env.users()), env.write_scope().clone())
            .await
            .user_id;
        let reserved = reserve_post_id(&env.write_scope(), env.posts())
            .await
            .unwrap();
        let markdown = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&env.posts()),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("interleaved Markdown"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();
        assert!(i64::from(confirmed(markdown).post_id) > i64::from(reserved));
    }

    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_update_canonicalizes_org_body(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        // Canonicalization runs on the update path too: a re-saved Org body has its
        // #+TITLE: stripped while an unrecognized #+FOO: and the content survive.
        let created = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("#+TITLE: First\n\noriginal"),
                title: None,
                format: PostFormat::Org,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();
        let created = confirmed(created);

        let record = perform_post_update(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostUpdate {
                timezone: None,
                post_id: created.post_id,
                editor_user_id: user_id,
                body: parse_post_body("#+TITLE: Second\n#+FOO: keep\n\nupdated"),
                title: None,
                format: PostFormat::Org,
                slug_override: None,
                publish: PublishUpdate::Publish { at: None },
                summary: None,
                audiences: Some(vec![AudienceTarget::Public]),
                tags: Some(Vec::new()),
                request_clock: UtcInstant::now(),
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let record = confirmed(record);
        assert_eq!(record.title.as_deref(), Some("Second"));
        assert!(
            !record.body.contains("#+TITLE:"),
            "stored body still has the title header: {:?}",
            record.body
        );
        assert!(
            record.body.contains("#+FOO: keep"),
            "body: {:?}",
            record.body
        );
        assert!(record.body.contains("updated"), "body: {:?}", record.body);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn perform_post_creation_rejects_title_only_org_body(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());

        // ADR-0024 canonicalization treats a leading `* heading` as the title *source*
        // and strips it, so this body leaves nothing to store (#811 decision 2).
        let creation = |body: &str, format: PostFormat| PostCreation {
            timezone: common::time::PublicationTimezone::utc(),
            user_id,
            body: parse_post_body(body),
            title: None,
            format,
            slug_override: None,
            published_at: None,
            max_attempts: 100,
            summary: None,
            audiences: vec![AudienceTarget::Public],
            tags: Vec::new(),
            idempotency_key: None,
            expectations: PostBookkeepingExpectation::default(),
        };

        let err = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            creation("* My Title\n", PostFormat::Org),
        )
        .await
        .expect_err("a title-only Org post has nothing left to store");
        assert!(matches!(err, PerformCreationError::EmptyPost), "{err:?}");

        // The discriminator: the same bytes are ordinary content in Markdown, so the
        // rejection is Org's title-stripping and not the `PostBody` parse.
        perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            creation("* My Title\n", PostFormat::Markdown),
        )
        .await
        .expect("the same bytes are content, not a title source, in Markdown");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn perform_post_update_rejects_title_only_org_body(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());

        // The update path rejects it too — editing a post down to nothing but its title
        // is the same nonsense as creating one that way.
        let created = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("* My Title\n\nreal content"),
                title: None,
                format: PostFormat::Org,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();
        let created = confirmed(created);

        let err = perform_post_update(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostUpdate {
                timezone: None,
                post_id: created.post_id,
                editor_user_id: user_id,
                body: parse_post_body("* My Title\n"),
                title: None,
                format: PostFormat::Org,
                slug_override: None,
                publish: PublishUpdate::Publish { at: None },
                summary: None,
                audiences: Some(vec![AudienceTarget::Public]),
                tags: Some(Vec::new()),
                request_clock: UtcInstant::now(),
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .expect_err("a title-only Org post has nothing left to store");
        assert!(matches!(err, PerformUpdateError::EmptyPost), "{err:?}");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_creation_markdown_body_keeps_its_heading(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        // Every format canonicalizes (#811); what distinguishes them is that only Org
        // treats its title source as a *header* and strips it. A Markdown `# H1` is
        // content and survives. Whitespace is canonicalized for both, hence the newline.
        let record = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("# H1\n\nBody text"),
                title: None,
                format: PostFormat::Markdown,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let record = confirmed(record);
        assert_eq!(record.body, "# H1\n\nBody text\n");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn test_perform_post_creation_org_title_rendered_once(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        // Double-title regression: the title text from the #+TITLE: line must not
        // survive into the stored body (hence rendered_html), so the page chrome's
        // title is the only place it appears. record.title still carries it.
        let record = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                body: parse_post_body("#+TITLE: Distinct Headline\n\nParagraph body"),
                title: None,
                format: PostFormat::Org,
                slug_override: None,
                published_at: None,
                max_attempts: 100,
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .unwrap();

        let record = confirmed(record);
        assert_eq!(record.title.as_deref(), Some("Distinct Headline"));
        assert!(
            !record.body.contains("Distinct Headline"),
            "stored body still carries the title text: {:?}",
            record.body
        );
        assert!(
            !record.rendered_html.contains("Distinct Headline"),
            "rendered html double-renders the title: {:?}",
            record.rendered_html
        );
    }

    // -- idempotency-key tests --
    /// Builds a minimal public Markdown [`PostCreation`] carrying `key`, so the
    /// dedup tests vary only the user, body, and key.
    fn creation_with_key(
        user_id: UserId,
        body: PostBody,
        key: Option<&IdempotencyKey>,
    ) -> PostCreation<'_> {
        PostCreation {
            timezone: common::time::PublicationTimezone::utc(),
            user_id,
            body,
            title: None,
            format: PostFormat::Markdown,
            slug_override: None,
            published_at: Some(UtcInstant::now()),
            max_attempts: 100,
            summary: None,
            audiences: vec![AudienceTarget::Public],
            tags: Vec::new(),
            idempotency_key: key,
            expectations: PostBookkeepingExpectation::default(),
        }
    }

    fn parse_idempotency_key(key: &str) -> IdempotencyKey {
        key.parse().unwrap()
    }
    #[apply(backends)]
    #[tokio::test]
    async fn perform_post_creation_dedups_on_idempotency_key(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        let key = parse_idempotency_key("k");
        seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            user_id,
            "original.jpg",
        )
        .await;
        seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            user_id,
            "attempted.jpg",
        )
        .await;

        let first = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            creation_with_key(
                user_id,
                parse_post_body(&format!("<img src=\"{}\">", media_url_for("original.jpg"))),
                Some(&key),
            ),
        )
        .await
        .unwrap();
        let first = confirmed(first);

        // Storage resolves the live mapping before any duplicate post, audience,
        // media, tag, or feed-event writes occur.
        let mut replay = creation_with_key(
            user_id,
            parse_post_body(&format!("<img src=\"{}\">", media_url_for("attempted.jpg"))),
            Some(&key),
        );
        replay.audiences = vec![AudienceTarget::Subscribers];
        let err = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            replay,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            PerformCreationError::IdempotencyConflict(post_id) if post_id == first.post_id
        ));

        let posts = storage
            .list_collection_by_user(user_id, None, parse_row_limit("50"))
            .await
            .unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].post_id, first.post_id);
        assert_eq!(
            env.current_post_media(first.post_id).await,
            vec![(
                media_ref_for("original.jpg"),
                MediaReferenceKind::Local,
                media_url_for("original.jpg")
                    .parse::<MediaReferenceForm>()
                    .expect("valid media reference form"),
            )]
        );
        assert_eq!(
            storage.get_post_audiences(first.post_id).await.unwrap(),
            vec![AudienceTarget::Public]
        );
        for table in ["posts", "post_audiences", "post_media", "idempotency_keys"] {
            let row_count = match table {
                "posts" => env
                    .base
                    .pool()
                    .scalar_i64("SELECT COUNT(*) FROM posts")
                    .await
                    .unwrap(),
                "post_audiences" => env
                    .base
                    .pool()
                    .scalar_i64("SELECT COUNT(*) FROM post_audiences")
                    .await
                    .unwrap(),
                "post_media" => env
                    .base
                    .pool()
                    .scalar_i64("SELECT COUNT(*) FROM post_media")
                    .await
                    .unwrap(),
                "idempotency_keys" => env
                    .base
                    .pool()
                    .scalar_i64("SELECT COUNT(*) FROM idempotency_keys")
                    .await
                    .unwrap(),
                _ => unreachable!("fixed table set"),
            };
            assert_eq!(row_count, 1, "the conflicting create left a row in {table}");
        }
    }

    // -- sanitization (#445) --

    /// A malicious body driven through the real creation path: the persisted
    /// `rendered_html` must carry no active markup.
    ///
    /// Markdown rather than `Html` on purpose — `pulldown-cmark` passes embedded raw
    /// HTML through untouched, so this is the format where the hole was least
    /// obvious. Re-reads through `list_collection_by_user` as well as checking the
    /// returned record, so this covers what is actually *stored* (and therefore what
    /// every later viewer gets) rather than only what `render()` handed back.
    #[apply(backends)]
    #[tokio::test]
    async fn perform_post_creation_sanitizes_stored_rendered_html(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());

        let record = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            creation_with_key(
                user_id,
                parse_post_body(
                    "Hello\n\n<script>alert(1)</script>\n\n<img src=\"x\" onerror=\"alert(1)\">",
                ),
                None,
            ),
        )
        .await
        .unwrap();

        let record = confirmed(record);
        let html = &record.rendered_html;
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("onerror"), "{html}");
        assert!(html.contains("Hello"), "benign content was lost: {html}");

        let posts = storage
            .list_collection_by_user(user_id, None, parse_row_limit("50"))
            .await
            .unwrap();
        let stored = &posts[0].rendered_html;
        assert!(!stored.contains("<script"), "stored: {stored}");
        assert!(!stored.contains("onerror"), "stored: {stored}");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn post_id_for_idempotency_key_maps(#[case] backend: Backend) {
        let env = backend.setup().await;
        let seeded_user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await;
        let user_id = seeded_user.user_id;

        let storage = Arc::clone(&env.posts());
        let key = parse_idempotency_key("k");
        let missing_key = parse_idempotency_key("unknown");

        let record = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            creation_with_key(user_id, parse_post_body("Body"), Some(&key)),
        )
        .await
        .unwrap();

        let mapped = storage
            .post_id_for_idempotency_key(user_id, &key)
            .await
            .unwrap();
        let record = confirmed(record);
        assert_eq!(mapped, Some(record.post_id));

        let missing = storage
            .post_id_for_idempotency_key(user_id, &missing_key)
            .await
            .unwrap();
        assert_eq!(missing, None);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn create_rendered_post_preserves_indeterminate_commit_without_reporting_success(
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
        let storage = Arc::clone(&env.posts());
        let committed_key = parse_idempotency_key("already-committed-key");
        let created_at: UtcInstant = "2026-08-31T12:00:00Z".parse().expect("fixed instant");
        let cutoff = UtcInstant::try_from(
            created_at
                .value()
                .checked_add(1_i64.hour())
                .expect("test instant remains representable"),
        )
        .expect("test instant is within application bounds");

        confirmed(
            perform_post_creation_at(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                created_at,
                creation_with_key(
                    user_id,
                    parse_post_body("original body"),
                    Some(&committed_key),
                ),
            )
            .await
            .expect("original keyed create"),
        );
        let reused = perform_post_creation_at(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            cutoff,
            creation_with_key(
                user_id,
                parse_post_body("must not replace committed post"),
                Some(&committed_key),
            ),
        )
        .await
        .expect_err("a committed key must remain a conflict");
        assert!(matches!(
            reused,
            PerformCreationError::IdempotencyConflict(_)
        ));

        // Acknowledgement loss needs a fresh key so it reaches the commit path.
        let key = parse_idempotency_key("indeterminate-commit-key");
        let outcome = create_rendered_post(
            &env.write_scope()
                .with_commit_acknowledgement_loss_after_commit_for_test(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            RenderedPostContent {
                timezone: common::time::PublicationTimezone::utc(),
                user_id,
                title: None,
                slug: parse_slug("indeterminate-commit"),
                body: parse_post_body("indeterminate body"),
                format: PostFormat::Markdown,
                published_at: Some(cutoff),
                summary: None,
                audiences: vec![AudienceTarget::Public],
                tags: Vec::new(),
                idempotency_key: Some(key.clone()),
                expectations: PostBookkeepingExpectation::default(),
            },
            cutoff,
        )
        .await
        .expect("a lost commit acknowledgement is a mutation outcome");
        let MutationOutcome::CommitIndeterminate(record) = outcome else {
            panic!("lost commit acknowledgement must not be reported as a confirmed creation");
        };

        assert_eq!(record.user_id, user_id);
        assert_eq!(record.slug, parse_slug("indeterminate-commit"));
        assert_eq!(record.body, parse_post_body("indeterminate body"));
        assert_eq!(record.published_at, Some(cutoff));
        assert_eq!(
            storage
                .post_id_for_idempotency_key(user_id, &key)
                .await
                .expect("replacement idempotency mapping"),
            Some(record.post_id),
            "the indeterminate creation's durable side effects must survive"
        );

        let replay = perform_post_creation_at(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            cutoff,
            creation_with_key(user_id, parse_post_body("retry body"), Some(&key)),
        )
        .await
        .expect_err("the acknowledged-lost key must replay its committed identity");
        assert!(matches!(
            replay,
            PerformCreationError::IdempotencyConflict(post_id) if post_id == record.post_id
        ));

        let stored = storage
            .get_post_by_id(
                record.post_id,
                &common::visibility::ViewerIdentity::local(user_id),
            )
            .await
            .expect("load indeterminate creation")
            .expect("indeterminate commit still created the post");
        assert_eq!(stored.post_id, record.post_id);
        assert_eq!(stored.user_id, record.user_id);
        assert_eq!(stored.author_username, record.author_username);
        assert_eq!(stored.title, record.title);
        assert_eq!(stored.slug, record.slug);
        assert_eq!(stored.body, record.body);
        assert_eq!(stored.format, record.format);
        assert_eq!(stored.rendered_html, record.rendered_html);
        assert_eq!(stored.created_at, record.created_at);
        assert_eq!(stored.updated_at, record.updated_at);
        assert_eq!(stored.published_at, record.published_at);
        assert_eq!(stored.deleted_at, record.deleted_at);
        assert_eq!(stored.summary, record.summary);
        assert!(stored.tags.is_empty());
        assert!(record.tags.is_empty());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn idempotency_mapping_remains_durable_after_the_former_expiry_window(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(Arc::clone(&env.users()), env.write_scope().clone())
            .await
            .user_id;
        let storage = Arc::clone(&env.posts());
        let key = parse_idempotency_key("retained-key");
        let created_at: UtcInstant = "2026-08-31T12:00:00Z".parse().expect("fixed instant");
        let first = confirmed(
            perform_post_creation_at(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&storage),
                Arc::clone(&env.feed_events()),
                created_at,
                creation_with_key(user_id, parse_post_body("first body"), Some(&key)),
            )
            .await
            .expect("first keyed create"),
        );

        let replay = perform_post_creation_at(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            "2030-08-31T12:00:00Z".parse().expect("later instant"),
            creation_with_key(user_id, parse_post_body("replacement body"), Some(&key)),
        )
        .await
        .expect_err("same key must not create a replacement");
        assert!(matches!(
            replay,
            PerformCreationError::IdempotencyConflict(post_id) if post_id == first.post_id
        ));
        assert_eq!(
            storage
                .post_id_for_idempotency_key(user_id, &key)
                .await
                .expect("durable lookup"),
            Some(first.post_id)
        );
        assert_eq!(
            env.base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM posts")
                .await
                .expect("count durable Posts"),
            1
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn concurrent_same_user_key_creates_one_post_and_durable_mapping(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let user_id = SeedUser::new()
            .seed(Arc::clone(&env.users()), env.write_scope().clone())
            .await
            .user_id;
        let storage = Arc::clone(&env.posts());
        let key = parse_idempotency_key("concurrent-key");
        let first_scope = env.write_scope();
        let first_locks = env.media_content_locks();
        let second_scope = env.write_scope();
        let second_locks = env.media_content_locks();
        let first = perform_post_creation(
            &first_scope,
            &first_locks,
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            creation_with_key(user_id, parse_post_body("first"), Some(&key)),
        );
        let second = perform_post_creation(
            &second_scope,
            &second_locks,
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            creation_with_key(user_id, parse_post_body("second"), Some(&key)),
        );
        let outcomes = tokio::join!(first, second);
        let (created, replayed) = match outcomes {
            (Ok(created), Err(PerformCreationError::IdempotencyConflict(post_id)))
            | (Err(PerformCreationError::IdempotencyConflict(post_id)), Ok(created)) => {
                (confirmed(created), post_id)
            }
            other => panic!("expected one create and one replay, got {other:?}"),
        };
        assert_eq!(replayed, created.post_id);
        assert_eq!(
            storage
                .post_id_for_idempotency_key(user_id, &key)
                .await
                .expect("load durable mapping"),
            Some(created.post_id)
        );
        assert_eq!(
            env.base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM posts")
                .await
                .expect("count Posts"),
            1
        );
        assert_eq!(
            env.base
                .pool()
                .scalar_i64("SELECT COUNT(*) FROM idempotency_keys")
                .await
                .expect("count durable mappings"),
            1
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn idempotency_key_is_per_user(#[case] backend: Backend) {
        let env = backend.setup().await;
        let user_a = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let user_b = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let storage = Arc::clone(&env.posts());
        let key = parse_idempotency_key("k");

        // The same key string from two users creates two independent posts.
        let post_a = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            creation_with_key(user_a, parse_post_body("A body"), Some(&key)),
        )
        .await
        .unwrap();
        let post_b = perform_post_creation(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&storage),
            Arc::clone(&env.feed_events()),
            creation_with_key(user_b, parse_post_body("B body"), Some(&key)),
        )
        .await
        .unwrap();
        let post_a = confirmed(post_a);
        let post_b = confirmed(post_b);
        assert_ne!(post_a.post_id, post_b.post_id);

        assert_eq!(
            storage
                .post_id_for_idempotency_key(user_a, &key)
                .await
                .unwrap(),
            Some(post_a.post_id)
        );
        assert_eq!(
            storage
                .post_id_for_idempotency_key(user_b, &key)
                .await
                .unwrap(),
            Some(post_b.post_id)
        );
    }

    #[test]
    fn idempotency_conflict_converts_to_internal_error() {
        use host::error::{ErrorKind, InternalError};

        // Covers the non-AtomPub conversion arm; the AtomPub handler normally
        // intercepts the replay decision first.
        let err: InternalError = PerformCreationError::IdempotencyConflict(PostId::from(42)).into();
        assert_eq!(err.kind(), ErrorKind::Internal);
        assert_eq!(err.public_message(), "server operation failed");
    }

    #[test]
    fn test_perform_creation_error_display_and_debug() {
        let err = PerformCreationError::EmptyPost;
        assert_eq!(
            err.to_string(),
            "post body is only its title, leaving nothing to store"
        );
        let debug = format!("{err:?}");
        assert!(debug.contains("EmptyPost"));

        let err = PerformCreationError::InvalidSlug(InvalidSlug);
        assert_eq!(
            err.to_string(),
            "slug must be non-empty, at most 80 characters, and contain only Unicode letters/digits (with their combining marks) and '-'"
        );

        let err = PerformCreationError::Exhausted(10);
        assert_eq!(
            err.to_string(),
            "unable to allocate a unique slug after 10 attempts"
        );

        let err = PerformCreationError::CreatedNotFound;
        assert_eq!(err.to_string(), "created post not found");
    }

    #[test]
    fn perform_creation_error_storage_preserves_sqlx_source() {
        use std::error::Error;
        // §3.1a: Storage carries the sqlx::Error as a typed source (downcastable
        // for classification), not a flattened string.
        let err = PerformCreationError::Storage(sqlx::Error::RowNotFound);
        let source = err.source().expect("Storage should expose a source");
        assert!(source.downcast_ref::<sqlx::Error>().is_some());
    }

    // -- PerformUpdateError tests --

    #[test]
    fn perform_update_error_empty_post_display() {
        let err = PerformUpdateError::EmptyPost;
        assert_eq!(
            err.to_string(),
            "post body is only its title, leaving nothing to store"
        );
    }

    #[test]
    fn perform_update_error_not_found_display() {
        let err = PerformUpdateError::NotFound;
        assert_eq!(err.to_string(), "post not found");
    }

    #[test]
    fn perform_update_error_unauthorized_display() {
        let err = PerformUpdateError::Unauthorized;
        assert_eq!(err.to_string(), "not authorized");
    }

    #[test]
    fn perform_update_error_from_update_post_not_found() {
        use crate::UpdatePostError;
        let err: PerformUpdateError = UpdatePostError::NotFound.into();
        assert!(matches!(err, PerformUpdateError::NotFound));
    }

    #[test]
    fn perform_update_error_from_update_post_unauthorized() {
        use crate::UpdatePostError;
        let err: PerformUpdateError = UpdatePostError::Unauthorized.into();
        assert!(matches!(err, PerformUpdateError::Unauthorized));
    }

    #[test]
    fn perform_update_error_from_slug_conflict() {
        use crate::UpdatePostError;
        let err: PerformUpdateError = UpdatePostError::SlugConflict.into();
        assert!(matches!(err, PerformUpdateError::SlugConflict));
    }

    #[test]
    fn perform_update_error_debug() {
        let err = PerformUpdateError::EmptyPost;
        let debug = format!("{err:?}");
        assert!(debug.contains("EmptyPost"));
    }

    #[test]
    fn perform_update_error_from_update_post_internal() {
        use crate::UpdatePostError;
        let err: PerformUpdateError = UpdatePostError::Internal(sqlx::Error::RowNotFound).into();
        assert!(matches!(err, PerformUpdateError::Storage(_)));
    }

    // Each arm maps to a fixed `(kind, public_message)` pair.
    #[test]
    fn update_render_failure_preserves_typed_cause_through_public_boundary() {
        use host::error::{ErrorKind, InternalError};

        let error = host::render::HighlightError::Initialization {
            language: "injected-invalid-query",
            detail: "unknown node".to_owned(),
        };
        let update: PerformUpdateError = crate::UpdatePostError::Render(error).into();
        assert!(matches!(update, PerformUpdateError::Render(_)));
        let failure: InternalError = update.into();
        assert_eq!(failure.kind(), ErrorKind::Internal);
        assert!(
            failure
                .operator_message()
                .contains("injected-invalid-query")
        );
        assert!(!failure.public_message().contains("unknown node"));
    }

    #[test]
    fn from_perform_update_error_maps_variants() {
        use host::error::{ErrorKind, InternalError};

        let empty: InternalError = PerformUpdateError::EmptyPost.into();
        assert_eq!(empty.kind(), ErrorKind::Validation);
        assert_eq!(
            empty.public_message(),
            "post body is only its title, leaving nothing to store"
        );

        let not_found: InternalError = PerformUpdateError::NotFound.into();
        assert_eq!(not_found.kind(), ErrorKind::NotFound);
        assert_eq!(not_found.public_message(), "Post not found");

        let unauthorized: InternalError = PerformUpdateError::Unauthorized.into();
        assert_eq!(unauthorized.kind(), ErrorKind::NotFound);
        assert_eq!(unauthorized.public_message(), "Post not found");

        let slug_conflict: InternalError = PerformUpdateError::SlugConflict.into();
        assert_eq!(slug_conflict.kind(), ErrorKind::Validation);
        assert_eq!(
            slug_conflict.public_message(),
            "slug already taken for this user"
        );

        let storage: InternalError = PerformUpdateError::Storage(sqlx::Error::PoolClosed).into();
        assert_eq!(storage.kind(), ErrorKind::Storage);
        assert_eq!(storage.public_message(), "storage operation failed");
    }

    // Each arm maps to a fixed `(kind, public_message)` pair; the invalid-slug
    // arm preserves the typed source.
    #[test]
    fn from_perform_creation_error_maps_variants() {
        use host::error::{ErrorKind, InternalError};

        let empty: InternalError = PerformCreationError::EmptyPost.into();
        assert_eq!(empty.kind(), ErrorKind::Validation);
        assert_eq!(
            empty.public_message(),
            "post body is only its title, leaving nothing to store"
        );

        let invalid_slug: InternalError =
            PerformCreationError::InvalidSlug(common::slug::InvalidSlug).into();
        assert_eq!(invalid_slug.kind(), ErrorKind::Validation);
        assert_eq!(
            invalid_slug.public_message(),
            common::slug::InvalidSlug.to_string()
        );
        // The typed slug error is preserved on the operator side, not flattened.
        assert!(
            invalid_slug
                .operator_message()
                .contains(&common::slug::InvalidSlug.to_string())
        );

        let exhausted: InternalError = PerformCreationError::Exhausted(5).into();
        assert_eq!(exhausted.kind(), ErrorKind::Internal);
        assert_eq!(exhausted.public_message(), "server operation failed");

        let created_not_found: InternalError = PerformCreationError::CreatedNotFound.into();
        assert_eq!(created_not_found.kind(), ErrorKind::Internal);
        assert_eq!(
            created_not_found.public_message(),
            "server operation failed"
        );

        let storage: InternalError = PerformCreationError::Storage(sqlx::Error::PoolClosed).into();
        assert_eq!(storage.kind(), ErrorKind::Storage);
        assert_eq!(storage.public_message(), "storage operation failed");

        let reservation = map_create_post_attempt_error(
            CreatePostError::Reservation(ReservePostIdError::CommitIndeterminate),
            false,
        )
        .expect_err("an indeterminate reservation cannot proceed to content writing");
        assert!(matches!(
            reservation,
            PerformCreationError::Reservation(ReservePostIdError::CommitIndeterminate)
        ));
        let reservation: InternalError = reservation.into();
        assert_eq!(reservation.kind(), ErrorKind::Internal);
        assert_eq!(reservation.public_message(), "server operation failed");
    }
    #[apply(backends)]
    #[tokio::test]
    async fn qualifying_local_reference_copies_the_canonical_source(#[case] backend: Backend) {
        let env = backend.setup().await;
        let mut users = seed_users::<4>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        users.sort();
        let [lowest_user, canonical_user, tied_user, author] = users;
        let media = media_ref_for("materialized.jpg");
        let earliest: UtcInstant = "2026-08-01T12:00:00Z".parse().expect("fixed instant");
        let later: UtcInstant = "2026-08-02T12:00:00Z".parse().expect("fixed instant");
        let canonical = MediaRecord {
            user_id: canonical_user,
            sha256: media.sha256.clone(),
            filename: media.filename.clone(),
            source: media.source,
            content_type: parse_content_type("image/jpeg"),
            size_bytes: parse_byte_size("3"),
            source_url: None,
            created_at: earliest,
        };
        let mut tied = canonical.clone();
        tied.user_id = tied_user;
        tied.size_bytes = parse_byte_size("4");
        let mut later_lowest_user = canonical.clone();
        later_lowest_user.user_id = lowest_user;
        later_lowest_user.size_bytes = parse_byte_size("5");
        later_lowest_user.created_at = later;
        create_media_record(
            env.media().clone(),
            env.write_scope().clone(),
            canonical.clone(),
        )
        .await;
        create_media_record(env.media().clone(), env.write_scope().clone(), tied).await;
        create_media_record(
            env.media().clone(),
            env.write_scope().clone(),
            later_lowest_user,
        )
        .await;

        let ownership = PostMediaOwnership::new(
            Arc::new(LocalOnlyResolver),
            env.base.instance_id().clone(),
            Arc::clone(&env.site_config()),
        );
        let outcome = perform_post_creation_with_media_ownership(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&env.posts()),
            Arc::clone(&env.feed_events()),
            &ownership,
            UtcInstant::now(),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id: author,
                body: parse_post_body(&format!(
                    "<img src=\"{}\">",
                    media_url_for("materialized.jpg")
                )),
                title: None,
                format: PostFormat::Html,
                slug_override: None,
                published_at: None,
                max_attempts: 1,
                summary: None,
                audiences: vec![AudienceTarget::Private],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .expect("post write succeeds");
        let _ = confirmed(outcome);

        let copied = env
            .media()
            .get_media(author, &media.sha256, &media.filename, &media.source)
            .await
            .expect("lookup succeeds")
            .expect("qualifying reference creates author record");
        assert_eq!(copied.source, canonical.source);
        assert_eq!(copied.content_type, canonical.content_type);
        assert_eq!(copied.size_bytes, canonical.size_bytes);
        assert_eq!(copied.source_url, canonical.source_url);
        assert_eq!(copied.created_at, canonical.created_at);
    }
    #[apply(backends)]
    #[tokio::test]
    async fn unproven_absolute_and_scheme_relative_references_do_not_materialize(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let [source_user, author] = seed_users::<2>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let media = seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            source_user,
            "unproven.jpg",
        )
        .await;
        let ownership = PostMediaOwnership::new(
            Arc::new(LocalOnlyResolver),
            env.base.instance_id().clone(),
            Arc::clone(&env.site_config()),
        );
        for reference in [
            format!("https://foreign.test{}", media_url_for("unproven.jpg")),
            format!("//foreign.test{}", media_url_for("unproven.jpg")),
        ] {
            perform_post_creation_with_media_ownership(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                &ownership,
                UtcInstant::now(),
                PostCreation {
                    timezone: common::time::PublicationTimezone::utc(),
                    user_id: author,
                    body: parse_post_body(&format!("<img src=\"{reference}\">")),
                    title: None,
                    format: PostFormat::Html,
                    slug_override: None,
                    published_at: None,
                    max_attempts: 10,
                    summary: None,
                    audiences: vec![AudienceTarget::Private],
                    tags: Vec::new(),
                    idempotency_key: None,
                    expectations: PostBookkeepingExpectation::default(),
                },
            )
            .await
            .expect("unproven reference does not reject post write");
        }
        assert!(
            env.media()
                .get_media(author, &media.sha256, &media.filename, &media.source)
                .await
                .expect("lookup succeeds")
                .is_none()
        );
    }
    #[apply(backends)]
    #[tokio::test]
    async fn missing_source_leaves_local_reference_post_write_successful(#[case] backend: Backend) {
        let env = backend.setup().await;
        let author = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let media = media_ref_for("absent-source.jpg");
        let ownership = PostMediaOwnership::new(
            Arc::new(LocalOnlyResolver),
            env.base.instance_id().clone(),
            Arc::clone(&env.site_config()),
        );
        let outcome = perform_post_creation_with_media_ownership(
            &env.write_scope(),
            &env.media_content_locks(),
            Arc::clone(&env.posts()),
            Arc::clone(&env.feed_events()),
            &ownership,
            UtcInstant::now(),
            PostCreation {
                timezone: common::time::PublicationTimezone::utc(),
                user_id: author,
                body: parse_post_body(&format!(
                    "<img src=\"{}\">",
                    media_url_for("absent-source.jpg")
                )),
                title: None,
                format: PostFormat::Html,
                slug_override: None,
                published_at: None,
                max_attempts: 1,
                summary: None,
                audiences: vec![AudienceTarget::Private],
                tags: Vec::new(),
                idempotency_key: None,
                expectations: PostBookkeepingExpectation::default(),
            },
        )
        .await
        .expect("missing source does not fail Post write");
        let _ = confirmed(outcome);
        assert!(
            env.media()
                .get_media(author, &media.sha256, &media.filename, &media.source)
                .await
                .expect("lookup succeeds")
                .is_none()
        );
    }
    #[apply(backends)]
    #[tokio::test]
    async fn content_update_materializes_author_record(#[case] backend: Backend) {
        let env = backend.setup().await;
        let [source_user, author] = seed_users::<2>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let media = seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            source_user,
            "updated.jpg",
        )
        .await;
        let post = confirmed(
            perform_post_creation(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                PostCreation {
                    timezone: common::time::PublicationTimezone::utc(),
                    user_id: author,
                    body: parse_post_body("Draft without media."),
                    title: None,
                    format: PostFormat::Markdown,
                    slug_override: None,
                    published_at: None,
                    max_attempts: 1,
                    summary: None,
                    audiences: vec![AudienceTarget::Private],
                    tags: Vec::new(),
                    idempotency_key: None,
                    expectations: PostBookkeepingExpectation::default(),
                },
            )
            .await
            .expect("initial post write succeeds"),
        );
        let ownership = PostMediaOwnership::new(
            Arc::new(LocalOnlyResolver),
            env.base.instance_id().clone(),
            Arc::clone(&env.site_config()),
        );
        confirmed(
            perform_post_update_with_media_ownership(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                &ownership,
                PostUpdate {
                    timezone: None,
                    post_id: post.post_id,
                    editor_user_id: author,
                    body: parse_post_body(&format!(
                        "<img src=\"{}\">",
                        media_url_for("updated.jpg")
                    )),
                    title: None,
                    format: PostFormat::Html,
                    slug_override: None,
                    publish: PublishUpdate::Unpublish,
                    summary: None,
                    audiences: Some(vec![AudienceTarget::Private]),
                    tags: None,
                    request_clock: UtcInstant::now(),
                    expectations: PostBookkeepingExpectation::default(),
                },
            )
            .await
            .expect("content update succeeds"),
        );
        assert!(
            env.media()
                .get_media(author, &media.sha256, &media.filename, &media.source)
                .await
                .expect("lookup succeeds")
                .is_some(),
            "a qualifying content update materializes the author's record"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn publication_only_update_does_not_materialize_author_record(#[case] backend: Backend) {
        let env = backend.setup().await;
        let [source_user, author] = seed_users::<2>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let media = seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            source_user,
            "publish-only.jpg",
        )
        .await;
        let post = confirmed(
            perform_post_creation(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                PostCreation {
                    timezone: common::time::PublicationTimezone::utc(),
                    user_id: author,
                    body: parse_post_body(&format!(
                        "<img src=\"{}\">",
                        media_url_for("publish-only.jpg")
                    )),
                    title: None,
                    format: PostFormat::Html,
                    slug_override: None,
                    published_at: None,
                    max_attempts: 1,
                    summary: None,
                    audiences: vec![AudienceTarget::Private],
                    tags: Vec::new(),
                    idempotency_key: None,
                    expectations: PostBookkeepingExpectation::default(),
                },
            )
            .await
            .expect("initial post write succeeds"),
        );
        confirmed(
            publish_post(
                &env.write_scope(),
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                post.post_id,
                author,
                UtcInstant::now(),
            )
            .await
            .expect("publication succeeds"),
        );
        assert!(
            env.media()
                .get_media(author, &media.sha256, &media.filename, &media.source)
                .await
                .expect("lookup succeeds")
                .is_none(),
            "publication does not resolve or materialize media"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn materialized_author_record_survives_reference_and_post_removal(
        #[case] backend: Backend,
    ) {
        let env = backend.setup().await;
        let [source_user, author] = seed_users::<2>(
            std::sync::Arc::clone(&env.users()),
            env.write_scope().clone(),
        )
        .await;
        let media = seed_media(
            std::sync::Arc::clone(&env.media()),
            env.write_scope().clone(),
            source_user,
            "retained.jpg",
        )
        .await;
        let ownership = PostMediaOwnership::new(
            Arc::new(LocalOnlyResolver),
            env.base.instance_id().clone(),
            Arc::clone(&env.site_config()),
        );
        let post = confirmed(
            perform_post_creation_with_media_ownership(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                &ownership,
                UtcInstant::now(),
                PostCreation {
                    timezone: common::time::PublicationTimezone::utc(),
                    user_id: author,
                    body: parse_post_body(&format!(
                        "<img src=\"{}\">",
                        media_url_for("retained.jpg")
                    )),
                    title: None,
                    format: PostFormat::Html,
                    slug_override: None,
                    published_at: None,
                    max_attempts: 1,
                    summary: None,
                    audiences: vec![AudienceTarget::Private],
                    tags: Vec::new(),
                    idempotency_key: None,
                    expectations: PostBookkeepingExpectation::default(),
                },
            )
            .await
            .expect("initial content write succeeds"),
        );
        confirmed(
            perform_post_update_with_media_ownership(
                &env.write_scope(),
                &env.media_content_locks(),
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                &ownership,
                PostUpdate {
                    timezone: None,
                    post_id: post.post_id,
                    editor_user_id: author,
                    body: parse_post_body("Reference removed."),
                    title: None,
                    format: PostFormat::Markdown,
                    slug_override: None,
                    publish: PublishUpdate::Unpublish,
                    summary: None,
                    audiences: Some(vec![AudienceTarget::Private]),
                    tags: None,
                    request_clock: UtcInstant::now(),
                    expectations: PostBookkeepingExpectation::default(),
                },
            )
            .await
            .expect("reference-removing update succeeds"),
        );
        confirmed(
            soft_delete_post(
                &env.write_scope(),
                Arc::clone(&env.posts()),
                Arc::clone(&env.feed_events()),
                post.post_id,
                author,
                UtcInstant::now(),
            )
            .await
            .expect("post deletion succeeds"),
        );
        let source_media = Arc::clone(&env.media());
        let source_ref = media.clone();
        let instance_id = env.base.instance_id().clone();
        let deletion = confirmed(
            env.write_scope()
                .run(move |transaction| {
                    Box::pin(async move {
                        source_media
                            .try_delete_media(
                                transaction,
                                source_user,
                                &source_ref,
                                &instance_id,
                                &crate::MediaReferenceEvidence::new(instance_id.clone()),
                                crate::MediaDeleteMode::GUARDED,
                            )
                            .await
                            .map_err(anyhow::Error::from)
                    })
                })
                .await
                .expect("source record deletion succeeds"),
        );
        assert_eq!(deletion, crate::TryDeleteOutcome::Deleted);
        assert!(
            env.media()
                .get_media(source_user, &media.sha256, &media.filename, &media.source)
                .await
                .expect("source lookup succeeds")
                .is_none(),
            "the source owner no longer has a record"
        );
        assert!(
            env.media()
                .get_media(author, &media.sha256, &media.filename, &media.source)
                .await
                .expect("author lookup succeeds")
                .is_some(),
            "a source deletion cannot pin or remove the author's independent record"
        );
    }
}
