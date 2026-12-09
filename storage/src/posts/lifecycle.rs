//! Post lifecycle bookkeeping, revisions, and shared mutation support.

use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Database, Decode, Encode, Executor, Pool, Result, Row, Type};

use crate::media_ownership::ProvenLocalMediaRefs;
use crate::posts::cursors::PostRevisionCursor;
use crate::posts::errors::{CreatePostError, UpdatePostError, is_active_post_slug_conflict};
use crate::posts::media;
use crate::posts::models::{
    CreatePostInput, PostLifecycle, PostMutation, PostRevisionMetadata, PostRevisionPage,
    RenderedHtml, RenderedPostTitle, UpdatePostInput, validate_rendered_title_presence,
};
use crate::posts::search::StoredPostSearchText;
use crate::posts::store::PostDialect;
use crate::posts::tags;
use crate::posts::update_decision::{
    self, AudienceRow, LockedPost, MediaRefRow, PostUpdateDecision, PublishedAtChange,
};
use crate::posts::visibility;
use crate::sql::{Exists, QueryStorageExt};
use crate::write_scope::WriteTransaction;
use common::idempotency_key::IdempotencyKey;
use common::ids::{AudienceId, PostId, RevisionId, TagId, UserId};
use common::media::{ContentHash, Filename, MediaSource};
use common::pagination::{PageSize, RowLimit};
use common::post_body::PostBody;
use common::post_search::post_search_projection;
use common::post_summary::PostSummary;
use common::post_title::PostTitle;
use common::render::PostFormat;
use common::slug::Slug;
use common::tag::{Tag, TagLabel};
use common::time::{PublicationTimezone, UtcInstant};

/// Persistence operation for a post's publication/deletion lifecycle.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PostLifecycleChange {
    Publish,
    SoftDelete,
    Unpublish,
}

impl PostLifecycleChange {
    fn changes(self, published_at: Option<UtcInstant>) -> bool {
        match self {
            Self::Publish => published_at.is_none(),
            Self::SoftDelete => true,
            Self::Unpublish => published_at.is_some(),
        }
    }
}

pub(crate) async fn lifecycle_post<DB>(
    transaction: &mut WriteTransaction,
    post_id: PostId,
    user_id: UserId,
    change: PostLifecycleChange,
    now: UtcInstant,
) -> Result<Option<PostMutation>>
where
    DB: PostDialect,
    (UserId, Option<UtcInstant>, Option<UtcInstant>): for<'r> sqlx::FromRow<'r, DB::Row>,
    (Exists,): for<'r> sqlx::FromRow<'r, DB::Row>,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'q> PostId: Encode<'q, DB> + Type<DB>,
    for<'q> RevisionId: Decode<'q, DB> + Type<DB>,
    for<'q> i64: Decode<'q, DB> + Encode<'q, DB> + Type<DB>,
    usize: sqlx::ColumnIndex<DB::Row>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
{
    let connection = DB::write_connection(transaction)?;
    let state = sqlx::query_as::<_, (UserId, Option<UtcInstant>, Option<UtcInstant>)>(
        DB::LIFECYCLE_STATE_SQL,
    )
    .bind_storage(post_id)
    .fetch_optional(&mut *connection)
    .await?;
    let Some((owner, deleted_at, published_at)) = state else {
        return Ok(None);
    };
    if owner != user_id || deleted_at.is_some() {
        return Ok(None);
    }

    let previous = DB::fetch_lifecycle_post(connection, post_id).await?;
    let previous_has_public_audience = sqlx::query_scalar::<_, Exists>(
        "SELECT EXISTS(
            SELECT 1 FROM post_audiences pa
            JOIN target_kinds tk ON tk.kind_id = pa.target_kind_id
            WHERE pa.post_id = $1 AND tk.name = 'public'
        )",
    )
    .bind_storage(post_id)
    .fetch_one(&mut *connection)
    .await?
    .into_bool();
    let changed = change.changes(published_at);
    if changed {
        DB::lock_lifecycle_media_references(connection, post_id).await?;
        capture_complete_post_revision::<DB>(connection, post_id, now).await?;
        match change {
            PostLifecycleChange::Publish => {
                sqlx::query(
                    "UPDATE posts SET published_at = $1, updated_at = $1,
                     mutation_version = mutation_version + 1 WHERE post_id = $2",
                )
                .bind_storage(now)
                .bind_storage(post_id)
                .execute(&mut *connection)
                .await?;
            }
            PostLifecycleChange::SoftDelete => {
                sqlx::query(
                    "UPDATE posts SET deleted_at = $1, mutation_version = mutation_version + 1
                     WHERE post_id = $2",
                )
                .bind_storage(now)
                .bind_storage(post_id)
                .execute(&mut *connection)
                .await?;
            }
            PostLifecycleChange::Unpublish => {
                sqlx::query(
                    "UPDATE posts SET published_at = NULL, updated_at = $1,
                     mutation_version = mutation_version + 1 WHERE post_id = $2",
                )
                .bind_storage(now)
                .bind_storage(post_id)
                .execute(&mut *connection)
                .await?;
            }
        }
    }
    let record = DB::fetch_lifecycle_post(connection, post_id).await?;
    Ok(Some(PostMutation {
        record,
        previous,
        previous_has_public_audience,
        changed,
    }))
}

