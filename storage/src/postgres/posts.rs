use async_trait::async_trait;
use sqlx::{Pool, Postgres, QueryBuilder};

use crate::posts::{
    lifecycle,
    media::{self, MediaReferenceEvidence},
    search::{PostMutationVersion, PostSearchBackfillCandidate},
    tags::{self, PostTag},
};
use crate::sql::{QueryBuilderStorageExt, QueryStorageExt};
use crate::{
    InstanceId, PostDialect, PostMutation, PostRecord, PostStore, TaggingError, WriteTransaction,
    postgres_connection,
};
use common::idempotency_key::IdempotencyKey;
use common::ids::{PostId, UserId};
use common::pagination::RowLimit;
use common::post_title::PostTitle;
use common::slug::Slug;
use common::tag::TagLabel;
use common::time::UtcInstant;
/// Postgres-backed post storage.
pub type PostgresPostStorage = PostStore<Postgres>;

/// Loads the exact current-subject media identities whose revision copies must
/// serialize with media deletion and reclamation (ADR-0154).
async fn load_current_post_media_lock_set(
    connection: &mut sqlx::PgConnection,
    post_id: PostId,
) -> Result<std::collections::BTreeSet<common::media::MediaRef>, sqlx::Error> {
    Ok(sqlx::query_as::<
        _,
        (
            common::media::MediaSource,
            common::media::ContentHash,
            common::media::Filename,
        ),
    >(
        "SELECT source, sha256, filename FROM post_media
         WHERE post_id = $1 AND subject_kind = 'current' AND revision_id = 0",
    )
    .bind_storage(post_id)
    .fetch_all(connection)
    .await?
    .into_iter()
    .map(|(source, sha256, filename)| common::media::MediaRef {
        source,
        sha256,
        filename,
    })
    .collect())
}

