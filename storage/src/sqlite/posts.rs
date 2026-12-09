use async_trait::async_trait;
use sqlx::{Pool, QueryBuilder, Sqlite};

use crate::posts::{
    lifecycle,
    media::{self, MediaReferenceEvidence},
    search::{PostMutationVersion, PostSearchBackfillCandidate},
    tags::{self, PostTag},
};
use crate::sql::{QueryBuilderStorageExt, QueryStorageExt};
use crate::{
    InstanceId, PostDialect, PostMutation, PostRecord, PostStore, TaggingError, WriteTransaction,
    sqlite_connection,
};
use common::idempotency_key::IdempotencyKey;
use common::ids::{PostId, UserId};
use common::pagination::RowLimit;
use common::post_title::PostTitle;
use common::slug::Slug;
use common::tag::TagLabel;
use common::time::UtcInstant;

/// SQLite-backed post storage.
pub type SqlitePostStorage = PostStore<Sqlite>;

async fn fetch_post(
    conn: &mut sqlx::SqliteConnection,
    post_id: PostId,
) -> Result<PostRecord, sqlx::Error> {
    sqlx::query_as::<_, PostRecord>(
        "SELECT p.post_id, p.user_id, u.username, u.display_name, p.title, p.rendered_title, p.slug, p.body, p.format,
                p.rendered_html, p.created_at, p.updated_at, p.published_at, p.deleted_at,
                p.summary, p.timezone,
                COALESCE((
                    SELECT json_group_array(json_object(
                        'tag_id', t.tag_id, 'tag_slug', t.tag_slug, 'tag_display', pt.tag_display
                    ) ORDER BY t.tag_slug)
                    FROM post_tags pt JOIN tags t ON pt.tag_id = t.tag_id WHERE pt.post_id = p.post_id
                ), '[]') AS tags
         FROM posts p JOIN users u ON u.user_id = p.user_id WHERE p.post_id = $1",
    )
    .bind_storage(post_id)
    .fetch_one(&mut *conn)
    .await
}

#[async_trait]
impl PostDialect for Sqlite {
    const RESERVE_POST_ID_SQL: &'static str = "UPDATE post_id_allocator
         SET last_post_id = MAX(last_post_id, (SELECT COALESCE(MAX(post_id), 0) FROM posts)) + 1
         WHERE id = 1 RETURNING last_post_id";
    /// `ORDER BY t.tag_slug` is what makes [`PostRecord::tags`] slug-ordered
    /// (#772); `SQLite`'s default BINARY collation is already byte order, so no
    /// `COLLATE` is needed here. See [`PostDialect::TAGS_SUBQUERY`] for why the
    /// Postgres twin does need one, and keep the two in sync.
    const TAGS_SUBQUERY: &'static str = "COALESCE((SELECT json_group_array(json_object('tag_id', t.tag_id, 'tag_slug', t.tag_slug, 'tag_display', pt.tag_display) ORDER BY t.tag_slug) FROM post_tags pt JOIN tags t ON pt.tag_id = t.tag_id WHERE pt.post_id = p.post_id), '[]')";

    const MANAGED_AUDIENCES_SUBQUERY: &'static str = "COALESCE((SELECT json_group_array(json_object('target_kind', tk.name, 'audience_id', pa.audience_id) ORDER BY tk.name, pa.audience_id) FROM post_audiences pa JOIN target_kinds tk ON tk.kind_id = pa.target_kind_id WHERE pa.post_id = p.post_id), '[]')";

    const BULK_LOCK_SUFFIX: &'static str = "";

    const PERMALINK_DATE_CLAUSE: &'static str = "date(COALESCE(p.published_at, p.created_at)) = $3";

    const PERMALINK_ALIAS_DATE_CLAUSE: &'static str =
        "date(COALESCE(p.published_at, p.created_at)) = $2";

    const HISTORICAL_PERMALINK_DATE_CLAUSE: &'static str = "alias.permalink_date = $3";

    const HISTORICAL_ALIAS_SHADOW_DATE_CLAUSE: &'static str =
        "date(COALESCE(shadow.published_at, shadow.created_at)) = alias.permalink_date";

    const DELETE_POST_AUDIENCES: &'static str = "DELETE FROM post_audiences WHERE post_id = ?";