/// `PostgreSQL`'s signed advisory-lock key for one user/idempotency-key pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, macros::SqlxBridge)]
pub(crate) struct IdempotencyAdvisoryLockKey(i64);

/// Derives the `PostgreSQL` advisory-lock key for one user's `Idempotency Key`.
///
/// A collision only serializes unrelated creates; it cannot change behavior.
#[must_use]
pub(crate) fn idempotency_advisory_lock_key(
    user_id: UserId,
    key: &IdempotencyKey,
) -> IdempotencyAdvisoryLockKey {
    let mut digest = Sha256::new();
    digest.update(i64::from(user_id).to_be_bytes());
    digest.update(key.as_ref().as_bytes());
    let digest: [u8; 32] = digest.finalize().into();
    IdempotencyAdvisoryLockKey(i64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ]))
}

/// Captures every scalar field belonging to a complete immutable prior Post
/// state. Child snapshot writes intentionally remain with Task 2's transaction.
/// Bind order: `captured_at, post_id`.
pub(crate) const INSERT_COMPLETE_POST_REVISION: &str = "INSERT INTO post_revisions
     (post_id, user_id, title, rendered_title, slug, body, format, rendered_html, summary,
      created_at, updated_at, published_at, deleted_at, timezone, captured_at)
     SELECT post_id, user_id, title, rendered_title, slug, body, format, rendered_html, summary,
            created_at, updated_at, published_at, deleted_at, timezone, $1
     FROM posts WHERE post_id = $2
     RETURNING revision_id";

/// This is decoded explicitly rather than through a positional `SQLx` tuple so
/// persisted values always cross the storage boundary as domain types.
pub(crate) struct RevisionDetailRow {
    pub(crate) timezone: PublicationTimezone,
    pub(crate) revision_id: RevisionId,
    pub(crate) post_id: PostId,
    pub(crate) user_id: UserId,
    pub(crate) title: Option<PostTitle>,
    pub(crate) slug: Slug,
    pub(crate) body: PostBody,
    pub(crate) format: PostFormat,
    pub(crate) rendered_html: RenderedHtml,
    pub(crate) rendered_title: Option<RenderedPostTitle>,
    pub(crate) summary: Option<PostSummary>,
    pub(crate) created_at: UtcInstant,
    pub(crate) updated_at: UtcInstant,
    pub(crate) published_at: Option<UtcInstant>,
    pub(crate) deleted_at: Option<UtcInstant>,
    pub(crate) captured_at: UtcInstant,
}

/// The typed columns required to render one immutable revision in a history list.
pub(crate) struct RevisionMetadataRow {
    revision_id: RevisionId,
    post_id: PostId,
    title: Option<PostTitle>,
    slug: Slug,
    captured_at: UtcInstant,
    deleted_at: Option<UtcInstant>,
    published_at: Option<UtcInstant>,
    current_deleted_at: Option<UtcInstant>,
}