async fn fetch_post(
    connection: &mut sqlx::PgConnection,
    post_id: PostId,
) -> Result<PostRecord, sqlx::Error> {
    sqlx::query_as::<_, PostRecord>(
        "SELECT p.post_id, p.user_id, u.username, u.display_name, p.title, p.rendered_title, p.slug, p.body, p.format,
                p.rendered_html, p.created_at, p.updated_at, p.published_at, p.deleted_at,
                p.summary, p.timezone,
                COALESCE((SELECT json_agg(json_build_object(
                    'tag_id', t.tag_id, 'tag_slug', t.tag_slug, 'tag_display', pt.tag_display
                ) ORDER BY t.tag_slug COLLATE \"C\") FROM post_tags pt
                JOIN tags t ON pt.tag_id = t.tag_id WHERE pt.post_id = p.post_id),
                '[]'::json)::text AS tags
         FROM posts p JOIN users u ON u.user_id = p.user_id WHERE p.post_id = $1",
    )
    .bind_storage(post_id)
    .fetch_one(&mut *connection)
    .await
}

#[async_trait]
impl PostDialect for Postgres {
    const RESERVE_POST_ID_SQL: &'static str =
        "SELECT nextval(pg_get_serial_sequence('posts', 'post_id'))";
    /// `ORDER BY t.tag_slug COLLATE "C"` is what makes [`PostRecord::tags`]
    /// slug-ordered (#772). The `COLLATE` is load-bearing — see
    /// [`PostDialect::TAGS_SUBQUERY`] for why — and must stay in sync with the
    /// `SQLite` twin.
    const TAGS_SUBQUERY: &'static str = "COALESCE((SELECT json_agg(json_build_object('tag_id', t.tag_id, 'tag_slug', t.tag_slug, 'tag_display', pt.tag_display) ORDER BY t.tag_slug COLLATE \"C\") FROM post_tags pt JOIN tags t ON pt.tag_id = t.tag_id WHERE pt.post_id = p.post_id), '[]'::json)::text";

    const MANAGED_AUDIENCES_SUBQUERY: &'static str = "COALESCE((SELECT json_agg(json_build_object('target_kind', tk.name, 'audience_id', pa.audience_id) ORDER BY tk.name COLLATE \"C\", pa.audience_id) FROM post_audiences pa JOIN target_kinds tk ON tk.kind_id = pa.target_kind_id WHERE pa.post_id = p.post_id), '[]'::json)::text";

    const BULK_LOCK_SUFFIX: &'static str = " FOR UPDATE OF p";

    const PERMALINK_DATE_CLAUSE: &'static str =
        "date(COALESCE(p.published_at, p.created_at) AT TIME ZONE 'UTC') = $3::date";

    const PERMALINK_ALIAS_DATE_CLAUSE: &'static str =
        "date(COALESCE(p.published_at, p.created_at) AT TIME ZONE 'UTC') = $2::date";

    const HISTORICAL_PERMALINK_DATE_CLAUSE: &'static str = "alias.permalink_date = $3::date";

    const HISTORICAL_ALIAS_SHADOW_DATE_CLAUSE: &'static str = "date(COALESCE(shadow.published_at, shadow.created_at) AT TIME ZONE 'UTC') = alias.permalink_date";

    const DELETE_POST_AUDIENCES: &'static str = "DELETE FROM post_audiences WHERE post_id = $1";

    // Bind order: post_id, audience_id, kind_name (matches `replace_post_audiences`).
    const INSERT_POST_AUDIENCE: &'static str = "INSERT INTO post_audiences \
         (post_id, audience_id, target_kind_id) \
         VALUES ($1, $2, (SELECT kind_id FROM target_kinds WHERE name = $3))";

    const LIFECYCLE_STATE_SQL: &'static str =
        "SELECT user_id, deleted_at, published_at FROM posts WHERE post_id = $1 FOR UPDATE";

    const PROJECTION_REFRESH_PROGRESS_SQL: &'static str = "SELECT version, cursor_post_id, completed FROM post_projection_refresh_progress WHERE id = 1 FOR UPDATE";

    async fn fetch_lifecycle_post(
        connection: &mut <Self as sqlx::Database>::Connection,
        post_id: PostId,
    ) -> sqlx::Result<PostRecord> {
        fetch_post(connection, post_id).await
    }

    async fn lock_lifecycle_media_references(
        connection: &mut <Self as sqlx::Database>::Connection,
        post_id: PostId,
    ) -> sqlx::Result<()> {
        let media = load_current_post_media_lock_set(&mut *connection, post_id).await?;
        Self::lock_media_references(connection, &media).await
    }

    async fn lock_media_references(
        conn: &mut <Self as sqlx::Database>::Connection,
        media: &std::collections::BTreeSet<common::media::MediaRef>,
    ) -> sqlx::Result<()> {
        let keys = media::media_advisory_lock_keys(media.iter().cloned());
        if keys.is_empty() {
            return Ok(());
        }
        for keys in keys.chunks(crate::sql::SET_OPERATION_BIND_BATCH) {
            let mut query =
                QueryBuilder::<Postgres>::new("SELECT pg_advisory_xact_lock(keys.lock_key) FROM (");
            query.push_values(keys, |mut row, key| {
                row.push_storage_bind(key);
            });
            query.push(") AS keys(lock_key) ORDER BY keys.lock_key");
            query.build().execute(&mut *conn).await?;
        }
        Ok(())
    }

    async fn lock_idempotency_mapping(
        conn: &mut <Self as sqlx::Database>::Connection,
        user_id: UserId,
        key: &IdempotencyKey,
    ) -> sqlx::Result<Option<PostId>> {
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind_storage(lifecycle::idempotency_advisory_lock_key(user_id, key))
            .execute(&mut *conn)
            .await?;
        sqlx::query_scalar(
            "SELECT post_id FROM idempotency_keys
             WHERE user_id = $1 AND key = $2
             FOR UPDATE",
        )
        .bind_storage(user_id)
        .bind_storage(key)
        .fetch_optional(&mut *conn)
        .await
    }

    const DELETE_POST_MEDIA: &'static str = "DELETE FROM post_media WHERE post_id = $1 AND subject_kind = 'current' AND revision_id = 0";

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
        let connection = postgres_connection(transaction)?;
        crate::posts::bulk::apply_bulk_post_operation::<Postgres>(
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
        let connection = postgres_connection(transaction)?;
        let post = sqlx::query_as::<_, (UserId, Option<common::time::UtcInstant>)>(
            "SELECT user_id, deleted_at FROM posts WHERE post_id = $1 FOR UPDATE",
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
        let media = load_current_post_media_lock_set(&mut *connection, post_id).await?;
        <Postgres as PostDialect>::lock_media_references(&mut *connection, &media).await?;
        let now = UtcInstant::now();
        lifecycle::capture_complete_post_revision::<Postgres>(&mut *connection, post_id, now)
            .await?;
        tags::apply_post_tag_diff::<Postgres>(&mut *connection, post_id, diff).await?;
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
        let mut query = QueryBuilder::<Postgres>::new(
            "WITH backfill(post_id, mutation_version, search_text) AS (",
        );
        query.push_values(candidates, |mut values, candidate| {
            values
                .push_storage_bind(candidate.post_id)
                .push_storage_bind(candidate.mutation_version)
                .push_storage_bind(candidate.search_text.clone());
        });
        query.push(
            ") UPDATE posts AS p SET search_text = b.search_text
             FROM backfill b
             WHERE p.post_id = b.post_id
               AND p.search_text IS NULL
               AND p.mutation_version = b.mutation_version",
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
        let mut query = QueryBuilder::<Postgres>::new(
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
        let mut query = QueryBuilder::<Postgres>::new(String::new());
        media::push_media_reference_evidence_cte(&mut query, evidence);
        query.push("SELECT DISTINCT pm.post_id");
        media::push_owner_media_reference_from_where(&mut query, user_id, media);
        media::push_live_media_reference_predicate(&mut query, current_instance_id);
        query.push(" ORDER BY pm.post_id");
        query.build_query_scalar::<PostId>().fetch_all(pool).await
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::{
        Backend, SeedUser, create_post_via_service, media_ref_for, media_url_for,
        set_post_tags_confirmed,
    };
    use common::test_support::{parse_post_body, parse_tag_label};
    use std::{sync::Arc, time::Duration};

    /// A tag mutation captures a complete revision, including current media. On
    /// `PostgreSQL` copy must wait for the ordinary media lock rather than
    /// racing a guarded delete or reclaim (ADR-0154).
    // guard:low-level-db — exercises a held PostgreSQL advisory lock directly
    #[tokio::test]
    async fn postgres_tag_revision_capture_waits_for_current_media_lock() {
        let env = Backend::Postgres.setup().await;
        let user = SeedUser::new()
            .seed(
                std::sync::Arc::clone(&env.users()),
                env.write_scope().clone(),
            )
            .await
            .user_id;
        let media = media_ref_for("tag-revision-lock.jpg");
        let post = create_post_via_service(
            env.posts().clone(),
            env.feed_events().clone(),
            env.write_scope().clone(),
            user,
            parse_post_body(&format!(
                "<img src=\"{}\">",
                media_url_for("tag-revision-lock.jpg")
            )),
        )
        .await;
        let held = env
            .base
            .pool()
            .lock_media_reference_for_write(&media)
            .await
            .expect("take the current media lock");
        let posts = Arc::clone(&env.posts());
        let write_scope = env.write_scope().clone();
        let mut tag_update = tokio::spawn(async move {
            set_post_tags_confirmed(
                &write_scope,
                posts,
                post,
                user,
                &[parse_tag_label("locked")],
            )
            .await
        });

        assert!(
            tokio::time::timeout(Duration::from_millis(300), &mut tag_update)
                .await
                .is_err(),
            "tag revision capture completed while its current media lock was held"
        );

        held.rollback()
            .await
            .expect("release the current media lock");
        tag_update
            .await
            .expect("tag update task panicked")
            .expect("tag update failed after lock release");
        assert_eq!(
            env.count_post_revisions(post)
                .await
                .expect("count captured revisions"),
            1,
            "the deferred tag mutation captures exactly one prior-state revision"
        );
    }
}
