//! Portable migration-contract coverage for upgrades that need to inspect both
//! the pre-migration and current schema on fresh databases.

/// Test-only old Collection cursor spelling, retained independently of the
/// current encoder so the physical comparison regression remains reproducible.
#[cfg(test)]
#[derive(macros::SqlxBridge)]
pub(crate) struct LegacyCollectionCursorText(String);

/// Raw fixture identities span the explicitly seeded tables, not domain keys.
#[cfg(test)]
#[derive(Debug, macros::SqlxBridge)]
struct InstantFixtureIdentity(String);

/// Physical `SQLite` instant text, deliberately not parsed or normalized.
#[cfg(test)]
#[derive(Debug, macros::SqlxBridge)]
struct PhysicalInstantText(String);

/// Native `PostgreSQL` timestamp bytes rendered as hex for exact comparison.
#[cfg(test)]
#[derive(Debug, macros::SqlxBridge)]
struct NativeInstantHex(String);

/// Table-qualified trigger/constraint name in an exact durability snapshot.
#[cfg(test)]
#[derive(Debug, macros::SqlxBridge)]
struct EnforcementFixtureName(String);

/// `SQLite`'s allocated page count for the fixture-only DDL capacity failure.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, macros::NumNewtype)]
#[num_newtype(inner = i64, min = 0, error = "page count must be nonnegative")]
struct FixturePageCount(i64);

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        EnforcementFixtureName, FixturePageCount, InstantFixtureIdentity, NativeInstantHex,
        PhysicalInstantText,
    };

    use crate::DbConnectOptions;
    use crate::code_migrations;
    use crate::posts::PostDialect;
    use crate::posts::search::{
        PostMutationVersion, PostSearchBackfillCandidate, StoredPostSearchText,
        backfill_post_search_projections,
    };
    use crate::sql::{QueryStorageExt, RowCount};
    use crate::subscriptions::CorruptSubscriberRef;
    use crate::test_support::{
        Backend, CloseablePool, PostgresDbGuard, PostgresTestConfig, backends, backends_matrix,
        sqlite_url, unique_postgres_url,
    };
    use common::ids::PostId;
    use common::visibility::SubscriberRef;

    use rstest::*;
    use rstest_reuse::*;
    use sqlx::migrate::{MigrateError, Migrator};
    use sqlx::{PgPool, SqlitePool};
    use tempfile::TempDir;

    /// The migration that creates the job queue.
    const JOB_QUEUE_MIGRATION: i64 = 55;

    /// Counts the feed regenerations a rebuild of rendered Posts enqueued.
    const FEED_REGENERATIONS: &str =
        "SELECT COUNT(*) FROM job_queue WHERE kind = 'feed.regenerate'";

    const SELECTED_INSTANT_FIXTURE_COLUMNS: &[(&str, &[&str])] = &[
        (
            "posts",
            &["created_at", "updated_at", "published_at", "deleted_at"],
        ),
        (
            "post_revisions",
            &[
                "created_at",
                "updated_at",
                "published_at",
                "deleted_at",
                "captured_at",
            ],
        ),
        ("sessions", &["created_at", "last_used_at"]),
        ("invites", &["created_at", "expires_at", "used_at"]),
        (
            "email_verifications",
            &["created_at", "expires_at", "used_at"],
        ),
        ("password_resets", &["created_at", "expires_at", "used_at"]),
        ("media", &["created_at"]),
        ("idempotency_keys", &["created_at"]),
        (
            "feed_events",
            &[
                "next_attempt_at",
                "claimed_at",
                "terminal_at",
                "created_at",
                "regenerated_at",
                "pinged_at",
            ],
        ),
        (
            "feed_cache",
            &["representation_modified_at", "generated_at"],
        ),
        ("passkey_credentials", &["created_at", "last_used_at"]),
        (
            "passkey_registration_ceremonies",
            &["expires_at", "claimed_at"],
        ),
        (
            "passkey_authentication_ceremonies",
            &["expires_at", "claimed_at"],
        ),
    ];

    static SQLITE_MIGRATOR: Migrator = sqlx::migrate!("./migrations/sqlite");
    static POSTGRES_MIGRATOR: Migrator = sqlx::migrate!("./migrations/postgres");

    #[apply(backends)]
    #[tokio::test]
    async fn session_kind_upgrade_preserves_legacy_rows_as_unknown(#[case] backend: Backend) {
        let database = MigrationDatabase::new(backend).await;
        database.migrate_to(51).await.unwrap();
        crate::with_closeable_pool!(&database.pool, pool, {
            sqlx::query("INSERT INTO users (username, password_hash, created_at) VALUES ('legacyuser', 'hash', CURRENT_TIMESTAMP)")
                .execute(pool).await.unwrap();
            sqlx::query("INSERT INTO sessions (token_hash, user_id, label, created_at, last_used_at) VALUES ('legacyhash', (SELECT user_id FROM users WHERE username = 'legacyuser'), 'Browser', '2020-01-01T00:00:00Z', '2020-01-02T00:00:00Z')")
                .execute(pool).await.unwrap();
        });
        database.migrate_current().await.unwrap();
        crate::with_closeable_pool!(&database.pool, pool, {
            let (kind, label, created, used): (crate::SessionKind, String, common::time::UtcInstant, common::time::UtcInstant) = sqlx::query_as("SELECT kind, label, created_at, last_used_at FROM sessions WHERE token_hash = 'legacyhash'")
                .fetch_one(pool).await.unwrap();
            assert_eq!(kind, crate::SessionKind::Unknown);
            assert_eq!(label, "Browser");
            assert_eq!(created, "2020-01-01T00:00:00Z".parse().unwrap());
            assert_eq!(used, "2020-01-02T00:00:00Z".parse().unwrap());
            assert!(
                sqlx::query("UPDATE sessions SET kind = 'invalid'")
                    .execute(pool)
                    .await
                    .is_err()
            );
        });
    }

    #[apply(backends)]
    #[tokio::test]
    async fn publication_timezone_upgrade_backfills_posts_and_prior_revisions(
        #[case] backend: Backend,
    ) {
        let database = MigrationDatabase::new(backend).await;
        database.migrate_to(52).await.unwrap();
        crate::with_closeable_pool!(&database.pool, pool, {
            sqlx::query("INSERT INTO users (username, password_hash, created_at) VALUES ('tzlegacy', 'hash', CURRENT_TIMESTAMP)").execute(pool).await.unwrap();
            sqlx::query("INSERT INTO posts (user_id, slug, body, format, rendered_html, created_at, updated_at, published_at) SELECT user_id, 'legacy-zone', 'body', 'markdown', '<p>body</p>', '2020-01-01T00:00:00Z', '2020-01-02T00:00:00Z', '2020-01-03T00:00:00Z' FROM users WHERE username = 'tzlegacy'").execute(pool).await.unwrap();
            sqlx::query("INSERT INTO post_revisions (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at, captured_at) SELECT post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at, updated_at FROM posts").execute(pool).await.unwrap();
        });
        let fallback_rows = match &database.pool {
            CloseablePool::Sqlite(pool) => crate::sqlite::publication_timezone_fallback_rows(pool)
                .await
                .unwrap(),
            CloseablePool::Postgres(pool) => {
                crate::postgres::publication_timezone_fallback_rows(pool)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(fallback_rows, 2);
        database.migrate_current().await.unwrap();
        let remaining = match &database.pool {
            CloseablePool::Sqlite(pool) => crate::sqlite::publication_timezone_fallback_rows(pool)
                .await
                .unwrap(),
            CloseablePool::Postgres(pool) => {
                crate::postgres::publication_timezone_fallback_rows(pool)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            remaining, 0,
            "subsequent starts must not report migrated rows again"
        );
        crate::with_closeable_pool!(&database.pool, pool, {
            for table in ["posts", "post_revisions"] {
                let sql = format!("SELECT timezone, published_at FROM {table}");
                let (zone, at): (String, common::time::UtcInstant) =
                    sqlx::query_as(sqlx::AssertSqlSafe(sql))
                        .fetch_one(pool)
                        .await
                        .unwrap();
                assert_eq!(zone, "UTC");
                assert_eq!(at, "2020-01-03T00:00:00Z".parse().unwrap());
            }
        });
    }

    // This deliberately starts before 0041 and leaves the real rendering queue
    // pending: enforcement must not run until those old writers have finished.
    #[apply(backends_matrix)]
    #[case::pre_0041(40)]
    #[case::immediately_preceding(53)]
    #[tokio::test]
    async fn canonical_instants_upgrade_rebuilds_legacy_posts_before_enforcement(
        backend: Backend,
        #[case] version: i64,
    ) {
        use crate::posts::CollectionCursor;
        use common::ids::UserId;
        use common::pagination::RowLimit;
        use common::time::UtcInstant;

        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(version).await.unwrap();
        let identity_override = match backend {
            Backend::Sqlite => "",
            Backend::Postgres => "OVERRIDING SYSTEM VALUE",
        };
        let user_sql = format!(
            "INSERT INTO users (user_id, username, password_hash, created_at) {identity_override} VALUES (1, 'instant-author', 'hash', CURRENT_TIMESTAMP)"
        );
        let posts_sql = format!("INSERT INTO posts (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at) {identity_override} VALUES
            (5, 1, 'five', 'changed rendering', 'markdown', '<p>stale</p>', '2005-01-02T01:59:00+00:00', '2026-09-25T12:00:25Z', '2005-01-02T01:59:00+00:00'),
            (266, 1, 'older', 'older', 'markdown', '<p>older</p>', '2005-01-02T01:59:00Z', '2026-09-24T12:00:25Z', NULL)");
        crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query(sqlx::AssertSqlSafe(user_sql))
                .execute(pool)
                .await
                .unwrap();
            sqlx::query(sqlx::AssertSqlSafe(posts_sql))
                .execute(pool)
                .await
                .unwrap();
        });
        db.pool.execute("INSERT INTO post_audiences (post_id, target_kind_id, audience_id) SELECT 5, kind_id, NULL FROM target_kinds WHERE name = 'public'").await.unwrap();
        db.migrate_current().await.unwrap();
        let cursor = CollectionCursor {
            updated_at: "2026-09-25T12:00:25Z".parse::<UtcInstant>().unwrap(),
            post_id: PostId::from(6),
        };
        // Reproduce the human's old bound spelling even after the encoder is
        // fixed; 266's older timestamp is a controlled fixture, not production data.
        let old_sql = match backend {
            Backend::Sqlite => {
                "SELECT post_id FROM posts WHERE (updated_at, post_id) < ($1, $2) ORDER BY updated_at DESC, post_id DESC"
            }
            Backend::Postgres => {
                "SELECT post_id FROM posts WHERE (updated_at, post_id) < ($1::timestamptz, $2) ORDER BY updated_at DESC, post_id DESC"
            }
        };
        let old: Vec<i64> = crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query_scalar(old_sql)
                .bind_storage(super::LegacyCollectionCursorText(
                    "2026-09-25T12:00:25+00:00".into(),
                ))
                .bind_storage(cursor.post_id)
                .fetch_all(pool)
                .await
                .unwrap()
        });
        match backend {
            Backend::Sqlite => {
                assert_eq!(old, [266]);
                assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'canonical_instants_v1_*'").await.unwrap(), 0);
            }
            Backend::Postgres => assert_eq!(old, [5, 266]),
        }
        let queued = db
            .pool
            .string_quintuples(
                "SELECT operation, '', '', '', '' FROM pending_code_migrations ORDER BY queue_id",
            )
            .await
            .unwrap();
        assert!(
            queued[..queued.len() - 1]
                .iter()
                .any(|row| row.0 == "rebuild_rendered_posts")
        );
        assert_eq!(queued.last().unwrap().0, "normalize_comparable_instants_v1");
        db.drain_pending_code_migrations().await;
        let row = crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query_as::<_, (String, UtcInstant, UtcInstant, String, i64)>("SELECT rendered_html, updated_at, created_at, timezone, mutation_version FROM posts WHERE post_id = 5").fetch_one(pool).await.unwrap()
        });
        assert_eq!(
            row,
            (
                "<p>changed rendering</p>\n".into(),
                cursor.updated_at,
                "2005-01-02T01:59:00Z".parse().unwrap(),
                "UTC".into(),
                1
            )
        );
        assert_eq!(db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(), 6);
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0
        );
        let factory = match &db.pool {
            CloseablePool::Sqlite(pool) => {
                assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM job_queue WHERE kind = 'feed.regenerate' AND length(created_at) = 30 AND length(next_attempt_at) = 30").await.unwrap(), 6);
                assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'canonical_instants_v1_*'").await.unwrap(), 26);
                assert_eq!(
                    db.pool
                        .string_quintuples(
                            "SELECT updated_at, created_at, '', '', '' FROM posts WHERE post_id = 5"
                        )
                        .await
                        .unwrap(),
                    [(
                        "2026-09-25T12:00:25.000000000Z".into(),
                        "2005-01-02T01:59:00.000000000Z".into(),
                        String::new(),
                        String::new(),
                        String::new()
                    )]
                );
                crate::StorageFactory::sqlite(pool.clone())
            }
            CloseablePool::Postgres(pool) => {
                assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM pg_constraint WHERE conname LIKE 'canonical_instants_v1_%'").await.unwrap(), 13);
                crate::StorageFactory::postgres(pool.clone())
            }
        };
        let posts = factory
            .posts()
            .list_collection_by_user(UserId::from(1), Some(&cursor), RowLimit::at_most(10))
            .await
            .unwrap();
        assert_eq!(
            posts.iter().map(|p| p.post_id).collect::<Vec<_>>(),
            [PostId::from(5), PostId::from(266)]
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn canonical_instants_enforcement_rejects_invalid_sql_writes(#[case] backend: Backend) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_current().await.unwrap();
        db.drain_pending_code_migrations().await;
        db.pool.execute("INSERT INTO users (username, password_hash, created_at) VALUES ('raw-instants', 'hash', CURRENT_TIMESTAMP)").await.unwrap();
        db.pool.execute("INSERT INTO posts (user_id, slug, body, format, rendered_html, created_at, updated_at) SELECT user_id, 'raw', 'body', 'markdown', '<p>body</p>', '0001-01-01T00:00:00.000000000Z', '9999-12-30T22:00:00.999999000Z' FROM users WHERE username = 'raw-instants'").await.unwrap();
        let invalid: &[&str] = match backend {
            Backend::Sqlite => &[
                "'2026-09-25T12:00:25Z'",
                "'2026-09-25T12:00:25.000000000+00:00'",
                "'0000-12-31T23:59:59.999999999Z'",
                "'9999-12-30T22:00:01.000000000Z'",
                "'2025-02-29T00:00:00.000000000Z'",
                "'1900-02-29T00:00:00.000000000Z'",
                "'2026-04-31T00:00:00.000000000Z'",
                "'2026-00-01T00:00:00.000000000Z'",
                "'2026-01-00T00:00:00.000000000Z'",
                "'2026-01-01T24:00:00.000000000Z'",
                "'2026-01-01T00:60:00.000000000Z'",
                "'2026-01-01T00:00:60.000000000Z'",
                "'２０２６-01-01T00:00:00.000000000Z'",
                "0",
                "2440587.5",
                "x'00'",
                "NULL",
            ],
            Backend::Postgres => &[
                "'-infinity'",
                "'infinity'",
                "'0001-01-01T00:00:00Z'::timestamptz - INTERVAL '1 microsecond'",
                "'9999-12-30T22:00:01Z'",
                "'2025-02-29T00:00:00Z'",
                "NULL",
            ],
        };
        for expression in invalid {
            let sql = format!("UPDATE posts SET updated_at = {expression} WHERE slug = 'raw'");
            let result = crate::with_closeable_pool!(&db.pool, pool, {
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(pool)
                    .await
                    .map(|_| ())
            });
            assert!(result.is_err(), "admitted {expression}");
        }
        let leap = match backend {
            Backend::Sqlite => {
                "UPDATE posts SET updated_at = '2000-02-29T23:59:59.000000001Z' WHERE slug = 'raw'"
            }
            Backend::Postgres => {
                "UPDATE posts SET updated_at = '2000-02-29T23:59:59.000001Z' WHERE slug = 'raw'"
            }
        };
        db.pool.execute(leap).await.unwrap();
        if matches!(backend, Backend::Sqlite) {
            assert!(
                db.pool
                    .execute("INSERT INTO feed_events (feed_url) VALUES ('/feed.atom')")
                    .await
                    .is_err(),
                "incompatible historical defaults must reject raw omission"
            );
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn canonical_instants_reuses_full_enforcement_and_rejects_completed_missing_sets(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_current().await.unwrap();
        db.drain_pending_code_migrations().await;
        db.pool.execute("INSERT INTO pending_code_migrations (operation) VALUES ('normalize_comparable_instants_v1')").await.unwrap();
        db.drain_pending(&|| Ok(()))
            .await
            .expect("an identical full set must be reusable");
        let drop_one = match backend {
            Backend::Sqlite => "DROP TRIGGER canonical_instants_v1_posts_insert",
            Backend::Postgres => "ALTER TABLE posts DROP CONSTRAINT canonical_instants_v1_posts",
        };
        db.pool.execute(drop_one).await.unwrap();
        assert!(
            crate::open_existing_database(&db.options, &crate::StorageRuntimeConfig::default())
                .await
                .is_err(),
            "completed normalization cannot admit a missing enforcement definition"
        );
        db.pool.execute("INSERT INTO pending_code_migrations (operation) VALUES ('normalize_comparable_instants_v1')").await.unwrap();
        assert!(
            db.drain_pending(&|| Ok(())).await.is_err(),
            "pending work cannot repair a partial set"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn canonical_instants_legacy_restore_backfills_distinct_passkey_handles(
        #[case] backend: Backend,
    ) {
        let source = MigrationDatabase::new(backend).await;
        source.migrate_current().await.unwrap();
        source.drain_pending_code_migrations().await;
        source.pool.execute("INSERT INTO users (username, password_hash, created_at) VALUES ('legacy-one', 'hash', CURRENT_TIMESTAMP), ('legacy-two', 'hash', CURRENT_TIMESTAMP)").await.unwrap();
        crate::with_closeable_pool!(&source.pool, pool, {
            crate::instance_identity::ensure(pool).await.unwrap();
        });
        let backup = TempDir::new().unwrap();
        std::fs::create_dir(backup.path().join("db")).unwrap();
        let mut manifest = source.export_fixture(backup.path()).await;
        manifest.format_version = crate::backup::LEGACY_BACKUP_FORMAT_VERSION;
        manifest
            .tables
            .retain(|table| table != "passkey_user_handles");
        let target = MigrationDatabase::new(backend).await;
        target.migrate_current().await.unwrap();
        target.drain_pending_code_migrations().await;
        let report = target
            .restore_fixture(backup.path(), &manifest)
            .await
            .unwrap();
        assert!(report.is_empty());
        let users = crate::with_closeable_pool!(&target.pool, pool, {
            sqlx::query_scalar::<_, common::ids::UserId>(
                "SELECT user_id FROM users ORDER BY user_id",
            )
            .fetch_all(pool)
            .await
            .unwrap()
        });
        assert_eq!(users.len(), 2);
        let factory = match &target.pool {
            CloseablePool::Sqlite(pool) => crate::StorageFactory::sqlite(pool.clone()),
            CloseablePool::Postgres(pool) => crate::StorageFactory::postgres(pool.clone()),
        };
        let passkeys = factory.passkeys();
        let first = passkeys.user_handle(users[0]).await.unwrap().unwrap();
        let second = passkeys.user_handle(users[1]).await.unwrap().unwrap();
        assert_ne!(first, second);
        assert_eq!(passkeys.user_handle(users[0]).await.unwrap(), Some(first));
    }

    #[apply(backends_matrix)]
    #[case::same_backend_pending_absent(false, false)]
    #[case::same_backend_pending_full(false, true)]
    #[case::opposite_backend_pending_absent(true, false)]
    #[case::opposite_backend_pending_full(true, true)]
    #[tokio::test]
    async fn canonical_instants_portable_restore_validates_pending_targets_before_native_binding(
        backend: Backend,
        #[case] opposite: bool,
        #[case] initialized: bool,
    ) {
        use common::time::UtcInstant;
        let source = MigrationDatabase::new(backend).await;
        source.migrate_current().await.unwrap();
        source.drain_pending_code_migrations().await;
        source.pool.execute("INSERT INTO users (username, password_hash, created_at) VALUES ('portable-instant', 'hash', CURRENT_TIMESTAMP)").await.unwrap();
        let instant: UtcInstant = "1999-12-31T23:59:59.123456700Z".parse().unwrap();
        crate::with_closeable_pool!(&source.pool, pool, {
            crate::instance_identity::ensure(pool).await.unwrap();
            sqlx::query("INSERT INTO posts (user_id, slug, body, format, rendered_html, created_at, updated_at) SELECT user_id, 'portable', 'body', 'markdown', '<p>body</p>', $1, $1 FROM users WHERE username = 'portable-instant'").bind_storage(instant).execute(pool).await.unwrap();
        });
        source.pool.execute("INSERT INTO pending_code_migrations (operation) VALUES ('normalize_comparable_instants_v1')").await.unwrap();
        let backup = TempDir::new().unwrap();
        std::fs::create_dir(backup.path().join("db")).unwrap();
        let manifest = match &source.pool {
            CloseablePool::Sqlite(pool) => crate::sqlite::backup::export_database(
                pool,
                backup.path(),
                crate::BackupMode::Directory,
            )
            .await
            .unwrap(),
            CloseablePool::Postgres(pool) => crate::postgres::backup::export_database(
                pool,
                backup.path(),
                crate::BackupMode::Directory,
            )
            .await
            .unwrap(),
        };
        let post_path = backup.path().join("db/posts.ndjson");
        let raw = std::fs::read_to_string(&post_path).unwrap();
        let original: serde_json::Value = serde_json::from_str(raw.trim()).unwrap();
        let source_text = match backend {
            Backend::Sqlite => "1999-12-31T23:59:59.123456700Z",
            Backend::Postgres => "1999-12-31T23:59:59.123457000Z",
        };
        assert_eq!(
            original["updated_at"], source_text,
            "PG export must use the common canonical formatter without inventing lost ns"
        );
        assert!(original["published_at"].is_null());
        let target_backend = match (backend, opposite) {
            (Backend::Sqlite, true) => Backend::Postgres,
            (Backend::Postgres, true) => Backend::Sqlite,
            (backend, false) => backend,
        };
        let mut target = MigrationDatabase::new(target_backend).await;
        target.migrate_current().await.unwrap();
        if initialized {
            target.drain_pending_code_migrations().await;
        }
        // Fixture DDL mutations and preflight share one physical schema cache;
        // concurrent/stale pooled schema caches are not the admission contract.
        target.reopen_durability_pool().await;
        target
            .restore_fixture(backup.path(), &manifest)
            .await
            .unwrap();
        assert_eq!(target.pool.scalar_i64("SELECT COUNT(*) FROM pending_code_migrations WHERE operation = 'normalize_comparable_instants_v1'").await.unwrap(), 1, "import must not consume queued work");
        let expected: UtcInstant = match target_backend {
            Backend::Postgres => "1999-12-31T23:59:59.123457000Z",
            Backend::Sqlite => source_text,
        }
        .parse()
        .unwrap();
        let restored = crate::with_closeable_pool!(&target.pool, pool, {
            sqlx::query_scalar::<_, UtcInstant>(
                "SELECT updated_at FROM posts WHERE slug = 'portable'",
            )
            .fetch_one(pool)
            .await
            .unwrap()
        });
        assert_eq!(restored, expected);
        for invalid in [
            serde_json::json!("1999-12-31T23:59:59.123457+00:00"),
            serde_json::json!("0000-12-31T23:59:59.000000000Z"),
            serde_json::json!("2025-02-29T00:00:00.000000000Z"),
            serde_json::json!(2_440_587.5),
            serde_json::Value::Null,
        ] {
            let mut row = original.clone();
            row["updated_at"] = invalid.clone();
            std::fs::write(
                &post_path,
                format!("{}\n", serde_json::to_string(&row).unwrap()),
            )
            .unwrap();
            assert!(
                target
                    .restore_fixture(backup.path(), &manifest)
                    .await
                    .is_err(),
                "restore admitted {invalid} on pending target"
            );
            let after = crate::with_closeable_pool!(&target.pool, pool, {
                sqlx::query_scalar::<_, UtcInstant>(
                    "SELECT updated_at FROM posts WHERE slug = 'portable'",
                )
                .fetch_one(pool)
                .await
                .unwrap()
            });
            assert_eq!(
                after, expected,
                "rejected restore must preserve durable prior rows"
            );
        }
        std::fs::write(&post_path, raw).unwrap();
        if initialized {
            target
                .pool
                .execute(match target_backend {
                    Backend::Sqlite => "DROP TRIGGER canonical_instants_v1_posts_insert",
                    Backend::Postgres => {
                        "ALTER TABLE posts DROP CONSTRAINT canonical_instants_v1_posts"
                    }
                })
                .await
                .unwrap();
            let error = target
                .restore_fixture(backup.path(), &manifest)
                .await
                .expect_err("restore must refuse a partial target set");
            assert!(
                error.to_string().contains("incomplete comparable-instant"),
                "{error}"
            );
        }
        target.pool.execute(match target_backend {
            Backend::Sqlite => "CREATE TRIGGER canonical_instants_v1_posts_insert BEFORE INSERT ON posts BEGIN SELECT RAISE(ABORT, 'different definition'); END",
            Backend::Postgres => "ALTER TABLE posts ADD CONSTRAINT canonical_instants_v1_posts CHECK (TRUE)",
        }).await.unwrap();
        let error = target
            .restore_fixture(backup.path(), &manifest)
            .await
            .expect_err(
                "restore must refuse different target DDL, regardless of imported queue rows",
            );
        assert!(
            error.to_string().contains("different comparable-instant"),
            "{error}"
        );
        for table in [
            "posts",
            "post_revisions",
            "sessions",
            "invites",
            "email_verifications",
            "password_resets",
            "media",
            "idempotency_keys",
            "feed_events",
            "feed_cache",
            "passkey_credentials",
            "passkey_registration_ceremonies",
            "passkey_authentication_ceremonies",
        ] {
            let statements = match target_backend {
                Backend::Sqlite => vec![
                    format!("DROP TRIGGER IF EXISTS canonical_instants_v1_{table}_insert"),
                    format!("DROP TRIGGER IF EXISTS canonical_instants_v1_{table}_update"),
                ],
                Backend::Postgres => vec![format!(
                    "ALTER TABLE {table} DROP CONSTRAINT IF EXISTS canonical_instants_v1_{table}"
                )],
            };
            for sql in statements {
                crate::with_closeable_pool!(&target.pool, pool, {
                    sqlx::query(sqlx::AssertSqlSafe(sql))
                        .execute(pool)
                        .await
                        .unwrap();
                });
            }
        }
        target.pool.execute("DELETE FROM pending_code_migrations WHERE operation = 'normalize_comparable_instants_v1'").await.unwrap();
        let error = target
            .restore_fixture(backup.path(), &manifest)
            .await
            .expect_err(
                "an incoming pending queue cannot excuse missing completed target enforcement",
            );
        assert!(
            error.to_string().contains("incomplete comparable-instant"),
            "{error}"
        );
        let after = crate::with_closeable_pool!(&target.pool, pool, {
            sqlx::query_scalar::<_, UtcInstant>(
                "SELECT updated_at FROM posts WHERE slug = 'portable'",
            )
            .fetch_one(pool)
            .await
            .unwrap()
        });
        assert_eq!(after, expected);
    }

    #[apply(backends_matrix)]
    #[case::malformed_text("'broken'", "'infinity'")]
    #[case::unsupported_blob("x'00'", "'-infinity'")]
    #[case::julian_zero("0", "'10000-01-01T00:00:00Z'")]
    #[tokio::test]
    async fn canonical_instants_invalid_legacy_cells_identify_rows_and_rollback_all_tables(
        backend: Backend,
        #[case] sqlite_cell: &str,
        #[case] postgres_cell: &str,
    ) {
        let mut db = MigrationDatabase::new(backend).await;
        db.migrate_to(53).await.unwrap();
        db.drain_pending_code_migrations().await;
        db.pool.execute("INSERT INTO users (username, password_hash, created_at) VALUES ('invalid-legacy', 'hash', CURRENT_TIMESTAMP)").await.unwrap();
        db.pool.execute("INSERT INTO posts (user_id, slug, body, format, rendered_html, created_at, updated_at) SELECT user_id, 'legacy', 'body', 'markdown', '<p>body</p>', '2005-01-02T01:59:00Z', '2005-01-02T01:59:00Z' FROM users WHERE username = 'invalid-legacy'").await.unwrap();
        let cell = match backend {
            Backend::Sqlite => sqlite_cell,
            Backend::Postgres => postgres_cell,
        };
        let sql = format!(
            "INSERT INTO feed_events (feed_url, next_attempt_at, created_at) VALUES ('/feed.atom', '2005-01-02T01:59:00Z', {cell})"
        );
        crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(pool)
                .await
                .unwrap();
        });
        db.migrate_current().await.unwrap();
        let error = db
            .drain_pending(&|| Ok(()))
            .await
            .expect_err("invalid legacy cell must block normalization");
        let diagnostic = error.to_string();
        db.reopen_durability_pool().await;
        assert!(diagnostic.contains("feed_events"), "{diagnostic}");
        if matches!(backend, Backend::Sqlite) {
            assert!(
                diagnostic.contains("created_at") && diagnostic.contains("rowid=1"),
                "{diagnostic}"
            );
            assert_eq!(
                db.pool
                    .string_quintuples(
                        "SELECT updated_at, '', '', '', '' FROM posts WHERE slug = 'legacy'"
                    )
                    .await
                    .unwrap()[0]
                    .0,
                "2005-01-02T01:59:00Z",
                "a later bad table rolls back earlier normalized rows"
            );
            assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'canonical_instants_v1_*'").await.unwrap(), 0);
        } else {
            assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM pg_constraint WHERE left(conname,22) = 'canonical_instants_v1_'").await.unwrap(), 0);
        }
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM pending_code_migrations WHERE operation = 'normalize_comparable_instants_v1'").await.unwrap(), 1);
        db.pool
            .execute("UPDATE feed_events SET created_at = '2005-01-02T01:59:00Z'")
            .await
            .unwrap();
        db.drain_pending_code_migrations().await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn canonical_instants_rejected_commit_discards_transaction_and_reopens_old_state(
        #[case] backend: Backend,
    ) {
        let mut db = MigrationDatabase::normalization_durability_fixture(backend).await;
        db.pool
            .execute("CREATE TABLE commit_parent (id INTEGER PRIMARY KEY)")
            .await
            .unwrap();
        db.pool.execute("CREATE TABLE commit_child (parent_id INTEGER REFERENCES commit_parent(id) DEFERRABLE INITIALLY DEFERRED)").await.unwrap();
        match backend {
            Backend::Sqlite => db.pool.execute("CREATE TRIGGER reject_normalization_commit AFTER DELETE ON pending_code_migrations WHEN OLD.operation = 'normalize_comparable_instants_v1' BEGIN INSERT INTO commit_child VALUES (1); END").await.unwrap(),
            Backend::Postgres => {
                db.pool.execute("CREATE FUNCTION reject_normalization_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO commit_child VALUES (1); RETURN OLD; END; $$").await.unwrap();
                db.pool.execute("CREATE TRIGGER reject_normalization_commit AFTER DELETE ON pending_code_migrations FOR EACH ROW WHEN (OLD.operation = 'normalize_comparable_instants_v1') EXECUTE FUNCTION reject_normalization_commit()").await.unwrap();
            }
        }
        let error = db
            .drain_pending(&|| Ok(()))
            .await
            .expect_err("deferred FK must reject the actual COMMIT");
        assert!(
            error.to_string().to_lowercase().contains("foreign key"),
            "{error}"
        );
        // A single-connection fixture makes returning an open transaction to the
        // pool observable, rather than letting another idle connection hide it.
        crate::with_closeable_pool!(&db.pool, pool, {
            let mut connection = pool.acquire().await.unwrap();
            sqlx::query("BEGIN")
                .execute(&mut *connection)
                .await
                .expect("failed COMMIT connection must be discarded, not pooled transactionally");
            sqlx::query("ROLLBACK")
                .execute(&mut *connection)
                .await
                .unwrap();
        });
        db.reopen_durability_pool().await;
        db.assert_normalization_durable_state(false).await;
        let drop_trigger = match backend {
            Backend::Sqlite => "DROP TRIGGER reject_normalization_commit",
            Backend::Postgres => {
                "DROP TRIGGER reject_normalization_commit ON pending_code_migrations"
            }
        };
        db.pool.execute(drop_trigger).await.unwrap();
        db.drain_pending_code_migrations().await;
        db.reopen_durability_pool().await;
        db.assert_normalization_durable_state(true).await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn canonical_instants_commit_acknowledgment_returns_completed_state(
        #[case] backend: Backend,
    ) {
        let mut db = MigrationDatabase::normalization_durability_fixture(backend).await;
        let pause = code_migrations::CommitPause::new(true);
        let task = db.spawn_paused_drain(std::sync::Arc::clone(&pause));
        pause.reached.notified().await;
        pause.resume.notify_one();
        task.await.unwrap().unwrap();
        db.reopen_durability_pool().await;
        db.assert_normalization_durable_state(true).await;
    }

    #[apply(backends_matrix)]
    #[case::cancel_before_commit(false)]
    #[case::suppress_ack_after_commit(true)]
    #[tokio::test]
    async fn canonical_instants_cancel_and_lost_ack_reconcile_from_physical_state(
        backend: Backend,
        #[case] committed: bool,
    ) {
        let mut db = MigrationDatabase::normalization_durability_fixture(backend).await;
        let pause = code_migrations::CommitPause::new(committed);
        let task = db.spawn_paused_drain(std::sync::Arc::clone(&pause));
        pause.reached.notified().await;
        task.abort();
        assert!(
            task.await.unwrap_err().is_cancelled(),
            "caller intentionally has no successful acknowledgment"
        );
        db.reopen_durability_pool().await;
        db.assert_normalization_durable_state(committed).await;
        if !committed {
            db.drain_pending_code_migrations().await;
            db.reopen_durability_pool().await;
            db.assert_normalization_durable_state(true).await;
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn canonical_instants_normalizes_every_selected_table_without_domain_mutations(
        #[case] backend: Backend,
    ) {
        use common::time::UtcInstant;
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(53).await.unwrap();
        db.drain_pending_code_migrations().await;
        let t = "1969-12-31T23:59:59.123456789+00:00";
        let inserts = db.seed_comparable_population().await;
        let index_sql = match backend {
            Backend::Sqlite => {
                "SELECT name, sql, '', '', '' FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL ORDER BY name"
            }
            Backend::Postgres => {
                "SELECT indexname, indexdef, '', '', '' FROM pg_indexes WHERE schemaname = 'public' ORDER BY indexname"
            }
        };
        let indexes = db.pool.string_quintuples(index_sql).await.unwrap();
        let user_before = db.pool.string_quintuples("SELECT CAST(created_at AS TEXT), '', '', '', '' FROM users WHERE username = 'population'").await.unwrap();
        db.migrate_to(54).await.unwrap();
        db.drain_pending_code_migrations().await;
        assert_eq!(
            db.pool.string_quintuples(index_sql).await.unwrap(),
            indexes,
            "normalization must preserve every existing index"
        );
        assert_eq!(db.pool.string_quintuples("SELECT CAST(created_at AS TEXT), '', '', '', '' FROM users WHERE username = 'population'").await.unwrap(), user_before, "unselected descriptive timestamps remain physically unchanged");
        let expected: UtcInstant = match backend {
            Backend::Sqlite => "1969-12-31T23:59:59.123456789Z",
            Backend::Postgres => "1969-12-31T23:59:59.123457000Z",
        }
        .parse()
        .unwrap();
        for (table, columns) in SELECTED_INSTANT_FIXTURE_COLUMNS {
            let count = crate::with_closeable_pool!(&db.pool, pool, {
                sqlx::query_scalar::<_, RowCount>(sqlx::AssertSqlSafe(format!(
                    "SELECT COUNT(*) FROM {table}"
                )))
                .fetch_one(pool)
                .await
                .unwrap()
            });
            assert_eq!(count.into_u64(), 2);
            for column in *columns {
                let nullable = matches!(
                    (*table, *column),
                    ("posts" | "post_revisions", "published_at" | "deleted_at")
                        | (
                            "invites" | "email_verifications" | "password_resets",
                            "used_at"
                        )
                        | (
                            "feed_events",
                            "claimed_at" | "terminal_at" | "regenerated_at" | "pinged_at"
                        )
                        | ("passkey_credentials", "last_used_at")
                        | (
                            "passkey_registration_ceremonies" | "passkey_authentication_ceremonies",
                            "claimed_at"
                        )
                );
                let (identity, nonnull_id, null_id) = match *table {
                    "posts" | "post_revisions" => ("slug", "population", "population-null"),
                    "sessions" => (
                        "token_hash",
                        "population-session",
                        "population-null-session",
                    ),
                    "invites" => ("code", "population", "population-null"),
                    "email_verifications" | "password_resets" => {
                        ("token_hash", "population", "population-null")
                    }
                    "media" => ("CAST(user_id AS TEXT)", "1", "2"),
                    "idempotency_keys" => ("key", "population", "population-null"),
                    "feed_events" | "feed_cache" => {
                        ("feed_url", "/feed.atom", "/~population-null/feed.atom")
                    }
                    "passkey_credentials" => ("credential_id", "population", "population-null"),
                    "passkey_registration_ceremonies" | "passkey_authentication_ceremonies" => {
                        ("handle_hash", "population", "population-null")
                    }
                    _ => unreachable!("explicit selected fixture table"),
                };
                let sql = format!("SELECT {identity}, {column} FROM {table}");
                let mut actual = crate::with_closeable_pool!(&db.pool, pool, {
                    sqlx::query_as::<_, (InstantFixtureIdentity, Option<UtcInstant>)>(
                        sqlx::AssertSqlSafe(sql.clone()),
                    )
                    .fetch_all(pool)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|(identity, instant)| (identity.0, instant))
                    .collect::<Vec<_>>()
                });
                actual.sort();
                let mut expected_cells = vec![
                    (nonnull_id.to_owned(), Some(expected)),
                    (
                        null_id.to_owned(),
                        if nullable { None } else { Some(expected) },
                    ),
                ];
                expected_cells.sort();
                assert_eq!(
                    actual, expected_cells,
                    "{table}.{column}: preserve instants and NULLs on their own identities"
                );
                if let CloseablePool::Sqlite(pool) = &db.pool {
                    let mut raw = sqlx::query_as::<
                        _,
                        (InstantFixtureIdentity, Option<PhysicalInstantText>),
                    >(sqlx::AssertSqlSafe(sql))
                    .fetch_all(pool)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|(identity, instant)| (identity.0, instant.map(|text| text.0)))
                    .collect::<Vec<_>>();
                    raw.sort();
                    let canonical = "1969-12-31T23:59:59.123456789Z".to_owned();
                    let mut expected_raw = vec![
                        (nonnull_id.to_owned(), Some(canonical.clone())),
                        (
                            null_id.to_owned(),
                            if nullable { None } else { Some(canonical) },
                        ),
                    ];
                    expected_raw.sort();
                    assert_eq!(
                        raw, expected_raw,
                        "physical canonical bytes and independent NULL identities for {table}.{column}"
                    );
                }
                let bad = match backend {
                    Backend::Sqlite => "broken",
                    Backend::Postgres => "infinity",
                };
                let sql = format!("UPDATE {table} SET {column} = '{bad}'");
                let error = crate::with_closeable_pool!(&db.pool, pool, {
                    sqlx::query(sqlx::AssertSqlSafe(sql))
                        .execute(pool)
                        .await
                        .map(|_| ())
                        .expect_err("every selected column rejects an invalid raw update")
                });
                assert!(
                    error.to_string().contains(match backend {
                        Backend::Sqlite => "noncanonical comparable instant",
                        Backend::Postgres => "canonical_instants_v1_",
                    }),
                    "{error}"
                );
                let sql = format!("UPDATE {table} SET {column} = NULL");
                let result = crate::with_closeable_pool!(&db.pool, pool, {
                    sqlx::query(sqlx::AssertSqlSafe(sql))
                        .execute(pool)
                        .await
                        .map(|_| ())
                });
                assert_eq!(
                    result.is_ok(),
                    nullable,
                    "explicit NULL rule for {table}.{column}: {result:?}"
                );
                if matches!(backend, Backend::Sqlite) {
                    for invalid_class in ["0", "x'00'"] {
                        let sql = format!("UPDATE {table} SET {column} = {invalid_class}");
                        let result = crate::with_closeable_pool!(&db.pool, pool, {
                            sqlx::query(sqlx::AssertSqlSafe(sql))
                                .execute(pool)
                                .await
                                .map(|_| ())
                        });
                        assert!(result.is_err(), "{table}.{column} admitted {invalid_class}");
                    }
                }
            }
        }
        for insert in &inserts {
            let bad = match backend {
                Backend::Sqlite => "broken",
                Backend::Postgres => "infinity",
            };
            let sql = insert.replace(t, bad);
            let error = crate::with_closeable_pool!(&db.pool, pool, {
                sqlx::query(sqlx::AssertSqlSafe(sql)).execute(pool).await.map(|_| ()).expect_err("raw INSERT must be rejected by timestamp admission before duplicate identities")
            });
            assert!(
                error.to_string().contains(match backend {
                    Backend::Sqlite => "noncanonical comparable instant",
                    Backend::Postgres => "canonical_instants_v1_",
                }),
                "{error}"
            );
        }
        if matches!(backend, Backend::Sqlite) {
            for omission in [
                "INSERT INTO posts (user_id, slug, body, format, rendered_html) SELECT user_id, 'omitted', 'body', 'markdown', '<p>body</p>' FROM users WHERE username = 'population'",
                "INSERT INTO post_revisions (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at) SELECT post_id, user_id, slug, body, format, rendered_html, created_at, updated_at FROM posts WHERE slug = 'population'",
                "INSERT INTO media (user_id, sha256, filename, source, content_type, size_bytes) SELECT user_id, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'omitted.png', 'upload', 'image/png', 1 FROM users WHERE username = 'population'",
                "INSERT INTO idempotency_keys (user_id, key, post_id) SELECT user_id, 'omitted', post_id FROM posts WHERE slug = 'population'",
            ] {
                assert!(
                    db.pool.execute(omission).await.is_err(),
                    "incompatible default omission must reject"
                );
            }
        }
        assert_eq!(
            db.pool
                .scalar_i64("SELECT mutation_version FROM posts WHERE slug = 'population'")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.pool
                .string_quintuples("SELECT timezone, '', '', '', '' FROM post_revisions")
                .await
                .unwrap()[0]
                .0,
            "US/Eastern"
        );
        if let CloseablePool::Sqlite(pool) = &db.pool {
            assert!(
                sqlx::query("PRAGMA foreign_key_check")
                    .fetch_all(pool)
                    .await
                    .unwrap()
                    .is_empty()
            );
            let bytes: PhysicalInstantText =
                sqlx::query_scalar("SELECT captured_at FROM post_revisions")
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(bytes.0, "1969-12-31T23:59:59.123456789Z");
        }
    }

    #[apply(backends_matrix)]
    #[case::queue_delete(false)]
    #[case::enforcement_ddl(true)]
    #[tokio::test]
    async fn canonical_instants_failed_ddl_or_queue_delete_reopens_old_state(
        backend: Backend,
        #[case] ddl: bool,
    ) {
        let mut db = MigrationDatabase::normalization_durability_fixture(backend).await;
        if ddl {
            match &db.pool {
                CloseablePool::Sqlite(pool) => {
                    let mut connection = pool.acquire().await.unwrap();
                    let (pages,): (FixturePageCount,) = sqlx::query_as("PRAGMA page_count")
                        .fetch_one(&mut *connection)
                        .await
                        .unwrap();
                    // A local fixture-only capacity failure: no runner limits,
                    // production setting, UDF, or generic fault facility changes.
                    sqlx::query(sqlx::AssertSqlSafe(format!(
                        "PRAGMA max_page_count = {}",
                        pages.0
                    )))
                    .execute(&mut *connection)
                    .await
                    .unwrap();
                }
                CloseablePool::Postgres(pool) => {
                    sqlx::query("SET default_transaction_read_only = on")
                        .execute(pool)
                        .await
                        .unwrap();
                }
            }
        } else {
            match backend {
                Backend::Sqlite => db.pool.execute("CREATE TRIGGER reject_normalization_delete BEFORE DELETE ON pending_code_migrations BEGIN SELECT RAISE(ABORT, 'injected queue delete failure'); END").await.unwrap(),
                Backend::Postgres => {
                    db.pool.execute("CREATE FUNCTION reject_normalization_delete() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected queue delete failure'; END; $$").await.unwrap();
                    db.pool.execute("CREATE TRIGGER reject_normalization_delete BEFORE DELETE ON pending_code_migrations FOR EACH ROW EXECUTE FUNCTION reject_normalization_delete()").await.unwrap();
                }
            }
        }
        let error = db
            .drain_pending(&|| Ok(()))
            .await
            .expect_err("injected storage failure must block open");
        assert!(
            error.to_string().contains(if ddl {
                "installing comparable-instant"
            } else {
                "injected queue delete failure"
            }),
            "failure must be at the assigned operation boundary: {error}"
        );
        db.reopen_durability_pool().await;
        db.assert_normalization_durable_state(false).await;
        if !ddl {
            db.pool
                .execute(match backend {
                    Backend::Sqlite => "DROP TRIGGER reject_normalization_delete",
                    Backend::Postgres => {
                        "DROP TRIGGER reject_normalization_delete ON pending_code_migrations"
                    }
                })
                .await
                .unwrap();
        }
        db.drain_pending_code_migrations().await;
        db.reopen_durability_pool().await;
        db.assert_normalization_durable_state(true).await;
    }

    #[apply(backends)]
    #[tokio::test]
    async fn canonical_instants_sql_order_equality_and_collection_ties_match_checked_instants(
        #[case] backend: Backend,
    ) {
        use crate::posts::CollectionCursor;
        use common::{ids::UserId, pagination::RowLimit, time::UtcInstant};
        let db = MigrationDatabase::new(backend).await;
        db.migrate_current().await.unwrap();
        db.drain_pending_code_migrations().await;
        db.pool.execute("INSERT INTO users (username, password_hash, created_at) VALUES ('ordering', 'hash', CURRENT_TIMESTAMP)").await.unwrap();
        let cases = [
            ("0001-01-01T00:00:00Z", "0001-01-01T00:00:00.000000000Z"),
            (
                "1969-12-31T23:59:59.000000001Z",
                "1969-12-31T23:59:59.000001000Z",
            ),
            ("1970-01-01T00:00:00Z", "1970-01-01T00:00:00.000000000Z"),
            (
                "1999-12-31T23:59:59.999999999Z",
                "2000-01-01T00:00:00.000000000Z",
            ),
            (
                "2000-01-01T00:00:00.000000001Z",
                "2000-01-01T00:00:00.000000000Z",
            ),
            ("2026-09-25T12:00:25Z", "2026-09-25T12:00:25.000000000Z"),
            (
                "2026-09-25T12:00:25.000000001Z",
                "2026-09-25T12:00:25.000000000Z",
            ),
            (
                "2026-09-25T12:00:25.000000999Z",
                "2026-09-25T12:00:25.000000000Z",
            ),
            (
                "2026-09-25T12:00:25.000001Z",
                "2026-09-25T12:00:25.000001000Z",
            ),
            (
                "2026-09-25T14:00:25.1+02:00",
                "2026-09-25T12:00:25.100000000Z",
            ),
            (
                "2026-09-25T14:00:25+02:00",
                "2026-09-25T12:00:25.000000000Z",
            ),
            ("2026-09-25T12:00:26Z", "2026-09-25T12:00:26.000000000Z"),
            (
                "2026-12-31T23:59:59.999999999Z",
                "2026-12-31T23:59:59.999999000Z",
            ),
            ("2027-01-01T00:00:00Z", "2027-01-01T00:00:00.000000000Z"),
            (
                "9999-12-30T22:00:00.999999999Z",
                "9999-12-30T22:00:00.999999000Z",
            ),
        ];
        let mut expected = Vec::new();
        for (index, (text, pg_text)) in cases.iter().enumerate() {
            let instant: UtcInstant = text.parse().unwrap();
            let stored = match backend {
                Backend::Sqlite => instant,
                Backend::Postgres => pg_text.parse().unwrap(),
            };
            let slug: common::slug::Slug = format!("ordering-{index}").parse().unwrap();
            let id: PostId = crate::with_closeable_pool!(&db.pool, pool, {
                sqlx::query_scalar("INSERT INTO posts (user_id, slug, body, format, rendered_html, created_at, updated_at) SELECT user_id, $1, 'ordering', 'markdown', '<p>ordering</p>', $2, $2 FROM users WHERE username = 'ordering' RETURNING post_id").bind_storage(slug).bind_storage(instant).fetch_one(pool).await.unwrap()
            });
            expected.push((stored, id));
        }
        expected.sort_by(|a, b| b.cmp(a));
        let actual = crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query_as::<_, (UtcInstant, PostId)>(
                "SELECT updated_at, post_id FROM posts ORDER BY updated_at DESC, post_id DESC",
            )
            .fetch_all(pool)
            .await
            .unwrap()
        });
        assert_eq!(actual, expected);
        for (instant, _) in &expected {
            let count = crate::with_closeable_pool!(&db.pool, pool, {
                sqlx::query_scalar::<_, RowCount>(
                    "SELECT COUNT(*) FROM posts WHERE updated_at = $1",
                )
                .bind_storage(*instant)
                .fetch_one(pool)
                .await
                .unwrap()
            });
            assert_eq!(
                usize::try_from(count.into_u64()).unwrap(),
                expected.iter().filter(|row| row.0 == *instant).count()
            );
        }
        let factory = match &db.pool {
            CloseablePool::Sqlite(pool) => crate::StorageFactory::sqlite(pool.clone()),
            CloseablePool::Postgres(pool) => crate::StorageFactory::postgres(pool.clone()),
        };
        let mut cursor = None;
        let mut traversed = Vec::new();
        loop {
            let page = factory
                .posts()
                .list_collection_by_user(UserId::from(1), cursor.as_ref(), RowLimit::at_most(2))
                .await
                .unwrap();
            if page.is_empty() {
                break;
            }
            assert!(
                traversed.len() < expected.len(),
                "cursor must terminate without repeated IDs"
            );
            let last = page.last().unwrap();
            cursor = Some(CollectionCursor {
                updated_at: last.updated_at,
                post_id: last.post_id,
            });
            traversed.extend(page.iter().map(|post| (post.updated_at, post.post_id)));
        }
        assert_eq!(traversed, expected);
    }

    #[apply(backends_matrix)]
    #[case::invalid_later_cell("1999-12-31T23:59:59+00:00")]
    #[case::valid_later_cell("1999-12-31T23:59:59.123456000Z")]
    #[tokio::test]
    async fn canonical_instants_restore_rejects_inconsistent_row_columns_without_discarding_cells(
        backend: Backend,
        #[case] later: &str,
    ) {
        const POSTS: &str = "SELECT slug, body, CAST(created_at AS TEXT), CAST(updated_at AS TEXT), CAST(post_id AS TEXT) FROM posts ORDER BY post_id";
        const QUEUE: &str = "SELECT CAST(queue_id AS TEXT), operation, '', '', '' FROM pending_code_migrations ORDER BY queue_id";
        let source = MigrationDatabase::new(backend).await;
        source.migrate_current().await.unwrap();
        source.drain_pending_code_migrations().await;
        source.pool.execute("INSERT INTO users (username, password_hash, created_at) VALUES ('row-shape-source', 'hash', CURRENT_TIMESTAMP)").await.unwrap();
        for slug in ["first", "second"] {
            let slug: common::slug::Slug = slug.parse().unwrap();
            crate::with_closeable_pool!(&source.pool, pool, {
                crate::instance_identity::ensure(pool).await.unwrap();
                sqlx::query("INSERT INTO posts (user_id, slug, body, format, rendered_html, created_at, updated_at) SELECT user_id, $1, 'source', 'markdown', '<p>source</p>', '2000-01-01T00:00:00.000000000Z', '2000-01-02T00:00:00.000000000Z' FROM users WHERE username = 'row-shape-source'").bind_storage(slug).execute(pool).await.unwrap();
            });
        }
        source.pool.execute("INSERT INTO pending_code_migrations (operation) VALUES ('normalize_comparable_instants_v1')").await.unwrap();
        let backup = TempDir::new().unwrap();
        std::fs::create_dir(backup.path().join("db")).unwrap();
        let manifest = source.export_fixture(backup.path()).await;
        let path = backup.path().join("db/posts.ndjson");
        let raw = std::fs::read_to_string(&path).unwrap();
        let mut rows: Vec<serde_json::Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        rows[0].as_object_mut().unwrap().remove("published_at");
        rows[1]["published_at"] = serde_json::json!(later);
        std::fs::write(
            &path,
            rows.iter()
                .map(|row| serde_json::to_string(row).unwrap() + "\n")
                .collect::<String>(),
        )
        .unwrap();
        let target = MigrationDatabase::new(backend).await;
        target.migrate_current().await.unwrap(); // Pending normalization, no new enforcement.
        target.pool.execute("INSERT INTO users (username, password_hash, created_at) VALUES ('row-shape-target', 'hash', CURRENT_TIMESTAMP)").await.unwrap();
        target.pool.execute("INSERT INTO posts (user_id, slug, body, format, rendered_html, created_at, updated_at) SELECT user_id, 'sentinel', 'keep', 'markdown', '<p>keep</p>', '2001-01-01T00:00:00.000000000Z', '2001-01-02T00:00:00.000000000Z' FROM users WHERE username = 'row-shape-target'").await.unwrap();
        let before = target.pool.string_quintuples(POSTS).await.unwrap();
        let queue = target.pool.string_quintuples(QUEUE).await.unwrap();
        let bytes_before = target.portable_fixture_bytes().await;
        let error = target.restore_fixture(backup.path(), &manifest).await.expect_err("neither valid nor invalid later supplied timestamps may disappear behind the first row's omitted column");
        assert!(
            error.to_string().contains("inconsistent row columns"),
            "{error}"
        );
        assert_eq!(target.pool.string_quintuples(POSTS).await.unwrap(), before);
        assert_eq!(target.pool.string_quintuples(QUEUE).await.unwrap(), queue);
        assert_eq!(target.portable_fixture_bytes().await, bytes_before);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn canonical_instants_restore_rejects_every_selected_supplied_cell_on_pending_unenforced_targets(
        #[case] backend: Backend,
    ) {
        let source = MigrationDatabase::new(backend).await;
        source.migrate_to(53).await.unwrap();
        source.drain_pending_code_migrations().await;
        source.seed_comparable_population().await;
        source.migrate_current().await.unwrap();
        source.drain_pending_code_migrations().await;
        crate::with_closeable_pool!(&source.pool, pool, {
            crate::instance_identity::ensure(pool).await.unwrap();
        });
        source.pool.execute("INSERT INTO pending_code_migrations (operation) VALUES ('normalize_comparable_instants_v1')").await.unwrap();
        let backup = TempDir::new().unwrap();
        std::fs::create_dir(backup.path().join("db")).unwrap();
        let manifest = source.export_fixture(backup.path()).await;
        let target = MigrationDatabase::new(backend).await;
        target.migrate_current().await.unwrap(); // Pending row, deliberately absent DDL.
        target
            .restore_fixture(backup.path(), &manifest)
            .await
            .unwrap();
        let before = target.portable_fixture_bytes().await;

        // These three tables are deliberately not normal export targets. Supply
        // negative current-schema input cells to the existing importer without
        // changing export eligibility or claiming portable live ceremony state.
        let at = "1969-12-31T23:59:59.123457000Z";
        let live_rows = [
            (
                "feed_cache",
                serde_json::json!({"feed_url":"/feed.atom","body":"body","etag":"etag","content_type":"application/atom+xml","semantic_fingerprint":"fingerprint","representation_modified_at":at,"generated_at":at}),
            ),
            (
                "passkey_registration_ceremonies",
                serde_json::json!({"handle_hash":"negative-input","purpose":"registration","user_id":1,"session_token_hash":"population-session","label":"label","origin":"https://example.test","rp_id":"example.test","state":"{}","expires_at":at,"claimed_at":at}),
            ),
            (
                "passkey_authentication_ceremonies",
                serde_json::json!({"handle_hash":"negative-input","purpose":"authentication","origin":"https://example.test","rp_id":"example.test","state":"{}","expires_at":at,"claimed_at":at}),
            ),
        ];
        let mut negative_manifest = manifest.clone();
        for (table, row) in &live_rows {
            assert!(!manifest.tables.iter().any(|name| name == table));
            negative_manifest.tables.push((*table).to_owned());
            std::fs::write(
                backup.path().join(format!("db/{table}.ndjson")),
                format!("{}\n", serde_json::to_string(row).unwrap()),
            )
            .unwrap();
        }
        for (table, columns) in SELECTED_INSTANT_FIXTURE_COLUMNS {
            let path = backup.path().join(format!("db/{table}.ndjson"));
            let raw = std::fs::read_to_string(&path).unwrap();
            let rows: Vec<serde_json::Value> = raw
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            for column in *columns {
                let index = rows
                    .iter()
                    .position(|row| row[*column].is_string())
                    .expect("each selected column has a real nonnull fixture");
                let canonical = rows[index][*column].as_str().unwrap();
                let legacy = canonical.strip_suffix('Z').unwrap().to_owned() + "+00:00";
                for invalid in [legacy, "0000-12-31T23:59:59.999999999Z".to_owned()] {
                    let mut corrupted = rows.clone();
                    corrupted[index][*column] = serde_json::json!(invalid);
                    std::fs::write(
                        &path,
                        corrupted
                            .iter()
                            .map(|row| serde_json::to_string(row).unwrap() + "\n")
                            .collect::<String>(),
                    )
                    .unwrap();
                    let error = target
                        .restore_fixture(backup.path(), &negative_manifest)
                        .await
                        .expect_err("every supplied selected cell must be admitted before binding");
                    assert!(
                        error.to_string().contains(&format!(
                            "noncanonical comparable instant in {table}.{column}"
                        )),
                        "{error}"
                    );
                    assert_eq!(
                        target.portable_fixture_bytes().await,
                        before,
                        "rejected {table}.{column} must leave the complete portable target unchanged"
                    );
                    for live in [
                        "feed_cache",
                        "passkey_registration_ceremonies",
                        "passkey_authentication_ceremonies",
                    ] {
                        let count = crate::with_closeable_pool!(&target.pool, pool, {
                            sqlx::query_scalar::<_, RowCount>(sqlx::AssertSqlSafe(format!(
                                "SELECT COUNT(*) FROM {live}"
                            )))
                            .fetch_one(pool)
                            .await
                            .unwrap()
                        });
                        assert_eq!(
                            count.into_u64(),
                            0,
                            "failed import cannot leave live transient rows"
                        );
                    }
                }
                std::fs::write(&path, &raw).unwrap();
            }
        }
    }

    // Ordered independently of SQL, with three genuinely equal instants at
    // both ends in different legacy spellings. Ties cross pages 1/2 in either
    // direction, alongside the interior zero/1/999ns and year/day boundaries.
    const CURSOR_LEGACY_TIMES: [&str; 13] = [
        "2019-12-31T23:59:59.999999Z",
        "2019-12-31T23:59:59.999999000+00:00",
        "2020-01-01T00:59:59.999999+01:00",
        "2020-01-01T00:00:00Z",
        "2020-01-01T01:00:00+01:00",
        "2020-01-01T00:00:00.000000000Z",
        "2020-01-01T00:00:00.000000001Z",
        "2020-01-01T00:00:00.000000999Z",
        "2020-01-01T00:00:00.000001Z",
        "2020-01-01T00:00:01Z",
        "2020-01-02T00:00:00Z",
        "2020-01-02T00:00:00.0+00:00",
        "2020-01-02T01:00:00+01:00",
    ];

    #[apply(backends_matrix)]
    #[case::site("site")]
    #[case::user("user")]
    #[case::tag("tag")]
    #[case::user_tag("user-tag")]
    #[tokio::test]
    async fn canonical_instants_upgraded_published_cursors_are_complete(
        backend: Backend,
        #[case] consumer: &str,
    ) {
        use crate::posts::{PostCursor, PublishedPageRequest};
        use common::{pagination::RowLimit, seed::TimelineOrder, visibility::ViewerIdentity};
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(53).await.unwrap();
        let (published, _) = db.seed_legacy_cursor_posts().await;
        db.migrate_current().await.unwrap();
        db.drain_pending_code_migrations().await;
        let factory = match &db.pool {
            CloseablePool::Sqlite(pool) => crate::StorageFactory::sqlite(pool.clone()),
            CloseablePool::Postgres(pool) => crate::StorageFactory::postgres(pool.clone()),
        };
        let posts = factory.posts();
        let username = "cursor-owner".parse().unwrap();
        let tag = "cursor".parse().unwrap();
        let now = "2021-01-01T00:00:00Z".parse().unwrap();
        for order in [TimelineOrder::Oldest, TimelineOrder::Newest] {
            for size in [1, 2] {
                let mut expected = published.clone();
                if order == TimelineOrder::Newest {
                    expected.reverse();
                }
                let mut cursor = None;
                let mut actual = Vec::new();
                loop {
                    let request = cursor.as_ref().map_or_else(
                        || PublishedPageRequest::first(order, RowLimit::at_most(size)),
                        |cursor| PublishedPageRequest::after(cursor, RowLimit::at_most(size)),
                    );
                    let page = match consumer {
                        "site" => posts
                            .list_published(request, &ViewerIdentity::Anonymous, now)
                            .await
                            .unwrap(),
                        "user" => posts
                            .list_published_by_user(
                                &username,
                                request,
                                &ViewerIdentity::Anonymous,
                                now,
                            )
                            .await
                            .unwrap(),
                        "tag" => posts
                            .list_posts_by_tag(&tag, request, &ViewerIdentity::Anonymous, now)
                            .await
                            .unwrap(),
                        "user-tag" => posts
                            .list_user_posts_by_tag(
                                1.into(),
                                &tag,
                                request,
                                &ViewerIdentity::Anonymous,
                                now,
                            )
                            .await
                            .unwrap(),
                        _ => unreachable!("bounded consumer cases"),
                    };
                    if page.is_empty() {
                        break;
                    }
                    assert!(
                        actual.len() < expected.len(),
                        "cursor must reach an empty page"
                    );
                    let last = page.last().unwrap();
                    cursor = Some(PostCursor {
                        published_at: last.published_at.unwrap(),
                        post_id: last.post_id,
                        order,
                    });
                    actual.extend(page.iter().map(|post| post.post_id));
                }
                assert_eq!(actual, expected, "{consumer}, {order:?}, size {size}");
            }
        }
    }

    #[apply(backends_matrix)]
    #[case::drafts("drafts")]
    #[case::scheduled("scheduled")]
    #[case::collection("collection")]
    #[case::management("management")]
    #[tokio::test]
    async fn canonical_instants_upgraded_owner_cursors_are_complete(
        backend: Backend,
        #[case] consumer: &str,
    ) {
        use crate::posts::{
            CollectionCursor, DraftPostCursor, PostManagementAudienceFilter, PostManagementRequest,
            PostManagementStateFilter, ScheduledPostCursor,
        };
        use common::pagination::{PageSize, RowLimit};
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(53).await.unwrap();
        let (published, drafts) = db.seed_legacy_cursor_posts().await;
        db.migrate_current().await.unwrap();
        db.drain_pending_code_migrations().await;
        let submicros = crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query_scalar::<_, common::time::UtcInstant>("SELECT updated_at FROM posts WHERE slug IN ('cursor-published-6', 'cursor-published-7') ORDER BY post_id").fetch_all(pool).await.unwrap()
        });
        let expected_submicros = match backend {
            Backend::Sqlite => [
                "2020-01-01T00:00:00.000000001Z",
                "2020-01-01T00:00:00.000000999Z",
            ],
            // Native PG literal admission rounds to micros, unlike the typed
            // encoder's post-2000 truncation covered by Deliverable A.
            Backend::Postgres => [
                "2020-01-01T00:00:00.000000000Z",
                "2020-01-01T00:00:00.000001000Z",
            ],
        }
        .map(|text| text.parse().unwrap());
        assert_eq!(submicros, expected_submicros);
        let factory = match &db.pool {
            CloseablePool::Sqlite(pool) => crate::StorageFactory::sqlite(pool.clone()),
            CloseablePool::Postgres(pool) => crate::StorageFactory::postgres(pool.clone()),
        };
        let posts = factory.posts();
        let mut expected = match consumer {
            "drafts" => drafts.clone(),
            "scheduled" => published.clone(),
            _ => published
                .iter()
                .zip(&drafts)
                .flat_map(|(a, b)| [*a, *b])
                .collect(),
        };
        if consumer != "scheduled" {
            expected.reverse();
        }
        for size in [1, 2] {
            let mut cursor: Option<CollectionCursor> = None;
            let mut actual = Vec::new();
            loop {
                let draft = cursor.map(|c| DraftPostCursor {
                    created_at: c.updated_at,
                    post_id: c.post_id,
                });
                let scheduled = cursor.map(|c| ScheduledPostCursor {
                    published_at: c.updated_at,
                    post_id: c.post_id,
                });
                let rows = match consumer {
                    "drafts" => posts
                        .list_drafts_by_user(
                            1.into(),
                            draft.as_ref(),
                            RowLimit::at_most(size),
                            "2021-01-01T00:00:00Z".parse().unwrap(),
                        )
                        .await
                        .unwrap(),
                    "scheduled" => posts
                        .list_scheduled_by_user(
                            1.into(),
                            scheduled.as_ref(),
                            RowLimit::at_most(size),
                            "2019-01-01T00:00:00Z".parse().unwrap(),
                        )
                        .await
                        .unwrap(),
                    "collection" => posts
                        .list_collection_by_user(1.into(), cursor.as_ref(), RowLimit::at_most(size))
                        .await
                        .unwrap(),
                    "management" => {
                        let request = PostManagementRequest::new(
                            PostManagementStateFilter::All,
                            PostManagementAudienceFilter::All,
                            "",
                            cursor,
                            PageSize::try_from(u32::try_from(size).unwrap()).unwrap(),
                            "2021-01-01T00:00:00Z".parse().unwrap(),
                        );
                        let page = posts.list_managed_posts(1.into(), &request).await.unwrap();
                        if page.posts.is_empty() {
                            break;
                        }
                        assert!(
                            actual.len() < expected.len(),
                            "management cursor must terminate"
                        );
                        let last = page.posts.last().unwrap();
                        cursor = Some(CollectionCursor {
                            updated_at: last.updated_at,
                            post_id: last.post_id,
                        });
                        if let Some(next) = page.next_cursor {
                            assert_eq!(
                                (next.updated_at, next.post_id),
                                (last.updated_at, last.post_id)
                            );
                        }
                        actual.extend(page.posts.iter().map(|post| post.post_id));
                        continue;
                    }
                    _ => unreachable!("bounded consumer cases"),
                };
                if rows.is_empty() {
                    break;
                }
                assert!(
                    actual.len() < expected.len(),
                    "cursor must reach an empty page"
                );
                let last = rows.last().unwrap();
                let at = match consumer {
                    "drafts" => last.created_at,
                    "scheduled" => last.published_at.unwrap(),
                    _ => last.updated_at,
                };
                cursor = Some(CollectionCursor {
                    updated_at: at,
                    post_id: last.post_id,
                });
                actual.extend(rows.iter().map(|post| post.post_id));
            }
            assert_eq!(actual, expected, "{consumer}, size {size}");
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn canonical_instants_upgraded_dead_letter_cursors_are_complete(
        #[case] backend: Backend,
    ) {
        use crate::feed_events::FeedEventDeadLetterCursor;
        use common::{ids::FeedEventId, pagination::PageSize};
        use host::feed::FeedEventPhase;
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(53).await.unwrap();
        let mut expected = Vec::new();
        for phase in ["regeneration", "publication"] {
            let mut ids = Vec::new();
            for (index, time) in CURSOR_LEGACY_TIMES.iter().enumerate() {
                let sql = format!(
                    "INSERT INTO feed_events (feed_url, status, phase, terminal_at, next_attempt_at, created_at) VALUES ('/~cursor-{phase}-{index}/feed.atom', 'failed', '{phase}', '{time}', '{time}', '{time}') RETURNING id"
                );
                let id: FeedEventId = crate::with_closeable_pool!(&db.pool, pool, {
                    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                        .fetch_one(pool)
                        .await
                        .unwrap()
                });
                ids.push(id);
            }
            ids.reverse();
            expected.push(ids);
        }
        db.migrate_current().await.unwrap();
        db.drain_pending_code_migrations().await;
        let factory = match &db.pool {
            CloseablePool::Sqlite(pool) => crate::StorageFactory::sqlite(pool.clone()),
            CloseablePool::Postgres(pool) => crate::StorageFactory::postgres(pool.clone()),
        };
        for (phase, expected) in [FeedEventPhase::Regeneration, FeedEventPhase::Publication]
            .into_iter()
            .zip(expected)
        {
            for size in [1, 2] {
                let mut cursor = None;
                let mut actual = Vec::new();
                loop {
                    let page = factory
                        .feed_events()
                        .dead_letters(phase, cursor, PageSize::try_from(size).unwrap())
                        .await
                        .unwrap();
                    if page.events.is_empty() {
                        break;
                    }
                    assert!(
                        actual.len() < expected.len(),
                        "dead-letter cursor must terminate"
                    );
                    let last = page.events.last().unwrap();
                    cursor = Some(FeedEventDeadLetterCursor {
                        terminal_at: last.terminal_at,
                        id: last.id,
                    });
                    actual.extend(page.events.iter().map(|event| event.id));
                }
                assert_eq!(actual, expected, "{phase:?}, size {size}");
            }
        }
    }

    fn migrator_through(source: &Migrator, version: i64) -> Migrator {
        Migrator {
            migrations: Cow::Owned(
                source
                    .iter()
                    .filter(|migration| migration.version <= version)
                    .cloned()
                    .collect(),
            ),
            ..Migrator::DEFAULT
        }
    }

    struct NormalizationDurabilityExpected {
        post_cells: (String, String),
        enforcement: Vec<(String, String, bool)>,
    }

    struct MigrationDatabase {
        options: DbConnectOptions,
        pool: CloseablePool,
        normalization_expected: Option<NormalizationDurabilityExpected>,
        /// Whether [`MigrationDatabase::create_job_queue`] made the queue that
        /// a later migration creates.
        early_job_queue: AtomicBool,
        _sqlite: Option<TempDir>,
        _postgres: Option<PostgresDbGuard>,
    }

    impl MigrationDatabase {
        async fn new(backend: Backend) -> Self {
            match backend {
                Backend::Sqlite => {
                    let base = TempDir::new().unwrap();
                    let options = sqlite_url(&base);
                    let DbConnectOptions::Sqlite(sqlite_options) = &options else {
                        unreachable!("sqlite_url always yields SQLite options")
                    };
                    let pool =
                        SqlitePool::connect_with(sqlite_options.clone().create_if_missing(true))
                            .await
                            .unwrap();
                    Self {
                        options,
                        pool: CloseablePool::Sqlite(pool),
                        normalization_expected: None,
                        early_job_queue: AtomicBool::new(false),
                        _sqlite: Some(base),
                        _postgres: None,
                    }
                }
                Backend::Postgres => {
                    let config = PostgresTestConfig::from_env();
                    let (options, guard) = unique_postgres_url(&config).await;
                    let DbConnectOptions::Postgres {
                        options: pg_options,
                        ..
                    } = &options
                    else {
                        unreachable!("unique_postgres_url always yields PostgreSQL options")
                    };
                    let pool = PgPool::connect_with(pg_options.clone()).await.unwrap();
                    Self {
                        options,
                        pool: CloseablePool::Postgres(pool),
                        normalization_expected: None,
                        early_job_queue: AtomicBool::new(false),
                        _sqlite: None,
                        _postgres: Some(guard),
                    }
                }
            }
        }

        async fn seed_legacy_cursor_posts(&self) -> (Vec<PostId>, Vec<PostId>) {
            self.pool.execute("INSERT INTO users (username, password_hash, created_at) VALUES ('cursor-owner', 'hash', CURRENT_TIMESTAMP)").await.unwrap();
            self.pool
                .execute("INSERT INTO tags (tag_slug) VALUES ('cursor')")
                .await
                .unwrap();
            let mut published = Vec::new();
            let mut drafts = Vec::new();
            for (index, time) in CURSOR_LEGACY_TIMES.iter().enumerate() {
                for (state, ids) in [("published", &mut published), ("draft", &mut drafts)] {
                    let publication = if state == "published" {
                        format!("'{time}'")
                    } else {
                        "NULL".to_owned()
                    };
                    let sql = format!(
                        "INSERT INTO posts (user_id, slug, body, format, rendered_html, created_at, updated_at, published_at) VALUES (1, 'cursor-{state}-{index}', 'body', 'markdown', '<p>body</p>', '{time}', '{time}', {publication}) RETURNING post_id"
                    );
                    let id: PostId = crate::with_closeable_pool!(&self.pool, pool, {
                        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                            .fetch_one(pool)
                            .await
                            .unwrap()
                    });
                    ids.push(id);
                    crate::with_closeable_pool!(&self.pool, pool, {
                        sqlx::query("INSERT INTO post_audiences (post_id, target_kind_id, audience_id) SELECT $1, kind_id, NULL FROM target_kinds WHERE name = 'public'").bind_storage(id).execute(pool).await.unwrap();
                        sqlx::query("INSERT INTO post_tags (post_id, tag_id, tag_display) SELECT $1, tag_id, 'Cursor' FROM tags WHERE tag_slug = 'cursor'").bind_storage(id).execute(pool).await.unwrap();
                    });
                }
            }
            // Native PG literal admission quantizes to micros. The adjacent
            // values remain ordered, including the larger native tie groups.
            (published, drafts)
        }

        async fn migrate_to(&self, version: i64) -> Result<(), MigrateError> {
            let early_queue = self.stash_early_job_queue(version).await;
            let migrated = match &self.pool {
                CloseablePool::Sqlite(pool) => {
                    migrator_through(&SQLITE_MIGRATOR, version).run(pool).await
                }
                CloseablePool::Postgres(pool) => {
                    migrator_through(&POSTGRES_MIGRATOR, version)
                        .run(pool)
                        .await
                }
            };
            self.restore_early_job_queue(early_queue).await;
            migrated
        }
        async fn migrate_current(&self) -> Result<(), MigrateError> {
            let early_queue = self
                .stash_early_job_queue(self.latest_migration_version())
                .await;
            let migrated = match &self.pool {
                CloseablePool::Sqlite(pool) => SQLITE_MIGRATOR.run(pool).await,
                CloseablePool::Postgres(pool) => POSTGRES_MIGRATOR.run(pool).await,
            };
            self.restore_early_job_queue(early_queue).await;
            migrated
        }

        /// Moves an early job queue aside before migrating to `version`, if that
        /// creates the queue, so that its migration finds none. Returns whether
        /// it did.
        async fn stash_early_job_queue(&self, version: i64) -> bool {
            let early_queue = version >= JOB_QUEUE_MIGRATION
                && self.early_job_queue.swap(false, Ordering::SeqCst);
            if early_queue {
                self.pool
                    .execute("CREATE TABLE early_job_queue AS SELECT * FROM job_queue")
                    .await
                    .unwrap();
                self.pool.execute("DROP TABLE job_queue").await.unwrap();
            }
            early_queue
        }

        /// Carries the jobs a test enqueued on an early queue over to the one
        /// the migrations created.
        async fn restore_early_job_queue(&self, early_queue: bool) {
            if !early_queue {
                return;
            }
            self.pool
                .execute(
                    "INSERT INTO job_queue (kind, payload_version, payload, job_key, status, \
                     attempts, claims, next_attempt_at, claimed_at, expires_at, failure, \
                     diagnostic, terminal_at, created_at) \
                     SELECT kind, payload_version, payload, job_key, status, attempts, claims, \
                     next_attempt_at, claimed_at, expires_at, failure, diagnostic, terminal_at, \
                     created_at FROM early_job_queue",
                )
                .await
                .unwrap();
            self.pool
                .execute("DROP TABLE early_job_queue")
                .await
                .unwrap();
        }

        /// Creates the job queue, without recording its migration, under a
        /// historical schema. A real open drains code migrations only after
        /// every SQL migration (ADR-0226), so the rebuild a test drains here
        /// finds the queue it enqueues feed regenerations on, as it would then.
        async fn create_job_queue(&self) {
            self.early_job_queue.store(true, Ordering::SeqCst);
            crate::with_closeable_pool!(&self.pool, pool, {
                let sql = match &self.pool {
                    CloseablePool::Sqlite(_) => {
                        include_str!("../migrations/sqlite/0055_create_job_queue.sql")
                    }
                    CloseablePool::Postgres(_) => {
                        include_str!("../migrations/postgres/0055_create_job_queue.sql")
                    }
                };
                sqlx::raw_sql(sql).execute(pool).await.unwrap();
            });
        }

        fn latest_migration_version(&self) -> i64 {
            let migrator = match &self.pool {
                CloseablePool::Sqlite(_) => &SQLITE_MIGRATOR,
                CloseablePool::Postgres(_) => &POSTGRES_MIGRATOR,
            };
            migrator
                .iter()
                .map(|migration| migration.version)
                .max()
                .expect("each backend has migrations")
        }

        async fn drain_pending_code_migrations(&self) {
            self.drain_pending(&|| Ok(()))
                .await
                .expect("offline migration succeeds");
        }

        async fn drain_pending(
            &self,
            authorize: &(dyn Fn() -> sqlx::Result<()> + Sync),
        ) -> sqlx::Result<()> {
            match &self.pool {
                CloseablePool::Sqlite(pool) => {
                    code_migrations::drain_pending(pool, authorize).await
                }
                CloseablePool::Postgres(pool) => {
                    code_migrations::drain_pending(pool, authorize).await
                }
            }
        }

        fn spawn_paused_drain(
            &self,
            pause: std::sync::Arc<code_migrations::CommitPause>,
        ) -> tokio::task::JoinHandle<sqlx::Result<()>> {
            match &self.pool {
                CloseablePool::Sqlite(pool) => {
                    let pool = pool.clone();
                    tokio::spawn(async move {
                        code_migrations::with_commit_pause(
                            pause,
                            code_migrations::drain_pending(&pool, &|| Ok(())),
                        )
                        .await
                    })
                }
                CloseablePool::Postgres(pool) => {
                    let pool = pool.clone();
                    tokio::spawn(async move {
                        code_migrations::with_commit_pause(
                            pause,
                            code_migrations::drain_pending(&pool, &|| Ok(())),
                        )
                        .await
                    })
                }
            }
        }

        async fn normalization_durability_fixture(backend: Backend) -> Self {
            let mut db = Self::new(backend).await;
            db.migrate_to(53).await.unwrap();
            db.drain_pending_code_migrations().await;
            db.pool.execute("INSERT INTO users (username, password_hash, created_at) VALUES ('durability', 'hash', CURRENT_TIMESTAMP)").await.unwrap();
            db.pool.execute("INSERT INTO posts (user_id, slug, body, format, rendered_html, created_at, updated_at) SELECT user_id, 'durability', 'body', 'markdown', '<p>body</p>', '2005-01-01T00:00:00.123456789+02:00', '2005-01-02T01:59:00Z' FROM users WHERE username = 'durability'").await.unwrap();
            db.migrate_current().await.unwrap();
            db.reopen_durability_pool().await;
            // Capture a separate ordinary completed upgrade as the exact v1 DDL
            // reference, then compare reopened fault outcomes to all its bytes.
            let reference = Self::new(backend).await;
            reference.migrate_current().await.unwrap();
            reference.drain_pending_code_migrations().await;
            let enforcement = reference.enforcement_snapshot().await;
            let mut names = Vec::new();
            for (table, _) in SELECTED_INSTANT_FIXTURE_COLUMNS {
                match backend {
                    Backend::Sqlite => {
                        for event in ["insert", "update"] {
                            names.push(format!("{table}.canonical_instants_v1_{table}_{event}"));
                        }
                    }
                    Backend::Postgres => {
                        names.push(format!("{table}.canonical_instants_v1_{table}"));
                    }
                }
            }
            names.sort();
            assert_eq!(
                enforcement
                    .iter()
                    .map(|row| row.0.clone())
                    .collect::<Vec<_>>(),
                names
            );
            assert!(
                enforcement.iter().all(|row| !row.1.is_empty() && row.2),
                "the canonical reference must contain complete definitions and validated PG constraints"
            );
            reference.pool.close().await;
            db.normalization_expected = Some(NormalizationDurabilityExpected {
                post_cells: db.physical_post_cells().await,
                enforcement,
            });
            db
        }

        async fn reopen_durability_pool(&mut self) {
            self.pool.close().await;
            // One connection is a pooling-ownership assertion seam, not runner
            // resource tuning: a second idle connection could conceal a leak.
            self.pool = match &self.options {
                DbConnectOptions::Sqlite(options) => CloseablePool::Sqlite(
                    sqlx::sqlite::SqlitePoolOptions::new()
                        .max_connections(1)
                        .connect_with(options.clone())
                        .await
                        .unwrap(),
                ),
                DbConnectOptions::Postgres { options, .. } => CloseablePool::Postgres(
                    sqlx::postgres::PgPoolOptions::new()
                        .max_connections(1)
                        .connect_with(options.clone())
                        .await
                        .unwrap(),
                ),
            };
        }

        async fn enforcement_snapshot(&self) -> Vec<(String, String, bool)> {
            use crate::backup::{CatalogConstraintValidated, CatalogDefinition};
            match &self.pool {
                CloseablePool::Sqlite(pool) => sqlx::query_as::<_, (EnforcementFixtureName, CatalogDefinition)>("SELECT tbl_name || '.' || name, sql FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'canonical_instants_v1_*' ORDER BY tbl_name, name").fetch_all(pool).await.unwrap().into_iter().map(|(name, definition)| (name.0, definition.into_inner(), true)).collect(),
                CloseablePool::Postgres(pool) => sqlx::query_as::<_, (EnforcementFixtureName, CatalogDefinition, CatalogConstraintValidated)>("SELECT r.relname::text || '.' || c.conname::text, pg_get_constraintdef(c.oid, false), c.convalidated FROM pg_constraint c JOIN pg_class r ON r.oid = c.conrelid JOIN pg_namespace n ON n.oid = r.relnamespace WHERE n.nspname = 'public' AND left(c.conname,22) = 'canonical_instants_v1_' ORDER BY r.relname, c.conname").fetch_all(pool).await.unwrap().into_iter().map(|(name, definition, validated)| (name.0, definition.into_inner(), validated.into_bool())).collect(),
            }
        }

        async fn physical_post_cells(&self) -> (String, String) {
            match &self.pool {
                CloseablePool::Sqlite(pool) => {
                    let (created, updated) =
                        sqlx::query_as::<_, (PhysicalInstantText, PhysicalInstantText)>(
                            "SELECT created_at, updated_at FROM posts WHERE slug = 'durability'",
                        )
                        .fetch_one(pool)
                        .await
                        .unwrap();
                    (created.0, updated.0)
                }
                CloseablePool::Postgres(pool) => {
                    let (created, updated) = sqlx::query_as::<_, (NativeInstantHex, NativeInstantHex)>("SELECT encode(timestamptz_send(created_at), 'hex'), encode(timestamptz_send(updated_at), 'hex') FROM posts WHERE slug = 'durability'").fetch_one(pool).await.unwrap();
                    (created.0, updated.0)
                }
            }
        }

        async fn assert_normalization_durable_state(&self, committed: bool) {
            use common::time::UtcInstant;
            let expected = self
                .normalization_expected
                .as_ref()
                .expect("durability fixture has an exact canonical reference");
            assert_eq!(self.pool.scalar_i64("SELECT COUNT(*) FROM pending_code_migrations WHERE operation = 'normalize_comparable_instants_v1'").await.unwrap(), i64::from(!committed));
            let physical = self.physical_post_cells().await;
            if committed && matches!(&self.pool, CloseablePool::Sqlite(_)) {
                assert_eq!(
                    physical,
                    (
                        "2004-12-31T22:00:00.123456789Z".to_owned(),
                        "2005-01-02T01:59:00.000000000Z".to_owned()
                    )
                );
            } else {
                // PG's two native binary timestamp cells must never be rewritten;
                // SQLite rollback must retain both original physical spellings.
                assert_eq!(physical, expected.post_cells);
            }
            let actual = crate::with_closeable_pool!(&self.pool, pool, {
                sqlx::query_as::<_, (UtcInstant, UtcInstant)>(
                    "SELECT created_at, updated_at FROM posts WHERE slug = 'durability'",
                )
                .fetch_one(pool)
                .await
                .unwrap()
            });
            let created = match &self.pool {
                CloseablePool::Sqlite(_) => "2004-12-31T22:00:00.123456789Z",
                CloseablePool::Postgres(_) => "2004-12-31T22:00:00.123457000Z",
            };
            assert_eq!(
                actual,
                (
                    created.parse().unwrap(),
                    "2005-01-02T01:59:00Z".parse().unwrap()
                )
            );
            let enforcement = self.enforcement_snapshot().await;
            if committed {
                assert_eq!(
                    enforcement, expected.enforcement,
                    "reopen requires exact names, full definitions and validated PG constraints, not equal counts"
                );
            } else {
                assert!(
                    enforcement.is_empty(),
                    "rollback cannot leave any new enforcement definition"
                );
            }
        }

        async fn seed_comparable_population(&self) -> Vec<String> {
            self.pool.execute("INSERT INTO users (username, password_hash, created_at) VALUES ('population', 'hash', '1999-01-01T00:00:00Z')").await.unwrap();
            let t = "1969-12-31T23:59:59.123456789+00:00";
            let inserts = vec![
                format!(
                    "INSERT INTO posts (user_id, slug, body, format, rendered_html, created_at, updated_at) SELECT user_id, 'population', 'body', 'markdown', '<p>body</p>', '{t}', '{t}' FROM users WHERE username = 'population'"
                ),
                format!(
                    "INSERT INTO post_revisions (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at, captured_at, timezone) SELECT post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, '{t}', '{t}', 'US/Eastern' FROM posts WHERE slug = 'population'"
                ),
                format!(
                    "INSERT INTO sessions (token_hash, user_id, label, created_at, last_used_at) SELECT 'population-session', user_id, 'label', '{t}', '{t}' FROM users WHERE username = 'population'"
                ),
                format!(
                    "INSERT INTO invites (code, created_at, expires_at, used_at) VALUES ('population', '{t}', '{t}', '{t}')"
                ),
                format!(
                    "INSERT INTO email_verifications (token_hash, user_id, email, created_at, expires_at) SELECT 'population', user_id, 'population@example.test', '{t}', '{t}' FROM users WHERE username = 'population'"
                ),
                format!(
                    "INSERT INTO password_resets (token_hash, user_id, created_at, expires_at) SELECT 'population', user_id, '{t}', '{t}' FROM users WHERE username = 'population'"
                ),
                format!(
                    "INSERT INTO media (user_id, sha256, filename, source, content_type, size_bytes, created_at) SELECT user_id, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'fixture.png', 'upload', 'image/png', 1, '{t}' FROM users WHERE username = 'population'"
                ),
                format!(
                    "INSERT INTO idempotency_keys (user_id, key, post_id, created_at) SELECT user_id, 'population', post_id, '{t}' FROM posts WHERE slug = 'population'"
                ),
                format!(
                    "INSERT INTO feed_events (feed_url, next_attempt_at, claimed_at, created_at, regenerated_at) VALUES ('/feed.atom', '{t}', '{t}', '{t}', '{t}')"
                ),
                format!(
                    "INSERT INTO feed_cache (feed_url, body, etag, content_type, representation_modified_at, generated_at, semantic_fingerprint) VALUES ('/feed.atom', 'body', 'etag', 'application/atom+xml', '{t}', '{t}', 'fingerprint')"
                ),
                format!(
                    "INSERT INTO passkey_credentials (credential_id, user_id, label, credential, created_at, last_used_at) SELECT 'population', user_id, 'label', '{{}}', '{t}', '{t}' FROM users WHERE username = 'population'"
                ),
                format!(
                    "INSERT INTO passkey_registration_ceremonies (handle_hash, purpose, user_id, session_token_hash, label, origin, rp_id, state, expires_at) SELECT 'population', 'registration', user_id, 'population-session', 'label', 'https://example.test', 'example.test', '{{}}', '{t}' FROM users WHERE username = 'population'"
                ),
                format!(
                    "INSERT INTO passkey_authentication_ceremonies (handle_hash, purpose, origin, rp_id, state, expires_at, claimed_at) VALUES ('population', 'authentication', 'https://example.test', 'example.test', '{{}}', '{t}', '{t}')"
                ),
            ];
            for insert in &inserts {
                crate::with_closeable_pool!(&self.pool, pool, {
                    sqlx::query(sqlx::AssertSqlSafe(insert.clone()))
                        .execute(pool)
                        .await
                        .unwrap();
                });
            }

            self.pool.execute("INSERT INTO users (username, password_hash, created_at) VALUES ('population-null', 'hash', '1999-01-01T00:00:00Z')").await.unwrap();
            for insert in &inserts {
                let copy = insert
                    .replace("population", "population-null")
                    .replace("'/feed.atom'", "'/~population-null/feed.atom'");
                crate::with_closeable_pool!(&self.pool, pool, {
                    sqlx::query(sqlx::AssertSqlSafe(copy))
                        .execute(pool)
                        .await
                        .unwrap();
                });
            }
            self.seed_comparable_nullable_cells(t).await;
            inserts
        }

        /// Seed NULL and nonnull identities independently for every nullable cell.
        async fn seed_comparable_nullable_cells(&self, t: &str) {
            // Distinct physical rows prove every nullable field both as a legacy
            // nonnull instant and as NULL; neither proof can stand in for the other.
            let nullable: &[(&str, &[&str], &str)] = &[
                ("posts", &["published_at", "deleted_at"], "slug"),
                ("post_revisions", &["published_at", "deleted_at"], "slug"),
                ("invites", &["used_at"], "code"),
                ("email_verifications", &["used_at"], "token_hash"),
                ("password_resets", &["used_at"], "token_hash"),
                (
                    "feed_events",
                    &["claimed_at", "terminal_at", "regenerated_at", "pinged_at"],
                    "feed_url",
                ),
                ("passkey_credentials", &["last_used_at"], "credential_id"),
                (
                    "passkey_registration_ceremonies",
                    &["claimed_at"],
                    "handle_hash",
                ),
                (
                    "passkey_authentication_ceremonies",
                    &["claimed_at"],
                    "handle_hash",
                ),
            ];
            for (table, columns, key) in nullable {
                for (identity, value) in [
                    ("population", format!("'{t}'")),
                    ("population-null", "NULL".to_owned()),
                ] {
                    let identity = if *table == "feed_events" {
                        if identity == "population" {
                            "/feed.atom"
                        } else {
                            "/~population-null/feed.atom"
                        }
                    } else {
                        identity
                    };
                    let assignments = columns
                        .iter()
                        .map(|column| format!("{column} = {value}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let sql =
                        format!("UPDATE {table} SET {assignments} WHERE {key} = '{identity}'");
                    crate::with_closeable_pool!(&self.pool, pool, {
                        sqlx::query(sqlx::AssertSqlSafe(sql))
                            .execute(pool)
                            .await
                            .unwrap();
                    });
                }
            }
        }

        async fn portable_fixture_bytes(&self) -> Vec<(String, String)> {
            let snapshot = TempDir::new().unwrap();
            std::fs::create_dir(snapshot.path().join("db")).unwrap();
            let manifest = self.export_fixture(snapshot.path()).await;
            let mut tables = manifest
                .tables
                .iter()
                .map(|table| {
                    (
                        table.clone(),
                        std::fs::read_to_string(snapshot.path().join(format!("db/{table}.ndjson")))
                            .unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            tables.sort();
            tables
        }

        async fn export_fixture(&self, path: &std::path::Path) -> crate::BackupManifest {
            match &self.pool {
                CloseablePool::Sqlite(pool) => {
                    crate::sqlite::backup::export_database(pool, path, crate::BackupMode::Directory)
                        .await
                        .unwrap()
                }
                CloseablePool::Postgres(pool) => crate::postgres::backup::export_database(
                    pool,
                    path,
                    crate::BackupMode::Directory,
                )
                .await
                .unwrap(),
            }
        }

        async fn restore_fixture(
            &self,
            path: &std::path::Path,
            manifest: &crate::BackupManifest,
        ) -> Result<crate::RestoreValidationReport, crate::BackupError> {
            match &self.pool {
                CloseablePool::Sqlite(pool) => {
                    crate::sqlite::backup::restore_database(pool, path, manifest).await
                }
                CloseablePool::Postgres(pool) => {
                    crate::postgres::backup::restore_database(pool, path, manifest).await
                }
            }
        }

        async fn backfill_post_search_projections(&self) {
            match &self.pool {
                CloseablePool::Sqlite(pool) => backfill_post_search_projections(pool)
                    .await
                    .expect("startup search backfill succeeds"),
                CloseablePool::Postgres(pool) => backfill_post_search_projections(pool)
                    .await
                    .expect("startup search backfill succeeds"),
            }
        }

        async fn apply_post_search_candidates(&self, candidates: &[PostSearchBackfillCandidate]) {
            match &self.pool {
                CloseablePool::Sqlite(pool) => {
                    <sqlx::Sqlite as PostDialect>::apply_post_search_backfill(pool, candidates)
                        .await
                        .expect("SQLite search batch applies");
                }
                CloseablePool::Postgres(pool) => {
                    <sqlx::Postgres as PostDialect>::apply_post_search_backfill(pool, candidates)
                        .await
                        .expect("PostgreSQL search batch applies");
                }
            }
        }

        async fn seed_legacy_post_media(&self) {
            let insert_user = match &self.pool {
                CloseablePool::Sqlite(_) => {
                    "INSERT INTO users \
                     (user_id, username, password_hash, created_at) \
                     VALUES (404, 'migration-media-author', 'hash', CURRENT_TIMESTAMP)"
                }
                CloseablePool::Postgres(_) => {
                    "INSERT INTO users \
                     (user_id, username, password_hash, created_at) \
                     OVERRIDING SYSTEM VALUE \
                     VALUES (404, 'migration-media-author', 'hash', CURRENT_TIMESTAMP)"
                }
            };
            let insert_post = match &self.pool {
                CloseablePool::Sqlite(_) => {
                    r#"
                    INSERT INTO posts
                    (post_id, user_id, title, slug, body, format, rendered_html, created_at, updated_at)
                    VALUES (505, 404, NULL, 'migration-media', 'body', 'html',
                    '<img src="/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/relative.jpg">
                     <img src="https://example.com/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/same.jpg">
                     <img src="https://foreign.example/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/foreign.jpg">
                     <img src="//example.com/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/scheme.jpg">
                     <img src="http://example.com/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/overlap.jpg">
                     <img src="//example.com/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/overlap.jpg">',
                     CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)
                "#
                }
                CloseablePool::Postgres(_) => {
                    r#"
                    INSERT INTO posts
                    (post_id, user_id, title, slug, body, format, rendered_html, created_at, updated_at)
                    OVERRIDING SYSTEM VALUE
                    VALUES (505, 404, NULL, 'migration-media', 'body', 'html',
                    '<img src="/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/relative.jpg">
                     <img src="https://example.com/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/same.jpg">
                     <img src="https://foreign.example/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/foreign.jpg">
                     <img src="//example.com/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/scheme.jpg">
                     <img src="http://example.com/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/overlap.jpg">
                     <img src="//example.com/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/overlap.jpg">',
                     CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)
                "#
                }
            };
            self.pool.execute(insert_user).await.unwrap();
            self.pool.execute(insert_post).await.unwrap();
            self.pool
                .execute(
                    "INSERT INTO post_media (post_id, source, sha256, filename) VALUES \
                     (505, 'upload', 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855', 'relative.jpg'), \
                     (505, 'upload', 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855', 'same.jpg'), \
                     (505, 'upload', 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855', 'foreign.jpg'), \
                     (505, 'upload', 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855', 'scheme.jpg'), \
                     (505, 'upload', 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855', 'overlap.jpg')",
                )
                .await
                .unwrap();
        }

        async fn post_media_references(&self) -> Vec<(String, String, String, String, String)> {
            self.pool
                .string_quintuples(
                    "SELECT source, sha256, filename, reference_kind, reference_form FROM post_media \
                     ORDER BY source, sha256, filename, reference_kind, reference_form",
                )
                .await
                .expect("post media rows query succeeds")
        }

        async fn seed_subscription_graph(&self, subscriber_ref: Option<&SubscriberRef>) {
            let insert_user = match &self.pool {
                CloseablePool::Sqlite(_) => {
                    "INSERT INTO users \
                     (user_id, username, password_hash, created_at) \
                     VALUES (101, 'migration-author', 'hash', CURRENT_TIMESTAMP)"
                }
                CloseablePool::Postgres(_) => {
                    "INSERT INTO users \
                     (user_id, username, password_hash, created_at) \
                     OVERRIDING SYSTEM VALUE \
                     VALUES (101, 'migration-author', 'hash', CURRENT_TIMESTAMP)"
                }
            };
            self.pool.execute(insert_user).await.unwrap();
            if let Some(subscriber_ref) = subscriber_ref {
                crate::with_closeable_pool!(&self.pool, pool, {
                    sqlx::query(
                        "INSERT INTO subscriptions \
                         (subscription_id, author_user_id, channel_id, subscriber_ref, status_id, created_at) \
                         SELECT 202, 101, channels.channel_id, $1, \
                                subscription_statuses.status_id, CURRENT_TIMESTAMP \
                         FROM channels CROSS JOIN subscription_statuses \
                         WHERE channels.name = 'local' AND subscription_statuses.name = 'active'",
                    )
                    .bind_storage(subscriber_ref)
                    .execute(pool)
                    .await
                    .map(|_| ())
                })
                .unwrap();
            } else {
                self.pool
                    .execute(
                        "INSERT INTO subscriptions \
                         (subscription_id, author_user_id, channel_id, subscriber_ref, status_id, created_at) \
                         SELECT 202, 101, channels.channel_id, '', \
                                subscription_statuses.status_id, CURRENT_TIMESTAMP \
                         FROM channels CROSS JOIN subscription_statuses \
                         WHERE channels.name = 'local' AND subscription_statuses.name = 'active'",
                    )
                    .await
                    .unwrap();
            }
            self.pool
                .execute(
                    "INSERT INTO audiences (audience_id, author_user_id, name, created_at) \
                     VALUES (303, 101, 'migration-audience', CURRENT_TIMESTAMP)",
                )
                .await
                .unwrap();
            self.pool
                .execute(
                    "INSERT INTO audience_members (audience_id, subscription_id, author_user_id) \
                     VALUES (303, 202, 101)",
                )
                .await
                .unwrap();
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0044_backfills_legacy_post_media_origins_from_rendered_html(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(26).await.unwrap();
        db.seed_legacy_post_media().await;

        db.migrate_to(44).await.unwrap();
        db.drain_pending_code_migrations().await;

        assert_eq!(
            db.pool
                .scalar_i64("SELECT MAX(version) FROM _sqlx_migrations")
                .await
                .unwrap(),
            44
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_media WHERE reference_kind = 'legacy'")
                .await
                .unwrap(),
            0,
            "startup backfill must replace every pre-provenance row"
        );
        let references = db.post_media_references().await;
        assert_eq!(references.len(), 6);
        assert!(references.iter().any(|(_, _, filename, kind, form)| {
            filename == "relative.jpg" && kind == "local" && form.ends_with("/relative.jpg")
        }));
        assert!(references.iter().any(|(_, _, filename, kind, form)| {
            filename == "same.jpg" && kind == "absolute" && form.starts_with("https://example.com/")
        }));
        assert!(references.iter().any(|(_, _, filename, kind, form)| {
            filename == "scheme.jpg"
                && kind == "scheme_relative"
                && form.starts_with("//example.com/")
        }));
        assert_eq!(
            references
                .iter()
                .filter(|(_, _, filename, _, _)| filename == "overlap.jpg")
                .count(),
            2,
            "absolute and scheme-relative spellings remain distinct exact rows"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn pending_code_migrations_are_ordered_reusable_and_reject_unknown_operations(
        #[case] backend: Backend,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(44).await.unwrap();
        db.pool
            .execute("INSERT INTO pending_code_migrations (operation) VALUES ('not_registered')")
            .await
            .unwrap();
        db.pool
            .execute("INSERT INTO pending_code_migrations (operation) VALUES ('backfill_post_media_references')")
            .await
            .unwrap();
        let authorized = AtomicUsize::new(0);
        let error = db
            .drain_pending(&|| {
                authorized.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await
            .expect_err("unknown operation stops before the following operation");
        assert!(error.to_string().contains("not_registered"));
        assert_eq!(authorized.load(Ordering::SeqCst), 2);
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            2,
            "the earlier migration committed and the unknown row remains"
        );
        db.pool
            .execute("DELETE FROM pending_code_migrations WHERE operation = 'not_registered'")
            .await
            .unwrap();
        db.drain_pending_code_migrations().await;
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0
        );
        db.pool
            .execute("INSERT INTO pending_code_migrations (operation) VALUES ('backfill_post_media_references')")
            .await
            .unwrap();
        db.drain_pending_code_migrations().await;
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0,
            "a later SQLx migration can enqueue the same operation again"
        );
        let error = db
            .drain_pending(&|| unreachable!("a drained queue must not request authorization"))
            .await;
        assert!(error.is_ok(), "no pending row needs no authorization");
    }

    #[apply(backends)]
    #[tokio::test]
    async fn pending_code_migration_rolls_back_work_if_queue_delete_fails(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(26).await.unwrap();
        db.seed_legacy_post_media().await;
        db.migrate_to(44).await.unwrap();
        let legacy_before = db
            .pool
            .scalar_i64("SELECT COUNT(*) FROM post_media WHERE reference_kind = 'legacy'")
            .await
            .unwrap();
        match backend {
            Backend::Sqlite => {
                db.pool.execute(
                    "CREATE TRIGGER reject_queue_delete BEFORE DELETE ON pending_code_migrations
                     BEGIN SELECT RAISE(ABORT, 'injected queue delete failure'); END",
                ).await.unwrap();
            }
            Backend::Postgres => {
                db.pool.execute(
                    "CREATE FUNCTION reject_queue_delete() RETURNS trigger LANGUAGE plpgsql AS $$
                     BEGIN RAISE EXCEPTION 'injected queue delete failure'; END; $$",
                ).await.unwrap();
                db.pool.execute(
                    "CREATE TRIGGER reject_queue_delete BEFORE DELETE ON pending_code_migrations
                     FOR EACH ROW EXECUTE FUNCTION reject_queue_delete()",
                ).await.unwrap();
            }
        }
        let error = db
            .drain_pending(&|| Ok(()))
            .await
            .expect_err("injected delete fails");
        assert!(error.to_string().contains("injected queue delete failure"));
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_media WHERE reference_kind = 'legacy'")
                .await
                .unwrap(),
            legacy_before,
            "the derived changes roll back with the pending row"
        );
        let drop_trigger = match backend {
            Backend::Sqlite => "DROP TRIGGER reject_queue_delete",
            Backend::Postgres => "DROP TRIGGER reject_queue_delete ON pending_code_migrations",
        };
        db.pool.execute(drop_trigger).await.unwrap();
        db.drain_pending_code_migrations().await;
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_media WHERE reference_kind = 'legacy'")
                .await
                .unwrap(),
            0
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn sqlx_failure_returns_no_opened_storage_or_rust_operation(#[case] backend: Backend) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(43).await.unwrap();
        match backend {
            Backend::Sqlite => {
                db.pool
                    .execute(
                        "CREATE TRIGGER reject_enqueue BEFORE INSERT ON pending_code_migrations
                     BEGIN SELECT RAISE(ABORT, 'injected SQLx failure'); END",
                    )
                    .await
                    .unwrap();
            }
            Backend::Postgres => {
                db.pool
                    .execute(
                        "CREATE FUNCTION reject_enqueue() RETURNS trigger LANGUAGE plpgsql AS $$
                     BEGIN RAISE EXCEPTION 'injected SQLx failure'; END; $$",
                    )
                    .await
                    .unwrap();
                db.pool
                    .execute(
                        "CREATE TRIGGER reject_enqueue BEFORE INSERT ON pending_code_migrations
                     FOR EACH ROW EXECUTE FUNCTION reject_enqueue()",
                    )
                    .await
                    .unwrap();
            }
        }
        let open =
            crate::open_existing_database(&db.options, &crate::StorageRuntimeConfig::default())
                .await;
        assert!(
            open.is_err(),
            "SQLx failure must prevent handing out a storage factory"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT MAX(version) FROM _sqlx_migrations")
                .await
                .unwrap(),
            43
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0,
            "the failing SQLx migration did not enqueue any Rust work"
        );
        let drop_trigger = match backend {
            Backend::Sqlite => "DROP TRIGGER reject_enqueue",
            Backend::Postgres => "DROP TRIGGER reject_enqueue ON pending_code_migrations",
        };
        db.pool.execute(drop_trigger).await.unwrap();
        crate::open_existing_database(&db.options, &crate::StorageRuntimeConfig::default())
            .await
            .expect("next open completes SQLx and drains Rust work");
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0047_rebuilds_existing_code_blocks_without_author_edits(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(46).await.unwrap();
        db.drain_pending_code_migrations().await;
        let user = match backend {
            Backend::Sqlite => {
                "INSERT INTO users (user_id, username, password_hash, created_at) VALUES (404, 'code-author', 'hash', CURRENT_TIMESTAMP)"
            }
            Backend::Postgres => {
                "INSERT INTO users (user_id, username, password_hash, created_at) OVERRIDING SYSTEM VALUE VALUES (404, 'code-author', 'hash', CURRENT_TIMESTAMP)"
            }
        };
        db.pool.execute(user).await.unwrap();
        let posts = match backend {
            Backend::Sqlite => {
                r#"INSERT INTO posts (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at, deleted_at) VALUES
                (505, 404, 'old-org', '#+begin_src emacs-lisp
(message "hello")
#+end_src', 'org', '<p>old Org</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL),
                (506, 404, 'old-markdown', '```haskell
main = putStrLn "hello"
```', 'markdown', '<p>old Markdown</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL),
                (507, 404, 'old-deleted', '#+begin_src emacs-lisp
(message "gone")
#+end_src', 'org', '<p>old Deleted</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-03-01T00:00:00Z'),
                (508, 404, 'old-html', '<p>authored</p>', 'html', '<p>old HTML</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL)"#
            }
            Backend::Postgres => {
                r#"INSERT INTO posts (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at, deleted_at) OVERRIDING SYSTEM VALUE VALUES
                (505, 404, 'old-org', '#+begin_src emacs-lisp
(message "hello")
#+end_src', 'org', '<p>old Org</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL),
                (506, 404, 'old-markdown', '```haskell
main = putStrLn "hello"
```', 'markdown', '<p>old Markdown</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL),
                (507, 404, 'old-deleted', '#+begin_src emacs-lisp
(message "gone")
#+end_src', 'org', '<p>old Deleted</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-03-01T00:00:00Z'),
                (508, 404, 'old-html', '<p>authored</p>', 'html', '<p>old HTML</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL)"#
            }
        };
        db.pool.execute(posts).await.unwrap();
        db.pool
            .execute(
                "INSERT INTO post_audiences (post_id, target_kind_id, audience_id)
             SELECT 505, kind_id, NULL FROM target_kinds WHERE name = 'public'",
            )
            .await
            .unwrap();
        db.pool.execute(
            "INSERT INTO post_revisions (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at)
             SELECT post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at FROM posts WHERE post_id = 505",
        ).await.unwrap();
        let snapshots = "SELECT CAST(post_id AS TEXT), body, rendered_html, CAST(updated_at AS TEXT), COALESCE(CAST(deleted_at AS TEXT), '') FROM posts ORDER BY post_id";
        let before = db.pool.string_quintuples(snapshots).await.unwrap();
        let revisions =
            "SELECT body, rendered_html, CAST(updated_at AS TEXT), '', '' FROM post_revisions";
        let old_revisions = db.pool.string_quintuples(revisions).await.unwrap();

        db.migrate_to(47).await.unwrap();
        assert_eq!(
            db.pool
                .scalar_i64("SELECT MAX(version) FROM _sqlx_migrations")
                .await
                .unwrap(),
            47
        );
        db.create_job_queue().await;
        assert_eq!(
            db.pool
                .string_quintuples("SELECT operation, '', '', '', '' FROM pending_code_migrations")
                .await
                .unwrap()[0]
                .0,
            "rebuild_rendered_posts"
        );
        let authorize = || Ok(());
        let error = host::test_faults::with_invalid_highlight_query(db.drain_pending(&authorize))
            .await
            .expect_err("a highlighter failure must stop the offline rebuild");
        let sqlx::Error::Decode(source) = error else {
            panic!("offline rendering must preserve a typed source: {error}");
        };
        assert!(matches!(
            source.downcast_ref::<host::render::HighlightError>(),
            Some(host::render::HighlightError::Initialization {
                language: "injected-invalid-query",
                ..
            })
        ));
        assert_eq!(db.pool.string_quintuples(snapshots).await.unwrap(), before);
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            1,
            "failed rendering leaves the queued rebuild available for retry"
        );
        db.drain_pending_code_migrations().await;

        let after = db.pool.string_quintuples(snapshots).await.unwrap();
        for (old, new) in before.iter().zip(&after) {
            assert_eq!(
                (
                    old.0.as_str(),
                    old.1.as_str(),
                    old.3.as_str(),
                    old.4.as_str()
                ),
                (
                    new.0.as_str(),
                    new.1.as_str(),
                    new.3.as_str(),
                    new.4.as_str()
                ),
                "authored body, identity, edit time and deletion remain unchanged"
            );
        }
        for post in after.iter().take(3) {
            assert!(
                post.2.contains("j-syn-"),
                "code block must be highlighted: {}",
                post.0
            );
        }
        assert_eq!(after[3].2, "<p>authored</p>");
        assert_eq!(
            db.pool.string_quintuples(revisions).await.unwrap(),
            old_revisions
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(),
            6,
            "only the public Org Post queues Site and User Feeds"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_projection_refresh_progress WHERE id = 1 AND completed = FALSE")
                .await
                .unwrap(),
            1,
            "bounded refresh can checkpoint without duplicate changes afterward"
        );
        // Current projection consumers require the complete current record schema.
        db.migrate_current().await.unwrap();
        let factory = match &db.pool {
            CloseablePool::Sqlite(pool) => crate::StorageFactory::sqlite(pool.clone()),
            CloseablePool::Postgres(pool) => crate::StorageFactory::postgres(pool.clone()),
        };
        factory.refresh_current_post_projections().await.unwrap();
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_projection_refresh_progress WHERE id = 1 AND completed = TRUE")
                .await
                .unwrap(),
            1,
            "the bounded checkpoint follows the offline rebuild"
        );
        assert_eq!(
            db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(),
            6,
            "unchanged projections must not enqueue duplicate events"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0045_runs_media_repair_before_render_rebuild(#[case] backend: Backend) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(26).await.unwrap();
        db.seed_legacy_post_media().await;
        db.migrate_to(45).await.unwrap();
        let pending = db
            .pool
            .string_quintuples(
                "SELECT operation, '', '', '', '' FROM pending_code_migrations ORDER BY queue_id",
            )
            .await
            .unwrap();
        assert_eq!(
            pending.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
            ["backfill_post_media_references", "rebuild_rendered_posts"]
        );
        db.drain_pending_code_migrations().await;
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_media WHERE subject_kind = 'current'")
                .await
                .unwrap(),
            0,
            "rebuild reconciles the backfilled references against the current authored body"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0048_requeues_full_current_post_rebuild(#[case] backend: Backend) {
        // The new migration must enqueue work even on an instance that drained 0047.
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(47).await.unwrap();
        db.drain_pending_code_migrations().await;
        let user = match backend {
            Backend::Sqlite => {
                "INSERT INTO users (user_id, username, password_hash, created_at) VALUES (60, 'footnote-author', 'hash', CURRENT_TIMESTAMP)"
            }
            Backend::Postgres => {
                "INSERT INTO users (user_id, username, password_hash, created_at) OVERRIDING SYSTEM VALUE VALUES (60, 'footnote-author', 'hash', CURRENT_TIMESTAMP)"
            }
        };
        db.pool.execute(user).await.unwrap();
        let posts = match backend {
            Backend::Sqlite => "INSERT INTO posts (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, deleted_at) VALUES
                (61, 60, 'footnote-one', 'reference[fn:n]\n\n[fn:n] note', 'org', '<p>old</p>', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NULL),
                (62, 60, 'footnote-two', 'reference[fn:n]\n\n[fn:n] note', 'org', '<p>old</p>', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            Backend::Postgres => "INSERT INTO posts (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, deleted_at) OVERRIDING SYSTEM VALUE VALUES
                (61, 60, 'footnote-one', 'reference[fn:n]\n\n[fn:n] note', 'org', '<p>old</p>', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NULL),
                (62, 60, 'footnote-two', 'reference[fn:n]\n\n[fn:n] note', 'org', '<p>old</p>', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        };
        db.pool.execute(posts).await.unwrap();
        db.pool.execute(
            "INSERT INTO post_revisions (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at)
             SELECT post_id, user_id, slug, body, format, rendered_html, created_at, updated_at FROM posts WHERE post_id = 61",
        ).await.unwrap();
        let before = db.pool.string_quintuples(
            "SELECT CAST(post_id AS TEXT), body, rendered_html, CAST(updated_at AS TEXT), COALESCE(CAST(deleted_at AS TEXT), '') FROM posts ORDER BY post_id",
        ).await.unwrap();
        db.migrate_to(48).await.unwrap();
        let pending = db
            .pool
            .string_quintuples(
                "SELECT operation, '', '', '', '' FROM pending_code_migrations ORDER BY queue_id",
            )
            .await
            .unwrap();
        assert_eq!(
            pending.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
            ["rebuild_rendered_posts"],
            "the follow-up migration reuses the full current-Post rebuild"
        );
        db.drain_pending_code_migrations().await;
        let after = db.pool.string_quintuples(
            "SELECT CAST(post_id AS TEXT), body, rendered_html, CAST(updated_at AS TEXT), COALESCE(CAST(deleted_at AS TEXT), '') FROM posts ORDER BY post_id",
        ).await.unwrap();
        for (index, id) in [61, 62].into_iter().enumerate() {
            assert_eq!(
                after[index].1, before[index].1,
                "authored Org source is immutable"
            );
            assert_eq!(after[index].3, before[index].3, "edit time is immutable");
            assert_eq!(
                after[index].4, before[index].4,
                "deletion time is immutable"
            );
            assert!(
                after[index].2.contains(&format!("id=\"post-{id}-fn-1\"")),
                "{}",
                after[index].2
            );
            assert!(
                after[index]
                    .2
                    .contains(&format!("href=\"#post-{id}-fnref-1-1\"")),
                "{}",
                after[index].2
            );
        }
        assert_ne!(
            after[0].2, after[1].2,
            "identical source gets distinct Post anchors"
        );
        let revision = db
            .pool
            .string_quintuples(
                "SELECT body, rendered_html, '', '', '' FROM post_revisions WHERE post_id = 61",
            )
            .await
            .unwrap();
        assert_eq!(revision[0].0, before[0].1);
        assert_eq!(
            revision[0].1, before[0].2,
            "historical Revision is immutable"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0,
            "the existing dispatcher consumes the follow-up request"
        );
    }

    async fn seed_verse_upgrade(db: &MigrationDatabase, backend: Backend) {
        let user = match backend {
            Backend::Sqlite => {
                "INSERT INTO users (user_id, username, password_hash, created_at) VALUES (90, 'verse-author', 'hash', CURRENT_TIMESTAMP)"
            }
            Backend::Postgres => {
                "INSERT INTO users (user_id, username, password_hash, created_at) OVERRIDING SYSTEM VALUE VALUES (90, 'verse-author', 'hash', CURRENT_TIMESTAMP)"
            }
        };
        db.pool.execute(user).await.unwrap();
        let posts = match backend {
            Backend::Sqlite => "INSERT INTO posts (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at, deleted_at) VALUES
             (91, 90, 'verse-public', '#+begin_verse\nFirst *bold* line.\n  Second line.\n\nLast line.\n#+end_verse', 'org', '<p>stale verse</p>', '2020-01-01T00:00:00Z', '2020-02-01T00:00:00Z', '2020-02-01T00:00:00Z', NULL),
             (92, 90, 'verse-deleted', '#+begin_verse\nFirst line.\nSecond line.\n#+end_verse', 'org', '<p>stale deleted</p>', '2020-01-01T00:00:00Z', '2020-02-01T00:00:00Z', '2020-02-01T00:00:00Z', '2020-03-01T00:00:00Z'),
             (93, 90, 'unchanged', '<p>unchanged</p>', 'html', '<p>unchanged</p>', '2020-01-01T00:00:00Z', '2020-02-01T00:00:00Z', '2020-02-01T00:00:00Z', NULL)",
            Backend::Postgres => "INSERT INTO posts (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at, deleted_at) OVERRIDING SYSTEM VALUE VALUES
             (91, 90, 'verse-public', '#+begin_verse\nFirst *bold* line.\n  Second line.\n\nLast line.\n#+end_verse', 'org', '<p>stale verse</p>', '2020-01-01T00:00:00Z', '2020-02-01T00:00:00Z', '2020-02-01T00:00:00Z', NULL),
             (92, 90, 'verse-deleted', '#+begin_verse\nFirst line.\nSecond line.\n#+end_verse', 'org', '<p>stale deleted</p>', '2020-01-01T00:00:00Z', '2020-02-01T00:00:00Z', '2020-02-01T00:00:00Z', '2020-03-01T00:00:00Z'),
             (93, 90, 'unchanged', '<p>unchanged</p>', 'html', '<p>unchanged</p>', '2020-01-01T00:00:00Z', '2020-02-01T00:00:00Z', '2020-02-01T00:00:00Z', NULL)",
        };
        db.pool.execute(posts).await.unwrap();
        db.pool.execute(
            "INSERT INTO post_audiences (post_id, target_kind_id, audience_id)
             SELECT p.post_id, tk.kind_id, NULL FROM posts p CROSS JOIN target_kinds tk WHERE tk.name = 'public'"
        ).await.unwrap();
        db.pool.execute(
            "INSERT INTO post_revisions (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at)
             SELECT post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at FROM posts WHERE post_id = 91"
        ).await.unwrap();
        db.pool.execute(
            "INSERT INTO feed_cache (feed_url, body, etag, content_type, representation_modified_at, generated_at, semantic_fingerprint)
             VALUES ('/feed.rss', 'stale', 'old-etag', 'application/rss+xml', '2020-02-01T00:00:00Z', '2020-02-01T00:00:00Z', 'old-fingerprint')"
        ).await.unwrap();
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0050_rebuilds_verse_after_prior_requests_completed(
        #[case] backend: Backend,
    ) {
        const AUTHORED: &str = "SELECT slug, body, CAST(updated_at AS TEXT), COALESCE(CAST(deleted_at AS TEXT), ''), CAST(mutation_version AS TEXT) FROM posts ORDER BY post_id";
        const RENDERED: &str = "SELECT rendered_html, '', '', '', '' FROM posts ORDER BY post_id";
        const HISTORY: &str = "SELECT body, rendered_html, CAST(updated_at AS TEXT), slug, format FROM post_revisions";
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(49).await.unwrap();
        db.drain_pending_code_migrations().await;
        seed_verse_upgrade(&db, backend).await;
        let before = db.pool.string_quintuples(AUTHORED).await.unwrap();
        let history = db.pool.string_quintuples(HISTORY).await.unwrap();
        let member_etag = |row: &(String, String, String, String, String)| {
            host::etag::PostContentEtag {
                timezone: &common::time::PublicationTimezone::utc(),
                title: None,
                slug: &row.0.parse().unwrap(),
                body: &row.1.parse().unwrap(),
                format: common::render::PostFormat::Org,
                summary: None,
                tags: vec![],
                audiences: vec![common::visibility::AudienceTarget::Public],
                draft: false,
            }
            .etag()
        };
        let etag_before = member_etag(&before[0]);
        db.migrate_to(50).await.unwrap();
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM pending_code_migrations WHERE operation = 'rebuild_rendered_posts'").await.unwrap(), 1);
        db.create_job_queue().await;
        db.drain_pending_code_migrations().await;
        let after = db.pool.string_quintuples(AUTHORED).await.unwrap();
        let rendered = db.pool.string_quintuples(RENDERED).await.unwrap();
        assert_eq!(
            after, before,
            "source, slug, edit/deletion times and mutation version remain authored"
        );
        assert_eq!(member_etag(&after[0]), etag_before);
        assert!(
            rendered[0].0.contains(
                "First <b>bold</b> line.<br>&nbsp;&nbsp;Second line.<br><br>Last line.<br>"
            ),
            "{}",
            rendered[0].0
        );
        assert!(
            rendered[1].0.contains("First line.<br>Second line.<br>"),
            "{}",
            rendered[1].0
        );
        assert_eq!(rendered[2].0, "<p>unchanged</p>");
        assert_eq!(db.pool.string_quintuples(HISTORY).await.unwrap(), history);
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM feed_cache WHERE feed_url = '/feed.rss'")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(),
            6,
            "only changed public Post invalidates Site and User feeds"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_media")
                .await
                .unwrap(),
            0,
            "text-only verse has no Media references"
        );
        db.migrate_current().await.unwrap();
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM pending_code_migrations WHERE operation = 'rebuild_rendered_posts'").await.unwrap(), 0, "the completed verse rebuild is not requeued");
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM pending_code_migrations WHERE operation = 'normalize_comparable_instants_v1'").await.unwrap(), 1, "the newer canonical-instant transition remains independently pending");
        db.drain_pending_code_migrations().await;
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0
        );
        assert_eq!(db.pool.string_quintuples(RENDERED).await.unwrap(), rendered);
        assert_eq!(
            db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(),
            6,
            "reopen does not duplicate feed events"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0049_requeues_quality_rebuild_without_restarting_refresh(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(48).await.unwrap();
        db.drain_pending_code_migrations().await;
        let user = match backend {
            Backend::Sqlite => {
                "INSERT INTO users (user_id, username, password_hash, created_at)
                VALUES (80, 'quality-author', 'hash', CURRENT_TIMESTAMP)"
            }
            Backend::Postgres => {
                "INSERT INTO users (user_id, username, password_hash, created_at)
                OVERRIDING SYSTEM VALUE VALUES (80, 'quality-author', 'hash', CURRENT_TIMESTAMP)"
            }
        };
        db.pool.execute(user).await.unwrap();
        let posts = match backend {
            Backend::Sqlite => {
                r#"INSERT INTO posts
                (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at, deleted_at) VALUES
                (81, 80, 'quality-org', '#+begin_src elisp
(message "hello")
#+end_src', 'org', '<p>old Org</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL),
                (82, 80, 'quality-md', '```haskell
{-# LANGUAGE Broken #-
module Main where
```', 'markdown', '<p>old Markdown</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL),
                (83, 80, 'quality-deleted', '#+begin_src elisp
(message "gone")
#+end_src', 'org', '<p>old Deleted</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-03-01T00:00:00Z'),
                (84, 80, 'quality-html', '<p>authored</p>', 'html', '<p>old HTML</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL)"#
            }
            Backend::Postgres => {
                r#"INSERT INTO posts
                (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at, deleted_at)
                OVERRIDING SYSTEM VALUE VALUES
                (81, 80, 'quality-org', '#+begin_src elisp
(message "hello")
#+end_src', 'org', '<p>old Org</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL),
                (82, 80, 'quality-md', '```haskell
{-# LANGUAGE Broken #-
module Main where
```', 'markdown', '<p>old Markdown</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL),
                (83, 80, 'quality-deleted', '#+begin_src elisp
(message "gone")
#+end_src', 'org', '<p>old Deleted</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-03-01T00:00:00Z'),
                (84, 80, 'quality-html', '<p>authored</p>', 'html', '<p>old HTML</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL)"#
            }
        };
        db.pool.execute(posts).await.unwrap();
        db.pool
            .execute(
                "INSERT INTO post_audiences (post_id, target_kind_id, audience_id)
             SELECT 81, kind_id, NULL FROM target_kinds WHERE name = 'public'",
            )
            .await
            .unwrap();
        db.pool.execute(
            "INSERT INTO post_revisions (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at)
             SELECT post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at
             FROM posts WHERE post_id = 81",
        ).await.unwrap();
        let snapshot = "SELECT CAST(post_id AS TEXT), body, rendered_html,
                        CAST(updated_at AS TEXT), COALESCE(CAST(deleted_at AS TEXT), '')
                        FROM posts ORDER BY post_id";
        let before = db.pool.string_quintuples(snapshot).await.unwrap();
        db.pool
            .execute(
                "UPDATE post_projection_refresh_progress
                 SET cursor_post_id = 77, completed = TRUE WHERE id = 1",
            )
            .await
            .unwrap();
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0,
            "older offline rebuilds have already drained"
        );

        db.migrate_to(49).await.unwrap();
        let progress = db
            .pool
            .string_quintuples(
                "SELECT CAST(version AS TEXT), CAST(cursor_post_id AS TEXT),
                        CAST(CASE WHEN completed THEN 1 ELSE 0 END AS TEXT), '', ''
                 FROM post_projection_refresh_progress WHERE id = 1",
            )
            .await
            .unwrap();
        assert_eq!(progress[0].0, "1");
        assert_eq!(progress[0].1, "77");
        assert_eq!(progress[0].2, "1");
        let pending = db
            .pool
            .string_quintuples(
                "SELECT operation, '', '', '', '' FROM pending_code_migrations ORDER BY queue_id",
            )
            .await
            .unwrap();
        assert_eq!(
            pending.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
            ["rebuild_rendered_posts"],
            "an already-completed installation must enqueue exactly one new rebuild"
        );
        db.migrate_to(49).await.unwrap();
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            1,
            "a repeated startup does not enqueue twice"
        );

        db.create_job_queue().await;
        db.drain_pending_code_migrations().await;
        let after = db.pool.string_quintuples(snapshot).await.unwrap();
        for (old, new) in before.iter().zip(&after) {
            assert_eq!(
                (&old.0, &old.1, &old.3, &old.4),
                (&new.0, &new.1, &new.3, &new.4),
                "identity, source, edit and deletion times stay authored"
            );
        }
        assert!(after[0].2.contains("j-syn-function-call"), "{}", after[0].2);
        assert!(after[1].2.contains("module Main where"), "{}", after[1].2);
        assert!(
            !after[1].2.contains("j-syn-keyword"),
            "the malformed Haskell block must not color the whole source"
        );
        assert!(
            after[2].2.contains("j-syn-function-call"),
            "the separate offline operation can rebuild a retained Deleted Post"
        );
        assert_eq!(after[3].2, "<p>authored</p>");
        let revision = db
            .pool
            .string_quintuples(
                "SELECT body, rendered_html, '', '', '' FROM post_revisions WHERE post_id = 81",
            )
            .await
            .unwrap();
        assert_eq!(revision[0].0, before[0].1);
        assert_eq!(
            revision[0].1, before[0].2,
            "historical Revision stays immutable"
        );
        assert_eq!(
            db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(),
            6,
            "only the changed public Org Post schedules Site and User feed formats"
        );
        let factory = match &db.pool {
            CloseablePool::Sqlite(pool) => crate::StorageFactory::sqlite(pool.clone()),
            CloseablePool::Postgres(pool) => crate::StorageFactory::postgres(pool.clone()),
        };
        factory.refresh_current_post_projections().await.unwrap();
        let checkpoint = db
            .pool
            .string_quintuples(
                "SELECT CAST(version AS TEXT), CAST(cursor_post_id AS TEXT),
                    CAST(CASE WHEN completed THEN 1 ELSE 0 END AS TEXT), '', ''
             FROM post_projection_refresh_progress WHERE id = 1",
            )
            .await
            .unwrap();
        assert_eq!(
            [
                checkpoint[0].0.as_str(),
                checkpoint[0].1.as_str(),
                checkpoint[0].2.as_str()
            ],
            ["1", "77", "1"]
        );
        assert_eq!(db.pool.string_quintuples(snapshot).await.unwrap(), after);
        assert_eq!(
            db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(),
            6,
            "completed version-1 pass must not duplicate offline rebuild events"
        );
        factory.refresh_current_post_projections().await.unwrap();
        assert_eq!(db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(), 6);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0045_rebuilds_only_changed_current_derivatives_and_public_feeds(
        #[case] backend: Backend,
    ) {
        use common::render::PostFormat;

        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(44).await.unwrap();
        db.drain_pending_code_migrations().await;
        let user = match backend {
            Backend::Sqlite => {
                "INSERT INTO users (user_id, username, password_hash, created_at) VALUES (404, 'rebuild-author', 'hash', CURRENT_TIMESTAMP)"
            }
            Backend::Postgres => {
                "INSERT INTO users (user_id, username, password_hash, created_at) OVERRIDING SYSTEM VALUE VALUES (404, 'rebuild-author', 'hash', CURRENT_TIMESTAMP)"
            }
        };
        db.pool.execute(user).await.unwrap();
        let posts = match backend {
            Backend::Sqlite => "INSERT INTO posts (post_id, user_id, title, rendered_title, slug, body, format, rendered_html, created_at, updated_at, published_at, deleted_at) VALUES
                (505, 404, 'A---B...', 'A---B...', 'rebuild-org', 'A---B...', 'org', '<p>A---B...</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL),
                (506, 404, NULL, NULL, 'rebuild-markdown', 'word', 'markdown', '<p>word</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL),
                (507, 404, NULL, NULL, 'rebuild-html', '<p>fixed</p>', 'html', '<p>fixed</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL),
                (508, 404, 'Deleted--', 'Deleted--', 'rebuild-deleted', 'Deleted---...', 'org', '<p>Deleted---...</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-03-01T00:00:00Z')",
            Backend::Postgres => "INSERT INTO posts (post_id, user_id, title, rendered_title, slug, body, format, rendered_html, created_at, updated_at, published_at, deleted_at) OVERRIDING SYSTEM VALUE VALUES
                (505, 404, 'A---B...', 'A---B...', 'rebuild-org', 'A---B...', 'org', '<p>A---B...</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL),
                (506, 404, NULL, NULL, 'rebuild-markdown', 'word', 'markdown', '<p>word</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL),
                (507, 404, NULL, NULL, 'rebuild-html', '<p>fixed</p>', 'html', '<p>fixed</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', NULL, NULL),
                (508, 404, 'Deleted--', 'Deleted--', 'rebuild-deleted', 'Deleted---...', 'org', '<p>Deleted---...</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', '2025-03-01T00:00:00Z')",
        };
        db.pool.execute(posts).await.unwrap();
        db.pool
            .execute("UPDATE posts SET rendered_html = '<p>stale</p>' WHERE post_id = 506")
            .await
            .unwrap();
        let title_only = match backend {
            Backend::Sqlite => "INSERT INTO posts (post_id, user_id, title, rendered_title, slug, body, format, rendered_html, created_at, updated_at)
                 VALUES (509, 404, 'title', 'stale', 'title-only', '<p>fixed</p>', 'html', '<p>fixed</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z')",
            Backend::Postgres => "INSERT INTO posts (post_id, user_id, title, rendered_title, slug, body, format, rendered_html, created_at, updated_at)
                 OVERRIDING SYSTEM VALUE VALUES (509, 404, 'title', 'stale', 'title-only', '<p>fixed</p>', 'html', '<p>fixed</p>', '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z')",
        };
        db.pool.execute(title_only).await.unwrap();
        db.pool
            .execute(
                "INSERT INTO post_audiences (post_id, target_kind_id, audience_id)
             SELECT 505, kind_id, NULL FROM target_kinds WHERE name = 'public'",
            )
            .await
            .unwrap();
        db.pool.execute(
            "INSERT INTO post_revisions (post_id, user_id, title, rendered_title, slug, body, format, rendered_html, created_at, updated_at, published_at)
             SELECT post_id, user_id, title, rendered_title, slug, body, format, rendered_html, created_at, updated_at, published_at FROM posts WHERE post_id = 505",
        ).await.unwrap();
        db.pool
            .execute("INSERT INTO tags (tag_slug) VALUES ('topic')")
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO post_tags (post_id, tag_id, tag_display)
             SELECT 505, tag_id, 'Topic' FROM tags WHERE tag_slug = 'topic'",
            )
            .await
            .unwrap();
        // The current upgrade also normalizes physical timestamp spelling.
        // Compare the immutable instant, retaining every other snapshot field.
        let post_instants = |rows: Vec<(String, String, String, String, String)>| {
            rows.into_iter()
                .map(|(id, title, body, html, at)| {
                    (
                        id,
                        title,
                        body,
                        html,
                        at.parse::<common::time::UtcInstant>().unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let revision_instants = |rows: Vec<(String, String, String, String, String)>| {
            rows.into_iter()
                .map(|(title, body, html, at, rendered)| {
                    (
                        title,
                        body,
                        html,
                        at.parse::<common::time::UtcInstant>().unwrap(),
                        rendered,
                    )
                })
                .collect::<Vec<_>>()
        };
        let before = post_instants(db.pool.string_quintuples(
            "SELECT CAST(post_id AS TEXT), COALESCE(title, ''), body, rendered_html, CAST(updated_at AS TEXT)
             FROM posts ORDER BY post_id",
        ).await.unwrap());
        let revision_before = revision_instants(db.pool.string_quintuples(
            "SELECT title, body, rendered_html, CAST(updated_at AS TEXT), COALESCE(rendered_title, '') FROM post_revisions",
        ).await.unwrap());
        db.pool.execute(
            "INSERT INTO feed_cache (feed_url, body, etag, content_type, representation_modified_at, generated_at, semantic_fingerprint)
             VALUES ('/feed.rss', 'stale', 'old-etag', 'application/rss+xml', '2025-02-01T00:00:00Z', '2025-02-01T00:00:00Z', 'old-fingerprint')",
        ).await.unwrap();
        db.migrate_current().await.unwrap();
        db.drain_pending_code_migrations().await;
        let after = post_instants(db.pool.string_quintuples(
            "SELECT CAST(post_id AS TEXT), COALESCE(title, ''), body, rendered_html, CAST(updated_at AS TEXT)
             FROM posts ORDER BY post_id",
        ).await.unwrap());
        let org = host::render::render_post(
            Some("A---B...".parse().unwrap()),
            "A---B...".parse().unwrap(),
            PostFormat::Org,
        )
        .unwrap();
        assert_eq!(
            after[0].2, before[0].2,
            "authored Org source remains unchanged"
        );
        assert_eq!(after[0].3, org.rendered_html().as_ref());
        let current_title = db
            .pool
            .string_quintuples(
                "SELECT rendered_title, '', '', '', '' FROM posts WHERE post_id = 505",
            )
            .await
            .unwrap();
        assert_eq!(current_title[0].0, org.rendered_title().unwrap().as_ref());
        assert_eq!(after[0].4, before[0].4, "semantic edit time is unchanged");
        assert_eq!(after[1].2, before[1].2, "Markdown source is unchanged");
        assert_eq!(
            after[1].3, "<p>word</p>\n",
            "Markdown derivative is rebuilt"
        );
        assert_eq!(after[1].4, before[1].4, "Markdown edit time is unchanged");
        assert_eq!(
            after[2], before[2],
            "HTML with current rendering is untouched"
        );
        assert_ne!(after[3].3, before[3].3, "retained Deleted Post is rebuilt");
        assert_eq!(after[3].4, before[3].4);
        assert_eq!(
            after[4].3, before[4].3,
            "title-only rebuild leaves HTML body unchanged"
        );
        assert_eq!(after[4].4, before[4].4);
        let title_only = db
            .pool
            .string_quintuples(
                "SELECT rendered_title, '', '', '', '' FROM posts WHERE post_id = 509",
            )
            .await
            .unwrap();
        assert_eq!(title_only[0].0, "title");
        assert_eq!(revision_instants(db.pool.string_quintuples(
            "SELECT title, body, rendered_html, CAST(updated_at AS TEXT), COALESCE(rendered_title, '') FROM post_revisions"
        ).await.unwrap()), revision_before, "historical Post Revision content and instants are immutable");
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_revisions")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM feed_cache WHERE feed_url = '/feed.rss'")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(),
            12,
            "only changed public Post affects site, User, and Tag feeds in three formats"
        );
        let paths = db
            .pool
            .string_quintuples(
                "SELECT job_key, '', '', '', '' FROM job_queue WHERE kind = 'feed.regenerate' ORDER BY job_key",
            )
            .await
            .unwrap();
        assert!(
            paths
                .iter()
                .any(|path| path.0.contains("/tags/topic/feed.rss")),
            "affected Tag Syndication Feeds are queued for regeneration"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0
        );
        db.pool
            .execute(
                "INSERT INTO pending_code_migrations (operation) VALUES ('rebuild_rendered_posts')",
            )
            .await
            .unwrap();
        db.drain_pending_code_migrations().await;
        assert_eq!(
            db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(),
            12,
            "byte-identical repeat rebuild produces no publish work"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0045_reconciles_current_media_and_rolls_back_failed_attempt(
        #[case] backend: Backend,
    ) {
        const HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(44).await.unwrap();
        db.drain_pending_code_migrations().await;
        let user = match backend {
            Backend::Sqlite => {
                "INSERT INTO users (user_id, username, password_hash, created_at) VALUES (404, 'media-rebuild', 'hash', CURRENT_TIMESTAMP)"
            }
            Backend::Postgres => {
                "INSERT INTO users (user_id, username, password_hash, created_at) OVERRIDING SYSTEM VALUE VALUES (404, 'media-rebuild', 'hash', CURRENT_TIMESTAMP)"
            }
        };
        db.pool.execute(user).await.unwrap();
        let post = match backend {
            Backend::Sqlite => {
                r#"INSERT INTO posts (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at)
              VALUES (505, 404, 'changed-media', '<img src="/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/new.jpg">', 'html',
                 '<img src="/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/old.jpg">',
                 '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z')"#
            }
            Backend::Postgres => {
                r#"INSERT INTO posts (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at)
              OVERRIDING SYSTEM VALUE VALUES (505, 404, 'changed-media', '<img src="/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/new.jpg">', 'html',
                 '<img src="/media/upload/e3/b0/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855/old.jpg">',
                 '2025-01-01T00:00:00Z', '2025-02-01T00:00:00Z')"#
            }
        };
        db.pool.execute(post).await.unwrap();
        db.pool.execute(
            "INSERT INTO post_revisions (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at)
             SELECT post_id, user_id, slug, body, format, rendered_html, created_at, updated_at FROM posts WHERE post_id = 505",
        ).await.unwrap();
        let insert_media = format!(
            "INSERT INTO media (user_id, sha256, filename, source, content_type, size_bytes) VALUES
             (404, '{HASH}', 'old.jpg', 'upload', 'image/jpeg', 1),
             (404, '{HASH}', 'new.jpg', 'upload', 'image/jpeg', 1)"
        );
        let insert_current = format!(
            "INSERT INTO post_media (post_id, source, sha256, filename, reference_kind, reference_form)
             VALUES (505, 'upload', '{HASH}', 'old.jpg', 'local', '/media/upload/e3/b0/{HASH}/old.jpg')"
        );
        let insert_revision = format!(
            "INSERT INTO post_media (post_id, subject_kind, revision_id, source, sha256, filename, reference_kind, reference_form)
             SELECT 505, 'revision', revision_id, 'upload', '{HASH}', 'old.jpg', 'local', '/media/upload/e3/b0/{HASH}/old.jpg'
             FROM post_revisions WHERE post_id = 505"
        );
        crate::with_closeable_pool!(&db.pool, pool, {
            async {
                // All substitutions use the fixed test-only content hash.
                sqlx::query(sqlx::AssertSqlSafe(insert_media))
                    .execute(pool)
                    .await?;
                sqlx::query(sqlx::AssertSqlSafe(insert_current))
                    .execute(pool)
                    .await?;
                sqlx::query(sqlx::AssertSqlSafe(insert_revision))
                    .execute(pool)
                    .await?;
                Ok::<_, sqlx::Error>(())
            }
            .await
        })
        .unwrap();
        let original_html = db.pool.string_quintuples(
            "SELECT rendered_html, body, CAST(updated_at AS TEXT), '', '' FROM posts WHERE post_id = 505"
        ).await.unwrap();
        db.migrate_to(45).await.unwrap();
        db.create_job_queue().await;
        match backend {
            Backend::Sqlite => db
                .pool
                .execute(
                    "CREATE TRIGGER reject_rebuild_delete BEFORE DELETE ON pending_code_migrations
                 BEGIN SELECT RAISE(ABORT, 'injected rebuild failure'); END",
                )
                .await
                .unwrap(),
            Backend::Postgres => {
                db.pool.execute(
                    "CREATE FUNCTION reject_rebuild_delete() RETURNS trigger LANGUAGE plpgsql AS $$
                     BEGIN RAISE EXCEPTION 'injected rebuild failure'; END; $$"
                ).await.unwrap();
                db.pool.execute(
                    "CREATE TRIGGER reject_rebuild_delete BEFORE DELETE ON pending_code_migrations
                     FOR EACH ROW EXECUTE FUNCTION reject_rebuild_delete()"
                ).await.unwrap();
            }
        }
        let error = db
            .drain_pending(&|| Ok(()))
            .await
            .expect_err("failure after rebuild rolls back");
        assert!(error.to_string().contains("injected rebuild failure"));
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            1
        );
        assert_eq!(db.pool.string_quintuples(
            "SELECT rendered_html, body, CAST(updated_at AS TEXT), '', '' FROM posts WHERE post_id = 505"
        ).await.unwrap(), original_html, "rendering rolls back with the queue row");
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM post_media WHERE subject_kind = 'current' AND filename = 'old.jpg'").await.unwrap(), 1);
        let drop_trigger = match backend {
            Backend::Sqlite => "DROP TRIGGER reject_rebuild_delete",
            Backend::Postgres => "DROP TRIGGER reject_rebuild_delete ON pending_code_migrations",
        };
        db.pool.execute(drop_trigger).await.unwrap();
        db.drain_pending_code_migrations().await;
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0
        );
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM post_media WHERE subject_kind = 'current' AND filename = 'old.jpg'").await.unwrap(), 0);
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM post_media WHERE subject_kind = 'current' AND filename = 'new.jpg'").await.unwrap(), 1);
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM post_media WHERE subject_kind = 'revision' AND filename = 'old.jpg'").await.unwrap(), 1);
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM media WHERE user_id = 404")
                .await
                .unwrap(),
            2,
            "Media Record ownership is unchanged"
        );
        assert_eq!(
            db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(),
            0,
            "non-public derivative change does not create publish work"
        );
        assert_eq!(db.pool.string_quintuples(
            "SELECT body, CAST(updated_at AS TEXT), '', '', '' FROM posts WHERE post_id = 505"
        ).await.unwrap()[0].0, original_html[0].1);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0048_rebuilds_footnote_media_and_public_feeds_atomically(
        #[case] backend: Backend,
    ) {
        const HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(47).await.unwrap();
        db.drain_pending_code_migrations().await;
        let user = match backend {
            Backend::Sqlite => {
                "INSERT INTO users (user_id, username, password_hash, created_at) VALUES (404, 'note-author', 'hash', CURRENT_TIMESTAMP)"
            }
            Backend::Postgres => {
                "INSERT INTO users (user_id, username, password_hash, created_at) OVERRIDING SYSTEM VALUE VALUES (404, 'note-author', 'hash', CURRENT_TIMESTAMP)"
            }
        };
        db.pool.execute(user).await.unwrap();
        let body = format!("reference[fn:n]\n\n[fn:n] [[/media/upload/e3/b0/{HASH}/new.jpg]]");
        let post = match backend {
            Backend::Sqlite => format!(
                "INSERT INTO posts (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at) VALUES (505, 404, 'note-media', '{body}', 'org', '<p>old</p>', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
            ),
            Backend::Postgres => format!(
                "INSERT INTO posts (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at) OVERRIDING SYSTEM VALUE VALUES (505, 404, 'note-media', '{body}', 'org', '<p>old</p>', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
            ),
        };
        crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query(sqlx::AssertSqlSafe(post))
                .execute(pool)
                .await
                .map(|_| ())
        })
        .unwrap();
        db.pool
            .execute(
                "INSERT INTO post_audiences (post_id, target_kind_id, audience_id)
             SELECT 505, kind_id, NULL FROM target_kinds WHERE name = 'public'",
            )
            .await
            .unwrap();
        db.pool.execute(
            "INSERT INTO post_revisions (post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at)
             SELECT post_id, user_id, slug, body, format, rendered_html, created_at, updated_at, published_at FROM posts WHERE post_id = 505",
        ).await.unwrap();
        let media = format!(
            "INSERT INTO media (user_id, sha256, filename, source, content_type, size_bytes) VALUES
             (404, '{HASH}', 'old.jpg', 'upload', 'image/jpeg', 1),
             (404, '{HASH}', 'new.jpg', 'upload', 'image/jpeg', 1)"
        );
        let current = format!(
            "INSERT INTO post_media (post_id, source, sha256, filename, reference_kind, reference_form)
             VALUES (505, 'upload', '{HASH}', 'old.jpg', 'local', '/media/upload/e3/b0/{HASH}/old.jpg')"
        );
        crate::with_closeable_pool!(&db.pool, pool, {
            async {
                sqlx::query(sqlx::AssertSqlSafe(media))
                    .execute(pool)
                    .await?;
                sqlx::query(sqlx::AssertSqlSafe(current))
                    .execute(pool)
                    .await?;
                Ok::<_, sqlx::Error>(())
            }
            .await
        })
        .unwrap();
        db.pool.execute(
            "INSERT INTO feed_cache (feed_url, body, etag, content_type, representation_modified_at, generated_at, semantic_fingerprint)
             VALUES ('/feed.rss', 'stale', 'old-etag', 'application/rss+xml', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, 'old-fingerprint')",
        ).await.unwrap();
        let before = db.pool.string_quintuples(
            "SELECT rendered_html, body, CAST(updated_at AS TEXT), '', '' FROM posts WHERE post_id = 505"
        ).await.unwrap();
        db.migrate_to(48).await.unwrap();
        db.create_job_queue().await;
        match backend {
            Backend::Sqlite => db.pool.execute(
                "CREATE TRIGGER reject_note_rebuild_delete BEFORE DELETE ON pending_code_migrations
                 BEGIN SELECT RAISE(ABORT, 'injected footnote rebuild failure'); END",
            ).await.unwrap(),
            Backend::Postgres => {
                db.pool.execute(
                    "CREATE FUNCTION reject_note_rebuild_delete() RETURNS trigger LANGUAGE plpgsql AS $$
                     BEGIN RAISE EXCEPTION 'injected footnote rebuild failure'; END; $$",
                ).await.unwrap();
                db.pool.execute(
                    "CREATE TRIGGER reject_note_rebuild_delete BEFORE DELETE ON pending_code_migrations
                     FOR EACH ROW EXECUTE FUNCTION reject_note_rebuild_delete()",
                ).await.unwrap();
            }
        }
        let error = db
            .drain_pending(&|| Ok(()))
            .await
            .expect_err("injected failure aborts all effects");
        assert!(
            error
                .to_string()
                .contains("injected footnote rebuild failure")
        );
        assert_eq!(db.pool.string_quintuples(
            "SELECT rendered_html, body, CAST(updated_at AS TEXT), '', '' FROM posts WHERE post_id = 505"
        ).await.unwrap(), before);
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM post_media WHERE subject_kind = 'current' AND filename = 'old.jpg'").await.unwrap(), 1);
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM post_media WHERE subject_kind = 'current' AND filename = 'new.jpg'").await.unwrap(), 0);
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM feed_cache WHERE feed_url = '/feed.rss' AND etag = 'old-etag'").await.unwrap(), 1);
        assert_eq!(db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(), 0);
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            1
        );
        let drop_trigger = match backend {
            Backend::Sqlite => "DROP TRIGGER reject_note_rebuild_delete",
            Backend::Postgres => {
                "DROP TRIGGER reject_note_rebuild_delete ON pending_code_migrations"
            }
        };
        db.pool.execute(drop_trigger).await.unwrap();
        db.drain_pending_code_migrations().await;
        let after = db.pool.string_quintuples(
            "SELECT rendered_html, body, CAST(updated_at AS TEXT), '', '' FROM posts WHERE post_id = 505"
        ).await.unwrap();
        assert_eq!(
            after[0].1, before[0].1,
            "authored Org source stays unchanged"
        );
        assert_eq!(
            after[0].2, before[0].2,
            "semantic edit time stays unchanged"
        );
        assert!(
            after[0].0.contains("id=\"post-505-fn-1\""),
            "{}",
            after[0].0
        );
        assert!(after[0].0.contains("new.jpg"), "{}", after[0].0);
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM post_media WHERE subject_kind = 'current' AND filename = 'old.jpg'").await.unwrap(), 0);
        assert_eq!(db.pool.scalar_i64("SELECT COUNT(*) FROM post_media WHERE subject_kind = 'current' AND filename = 'new.jpg'").await.unwrap(), 1);
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_media WHERE subject_kind = 'current'")
                .await
                .unwrap(),
            1,
            "Media rows match only the sanitized referenced note"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM feed_cache WHERE feed_url = '/feed.rss'")
                .await
                .unwrap(),
            0
        );
        assert_eq!(db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(), 6);
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM pending_code_migrations")
                .await
                .unwrap(),
            0
        );
        let revision = db
            .pool
            .string_quintuples(
                "SELECT body, rendered_html, '', '', '' FROM post_revisions WHERE post_id = 505",
            )
            .await
            .unwrap();
        assert_eq!(revision[0].0, before[0].1);
        assert_eq!(
            revision[0].1, before[0].0,
            "historical Revision is untouched"
        );
        db.pool
            .execute(
                "INSERT INTO pending_code_migrations (operation) VALUES ('rebuild_rendered_posts')",
            )
            .await
            .unwrap();
        db.drain_pending_code_migrations().await;
        assert_eq!(
            db.pool.scalar_i64(FEED_REGENERATIONS).await.unwrap(),
            6,
            "repeat rebuild emits no duplicate events"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0039_adds_nullable_columns_without_repairing_existing_rows(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(38).await.unwrap();
        db.pool
            .execute(
                "INSERT INTO users (username, password_hash, created_at) \
                 VALUES ('rendered-title-author', 'hash', CURRENT_TIMESTAMP)",
            )
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO posts \
                 (user_id, title, slug, body, format, rendered_html, created_at, updated_at) \
                 VALUES ((SELECT user_id FROM users WHERE username = 'rendered-title-author'), \
                 'legacy title', 'legacy-title', 'body', 'markdown', '<p>body</p>', \
                 CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO post_revisions \
                 (post_id, user_id, title, slug, body, format, rendered_html, summary, \
                  created_at, updated_at, published_at, deleted_at) \
                 SELECT post_id, user_id, title, slug, body, format, rendered_html, NULL, \
                        created_at, updated_at, NULL, NULL \
                 FROM posts",
            )
            .await
            .unwrap();

        db.migrate_to(39).await.unwrap();

        let nullable_column_count = match &db.pool {
            CloseablePool::Sqlite(pool) => {
                sqlx::query_scalar::<_, RowCount>(
                    "SELECT COUNT(*) FROM pragma_table_info('posts') \
                     WHERE name = 'rendered_title' AND \"notnull\" = 0",
                )
                .fetch_one(pool)
                .await
                .unwrap()
                .into_u64()
                    + sqlx::query_scalar::<_, RowCount>(
                        "SELECT COUNT(*) FROM pragma_table_info('post_revisions') \
                         WHERE name = 'rendered_title' AND \"notnull\" = 0",
                    )
                    .fetch_one(pool)
                    .await
                    .unwrap()
                    .into_u64()
            }
            CloseablePool::Postgres(pool) => sqlx::query_scalar::<_, RowCount>(
                "SELECT COUNT(*) FROM information_schema.columns \
                 WHERE table_name IN ('posts', 'post_revisions') \
                 AND column_name = 'rendered_title' AND is_nullable = 'YES'",
            )
            .fetch_one(pool)
            .await
            .unwrap()
            .into_u64(),
        };
        assert_eq!(
            nullable_column_count, 2,
            "migration 0039 adds both Rendered Title columns as nullable"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM posts WHERE rendered_title IS NULL")
                .await
                .unwrap(),
            1,
            "migration 0039 does not repair an existing Post"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_revisions WHERE rendered_title IS NULL")
                .await
                .unwrap(),
            1,
            "migration 0039 does not repair an existing Post Revision"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0032_invalidates_pre_fingerprint_feed_cache_rows(#[case] backend: Backend) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(31).await.unwrap();
        db.pool
            .execute(
                "INSERT INTO feed_cache \
                 (feed_url, body, etag, content_type, updated_at, generated_at) VALUES \
                 ('/feed.rss', '<rss/>', '\"legacy\"', 'application/rss+xml; charset=utf-8', \
                 CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .await
            .unwrap();

        db.migrate_current().await.unwrap();

        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM feed_cache")
                .await
                .unwrap(),
            0,
            "legacy cache rows cannot establish semantic identity"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0040_invalidates_pre_rendered_title_feed_cache_rows(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(39).await.unwrap();
        db.pool
            .execute(
                "INSERT INTO feed_cache \
                 (feed_url, body, etag, content_type, representation_modified_at, generated_at, semantic_fingerprint) VALUES \
                 ('/feed.rss', '<rss/>', '\"legacy\"', 'application/rss+xml; charset=utf-8', \
                 CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, \
                 '0000000000000000000000000000000000000000000000000000000000000000')",
            )
            .await
            .unwrap();
        db.pool
            .execute("INSERT INTO site_config (key, value) VALUES ('legacy.unrelated', 'retained')")
            .await
            .unwrap();

        db.migrate_current().await.unwrap();

        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM feed_cache")
                .await
                .unwrap(),
            0,
            "pre-Rendered-Title cache bytes cannot be served"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM site_config WHERE key = 'legacy.unrelated' AND value = 'retained'")
                .await
                .unwrap(),
            1,
            "cache invalidation must not erase unrelated durable state"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0041_repairs_duplicate_active_slugs_before_enforcing_uniqueness(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(40).await.unwrap();
        let insert_user = match &db.pool {
            CloseablePool::Sqlite(_) => {
                "INSERT INTO users (user_id, username, password_hash, created_at) VALUES
                 (6101, 'slug-migration-a', 'hash', CURRENT_TIMESTAMP),
                 (6102, 'slug-migration-b', 'hash', CURRENT_TIMESTAMP)"
            }
            CloseablePool::Postgres(_) => {
                "INSERT INTO users (user_id, username, password_hash, created_at)
                 OVERRIDING SYSTEM VALUE VALUES
                 (6101, 'slug-migration-a', 'hash', CURRENT_TIMESTAMP),
                 (6102, 'slug-migration-b', 'hash', CURRENT_TIMESTAMP)"
            }
        };
        db.pool.execute(insert_user).await.unwrap();
        let insert_posts = match &db.pool {
            CloseablePool::Sqlite(_) => {
                "INSERT INTO posts
                 (post_id, user_id, title, rendered_title, slug, body, format, rendered_html,
                  created_at, updated_at, published_at, summary, deleted_at) VALUES
                 (6110, 6101, 'Oldest', 'Oldest', 'shared', 'oldest', 'html', '<p>oldest</p>',
                  '2026-01-01T00:00:00Z', '2030-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL, NULL),
                 (6111, 6101, 'Middle', 'Middle', 'shared', 'middle', 'html', '<p>middle</p>',
                  '2026-01-02T00:00:00Z', '2026-01-02T00:00:00Z', '2026-01-02T00:00:00Z', NULL, NULL),
                 (6112, 6101, 'Newest', 'Newest', 'shared', 'newest', 'html', '<p>newest</p>',
                  '2026-01-03T00:00:00Z', '2026-01-03T00:00:00Z', '2026-01-03T00:00:00Z', NULL, NULL),
                 (6113, 6101, 'Occupied', 'Occupied', 'shared-1', 'occupied', 'html', '<p>occupied</p>',
                  '2026-01-04T00:00:00Z', '2026-01-04T00:00:00Z', '2026-01-04T00:00:00Z', NULL, NULL),
                 (6114, 6101, 'Deleted', 'Deleted', 'shared', 'deleted', 'html', '<p>deleted</p>',
                  '2026-01-05T00:00:00Z', '2026-01-05T00:00:00Z', '2026-01-05T00:00:00Z', NULL, '2026-01-06T00:00:00Z'),
                 (6120, 6102, 'Other User', 'Other User', 'shared', 'other', 'html', '<p>other</p>',
                  '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL, NULL)"
            }
            CloseablePool::Postgres(_) => {
                "INSERT INTO posts
                 (post_id, user_id, title, rendered_title, slug, body, format, rendered_html,
                  created_at, updated_at, published_at, summary, deleted_at)
                 OVERRIDING SYSTEM VALUE VALUES
                 (6110, 6101, 'Oldest', 'Oldest', 'shared', 'oldest', 'html', '<p>oldest</p>',
                  '2026-01-01T00:00:00Z', '2030-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL, NULL),
                 (6111, 6101, 'Middle', 'Middle', 'shared', 'middle', 'html', '<p>middle</p>',
                  '2026-01-02T00:00:00Z', '2026-01-02T00:00:00Z', '2026-01-02T00:00:00Z', NULL, NULL),
                 (6112, 6101, 'Newest', 'Newest', 'shared', 'newest', 'html', '<p>newest</p>',
                  '2026-01-03T00:00:00Z', '2026-01-03T00:00:00Z', '2026-01-03T00:00:00Z', NULL, NULL),
                 (6113, 6101, 'Occupied', 'Occupied', 'shared-1', 'occupied', 'html', '<p>occupied</p>',
                  '2026-01-04T00:00:00Z', '2026-01-04T00:00:00Z', '2026-01-04T00:00:00Z', NULL, NULL),
                 (6114, 6101, 'Deleted', 'Deleted', 'shared', 'deleted', 'html', '<p>deleted</p>',
                  '2026-01-05T00:00:00Z', '2026-01-05T00:00:00Z', '2026-01-05T00:00:00Z', NULL, '2026-01-06T00:00:00Z'),
                 (6120, 6102, 'Other User', 'Other User', 'shared', 'other', 'html', '<p>other</p>',
                  '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL, NULL)"
            }
        };
        db.pool.execute(insert_posts).await.unwrap();
        let insert_long_slugs = match &db.pool {
            CloseablePool::Sqlite(_) => {
                "INSERT INTO posts
                 (post_id, user_id, title, rendered_title, slug, body, format, rendered_html,
                  created_at, updated_at, published_at) VALUES
                 (6121, 6102, 'Long Old', 'Long Old', replace(hex(zeroblob(80)), '00', '界'),
                  'old', 'html', '<p>old</p>', '2026-02-01T00:00:00Z',
                  '2026-02-01T00:00:00Z', '2026-02-01T00:00:00Z'),
                 (6122, 6102, 'Long New', 'Long New', replace(hex(zeroblob(80)), '00', '界'),
                  'new', 'html', '<p>new</p>', '2026-02-02T00:00:00Z',
                  '2026-02-02T00:00:00Z', '2026-02-02T00:00:00Z')"
            }
            CloseablePool::Postgres(_) => {
                "INSERT INTO posts
                 (post_id, user_id, title, rendered_title, slug, body, format, rendered_html,
                  created_at, updated_at, published_at)
                 OVERRIDING SYSTEM VALUE VALUES
                 (6121, 6102, 'Long Old', 'Long Old', repeat('界', 80),
                  'old', 'html', '<p>old</p>', '2026-02-01T00:00:00Z',
                  '2026-02-01T00:00:00Z', '2026-02-01T00:00:00Z'),
                 (6122, 6102, 'Long New', 'Long New', repeat('界', 80),
                  'new', 'html', '<p>new</p>', '2026-02-02T00:00:00Z',
                  '2026-02-02T00:00:00Z', '2026-02-02T00:00:00Z')"
            }
        };
        db.pool.execute(insert_long_slugs).await.unwrap();
        let insert_edge_groups = match &db.pool {
            CloseablePool::Sqlite(_) => {
                "INSERT INTO posts
                 (post_id, user_id, title, rendered_title, slug, body, format, rendered_html,
                  created_at, updated_at, published_at) VALUES
                 (6123, 6102, 'Colliding Long Old', 'Colliding Long Old',
                  replace(hex(zeroblob(78)), '00', '界') || '甲乙', 'old', 'html', '<p>old</p>',
                  '2026-02-03T00:00:00Z', '2026-02-03T00:00:00Z', '2026-02-03T00:00:00Z'),
                 (6124, 6102, 'Colliding Long New', 'Colliding Long New',
                  replace(hex(zeroblob(78)), '00', '界') || '甲乙', 'new', 'html', '<p>new</p>',
                  '2026-02-04T00:00:00Z', '2026-02-04T00:00:00Z', '2026-02-04T00:00:00Z'),
                 (6140, 6101, 'Quad One', 'Quad One', 'quad', 'one', 'html', '<p>one</p>',
                  '2026-03-01T00:00:00Z', '2026-03-01T00:00:00Z', '2026-03-01T00:00:00Z'),
                 (6141, 6101, 'Quad Two', 'Quad Two', 'quad', 'two', 'html', '<p>two</p>',
                  '2026-03-02T00:00:00Z', '2026-03-02T00:00:00Z', '2026-03-02T00:00:00Z'),
                 (6142, 6101, 'Quad Three', 'Quad Three', 'quad', 'three', 'html', '<p>three</p>',
                  '2026-03-03T00:00:00Z', '2026-03-03T00:00:00Z', '2026-03-03T00:00:00Z'),
                 (6143, 6101, 'Quad Four', 'Quad Four', 'quad', 'four', 'html', '<p>four</p>',
                  '2026-03-04T00:00:00Z', '2026-03-04T00:00:00Z', '2026-03-04T00:00:00Z'),
                 (6150, 6102, 'Cutoff Old', 'Cutoff Old',
                  replace(hex(zeroblob(77)), '00', 'a') || '-bb', 'old', 'html', '<p>old</p>',
                  '2026-04-01T00:00:00Z', '2026-04-01T00:00:00Z', '2026-04-01T00:00:00Z'),
                 (6151, 6102, 'Cutoff New', 'Cutoff New',
                  replace(hex(zeroblob(77)), '00', 'a') || '-bb', 'new', 'html', '<p>new</p>',
                  '2026-04-02T00:00:00Z', '2026-04-02T00:00:00Z', '2026-04-02T00:00:00Z')"
            }
            CloseablePool::Postgres(_) => {
                "INSERT INTO posts
                 (post_id, user_id, title, rendered_title, slug, body, format, rendered_html,
                  created_at, updated_at, published_at)
                 OVERRIDING SYSTEM VALUE VALUES
                 (6123, 6102, 'Colliding Long Old', 'Colliding Long Old',
                  repeat('界', 78) || '甲乙', 'old', 'html', '<p>old</p>',
                  '2026-02-03T00:00:00Z', '2026-02-03T00:00:00Z', '2026-02-03T00:00:00Z'),
                 (6124, 6102, 'Colliding Long New', 'Colliding Long New',
                  repeat('界', 78) || '甲乙', 'new', 'html', '<p>new</p>',
                  '2026-02-04T00:00:00Z', '2026-02-04T00:00:00Z', '2026-02-04T00:00:00Z'),
                 (6140, 6101, 'Quad One', 'Quad One', 'quad', 'one', 'html', '<p>one</p>',
                  '2026-03-01T00:00:00Z', '2026-03-01T00:00:00Z', '2026-03-01T00:00:00Z'),
                 (6141, 6101, 'Quad Two', 'Quad Two', 'quad', 'two', 'html', '<p>two</p>',
                  '2026-03-02T00:00:00Z', '2026-03-02T00:00:00Z', '2026-03-02T00:00:00Z'),
                 (6142, 6101, 'Quad Three', 'Quad Three', 'quad', 'three', 'html', '<p>three</p>',
                  '2026-03-03T00:00:00Z', '2026-03-03T00:00:00Z', '2026-03-03T00:00:00Z'),
                 (6143, 6101, 'Quad Four', 'Quad Four', 'quad', 'four', 'html', '<p>four</p>',
                  '2026-03-04T00:00:00Z', '2026-03-04T00:00:00Z', '2026-03-04T00:00:00Z'),
                 (6150, 6102, 'Cutoff Old', 'Cutoff Old', repeat('a', 77) || '-bb',
                  'old', 'html', '<p>old</p>', '2026-04-01T00:00:00Z',
                  '2026-04-01T00:00:00Z', '2026-04-01T00:00:00Z'),
                 (6151, 6102, 'Cutoff New', 'Cutoff New', repeat('a', 77) || '-bb',
                  'new', 'html', '<p>new</p>', '2026-04-02T00:00:00Z',
                  '2026-04-02T00:00:00Z', '2026-04-02T00:00:00Z')"
            }
        };
        db.pool.execute(insert_edge_groups).await.unwrap();
        db.pool
            .execute("INSERT INTO tags (tag_id, tag_slug) VALUES (6130, 'migration-tag')")
            .await
            .unwrap();
        db.pool
            .execute("INSERT INTO post_tags (post_id, tag_id, tag_display) VALUES (6110, 6130, 'Migration Tag')")
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO post_audiences (post_id, target_kind_id, audience_id)
                 SELECT 6110, kind_id, NULL FROM target_kinds WHERE name = 'public'",
            )
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO post_media
                 (post_id, source, sha256, filename, reference_kind, reference_form)
                 VALUES (6110, 'local', 'hash', 'migration.png', 'legacy', '')",
            )
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO feed_cache
                 (feed_url, body, etag, content_type, representation_modified_at, generated_at, semantic_fingerprint)
                 VALUES ('/~slug-migration-a/feed.atom', '<feed/>', '\"old\"', 'application/atom+xml',
                         CURRENT_TIMESTAMP, CURRENT_TIMESTAMP,
                         '0000000000000000000000000000000000000000000000000000000000000000')",
            )
            .await
            .unwrap();

        db.migrate_current().await.unwrap();

        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM posts WHERE post_id = 6112 AND slug = 'shared'")
                .await
                .unwrap(),
            1,
            "newest duplicate retains the base slug"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT CAST(substr(slug, 8) AS BIGINT) FROM posts WHERE post_id = 6110"
                )
                .await
                .unwrap(),
            2,
            "oldest duplicate takes the first unoccupied suffix"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT CAST(substr(slug, 8) AS BIGINT) FROM posts WHERE post_id = 6111"
                )
                .await
                .unwrap(),
            3,
            "later repaired duplicates skip earlier allocations"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_permalink_aliases WHERE user_id = 6101 AND slug = 'shared'")
                .await
                .unwrap(),
            2,
            "each renamed Post retains its old permalink identity"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM posts
                     WHERE post_id = 6121 AND length(slug) = 80 AND slug LIKE '%-1'",
                )
                .await
                .unwrap(),
            1,
            "suffix allocation preserves the Unicode scalar length boundary"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM posts
                     WHERE post_id = 6123 AND length(slug) = 80 AND slug LIKE '%-2'",
                )
                .await
                .unwrap(),
            1,
            "backend-neutral queue order resolves colliding truncated candidates"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM posts
                     WHERE post_id = 6150 AND length(slug) = 79
                       AND slug LIKE '%-1' AND slug NOT LIKE '%--1'",
                )
                .await
                .unwrap(),
            1,
            "migration suffixes trim a hyphen exposed at the truncation boundary"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM posts WHERE
                     (post_id = 6140 AND slug = 'quad-1') OR
                     (post_id = 6141 AND slug = 'quad-2') OR
                     (post_id = 6142 AND slug = 'quad-3') OR
                     (post_id = 6143 AND slug = 'quad')",
                )
                .await
                .unwrap(),
            4,
            "four-Post groups keep the newest base and suffix oldest-first"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM posts WHERE post_id = 6114 AND slug = 'shared'")
                .await
                .unwrap(),
            1,
            "Deleted Posts do not participate in repair"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM posts WHERE post_id = 6120 AND slug = 'shared'")
                .await
                .unwrap(),
            1,
            "each User has an independent active slug namespace"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_revisions WHERE post_id IN (6110, 6111)")
                .await
                .unwrap(),
            2,
            "each repair captures exactly one prior-state Revision"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM post_revisions
                     WHERE post_id = 6110 AND slug = 'shared' AND body = 'oldest'
                       AND updated_at = '2030-01-01T00:00:00Z'",
                )
                .await
                .unwrap(),
            1,
            "the Revision retains the complete pre-repair scalar state"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM post_revision_tags prt
                     JOIN post_revisions pr ON pr.revision_id = prt.revision_id
                     WHERE pr.post_id = 6110 AND prt.tag_slug = 'migration-tag'",
                )
                .await
                .unwrap(),
            1,
            "repair preserves Revision tag state"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM post_revision_audiences pra
                     JOIN post_revisions pr ON pr.revision_id = pra.revision_id
                     WHERE pr.post_id = 6110 AND pra.target_kind = 'public'",
                )
                .await
                .unwrap(),
            1,
            "repair preserves Revision audience state"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM post_media pm
                     JOIN post_revisions pr ON pr.revision_id = pm.revision_id
                     WHERE pr.post_id = 6110 AND pm.subject_kind = 'revision'",
                )
                .await
                .unwrap(),
            1,
            "repair snapshots current media references"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM posts WHERE post_id = 6110 AND updated_at > '2030-01-01T00:00:00Z'")
                .await
                .unwrap(),
            1,
            "repair clock is strictly later even for restored future timestamps"
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM feed_cache")
                .await
                .unwrap(),
            0,
            "permalink-bearing cache state is invalidated"
        );
        db.pool
            .execute(
                "INSERT INTO posts
                 (user_id, title, rendered_title, slug, body, format, rendered_html,
                  created_at, updated_at, published_at)
                 VALUES (6101, 'Conflict', 'Conflict', 'shared', 'body', 'html', '<p>body</p>',
                         CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .await
            .expect_err("the active per-User slug constraint must arbitrate writes");
        db.pool
            .execute("UPDATE posts SET deleted_at = CURRENT_TIMESTAMP WHERE post_id = 6112")
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO posts
                 (user_id, title, rendered_title, slug, body, format, rendered_html,
                  created_at, updated_at, published_at)
                 VALUES (6101, 'Replacement', 'Replacement', 'shared', 'body', 'html', '<p>body</p>',
                         CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .await
            .expect("soft deletion releases the active slug");

        db.migrate_current().await.unwrap();
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_revisions WHERE post_id IN (6110, 6111)")
                .await
                .unwrap(),
            2,
            "an already-applied migration is inert"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0042_backfills_search_projection_and_rejects_stale_candidates(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(41).await.unwrap();
        let (insert_user, insert_post) = match &db.pool {
            CloseablePool::Sqlite(_) => (
                "INSERT INTO users (user_id, username, password_hash, created_at)
                 VALUES (604, 'search-backfill-author', 'hash', CURRENT_TIMESTAMP)",
                "INSERT INTO posts
                 (post_id, user_id, title, rendered_title, slug, body, format, rendered_html,
                  created_at, updated_at)
                 VALUES (605, 604, 'Old Title', 'Old Title', 'legacy-slug', 'body', 'markdown',
                         '<p>body</p>', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            ),
            CloseablePool::Postgres(_) => (
                "INSERT INTO users (user_id, username, password_hash, created_at)
                 OVERRIDING SYSTEM VALUE
                 VALUES (604, 'search-backfill-author', 'hash', CURRENT_TIMESTAMP)",
                "INSERT INTO posts
                 (post_id, user_id, title, rendered_title, slug, body, format, rendered_html,
                  created_at, updated_at)
                 OVERRIDING SYSTEM VALUE
                 VALUES (605, 604, 'Old Title', 'Old Title', 'legacy-slug', 'body', 'markdown',
                         '<p>body</p>', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            ),
        };
        db.pool.execute(insert_user).await.unwrap();
        db.pool.execute(insert_post).await.unwrap();

        db.migrate_current().await.unwrap();
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM posts
                     WHERE post_id = 605 AND search_text IS NULL AND mutation_version = 1",
                )
                .await
                .unwrap(),
            1,
            "migration leaves derivation to bounded startup work"
        );

        let stale = PostSearchBackfillCandidate {
            post_id: PostId::from(605),
            mutation_version: PostMutationVersion::initial(),
            search_text: StoredPostSearchText::from("old title legacy-slug".to_owned()),
        };
        db.pool
            .execute(
                "UPDATE posts SET title = 'New Title', rendered_title = 'New Title',
                 mutation_version = 2 WHERE post_id = 605",
            )
            .await
            .unwrap();
        db.apply_post_search_candidates(&[stale]).await;
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM posts WHERE post_id = 605 AND search_text IS NULL"
                )
                .await
                .unwrap(),
            1,
            "a stale derivation cannot overwrite newer Post state"
        );

        db.backfill_post_search_projections().await;
        db.backfill_post_search_projections().await;
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM posts
                     WHERE post_id = 605 AND search_text = 'new title legacy-slug'
                       AND mutation_version = 2",
                )
                .await
                .unwrap(),
            1,
            "startup backfill is idempotent and derives the current normalized value"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0034_removes_legacy_theme_rows_after_0033_backfill(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(32).await.unwrap();
        db.pool
            .execute("INSERT INTO site_config (key, value) VALUES ('site.theme', 'reader')")
            .await
            .unwrap();
        let insert_user = match &db.pool {
            CloseablePool::Sqlite(_) => {
                "INSERT INTO users (user_id, username, password_hash, created_at) \
                 VALUES (101, 'theme-cutover-user', 'hash', CURRENT_TIMESTAMP)"
            }
            CloseablePool::Postgres(_) => {
                "INSERT INTO users (user_id, username, password_hash, created_at) \
                 OVERRIDING SYSTEM VALUE \
                 VALUES (101, 'theme-cutover-user', 'hash', CURRENT_TIMESTAMP)"
            }
        };
        db.pool.execute(insert_user).await.unwrap();
        db.pool
            .execute("INSERT INTO user_config (user_id, key, value) VALUES (101, 'user.theme', 'terminal')")
            .await
            .unwrap();

        db.migrate_current().await.unwrap();

        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM theme_selections \
                     WHERE catalog_owner_key = 'site' AND builtin_theme = 'reader' AND theme_id IS NULL",
                )
                .await
                .unwrap(),
            1,
            "site selection survives the cutover",
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM theme_selections \
                     WHERE catalog_owner_key = 'user:101' AND builtin_theme = 'terminal' AND theme_id IS NULL",
                )
                .await
                .unwrap(),
            1,
            "author selection survives the cutover",
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT (SELECT COUNT(*) FROM site_config WHERE key = 'site.theme') \
                     + (SELECT COUNT(*) FROM user_config WHERE key = 'user.theme')",
                )
                .await
                .unwrap(),
            0,
            "0034 removes legacy theme rows after their selections are materialized",
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT MAX(version) FROM _sqlx_migrations")
                .await
                .unwrap(),
            db.latest_migration_version(),
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0028_preserves_complete_revision_children_and_exact_media_subjects(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_current().await.unwrap();
        db.pool
            .execute(
                "INSERT INTO users (username, password_hash, created_at) \
                 VALUES ('revision-author', 'hash', CURRENT_TIMESTAMP)",
            )
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO posts \
                 (user_id, title, slug, body, format, rendered_html, created_at, updated_at) \
                 VALUES ((SELECT user_id FROM users WHERE username = 'revision-author'), \
                 NULL, 'revision-post', 'body', 'markdown', '<p>body</p>', \
                 CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO post_revisions \
                 (post_id, user_id, title, slug, body, format, rendered_html, summary, \
                  created_at, updated_at, published_at, deleted_at) \
                 SELECT post_id, user_id, NULL, slug, body, format, rendered_html, NULL, \
                        created_at, updated_at, NULL, NULL \
                 FROM posts WHERE slug = 'revision-post'",
            )
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO post_revision_tags (revision_id, tag_slug, tag_display) \
                 SELECT revision_id, 'immutable-revision-tag', 'Immutable revision tag' \
                 FROM post_revisions",
            )
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO post_revision_audiences (revision_id, target_kind, audience_id) \
                 SELECT revision_id, 'public', NULL FROM post_revisions",
            )
            .await
            .unwrap();
        db.pool
            .execute(
                "INSERT INTO post_revision_audiences (revision_id, target_kind, audience_id) \
                 SELECT revision_id, 'named', 999999 FROM post_revisions",
            )
            .await
            .unwrap();
        let duplicate_audience_error = db
            .pool
            .execute(
                "INSERT INTO post_revision_audiences (revision_id, target_kind, audience_id) \
                 SELECT revision_id, 'public', NULL FROM post_revisions",
            )
            .await
            .expect_err("a built-in audience target occurs at most once per revision");
        assert!(duplicate_audience_error.as_database_error().is_some());
        db.pool
            .execute(
                "INSERT INTO post_media \
                 (post_id, subject_kind, revision_id, source, sha256, filename, reference_kind, reference_form) \
                 SELECT post_id, 'revision', revision_id, 'upload', \
                 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855', \
                 'revision.jpg', 'local', '/media/upload/revision.jpg' \
                 FROM post_revisions",
            )
            .await
            .unwrap();

        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM post_revisions WHERE summary IS NULL \
                 AND published_at IS NULL AND deleted_at IS NULL AND captured_at IS NOT NULL"
                )
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_revision_tags")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.pool
                .scalar_i64("SELECT COUNT(*) FROM post_revision_audiences")
                .await
                .unwrap(),
            2
        );
        let duplicate_current = db.pool.execute(
            "INSERT INTO post_media \
             (post_id, subject_kind, revision_id, source, sha256, filename, reference_kind, reference_form) \
             SELECT post_id, 'current', 0, 'upload', \
             'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855', \
             'current.jpg', 'local', '/media/upload/current.jpg' FROM posts",
        );
        duplicate_current.await.unwrap();
        let duplicate_error = db
            .pool
            .execute(
                "INSERT INTO post_media \
                 (post_id, subject_kind, revision_id, source, sha256, filename, reference_kind, reference_form) \
                 SELECT post_id, 'current', 0, 'upload', \
                 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855', \
                 'current.jpg', 'local', '/media/upload/current.jpg' FROM posts",
            )
            .await
            .expect_err("one exact current media subject is unique");
        assert!(duplicate_error.as_database_error().is_some());
        db.pool
            .execute(
                "INSERT INTO posts \
                 (user_id, title, slug, body, format, rendered_html, created_at, updated_at) \
                 VALUES ((SELECT user_id FROM users WHERE username = 'revision-author'), \
                 NULL, 'revision-other-post', 'body', 'markdown', '<p>body</p>', \
                 CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .await
            .unwrap();
        let cross_post_error = db
            .pool
            .execute(
                "INSERT INTO post_media \
                 (post_id, subject_kind, revision_id, source, sha256, filename, reference_kind, reference_form) \
                 SELECT p.post_id, 'revision', r.revision_id, 'upload', \
                 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855', \
                 'wrong-post.jpg', 'local', '/media/upload/wrong-post.jpg' \
                 FROM post_revisions r CROSS JOIN posts p WHERE p.slug = 'revision-other-post'",
            )
            .await
            .expect_err("a revision media subject must name its revision's post");
        assert!(cross_post_error.as_database_error().is_some());
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0026_upgrades_valid_subscription_graph_without_losing_schema_contracts(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(25).await.unwrap();
        let subscriber_ref: SubscriberRef = "opaque-ref".parse().unwrap();
        db.seed_subscription_graph(Some(&subscriber_ref)).await;

        db.migrate_to(26).await.unwrap();

        assert_eq!(
            db.pool
                .scalar_i64("SELECT MAX(version) FROM _sqlx_migrations")
                .await
                .unwrap(),
            26
        );
        let preserved_subscriber = crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM subscriptions \
                 WHERE subscription_id = 202 AND author_user_id = 101 \
                   AND subscriber_ref = $1 AND created_at IS NOT NULL",
            )
            .bind_storage(&subscriber_ref)
            .fetch_one(pool)
            .await
            .unwrap()
        });
        assert_eq!(
            preserved_subscriber, 1,
            "the rebuild must preserve the subscription ID and stored values"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM audience_members \
                     WHERE audience_id = 303 AND subscription_id = 202 AND author_user_id = 101",
                )
                .await
                .unwrap(),
            1,
            "the rebuild must preserve dependent audience membership"
        );

        let empty_error = crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query(
                "INSERT INTO subscriptions \
                 (subscription_id, author_user_id, channel_id, subscriber_ref, status_id) \
                 SELECT 203, 101, channels.channel_id, $1, subscription_statuses.status_id \
                 FROM channels CROSS JOIN subscription_statuses \
                 WHERE channels.name = 'local' AND subscription_statuses.name = 'active'",
            )
            .bind_storage(CorruptSubscriberRef(String::new()))
            .execute(pool)
            .await
            .map(|_| ())
        })
        .expect_err("migration 0026 must reject a zero-length subscriber reference");
        assert!(
            empty_error
                .as_database_error()
                .is_some_and(sqlx::error::DatabaseError::is_check_violation)
        );
        let null_error = db
            .pool
            .execute(
                "INSERT INTO subscriptions \
                 (subscription_id, author_user_id, channel_id, subscriber_ref, status_id) \
                 SELECT 203, 101, channels.channel_id, NULL, subscription_statuses.status_id \
                 FROM channels CROSS JOIN subscription_statuses \
                 WHERE channels.name = 'local' AND subscription_statuses.name = 'active'",
            )
            .await
            .expect_err("migration 0026 must retain subscriber_ref NOT NULL");
        assert!(matches!(
            null_error
                .as_database_error()
                .map(sqlx::error::DatabaseError::kind),
            Some(sqlx::error::ErrorKind::NotNullViolation)
        ));

        crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query(
                "INSERT INTO subscriptions \
                 (subscription_id, author_user_id, channel_id, subscriber_ref, status_id) \
                 SELECT 203, 101, channels.channel_id, $1, subscription_statuses.status_id \
                 FROM channels CROSS JOIN subscription_statuses \
                 WHERE channels.name = 'local' AND subscription_statuses.name = 'active'",
            )
            .bind_storage(CorruptSubscriberRef("   ".to_owned()))
            .execute(pool)
            .await
            .unwrap();
        });
        let whitespace_subscriber = crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM subscriptions \
                 WHERE subscription_id = 203 AND subscriber_ref = $1 \
                   AND created_at IS NOT NULL",
            )
            .bind_storage(CorruptSubscriberRef("   ".to_owned()))
            .fetch_one(pool)
            .await
            .unwrap()
        });
        assert_eq!(
            whitespace_subscriber, 1,
            "the portable schema subset rejects only zero length and retains the timestamp default"
        );

        let duplicate_error = crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query(
                "INSERT INTO subscriptions \
                 (subscription_id, author_user_id, channel_id, subscriber_ref, status_id) \
                 SELECT 204, 101, channels.channel_id, $1, subscription_statuses.status_id \
                 FROM channels CROSS JOIN subscription_statuses \
                 WHERE channels.name = 'local' AND subscription_statuses.name = 'active'",
            )
            .bind_storage(&subscriber_ref)
            .execute(pool)
            .await
            .map(|_| ())
        })
        .expect_err("the identity UNIQUE constraint must survive migration 0026");
        assert!(
            duplicate_error
                .as_database_error()
                .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
        );

        let missing_parents: SubscriberRef = "missing-parents".parse().unwrap();
        let foreign_key_error = crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query(
                "INSERT INTO subscriptions \
                 (subscription_id, author_user_id, channel_id, subscriber_ref, status_id) \
                 VALUES (204, 999, 999, $1, 999)",
            )
            .bind_storage(missing_parents)
            .execute(pool)
            .await
            .map(|_| ())
        })
        .expect_err("subscription foreign keys must survive migration 0026");
        assert!(
            foreign_key_error
                .as_database_error()
                .is_some_and(sqlx::error::DatabaseError::is_foreign_key_violation)
        );

        match backend {
            Backend::Sqlite => {
                assert_eq!(
                    db.pool
                        .scalar_i64(
                            "SELECT COUNT(*) FROM pragma_index_list('subscriptions') \
                             WHERE name = 'idx_subscriptions_author_status'",
                        )
                        .await
                        .unwrap(),
                    1
                );
                assert_eq!(
                    db.pool
                        .scalar_i64(
                            "SELECT COUNT(*) FROM pragma_index_list('subscriptions') \
                             WHERE origin = 'u'",
                        )
                        .await
                        .unwrap(),
                    2,
                    "both subscription UNIQUE constraints must survive the rebuild"
                );
                assert_eq!(
                    db.pool
                        .scalar_i64("SELECT COUNT(*) FROM pragma_foreign_key_list('subscriptions')")
                        .await
                        .unwrap(),
                    3
                );
            }
            Backend::Postgres => {
                assert_eq!(
                    db.pool
                        .scalar_i64(
                            "SELECT COUNT(*) FROM pg_indexes \
                             WHERE schemaname = 'public' AND tablename = 'subscriptions' \
                               AND indexname = 'idx_subscriptions_author_status'",
                        )
                        .await
                        .unwrap(),
                    1
                );
                assert_eq!(
                    db.pool
                        .scalar_i64(
                            "SELECT COUNT(*) FROM pg_constraint \
                             WHERE conrelid = 'subscriptions'::regclass AND contype = 'u'",
                        )
                        .await
                        .unwrap(),
                    2
                );
                assert_eq!(
                    db.pool
                        .scalar_i64(
                            "SELECT COUNT(*) FROM pg_constraint \
                             WHERE conrelid = 'subscriptions'::regclass AND contype = 'f'",
                        )
                        .await
                        .unwrap(),
                    3
                );
            }
        }
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0026_rejects_existing_empty_ref_without_mutating_dependency_graph(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(25).await.unwrap();
        db.seed_subscription_graph(None).await;

        db.migrate_to(26)
            .await
            .expect_err("an existing empty subscriber reference must abort the migration");

        assert_eq!(
            db.pool
                .scalar_i64("SELECT MAX(version) FROM _sqlx_migrations")
                .await
                .unwrap(),
            25,
            "the failed migration must not be recorded"
        );
        let invalid_subscriber = crate::with_closeable_pool!(&db.pool, pool, {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM subscriptions \
                 WHERE subscription_id = 202 AND author_user_id = 101 AND subscriber_ref = $1",
            )
            .bind_storage(CorruptSubscriberRef(String::new()))
            .fetch_one(pool)
            .await
            .unwrap()
        });
        assert_eq!(
            invalid_subscriber, 1,
            "the invalid pre-upgrade subscription must remain untouched for operator repair"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM audience_members \
                     WHERE audience_id = 303 AND subscription_id = 202 AND author_user_id = 101",
                )
                .await
                .unwrap(),
            1,
            "a failed upgrade must not silently remove dependent audience membership"
        );
        let check_count = match backend {
            Backend::Sqlite => db
                .pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM sqlite_master \
                         WHERE type = 'table' AND name = 'subscriptions' \
                           AND instr(sql, 'subscriptions_subscriber_ref_nonempty') > 0",
                )
                .await
                .unwrap(),
            Backend::Postgres => db
                .pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM pg_constraint \
                         WHERE conrelid = 'subscriptions'::regclass \
                           AND conname = 'subscriptions_subscriber_ref_nonempty'",
                )
                .await
                .unwrap(),
        };
        assert_eq!(
            check_count, 0,
            "the failed migration must leave the version-25 schema in place"
        );
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0029_backfills_feed_terminal_instants_and_adds_retention_indexes(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(28).await.unwrap();
        db.pool
            .execute(
                "INSERT INTO feed_events
                    (feed_url, status, created_at, pinged_at, next_attempt_at, claimed_at)
                 VALUES
                 ('/~done-known/feed.rss', 'done', '2026-01-01T00:00:00Z',
                  '2026-01-02T00:00:00Z', '2026-01-01T00:00:00Z', NULL),
                 ('/~done-fallback/feed.rss', 'done', '2026-01-03T00:00:00Z',
                  NULL, '2026-01-03T00:00:00Z', NULL),
                 ('/~failed/feed.rss', 'failed', '2026-01-04T00:00:00Z',
                  NULL, '2026-01-04T00:00:00Z', '2026-01-06T00:00:00Z'),
                 ('/~pending/feed.rss', 'pending', '2026-01-05T00:00:00Z',
                  NULL, '2026-01-05T00:00:00Z', NULL)",
            )
            .await
            .unwrap();

        db.migrate_current().await.unwrap();

        assert_eq!(
            db.pool
                .scalar_i64("SELECT MAX(version) FROM _sqlx_migrations")
                .await
                .unwrap(),
            db.latest_migration_version()
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM feed_events
                     WHERE status = 'done' AND pinged_at IS NOT NULL
                       AND terminal_at = pinged_at",
                )
                .await
                .unwrap(),
            1,
            "a known completion instant must remain the retention anchor"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM feed_events
                     WHERE feed_url = '/~done-fallback/feed.rss'
                       AND terminal_at = created_at",
                )
                .await
                .unwrap(),
            1,
            "a legacy completion without pinged_at must retain its original age"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM feed_events
                     WHERE feed_url = '/~failed/feed.rss'
                       AND terminal_at = claimed_at",
                )
                .await
                .unwrap(),
            1,
            "a legacy exhaustion must retain its final-attempt age"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM feed_events
                     WHERE status IN ('done', 'failed') AND terminal_at IS NOT NULL",
                )
                .await
                .unwrap(),
            3,
            "every legacy terminal row needs a deterministic retention anchor"
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM feed_events
                     WHERE status = 'pending' AND terminal_at IS NULL",
                )
                .await
                .unwrap(),
            1,
            "non-terminal rows must not acquire a terminal instant"
        );

        let retention_index_count = match backend {
            Backend::Sqlite => db
                .pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM sqlite_master
                         WHERE type = 'index' AND name IN (
                           'idx_idempotency_keys_created_at',
                           'idx_invites_expires_at',
                           'idx_invites_used_at',
                           'idx_email_verifications_expires_at',
                           'idx_email_verifications_used_at',
                           'idx_password_resets_expires_at',
                           'idx_password_resets_used_at',
                           'idx_feed_events_terminal_retention'
                         )",
                )
                .await
                .unwrap(),
            Backend::Postgres => db
                .pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM pg_indexes
                         WHERE schemaname = 'public' AND indexname IN (
                           'idx_idempotency_keys_created_at',
                           'idx_invites_expires_at',
                           'idx_invites_used_at',
                           'idx_email_verifications_expires_at',
                           'idx_email_verifications_used_at',
                           'idx_password_resets_expires_at',
                           'idx_password_resets_used_at',
                           'idx_feed_events_terminal_retention'
                         )",
                )
                .await
                .unwrap(),
        };
        assert_eq!(retention_index_count, 8);
    }

    #[apply(backends)]
    #[tokio::test]
    async fn migration_0030_maps_legacy_feed_event_attempts_to_one_phase(#[case] backend: Backend) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(29).await.unwrap();
        db.pool.execute(
            "INSERT INTO feed_events \
             (feed_url, status, attempts, last_error, next_attempt_at, created_at, regenerated_at, terminal_at) VALUES \
             ('/pending.rss', 'pending', 3, 'pending error', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NULL, NULL), \
             ('/regeneration.rss', 'failed', 4, 'regeneration error', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NULL, CURRENT_TIMESTAMP), \
             ('/publication.rss', 'failed', 5, 'publication error', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        ).await.unwrap();
        db.migrate_current().await.unwrap();

        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM feed_events \
                 WHERE phase = 'regeneration' AND regeneration_attempts = 3 \
                   AND publication_attempts = 0 AND status = 'pending'",
                )
                .await
                .unwrap(),
            1,
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM feed_events \
                 WHERE phase = 'regeneration' AND regeneration_attempts = 4 \
                   AND regeneration_diagnostic = 'regeneration error' \
                   AND publication_attempts = 0 AND publication_diagnostic IS NULL",
                )
                .await
                .unwrap(),
            1,
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM feed_events \
                 WHERE phase = 'publication' AND publication_attempts = 5 \
                   AND publication_diagnostic = 'publication error' \
                   AND regeneration_attempts = 0 AND regeneration_diagnostic IS NULL",
                )
                .await
                .unwrap(),
            1,
        );
    }
    #[apply(backends)]
    #[tokio::test]
    async fn migration_0037_backfills_one_valid_unique_handle_for_existing_users(
        #[case] backend: Backend,
    ) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_to(36).await.unwrap();
        let insert = match backend {
            Backend::Sqlite => {
                "INSERT INTO users (user_id, username, password_hash, created_at) VALUES \
                 (901, 'passkey-migration-a', 'hash', CURRENT_TIMESTAMP), \
                 (902, 'passkey-migration-b', 'hash', CURRENT_TIMESTAMP)"
            }
            Backend::Postgres => {
                "INSERT INTO users (user_id, username, password_hash, created_at) \
                 OVERRIDING SYSTEM VALUE VALUES \
                 (901, 'passkey-migration-a', 'hash', CURRENT_TIMESTAMP), \
                 (902, 'passkey-migration-b', 'hash', CURRENT_TIMESTAMP)"
            }
        };
        db.pool.execute(insert).await.unwrap();
        db.migrate_current().await.unwrap();
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM passkey_user_handles \
                     WHERE user_id IN (901, 902) AND length(user_handle) = 32",
                )
                .await
                .unwrap(),
            2,
        );
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT COUNT(DISTINCT user_handle) FROM passkey_user_handles \
                     WHERE user_id IN (901, 902)",
                )
                .await
                .unwrap(),
            2,
        );
    }

    /// System metadata must have no custom catalog/owner foreign key: deployed
    /// bundled revisions are closed release input, not mutable Site themes.
    #[apply(backends)]
    #[tokio::test]
    async fn migration_0051_creates_closed_system_theme_metadata(#[case] backend: Backend) {
        let db = MigrationDatabase::new(backend).await;
        db.migrate_current().await.unwrap();
        assert_eq!(
            db.pool
                .scalar_i64(
                    "SELECT (SELECT COUNT(*) FROM system_theme_revisions) + \
                     (SELECT COUNT(*) FROM system_theme_revision_assets) + \
                     (SELECT COUNT(*) FROM system_theme_current) + \
                     (SELECT COUNT(*) FROM system_application_current) + \
                     (SELECT COUNT(*) FROM system_theme_content_references)",
                )
                .await
                .unwrap(),
            0,
            "fresh system tables are empty"
        );
        let index_count = match backend {
            Backend::Sqlite => db
                .pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM pragma_index_list('system_theme_content_references') \
                     WHERE name = 'system_theme_content_references_live_digest'",
                )
                .await
                .unwrap(),
            Backend::Postgres => db
                .pool
                .scalar_i64(
                    "SELECT COUNT(*) FROM pg_indexes \
                     WHERE schemaname = 'public' \
                       AND tablename = 'system_theme_content_references' \
                       AND indexname = 'system_theme_content_references_live_digest'",
                )
                .await
                .unwrap(),
        };
        assert_eq!(
            index_count, 1,
            "admission's live-reference read must avoid scanning retained history"
        );
    }
}