/// Decodes a raw SQL row into a storage-internal typed projection.
pub(crate) trait DecodeRawRow<DB: Database>: Sized {
    fn decode(row: DB::Row) -> Result<Self>;
}

impl<DB> DecodeRawRow<DB> for RevisionDetailRow
where
    for<'r> PublicationTimezone: Decode<'r, DB> + Type<DB>,
    DB: Database,
    for<'r> RevisionId: Decode<'r, DB> + Type<DB>,
    for<'r> PostId: Decode<'r, DB> + Type<DB>,
    for<'r> UserId: Decode<'r, DB> + Type<DB>,
    for<'r> Option<PostTitle>: Decode<'r, DB> + Type<DB>,
    for<'r> Slug: Decode<'r, DB> + Type<DB>,
    for<'r> PostBody: Decode<'r, DB> + Type<DB>,
    for<'r> PostFormat: Decode<'r, DB> + Type<DB>,
    for<'r> RenderedHtml: Decode<'r, DB> + Type<DB>,
    for<'r> RenderedPostTitle: Decode<'r, DB> + Type<DB>,
    for<'r> Option<PostSummary>: Decode<'r, DB> + Type<DB>,
    for<'r> UtcInstant: Decode<'r, DB> + Type<DB>,
    for<'r> Option<UtcInstant>: Decode<'r, DB> + Type<DB>,
    for<'r> &'r str: sqlx::ColumnIndex<DB::Row>,
{
    fn decode(row: DB::Row) -> Result<Self> {
        let title = row.try_get::<Option<PostTitle>, _>("title")?;
        let rendered_title = row.try_get::<Option<RenderedPostTitle>, _>("rendered_title")?;
        validate_rendered_title_presence(title.as_ref(), rendered_title.as_ref())?;
        Ok(Self {
            revision_id: row.try_get::<RevisionId, _>("revision_id")?,
            post_id: row.try_get::<PostId, _>("post_id")?,
            timezone: row.try_get::<PublicationTimezone, _>("timezone")?,
            user_id: row.try_get::<UserId, _>("user_id")?,
            title,
            slug: row.try_get::<Slug, _>("slug")?,
            body: row.try_get::<PostBody, _>("body")?,
            format: row.try_get::<PostFormat, _>("format")?,
            rendered_html: row.try_get::<RenderedHtml, _>("rendered_html")?,
            rendered_title,
            summary: row.try_get::<Option<PostSummary>, _>("summary")?,
            created_at: row.try_get::<UtcInstant, _>("created_at")?,
            updated_at: row.try_get::<UtcInstant, _>("updated_at")?,
            published_at: row.try_get::<Option<UtcInstant>, _>("published_at")?,
            deleted_at: row.try_get::<Option<UtcInstant>, _>("deleted_at")?,
            captured_at: row.try_get::<UtcInstant, _>("captured_at")?,
        })
    }
}

impl<DB> DecodeRawRow<DB> for RevisionMetadataRow
where
    DB: Database,
    for<'r> RevisionId: Decode<'r, DB> + Type<DB>,
    for<'r> PostId: Decode<'r, DB> + Type<DB>,
    for<'r> Option<PostTitle>: Decode<'r, DB> + Type<DB>,
    for<'r> Slug: Decode<'r, DB> + Type<DB>,
    for<'r> UtcInstant: Decode<'r, DB> + Type<DB>,
    for<'r> Option<UtcInstant>: Decode<'r, DB> + Type<DB>,
    for<'r> &'r str: sqlx::ColumnIndex<DB::Row>,
{
    fn decode(row: DB::Row) -> Result<Self> {
        Ok(Self {
            revision_id: row.try_get::<RevisionId, _>("revision_id")?,
            post_id: row.try_get::<PostId, _>("post_id")?,
            title: row.try_get::<Option<PostTitle>, _>("title")?,
            slug: row.try_get::<Slug, _>("slug")?,
            captured_at: row.try_get::<UtcInstant, _>("captured_at")?,
            deleted_at: row.try_get::<Option<UtcInstant>, _>("deleted_at")?,
            published_at: row.try_get::<Option<UtcInstant>, _>("published_at")?,
            current_deleted_at: row.try_get::<Option<UtcInstant>, _>("current_deleted_at")?,
        })
    }
}