    // Bind order: post_id, audience_id, kind_name (matches `replace_post_audiences`).
    const INSERT_POST_AUDIENCE: &'static str = "INSERT INTO post_audiences \
         (post_id, audience_id, target_kind_id) \
         VALUES (?, ?, (SELECT kind_id FROM target_kinds WHERE name = ?))";

    const LIFECYCLE_STATE_SQL: &'static str =
        "SELECT user_id, deleted_at, published_at FROM posts WHERE post_id = $1";

    const PROJECTION_REFRESH_PROGRESS_SQL: &'static str = "SELECT version, cursor_post_id, completed FROM post_projection_refresh_progress WHERE id = 1";

    async fn fetch_lifecycle_post(
        conn: &mut <Self as sqlx::Database>::Connection,
        post_id: PostId,
    ) -> sqlx::Result<PostRecord> {
        fetch_post(conn, post_id).await
    }

    async fn lock_lifecycle_media_references(
        _conn: &mut <Self as sqlx::Database>::Connection,
        _post_id: PostId,
    ) -> sqlx::Result<()> {
        Ok(())
    }

    async fn lock_media_references(
        _conn: &mut <Self as sqlx::Database>::Connection,
        _media: &std::collections::BTreeSet<common::media::MediaRef>,
    ) -> sqlx::Result<()> {
        Ok(())
    }

    async fn lock_idempotency_mapping(
        conn: &mut <Self as sqlx::Database>::Connection,
        user_id: UserId,
        key: &IdempotencyKey,
    ) -> sqlx::Result<Option<PostId>> {
        // WriteScope starts SQLite mutations with BEGIN IMMEDIATE, so the
        // database writer lock serializes both present and absent mappings.
        sqlx::query_scalar("SELECT post_id FROM idempotency_keys WHERE user_id = $1 AND key = $2")
            .bind_storage(user_id)
            .bind_storage(key)
            .fetch_optional(&mut *conn)
            .await
    }

    const DELETE_POST_MEDIA: &'static str =
        "DELETE FROM post_media WHERE post_id = ? AND subject_kind = 'current' AND revision_id = 0";

