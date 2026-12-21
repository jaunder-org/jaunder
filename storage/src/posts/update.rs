//! Post update's effects: the reads, locks and writes around its decisions.
//!
//! Every decision comes from [`update_decision`], made over the state read here
//! under the Post's write lock (`FOR UPDATE` on `PostgreSQL`, `BEGIN IMMEDIATE`
//! on `SQLite`), so no other writer can change what was decided before it is
//! written (#1420).

use sqlx::{ColumnIndex, Decode, Encode, Error, Executor, FromRow, Result, Type, query, query_as};

use crate::media_ownership::ProvenLocalMediaRefs;
use crate::posts::errors::{UpdatePostError, is_active_post_slug_conflict};
use crate::posts::lifecycle::capture_complete_post_revision;
use crate::posts::media::replace_post_media;
use crate::posts::models::{
    PostMutation, PostUpdateMutation, RenderedHtml, RenderedPostTitle, UpdatePostInput,
};
use crate::posts::search::StoredPostSearchText;
use crate::posts::store::PostDialect;
use crate::posts::tags::apply_post_tag_diff;
use crate::posts::update_decision::{
    AudienceRow, LockedPost, MediaRefRow, PublishedAtChange, UpdateRejection, check_editable,
    decide_post_update,
};
use crate::posts::visibility::{
    POST_AUDIENCE_ROWS_SQL, audience_targets_from_rows, replace_post_audiences,
};
use crate::sql::QueryStorageExt;
use crate::write_scope::WriteTransaction;
use common::ids::{AudienceId, PostId, RevisionId, TagId, UserId};
use common::media::{ContentHash, Filename, MediaSource};
use common::post_body::PostBody;
use common::post_summary::PostSummary;
use common::post_title::PostTitle;
use common::render::PostFormat;
use common::slug::Slug;
use common::tag::{Tag, TagLabel};
use common::time::{PublicationTimezone, UtcInstant};

impl From<UpdateRejection> for UpdatePostError {
    fn from(rejection: UpdateRejection) -> Self {
        match rejection {
            UpdateRejection::NotFound => Self::NotFound,
            UpdateRejection::Unauthorized => Self::Unauthorized,
            UpdateRejection::BookkeepingMismatch => Self::BookkeepingMismatch,
            UpdateRejection::StaleContent => Self::StaleContent,
        }
    }
}

/// Updates an owner's Post inside the caller's write scope, writing only what
/// the decision's plan names, and returns the post-write state and its content
/// validator read under the same lock.
pub(crate) async fn update_post<DB>(
    transaction: &mut WriteTransaction,
    post_id: PostId,
    editor_user_id: UserId,
    input: &UpdatePostInput,
    local_media: &ProvenLocalMediaRefs,
) -> Result<PostUpdateMutation, UpdatePostError>
where
    DB: PostDialect,
    (UserId, Option<UtcInstant>, Option<UtcInstant>): for<'r> FromRow<'r, DB::Row>,
    AudienceRow: for<'r> FromRow<'r, DB::Row>,
    MediaRefRow: for<'r> FromRow<'r, DB::Row>,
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
    usize: ColumnIndex<DB::Row>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: sqlx::IntoArguments<DB>,
{
    let connection = DB::write_connection(transaction)?;
    let lock_state =
        query_as::<_, (UserId, Option<UtcInstant>, Option<UtcInstant>)>(DB::LIFECYCLE_STATE_SQL)
            .bind_storage(post_id)
            .fetch_optional(&mut *connection)
            .await?;
    check_editable(
        lock_state.map(|(owner, deleted_at, _)| (owner, deleted_at)),
        editor_user_id,
    )?;
    let previous = DB::fetch_lifecycle_post(connection, post_id).await?;
    let audiences = query_as::<_, AudienceRow>(POST_AUDIENCE_ROWS_SQL)
        .bind_storage(post_id)
        .fetch_all(&mut *connection)
        .await?;
    let media = query_as::<_, MediaRefRow>(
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
    let Some(plan) = decide_post_update(&locked, input)? else {
        // Nothing is written, so the locked state is the post-write state.
        return Ok(post_update_mutation(
            PostMutation {
                record: previous.clone(),
                previous,
                previous_has_public_audience,
                changed: false,
            },
            &audiences,
        ));
    };

    DB::lock_media_references(connection, &plan.media_locks).await?;
    let now = input.request_clock;
    capture_complete_post_revision::<DB>(connection, post_id, now).await?;
    // A `NULL` bind keeps the column: the plan leaves kept values unbound so
    // their stored bytes are not rewritten from a decoded form.
    query(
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
    .bind_storage(plan.timezone)
    .bind_storage(post_id)
    .execute(&mut *connection)
    .await
    .map_err(|error| match error {
        Error::Database(database) if is_active_post_slug_conflict(database.as_ref()) => {
            UpdatePostError::SlugConflict
        }
        error => UpdatePostError::Internal(error),
    })?;
    if let PublishedAtChange::Write(published_at) = plan.published_at {
        query("UPDATE posts SET published_at = $1 WHERE post_id = $2")
            .bind_storage(published_at)
            .bind_storage(post_id)
            .execute(&mut *connection)
            .await?;
    }
    if let Some(audiences) = plan.audiences {
        replace_post_audiences::<DB>(connection, post_id, audiences).await?;
    }
    apply_post_tag_diff::<DB>(&mut *connection, post_id, plan.tags).await?;
    replace_post_media::<DB>(connection, post_id, input.rendered.media()).await?;
    DB::materialize_proven_local_media(connection, editor_user_id, local_media).await?;
    let record = DB::fetch_lifecycle_post(connection, post_id).await?;
    let audiences = query_as::<_, AudienceRow>(POST_AUDIENCE_ROWS_SQL)
        .bind_storage(post_id)
        .fetch_all(&mut *connection)
        .await?;
    Ok(post_update_mutation(
        PostMutation {
            record,
            previous,
            previous_has_public_audience,
            changed: true,
        },
        &audiences,
    ))
}

/// Pairs the mutation evidence with its record's stored audiences and the
/// validator the next under-lock check computes from the same rows.
fn post_update_mutation(mutation: PostMutation, rows: &[AudienceRow]) -> PostUpdateMutation {
    let audiences = audience_targets_from_rows(rows);
    let content_etag = mutation.record.content_etag(&audiences);
    PostUpdateMutation {
        mutation,
        audiences,
        content_etag,
    }
}