/// Derives the stable lifecycle label from a state snapshot and an explicit
/// clock. Revision callers pass `captured_at`; current-summary callers pass
/// their request clock.
pub(crate) fn post_lifecycle(
    deleted_at: Option<UtcInstant>,
    published_at: Option<UtcInstant>,
    now: UtcInstant,
) -> PostLifecycle {
    if deleted_at.is_some() {
        PostLifecycle::Deleted
    } else if published_at.is_none() {
        PostLifecycle::Draft
    } else if published_at.is_some_and(|published_at| published_at > now) {
        PostLifecycle::Scheduled
    } else {
        PostLifecycle::Published
    }
}

pub(crate) fn revision_page(
    mut revisions: Vec<PostRevisionMetadata>,
    page_size: PageSize,
) -> PostRevisionPage {
    let has_more = page_size.has_more(revisions.len());
    revisions.truncate(page_size.page_len());
    let next_cursor = has_more
        .then(|| {
            revisions.last().map(|revision| PostRevisionCursor {
                revision_id: revision.revision_id,
            })
        })
        .flatten();
    PostRevisionPage {
        revisions,
        next_cursor,
    }
}

pub(crate) async fn revision_metadata_rows<DB>(
    pool: &Pool<DB>,
    user_id: UserId,
    post_id: Option<PostId>,
    cursor: Option<PostRevisionCursor>,
    limit: RowLimit,
) -> Result<Vec<PostRevisionMetadata>>
where
    DB: Database,
    for<'c> &'c Pool<DB>: Executor<'c, Database = DB>,
    for<'q> UserId: Encode<'q, DB> + Type<DB>,
    for<'q> PostId: Encode<'q, DB> + Type<DB>,
    for<'q> RevisionId: Encode<'q, DB> + Type<DB>,
    for<'q> RowLimit: Encode<'q, DB> + Type<DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
    RevisionMetadataRow: DecodeRawRow<DB>,
{
    let sql = if post_id.is_some() {
        "SELECT r.revision_id, r.post_id, r.title, r.slug, r.captured_at,
                r.deleted_at, r.published_at, p.deleted_at AS current_deleted_at
         FROM post_revisions r
         JOIN posts p ON p.post_id = r.post_id
         WHERE r.user_id = $1 AND r.post_id = $2 AND r.revision_id < $3
         ORDER BY r.revision_id DESC LIMIT $4"
    } else {
        "SELECT r.revision_id, r.post_id, r.title, r.slug, r.captured_at,
                r.deleted_at, r.published_at, p.deleted_at AS current_deleted_at
         FROM post_revisions r
         JOIN posts p ON p.post_id = r.post_id
         WHERE r.user_id = $1 AND r.revision_id < $2
         ORDER BY r.revision_id DESC LIMIT $3"
    };
    // This branch selects one of two fixed query shapes solely to preserve bind positions.
    let after = cursor.map_or(RevisionId::from(i64::MAX), |cursor| cursor.revision_id);
    let rows = if let Some(post_id) = post_id {
        sqlx::query(AssertSqlSafe(sql))
            .bind_storage(user_id)
            .bind_storage(post_id)
            .bind_storage(after)
            .bind_storage(limit)
            .fetch_all(pool)
            .await?
    } else {
        sqlx::query(AssertSqlSafe(sql))
            .bind_storage(user_id)
            .bind_storage(after)
            .bind_storage(limit)
            .fetch_all(pool)
            .await?
    };
    Ok(rows
        .into_iter()
        .map(RevisionMetadataRow::decode)
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .map(|row| PostRevisionMetadata {
            revision_id: row.revision_id,
            post_id: row.post_id,
            title: row.title,
            slug: row.slug,
            captured_at: row.captured_at,
            snapshot_lifecycle: post_lifecycle(row.deleted_at, row.published_at, row.captured_at),
            current_deleted: row.current_deleted_at.is_some(),
        })
        .collect())
}