    async fn publish_post(
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<Option<PostMutation>, sqlx::Error> {
        lifecycle::lifecycle_post::<Self>(
            transaction,
            post_id,
            user_id,
            lifecycle::PostLifecycleChange::Publish,
            now,
        )
        .await
    }

    async fn soft_delete_post(
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<Option<PostMutation>, sqlx::Error> {
        lifecycle::lifecycle_post::<Self>(
            transaction,
            post_id,
            user_id,
            lifecycle::PostLifecycleChange::SoftDelete,
            now,
        )
        .await
    }

    async fn bulk_mutate_posts(
        transaction: &mut WriteTransaction,
        user_id: UserId,
        snapshot: &crate::ManagementSelectionSnapshot,
        operation: &crate::BulkPostOperation,
        now: UtcInstant,
    ) -> Result<crate::BulkPostMutationEvidence, crate::BulkPostMutationError> {
        let connection = sqlite_connection(transaction)?;
        crate::posts::bulk::apply_bulk_post_operation::<Sqlite>(
            connection, user_id, snapshot, operation, now,
        )
        .await
    }

    async fn unpublish_post(
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        now: UtcInstant,
    ) -> Result<Option<PostMutation>, sqlx::Error> {
        lifecycle::lifecycle_post::<Self>(
            transaction,
            post_id,
            user_id,
            lifecycle::PostLifecycleChange::Unpublish,
            now,
        )
        .await
    }

    async fn set_post_tags(
        transaction: &mut WriteTransaction,
        post_id: PostId,
        user_id: UserId,
        desired: &[TagLabel],
    ) -> Result<(), TaggingError> {
        let connection = sqlite_connection(transaction)?;
        let post = sqlx::query_as::<_, (UserId, Option<common::time::UtcInstant>)>(
            "SELECT user_id, deleted_at FROM posts WHERE post_id = $1",
        )
        .bind_storage(post_id)
        .fetch_optional(&mut *connection)
        .await?;
        match post {
            None | Some((_, Some(_))) => return Err(TaggingError::PostNotFound),
            Some((owner, None)) if owner != user_id => return Err(TaggingError::Unauthorized),
            Some(_) => {}
        }
        let existing = sqlx::query_as::<_, PostTag>(tags::SELECT_POST_TAGS)
            .bind_storage(post_id)
            .fetch_all(&mut *connection)
            .await?;
        let diff = tags::post_tag_diff(&existing, desired);
        if diff.to_add.is_empty() && diff.to_remove.is_empty() {
            return Ok(());
        }
        let now = UtcInstant::now();
        lifecycle::capture_complete_post_revision::<Sqlite>(&mut *connection, post_id, now).await?;
        tags::apply_post_tag_diff::<Sqlite>(&mut *connection, post_id, diff).await?;
        sqlx::query(
            "UPDATE posts SET updated_at = $1, mutation_version = mutation_version + 1
             WHERE post_id = $2",
        )
        .bind_storage(now)
        .bind_storage(post_id)
        .execute(&mut *connection)
        .await?;
        Ok(())
    }

    async fn list_post_search_backfill_candidates(
        pool: &Pool<Self>,
        cursor: Option<PostId>,
        limit: RowLimit,
    ) -> sqlx::Result<Vec<(PostId, Option<PostTitle>, Slug, PostMutationVersion)>> {
        if let Some(cursor) = cursor {
            sqlx::query_as(
                "SELECT post_id, title, slug, mutation_version FROM posts
                 WHERE search_text IS NULL AND post_id > $1 ORDER BY post_id LIMIT $2",
            )
            .bind_storage(cursor)
            .bind_storage(limit)
            .fetch_all(pool)
            .await
        } else {
            sqlx::query_as(
                "SELECT post_id, title, slug, mutation_version FROM posts
                 WHERE search_text IS NULL ORDER BY post_id LIMIT $1",
            )
            .bind_storage(limit)
            .fetch_all(pool)
            .await
        }
    }

    async fn apply_post_search_backfill(
        pool: &Pool<Self>,
        candidates: &[PostSearchBackfillCandidate],
    ) -> sqlx::Result<()> {
        if candidates.is_empty() {
            return Ok(());
        }
        let mut query = QueryBuilder::<Sqlite>::new(
            "WITH backfill(post_id, mutation_version, search_text) AS (",
        );
        query.push_values(candidates, |mut values, candidate| {
            values
                .push_storage_bind(candidate.post_id)
                .push_storage_bind(candidate.mutation_version)
                .push_storage_bind(candidate.search_text.clone());
        });
        query.push(
            ") UPDATE posts SET search_text = (
                 SELECT b.search_text FROM backfill b WHERE b.post_id = posts.post_id
             )
             WHERE search_text IS NULL AND EXISTS (
                 SELECT 1 FROM backfill b
                 WHERE b.post_id = posts.post_id
                   AND b.mutation_version = posts.mutation_version
             )",
        );
        query.build().execute(pool).await?;
        Ok(())
    }

    async fn insert_post_media_rows(
        conn: &mut Self::Connection,
        rows: std::collections::BTreeSet<(
            PostId,
            common::media::MediaRef,
            common::media::MediaReferenceKind,
            common::media::MediaReferenceForm,
        )>,
    ) -> sqlx::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut query = QueryBuilder::<Sqlite>::new(
            "INSERT INTO post_media (post_id, source, sha256, filename, reference_kind, reference_form) ",
        );
        query.push_values(rows, |mut values, (post_id, media, kind, form)| {
            values
                .push_storage_bind(post_id)
                .push_storage_bind(media.source)
                .push_storage_bind(media.sha256)
                .push_storage_bind(media.filename)
                .push_storage_bind(kind)
                .push_storage_bind(form);
        });
        query.build().execute(&mut *conn).await?;
        Ok(())
    }

    async fn list_posts_referencing_media(
        pool: &Pool<Self>,
        user_id: UserId,
        media: &common::media::MediaRef,
        current_instance_id: &InstanceId,
        evidence: &MediaReferenceEvidence,
    ) -> sqlx::Result<Vec<PostId>> {
        let mut query = QueryBuilder::<Sqlite>::new(String::new());
        media::push_media_reference_evidence_cte(&mut query, evidence);
        query.push("SELECT DISTINCT pm.post_id");
        media::push_owner_media_reference_from_where(&mut query, user_id, media);
        media::push_live_media_reference_predicate(&mut query, current_instance_id);
        query.push(" ORDER BY pm.post_id");
        query.build_query_scalar::<PostId>().fetch_all(pool).await
    }
}