pub(crate) fn create_expectations_match(input: &CreatePostInput) -> bool {
    let expected = &input.expectations;
    expected
        .slug
        .as_ref()
        .is_none_or(|slug| slug == &input.slug)
        && expected
            .format
            .is_none_or(|format| format == input.rendered.format())
        && expected
            .published_at
            .is_none_or(|published_at| published_at == input.published_at)
}

/// Updates an owner's Post inside the caller's write scope.
///
/// This is the effect side of Post update: every decision comes from
/// [`update_decision`], made over the state read here under the Post's write
/// lock (`FOR UPDATE` on `PostgreSQL`, `BEGIN IMMEDIATE` on `SQLite`), so no
/// other writer can change what was decided before it is written.
pub(crate) async fn update_post<DB>(
    transaction: &mut WriteTransaction,
    post_id: PostId,
    editor_user_id: UserId,
    input: &UpdatePostInput,
    local_media: &ProvenLocalMediaRefs,
) -> std::result::Result<PostMutation, UpdatePostError>
where
    DB: PostDialect,
    (UserId, Option<UtcInstant>, Option<UtcInstant>): for<'r> sqlx::FromRow<'r, DB::Row>,
    AudienceRow: for<'r> sqlx::FromRow<'r, DB::Row>,
    MediaRefRow: for<'r> sqlx::FromRow<'r, DB::Row>,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'q> Option<UtcInstant>: Encode<'q, DB> + Type<DB>,
    for<'q> PostId: Encode<'q, DB> + Type<DB>,
    for<'q> UserId: Encode<'q, DB> + Type<DB>,
    for<'q> RevisionId: Decode<'q, DB> + Type<DB>,
    for<'q> TagId: Decode<'q, DB> + Encode<'q, DB> + Type<DB>,
    for<'q> Tag: Encode<'q, DB> + Type<DB>,
    for<'q> &'q Tag: Encode<'q, DB> + Type<DB>,
    for<'q> &'q TagLabel: Encode<'q, DB> + Type<DB>,
    for<'q> i64: Decode<'q, DB> + Encode<'q, DB> + Type<DB>,
    for<'q> Option<&'q PostTitle>: Encode<'q, DB> + Type<DB>,
    for<'q> Option<&'q RenderedPostTitle>: Encode<'q, DB> + Type<DB>,
    for<'q> Option<&'q Slug>: Encode<'q, DB> + Type<DB>,
    for<'q> &'q PostBody: Encode<'q, DB> + Type<DB>,
    for<'q> PostFormat: Encode<'q, DB> + Type<DB>,
    for<'q> &'q RenderedHtml: Encode<'q, DB> + Type<DB>,
    for<'q> Option<&'q PostSummary>: Encode<'q, DB> + Type<DB>,
    for<'q> StoredPostSearchText: Encode<'q, DB> + Type<DB>,
    for<'q> Option<&'q PublicationTimezone>: Encode<'q, DB> + Type<DB>,
    for<'q> Option<AudienceId>: Encode<'q, DB> + Type<DB>,
    for<'q> &'q str: Encode<'q, DB> + Type<DB>,
    String: Type<DB>,
    for<'q> String: Encode<'q, DB>,
    for<'q> MediaSource: Encode<'q, DB> + Type<DB>,
    for<'q> &'q ContentHash: Encode<'q, DB> + Type<DB>,
    for<'q> &'q Filename: Encode<'q, DB> + Type<DB>,
    usize: sqlx::ColumnIndex<DB::Row>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
{
    let connection = DB::write_connection(transaction)?;
    let lock_state = sqlx::query_as::<_, (UserId, Option<UtcInstant>, Option<UtcInstant>)>(
        DB::LIFECYCLE_STATE_SQL,
    )
    .bind_storage(post_id)
    .fetch_optional(&mut *connection)
    .await?;
    update_decision::check_editable(
        lock_state.map(|(owner, deleted_at, _)| (owner, deleted_at)),
        editor_user_id,
    )?;
    let previous = DB::fetch_lifecycle_post(connection, post_id).await?;
    let audiences = sqlx::query_as::<_, AudienceRow>(
        "SELECT tk.name, pa.audience_id FROM post_audiences pa
         JOIN target_kinds tk ON tk.kind_id = pa.target_kind_id WHERE pa.post_id = $1",
    )
    .bind_storage(post_id)
    .fetch_all(&mut *connection)
    .await?;
    let media = sqlx::query_as::<_, MediaRefRow>(
        "SELECT source, sha256, filename, reference_kind, reference_form FROM post_media
         WHERE post_id = $1 AND subject_kind = 'current' AND revision_id = 0",
    )
    .bind_storage(post_id)
    .fetch_all(&mut *connection)
    .await?;
    let locked = LockedPost {
        record: &previous,
        audiences: &audiences,
        media: &media,
    };
    let previous_has_public_audience = locked.has_public_audience();
    let PostUpdateDecision::Apply(plan) = update_decision::decide_post_update(&locked, input)?
    else {
        return Ok(PostMutation {
            record: previous.clone(),
            previous,
            previous_has_public_audience,
            changed: false,
        });
    };

    DB::lock_media_references(connection, &plan.media_locks).await?;
    let now = input.request_clock;
    capture_complete_post_revision::<DB>(connection, post_id, now).await?;
    sqlx::query(
        "UPDATE posts
         SET title = $1, slug = COALESCE($2, slug), rendered_title = $3, body = $4,
             format = $5, rendered_html = $6, updated_at = $7, summary = $8,
             search_text = $9, timezone = COALESCE($10, timezone),
             mutation_version = mutation_version + 1
         WHERE post_id = $11",
    )
    .bind_storage(input.rendered.title())
    .bind_storage(plan.slug)
    .bind_storage(input.rendered.rendered_title())
    .bind_storage(input.rendered.body())
    .bind_storage(input.rendered.format())
    .bind_storage(input.rendered.rendered_html())
    .bind_storage(now)
    .bind_storage(input.summary.as_ref())
    .bind_storage(plan.search_text)
    .bind_storage(input.timezone.as_ref())
    .bind_storage(post_id)
    .execute(&mut *connection)
    .await
    .map_err(|error| match error {
        sqlx::Error::Database(database) if is_active_post_slug_conflict(database.as_ref()) => {
            UpdatePostError::SlugConflict
        }
        error => UpdatePostError::Internal(error),
    })?;
    if let PublishedAtChange::Write(published_at) = plan.published_at {
        sqlx::query("UPDATE posts SET published_at = $1 WHERE post_id = $2")
            .bind_storage(published_at)
            .bind_storage(post_id)
            .execute(&mut *connection)
            .await?;
    }
    if let Some(audiences) = plan.audiences {
        visibility::replace_post_audiences::<DB>(connection, post_id, audiences).await?;
    }
    tags::apply_post_tag_diff::<DB>(&mut *connection, post_id, plan.tags).await?;
    media::replace_post_media::<DB>(connection, post_id, input.rendered.media()).await?;
    DB::materialize_proven_local_media(connection, editor_user_id, local_media).await?;
    let record = DB::fetch_lifecycle_post(connection, post_id).await?;
    Ok(PostMutation {
        record,
        previous,
        previous_has_public_audience,
        changed: true,
    })
}

/// Writes one post row and its audience rows onto a caller-supplied transaction
/// connection, so it joins whatever transaction is open.
///
/// This is the single place that knows the post `INSERT` and the
/// unique-violation → [`CreatePostError::SlugConflict`] mapping: both
/// `create_post` (write one) and `create_posts` (write many in one transaction)
/// are pure transaction orchestration over it, so the row-write logic lives once
/// rather than being duplicated per arity.
pub(crate) async fn write_post_in_tx<DB>(
    conn: &mut DB::Connection,
    input: &CreatePostInput,
    now: UtcInstant,
) -> Result<PostId, CreatePostError>
where
    DB: PostDialect,
    for<'q> &'q PublicationTimezone: Encode<'q, DB> + Type<DB>,
    for<'q> i64: Decode<'q, DB> + Encode<'q, DB> + Type<DB>,
    for<'q> Option<AudienceId>: Encode<'q, DB> + Type<DB>,
    for<'q> &'q str: Encode<'q, DB> + Type<DB>,
    for<'q> Option<&'q str>: Encode<'q, DB> + Type<DB>,
    for<'q> Option<String>: Encode<'q, DB> + Type<DB>,
    for<'q> &'q IdempotencyKey: Encode<'q, DB> + Type<DB>,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'q> Option<UtcInstant>: Encode<'q, DB> + Type<DB>,
    // `Slug`/`PostBody` bind as themselves and `PostTitle` as `Option<&PostTitle>`
    // via the ADR-0071 sqlx bridge (the `Option<&…>` pair covers the nullable
    // `title` bind).
    String: Type<DB>,
    for<'q> String: Encode<'q, DB>,
    for<'q> Option<&'q PostTitle>: Encode<'q, DB> + Type<DB>,
    for<'q> Option<&'q RenderedPostTitle>: Encode<'q, DB> + Type<DB>,
    // `summary` binds as `Option<&PostSummary>` via the ADR-0071 sqlx bridge on
    // the create paths, mirroring the `Option<&PostTitle>` bound above.
    for<'q> Option<&'q PostSummary>: Encode<'q, DB> + Type<DB>,
    (PostId,): for<'r> sqlx::FromRow<'r, DB::Row>,
    usize: sqlx::ColumnIndex<DB::Row>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
{
    DB::lock_media_references(conn, &media::media_lock_set(input.rendered.media())).await?;

    if let Some(key) = input.idempotency_key.as_ref()
        && let Some(post_id) = DB::lock_idempotency_mapping(conn, input.user_id, key).await?
    {
        return Err(CreatePostError::IdempotencyConflict(post_id));
    }

    let search_text: StoredPostSearchText =
        post_search_projection(input.rendered.title(), &input.slug).into();
    // All PostStore creates use the same allocator. A concurrent Markdown or
    // fixture create must never claim an ID already reserved for Org rendering.
    let identity = match input.reserved_post_id {
        Some(id) => id,
        None => {
            sqlx::query_scalar::<_, PostId>(DB::RESERVE_POST_ID_SQL)
                .fetch_one(&mut *conn)
                .await?
        }
    };
    let post_id = sqlx::query_scalar::<_, PostId>(
        "INSERT INTO posts (post_id, user_id, title, rendered_title, slug, search_text, body, format, rendered_html, created_at, updated_at, published_at, summary, timezone)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
         RETURNING post_id",
    )
        .bind_storage(identity)
        .bind_storage(input.user_id)
        // `Option::as_ref` → `Option<&PostTitle>` (a typed newtype bind, not an
        // `AsRef<str>` strip); the sqlx bridge encodes `Option<&PostTitle>`.
        .bind_storage(input.rendered.title())
        .bind_storage(input.rendered.rendered_title())
        .bind_storage(&input.slug)
        .bind_storage(search_text)
        .bind_storage(input.rendered.body())
        .bind_storage(input.rendered.format())
        .bind_storage(input.rendered.rendered_html())
        .bind_storage(now)
        .bind_storage(now)
        .bind_storage(input.published_at)
        // `Option::as_ref` → `Option<&PostSummary>` (a typed newtype bind via the
        // ADR-0071 sqlx bridge, not an `AsRef<str>` strip); the `sqlx-newtype-bind`
        // gate forbids stripping to `&str` here.
        .bind_storage(input.summary.as_ref())
        .bind_storage(&input.timezone)
        .fetch_one(&mut *conn)
        .await
        .map_err(|error| match error {
            sqlx::Error::Database(database) if is_active_post_slug_conflict(database.as_ref()) => {
                CreatePostError::SlugConflict
            }
            error => CreatePostError::Internal(error),
        })?;

    if !create_expectations_match(input) {
        return Err(CreatePostError::BookkeepingMismatch);
    }

    visibility::replace_post_audiences::<DB>(conn, post_id, &input.audiences).await?;
    media::replace_post_media::<DB>(conn, post_id, input.rendered.media()).await?;
    tags::insert_post_tags::<DB>(conn, post_id, &input.tags).await?;

    if let Some(key) = input.idempotency_key.as_ref() {
        sqlx::query(
            "INSERT INTO idempotency_keys (user_id, key, post_id, created_at)
             VALUES ($1, $2, $3, $4)",
        )
        .bind_storage(input.user_id)
        .bind_storage(key)
        .bind_storage(post_id)
        .bind_storage(now)
        .execute(&mut *conn)
        .await
        .map_err(CreatePostError::Internal)?;
    }

    Ok(post_id)
}

/// Captures the locked current state and every normalized child before mutation.
///
/// The copies are SQL-to-SQL rather than reconstructed from an application read:
/// this preserves the exact current media spelling and keeps immutable history
/// independent of later tag/audience lookup changes.
pub(crate) async fn capture_complete_post_revision<DB>(
    conn: &mut DB::Connection,
    post_id: PostId,
    captured_at: UtcInstant,
) -> Result<RevisionId>
where
    DB: Database,
    for<'q> UtcInstant: Encode<'q, DB> + Type<DB>,
    for<'q> PostId: Encode<'q, DB> + Type<DB>,
    for<'q> RevisionId: Decode<'q, DB> + Type<DB>,
    for<'q> i64: Decode<'q, DB> + Encode<'q, DB> + Type<DB>,
    usize: sqlx::ColumnIndex<DB::Row>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
{
    let revision_id = sqlx::query_scalar::<_, RevisionId>(INSERT_COMPLETE_POST_REVISION)
        .bind_storage(captured_at)
        .bind_storage(post_id)
        .fetch_one(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO post_revision_tags (revision_id, tag_slug, tag_display)
         SELECT $1, t.tag_slug, pt.tag_display
         FROM post_tags pt JOIN tags t ON t.tag_id = pt.tag_id
         WHERE pt.post_id = $2",
    )
    .bind_storage(revision_id)
    .bind_storage(post_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO post_revision_audiences (revision_id, target_kind, audience_id)
         SELECT $1, tk.name, pa.audience_id
         FROM post_audiences pa JOIN target_kinds tk ON tk.kind_id = pa.target_kind_id
         WHERE pa.post_id = $2",
    )
    .bind_storage(revision_id)
    .bind_storage(post_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO post_media
             (post_id, subject_kind, revision_id, source, sha256, filename, reference_kind, reference_form)
         SELECT post_id, 'revision', $1, source, sha256, filename, reference_kind, reference_form
         FROM post_media
         WHERE post_id = $2 AND subject_kind = 'current' AND revision_id = 0",
    )
    .bind_storage(revision_id)
    .bind_storage(post_id)
    .execute(&mut *conn)
    .await?;
    Ok(revision_id)
}

#[cfg(test)]
mod tests {
    use crate::posts::models::PostBookkeepingExpectation;
    use crate::posts::models::PostFormat;
    use common::ids::PostId;
    use common::test_support::{parse_etag, parse_slug};

    #[test]
    fn org_bookkeeping_conversion_preserves_each_persistence_expectation() {
        let published_at = "2026-08-26T12:00:00Z".parse().unwrap();
        let bookkeeping = common::org::OrgBookkeeping {
            slug: Some(parse_slug("expected-slug")),
            format: Some(PostFormat::Org),
            post_id: Some(PostId::from(7)),
            synced: Some(parse_etag("\"sha256-current\"")),
            synced_at: None,
            date_utc: Some(published_at),
        };

        let expectations: PostBookkeepingExpectation = bookkeeping.into();
        assert_eq!(expectations.slug, Some(parse_slug("expected-slug")));
        assert_eq!(expectations.format, Some(PostFormat::Org));
        assert_eq!(expectations.published_at, Some(Some(published_at)));
        assert_eq!(expectations.post_id, Some(PostId::from(7)));
        assert_eq!(
            expectations.content_etag,
            Some(parse_etag("\"sha256-current\""))
        );
    }
}
