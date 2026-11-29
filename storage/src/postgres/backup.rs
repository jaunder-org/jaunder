use std::{
    fs::File,
    io::{BufWriter, Write},
    path::Path,
    sync::Arc,
};

use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Error, PgConnection, PgPool, Postgres, Row, query::Query};

use crate::backup::{
    self, BINARY_WIRE_KEY, BackupError, BackupManifest, BackupMode, BackupRowJson,
    CatalogColumnName, CatalogNullability, CatalogTableName, CatalogTypeName, ColumnInfo,
    MigrationVersion, RestoreBindValue, RestoreText, RestoreValidationReport, is_binary_column,
    lowercase_hex,
};

use crate::helpers;
use crate::passkeys::PasskeyUserHandle;
use crate::sql;
use crate::sql::QueryStorageExt;
use common::ids::UserId;

fn finish_export_rollback(
    primary: Result<BackupManifest, BackupError>,
    rollback: Result<(), Error>,
) -> Result<BackupManifest, BackupError> {
    helpers::preserve_after_secondary(
        primary,
        rollback,
        host::error::ErrorKind::Storage,
        host::error::ErrorClass::Transient,
        "storage.postgres.backup.export.rollback",
    )
}

fn finish_restore_rollback<T>(
    primary: Result<T, BackupError>,
    rollback: Result<(), Error>,
) -> Result<T, BackupError> {
    helpers::preserve_after_secondary(
        primary,
        rollback,
        host::error::ErrorKind::Storage,
        host::error::ErrorClass::Transient,
        "storage.postgres.backup.restore.rollback",
    )
}

/// Map every `PostgreSQL` integrity-constraint violation (SQLSTATE class `23`) to
/// the backend-independent restore category. `SQLite` applies the same contract
/// to its native constraint kinds and final foreign-key validation; all other
/// database errors remain infrastructure failures.
fn map_restore_error(error: Error) -> BackupError {
    let constraint_message = error
        .as_database_error()
        .filter(|db| db.code().is_some_and(|code| code.starts_with("23")))
        .map(|db| db.message().to_owned());
    match constraint_message {
        Some(message) => BackupError::ConstraintViolation(message),
        None => BackupError::Sqlx(error),
    }
}

pub(crate) async fn export_database(
    pool: &PgPool,
    destination_path: &Path,
    mode: BackupMode,
) -> Result<BackupManifest, BackupError> {
    let mut connection = pool.acquire().await?;
    // Snapshot the whole database at one instant: REPEATABLE READ gives every
    // table read below the same MVCC snapshot, so a concurrent writer cannot make
    // the multi-table export internally inconsistent. (SQLite achieves this with
    // BEGIN IMMEDIATE.)
    sqlx::query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *connection)
        .await?;

    let result = async {
        let tables = existing_export_tables(&mut connection).await?;
        let schema_version = schema_version(&mut connection).await?;
        let schema_checksum = schema_checksum(&mut connection).await?;

        for table in &tables {
            let table_name = CatalogTableName::from(table.as_str());
            let columns = columns(&mut connection, &table_name).await?;
            export_table(&mut connection, destination_path, table, &columns).await?;
        }

        Ok(backup::build_manifest(
            schema_version,
            schema_checksum,
            mode,
            tables,
        ))
    }
    .await;

    match result {
        Ok(manifest) => {
            sqlx::query("COMMIT").execute(&mut *connection).await?;
            Ok(manifest)
        }
        // Export rollback is unreachable through the public `export_backup`
        // (`export_directory_backup` always creates the `db/` subdir before the
        // dialect writes). It is exercised directly by pointing the dialect
        // `export_database` at a destination lacking `db/` (see tests). Parity
        // with sqlite/backup.rs.
        Err(error) => finish_export_rollback(
            Err(error),
            sqlx::query("ROLLBACK")
                .execute(&mut *connection)
                .await
                .map(|_| ()),
        ),
    }
}

pub(crate) async fn restore_database(
    pool: &PgPool,
    source_path: &Path,
    manifest: &BackupManifest,
) -> Result<RestoreValidationReport, BackupError> {
    restore_database_transaction(pool, source_path, manifest, true).await
}

pub(crate) async fn preflight_restore_database(
    pool: &PgPool,
    source_path: &Path,
    manifest: &BackupManifest,
) -> Result<(), BackupError> {
    restore_database_transaction(pool, source_path, manifest, false)
        .await
        .map(|_| ())
}

async fn restore_database_transaction(
    pool: &PgPool,
    source_path: &Path,
    manifest: &BackupManifest,
    commit: bool,
) -> Result<RestoreValidationReport, BackupError> {
    let mut connection = pool.acquire().await?;
    let schema_version = schema_version(&mut connection).await?;
    backup::ensure_schema_version(manifest, schema_version)?;
    backup::validate_instance_identity_backup(source_path, manifest)?;
    let (pending,): (crate::sql::Exists,) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM pending_code_migrations WHERE operation = 'normalize_comparable_instants_v1')").fetch_one(&mut *connection).await?;
    // Check the target independently of any queue rows about to be imported.
    crate::code_migrations::check_postgres_enforcement(&mut connection, pending.into_bool())
        .await?;
    sqlx::query("BEGIN")
        .execute(&mut *connection)
        .await
        .map_err(map_restore_error)?;
    // Defer foreign keys until COMMIT while preserving a parent-first import
    // order for constraints that cannot be deferred, such as revision-media
    // subject triggers. Every FK is still checked once, at COMMIT — a
    // referentially-broken restore fails the whole transaction, matching
    // SQLite's end-of-import `foreign_key_check`.
    sqlx::query("SET CONSTRAINTS ALL DEFERRED")
        .execute(&mut *connection)
        .await?;
    let result = async {
        let mut validation_report = RestoreValidationReport::default();
        // Clear every live portable table before loading any, including tables
        // introduced after an older supported manifest. `SET CONSTRAINTS` defers
        // foreign-key *checks*, not `ON DELETE CASCADE` *actions*
        // (docs/adr/0115-clear-then-load-restore.md).
        // Table names originate in the validated catalog and are PostgreSQL-quoted.
        let live_tables = existing_export_tables(&mut connection).await?;
        for table in backup::restore_table_order(&live_tables).into_iter().rev() {
            sqlx::query(AssertSqlSafe(format!(
                "DELETE FROM {}",
                sql::quote_identifier(table)
            )))
            .execute(&mut *connection)
            .await
            .map_err(map_restore_error)?;
        }
        for table in backup::restore_table_order(&manifest.tables) {
            let table_name = CatalogTableName::from(table);
            let columns = columns(&mut connection, &table_name).await?;
            import_table(
                &mut connection,
                source_path,
                table,
                &columns,
                &mut validation_report,
            )
            .await?;
        }
        backfill_legacy_passkey_user_handles(&mut connection, manifest).await?;
        sqlx::query(crate::posts::refresh::RESET_CHECKPOINT_SQL)
            .execute(&mut *connection)
            .await?;
        // Validate even when pending normalization legitimately has no DDL yet.
        crate::code_migrations::validate_postgres_population(&mut connection).await?;
        let (pending,): (crate::sql::Exists,) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM pending_code_migrations WHERE operation = 'normalize_comparable_instants_v1')").fetch_one(&mut *connection).await?;
        crate::code_migrations::check_postgres_enforcement(&mut connection, pending.into_bool()).await?;
        // PostgreSQL's `setval` is not transactional. Preflight intentionally
        // rolls back its import, so it must not advance target sequences.
        if commit {
            repair_sequences(&mut connection).await?;
        }
        Ok(validation_report)
    }
    .await;

    match result {
        Ok(validation_report) => {
            if commit {
                // Deferred foreign keys are checked here, at COMMIT, so a dangling-FK
                // restore fails on this statement (Postgres aborts the transaction
                // automatically). Route it through `map_restore_error` so class-23
                // surfaces as `ConstraintViolation`, identical to SQLite's
                // end-of-import `foreign_key_check`, rather than a raw `Sqlx` error.
                sqlx::query("COMMIT")
                    .execute(&mut *connection)
                    .await
                    .map_err(map_restore_error)?;
            } else {
                // Force deferred constraints before the rollback so preflight has
                // the same relational validity gate as a committing restore.
                sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
                    .execute(&mut *connection)
                    .await
                    .map_err(map_restore_error)?;
                sqlx::query("ROLLBACK").execute(&mut *connection).await?;
            }
            Ok(validation_report)
        }
        Err(error) => finish_restore_rollback(
            Err(error),
            sqlx::query("ROLLBACK")
                .execute(&mut *connection)
                .await
                .map(|_| ()),
        ),
    }
}

/// Format-1 backups predate Passkey handles. Create one for every imported
/// user before the restore transaction can commit and expose them. A
/// format-1 manifest that already names the table keeps its imported handles.
async fn backfill_legacy_passkey_user_handles(
    connection: &mut PgConnection,
    manifest: &BackupManifest,
) -> Result<(), BackupError> {
    if manifest.format_version != backup::LEGACY_BACKUP_FORMAT_VERSION
        || manifest
            .tables
            .iter()
            .any(|table| table == "passkey_user_handles")
    {
        return Ok(());
    }

    let user_ids = sqlx::query_scalar::<_, UserId>("SELECT user_id FROM users")
        .fetch_all(&mut *connection)
        .await?;
    for user_id in user_ids {
        sqlx::query("INSERT INTO passkey_user_handles (user_id, user_handle) VALUES ($1, $2)")
            .bind_storage(user_id)
            .bind_storage(PasskeyUserHandle::generate())
            .execute(&mut *connection)
            .await
            .map_err(map_restore_error)?;
    }
    Ok(())
}

async fn existing_export_tables(connection: &mut PgConnection) -> Result<Vec<String>, BackupError> {
    let rows = sqlx::query(
        "SELECT table_name
         FROM information_schema.tables
         WHERE table_schema = 'public' AND table_type = 'BASE TABLE'",
    )
    .fetch_all(&mut *connection)
    .await?;
    let names = rows
        .into_iter()
        .map(|row| {
            row.try_get::<CatalogTableName, _>("table_name")
                .map(CatalogTableName::into_inner)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(backup::table_set(names))
}

async fn import_table(
    connection: &mut PgConnection,
    source_path: &Path,
    table: &str,
    columns: &[ColumnInfo],
    validation_report: &mut RestoreValidationReport,
) -> Result<(), BackupError> {
    let rows = backup::read_table_rows(source_path, table)?;
    backup::validate_restore_row_columns(table, &rows)?;
    if rows.is_empty() {
        return Ok(());
    }

    let column_names = columns
        .iter()
        .filter(|column| rows[0].contains_key(&column.name))
        .cloned()
        .collect::<Vec<_>>();
    let insert = Arc::new(insert_sql(table, &column_names));
    // The validated catalog contributes only quoted table/column names, generated casts, and placeholders.

    let mut bound_rows = Vec::with_capacity(rows.len());
    for row in &rows {
        backup::validate_restore_row(table, row, validation_report);
        let values = column_names
            .iter()
            .map(|column| {
                // The first row selects these names and equal key sets were
                // validated above, so no later row can lack a selected cell.
                let value = &row[&column.name];
                backup::restore_bind_value(table, column, value)
            })
            .collect::<Result<Vec<_>, _>>()?;
        bound_rows.push(values);
    }

    for values in bound_rows {
        let mut query = sqlx::query(AssertSqlSafe(Arc::clone(&insert)));
        for value in values {
            query = bind_restore_value(query, value);
        }
        query
            .execute(&mut *connection)
            .await
            .map_err(map_restore_error)?;
    }

    Ok(())
}

fn bind_restore_value(
    query: Query<'_, Postgres, sqlx::postgres::PgArguments>,
    value: RestoreBindValue,
) -> Query<'_, Postgres, sqlx::postgres::PgArguments> {
    match value {
        RestoreBindValue::Null => query.bind_storage(Option::<RestoreText>::None),
        RestoreBindValue::Instant(value) => query.bind_storage(value),
        RestoreBindValue::Boolean(value) => query.bind_storage(value.into_text()),
        RestoreBindValue::Integer(value) => query.bind_storage(value.into_text()),
        RestoreBindValue::Real { text, .. } => query.bind_storage(text),
        RestoreBindValue::Text(value) => query.bind_storage(value),
        RestoreBindValue::Json(value) => query.bind_storage(value),
        RestoreBindValue::Binary(value) => query.bind_storage(value),
    }
}

fn insert_sql(table: &str, columns: &[ColumnInfo]) -> String {
    let column_list = columns
        .iter()
        .map(|column| sql::quote_identifier(&column.name))
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = columns
        .iter()
        .enumerate()
        .map(|(index, column)| format!("CAST(${} AS {})", index + 1, restore_type(column)))
        .collect::<Vec<_>>()
        .join(", ");
    // `users.user_id` is GENERATED ALWAYS AS IDENTITY, so OVERRIDING SYSTEM VALUE
    // is required to restore the original ids. The other tables use serial-style
    // defaults that accept explicit ids without an override.
    if table == "users" {
        format!(
            "INSERT INTO {} ({column_list}) OVERRIDING SYSTEM VALUE VALUES ({placeholders})",
            sql::quote_identifier(table)
        )
    } else {
        format!(
            "INSERT INTO {} ({column_list}) VALUES ({placeholders})",
            sql::quote_identifier(table)
        )
    }
}

fn restore_type(column: &ColumnInfo) -> &'static str {
    match column.type_name.as_str() {
        "bytea" => "BYTEA",
        "bool" => "BOOLEAN",
        "date" => "DATE",
        "int2" => "SMALLINT",
        "int4" => "INTEGER",
        "int8" => "BIGINT",
        "timestamptz" => "TIMESTAMPTZ",
        _ => "TEXT",
    }
}

/// Advance each table's identity/serial sequence past the largest id just
/// imported. Restore inserts explicit ids, which does not move the sequence, so
/// without this the next INSERT would reuse an existing id and hit a unique
/// violation. The third `setval` arg (`COUNT(*) > 0`) leaves the sequence
/// "uncalled" for an empty table, so the first inserted row still gets id 1.
///
/// The serial/identity columns are derived from the catalog rather than
/// hand-listed, so a newly backed-up table's sequence is repaired automatically.
async fn repair_sequences(connection: &mut PgConnection) -> Result<(), BackupError> {
    let serial_columns = sqlx::query(
        "SELECT table_name, column_name
         FROM information_schema.columns
         WHERE table_schema = 'public'
           AND (is_identity = 'YES' OR column_default LIKE 'nextval(%')",
    )
    .fetch_all(&mut *connection)
    .await?;
    for row in serial_columns {
        let table = row.try_get::<CatalogTableName, _>("table_name")?;
        let column = row.try_get::<CatalogColumnName, _>("column_name")?;
        // Catalog names are bound as text when passed to
        // `pg_get_serial_sequence`; only their uses as table/column identifiers
        // require PostgreSQL identifier quoting.
        let table_identifier = sql::quote_identifier(table.as_str());
        let column_identifier = sql::quote_identifier(column.as_str());
        let sql = AssertSqlSafe(format!(
            "SELECT setval(
                pg_get_serial_sequence($1, $2),
                COALESCE((SELECT MAX({column_identifier}) FROM {table_identifier}), 1),
                (SELECT COUNT(*) > 0 FROM {table_identifier})
            )"
        ));
        sqlx::query(sql)
            .bind_storage(table)
            .bind_storage(column)
            .execute(&mut *connection)
            .await?;
    }
    Ok(())
}

async fn columns(
    connection: &mut PgConnection,
    table: &CatalogTableName,
) -> Result<Vec<ColumnInfo>, BackupError> {
    let rows = sqlx::query(
        "SELECT column_name, udt_name
         FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = $1
         ORDER BY ordinal_position",
    )
    .bind_storage(table)
    .fetch_all(&mut *connection)
    .await?;
    rows.into_iter()
        .map(|row| {
            // `ColumnInfo` is a plain struct, so its field types police nothing — the
            // turbofish is what makes these two decodes visible to `sqlx-newtype-decode`.
            Ok(ColumnInfo {
                name: row
                    .try_get::<CatalogColumnName, _>("column_name")?
                    .into_inner(),
                type_name: row.try_get::<CatalogTypeName, _>("udt_name")?.into_inner(),
            })
        })
        .collect()
}

async fn export_table(
    connection: &mut PgConnection,
    destination_path: &Path,
    table: &str,
    columns: &[ColumnInfo],
) -> Result<(), BackupError> {
    let file = File::create(destination_path.join("db").join(format!("{table}.ndjson")))?;
    let mut writer = BufWriter::new(file);
    // JSON export has only backend-quoted catalog identifiers and fixed SQL fragments.
    let select = json_select(table, columns);
    let mut rows = sqlx::query(AssertSqlSafe(select)).fetch(&mut *connection);

    while let Some(row) = rows.try_next().await? {
        let json: BackupRowJson = row.try_get(0)?;
        let mut cells: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(json.as_bytes())?;
        for (column, value) in &mut cells {
            if backup::comparable_instant_nullability(table, column).is_some() && !value.is_null() {
                // UtcInstant's checked serde boundary validates both the JSON
                // representation and bounds; native timestamps need no second parser.
                let instant: common::time::UtcInstant = serde::Deserialize::deserialize(&*value)
                    .map_err(|_| {
                        BackupError::InvalidBackup(format!(
                            "native timestamp is outside application bounds: {table}.{column}"
                        ))
                    })?;
                *value = serde_json::Value::String(instant.to_string());
            }
        }
        serde_json::to_writer(&mut writer, &cells)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;
    Ok(())
}

fn json_select(table: &str, columns: &[ColumnInfo]) -> String {
    let column_list = columns
        .iter()
        .map(|column| {
            let name = sql::quote_identifier(&column.name);
            if is_binary_column(column) {
                format!(
                    "CASE WHEN {name} IS NULL THEN NULL ELSE jsonb_build_object('{BINARY_WIRE_KEY}', encode({name}, 'hex')) END AS {name}"
                )
            } else {
                name
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT to_jsonb(export_row)::text FROM (SELECT {column_list} FROM {} ORDER BY {}) AS export_row",
        sql::quote_identifier(table),
        backup::order_by_clause(columns, sql::quote_identifier)
    )
}

async fn schema_version(connection: &mut PgConnection) -> Result<i64, BackupError> {
    Ok(sqlx::query_scalar::<_, Option<MigrationVersion>>(
        "SELECT MAX(version) FROM _sqlx_migrations",
    )
    .fetch_one(&mut *connection)
    .await?
    .map_or(0, MigrationVersion::into_i64))
}

async fn schema_checksum(connection: &mut PgConnection) -> Result<String, BackupError> {
    let rows = sqlx::query(
        "SELECT table_name, column_name, udt_name, is_nullable, ordinal_position
         FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name <> '_sqlx_migrations'
         ORDER BY table_name, ordinal_position",
    )
    .fetch_all(&mut *connection)
    .await?;
    let mut hasher = Sha256::new();
    for row in rows {
        let table_name = row
            .try_get::<CatalogTableName, _>("table_name")?
            .into_inner();
        let column_name = row
            .try_get::<CatalogColumnName, _>("column_name")?
            .into_inner();
        let type_name = row.try_get::<CatalogTypeName, _>("udt_name")?.into_inner();
        let is_nullable: CatalogNullability = row.try_get("is_nullable")?;
        hasher.update(table_name.as_bytes());
        hasher.update(b"\0");
        hasher.update(column_name.as_bytes());
        hasher.update(b"\0");
        hasher.update(type_name.as_bytes());
        hasher.update(b"\0");
        hasher.update(is_nullable.as_bytes());
        hasher.update(b"\0");
    }
    Ok(lowercase_hex(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Backend, CloseablePool, SeedUser, postgres_only};
    use rstest::*;
    use rstest_reuse::*;

    // reason: native PostgreSQL infinity is representable before the offline
    // bounds transition; the export boundary must reject it without rewriting it.
    #[apply(postgres_only)]
    #[tokio::test]
    async fn canonical_instants_export_rejects_native_infinity(#[case] backend: Backend) {
        let env = backend.setup().await;
        let CloseablePool::Postgres(pool) = env.base.pool() else {
            unreachable!("postgres_only supplies a PostgreSQL pool")
        };
        sqlx::query("ALTER TABLE feed_events DROP CONSTRAINT canonical_instants_v1_feed_events")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO feed_events (feed_url, next_attempt_at, created_at) VALUES ('/feed.atom', 'infinity', CURRENT_TIMESTAMP)")
            .execute(pool).await.unwrap();
        let backup = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(backup.path().join("db")).unwrap();
        let error = export_database(pool, backup.path(), BackupMode::Directory)
            .await
            .unwrap_err();
        assert!(
            matches!(error, BackupError::InvalidBackup(ref message) if message == "native timestamp is outside application bounds: feed_events.next_attempt_at"),
            "{error}"
        );
        let (remaining,): (crate::sql::RowCount,) =
            sqlx::query_as("SELECT COUNT(*) FROM feed_events WHERE next_attempt_at = 'infinity'")
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(remaining.into_u64(), 1);
    }

    fn primary_io_error() -> BackupError {
        BackupError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "primary backup failure",
        ))
    }

    #[test]
    fn continuation_reporting_rollback_failures_preserve_backup_primary_sources_and_report_once() {
        let (export, trace) = crate::helpers::swallowed_test::capture(|| {
            finish_export_rollback(Err(primary_io_error()), Err(sqlx::Error::PoolClosed))
        });
        assert!(matches!(
            export,
            Err(BackupError::Io(error))
                if error.kind() == std::io::ErrorKind::PermissionDenied
                    && error.to_string() == "primary backup failure"
        ));
        crate::helpers::swallowed_test::assert_one_report(
            &trace,
            "storage.postgres.backup.export.rollback",
        );

        let (restore, trace) = crate::helpers::swallowed_test::capture(|| {
            finish_restore_rollback::<()>(Err(primary_io_error()), Err(sqlx::Error::PoolClosed))
        });
        assert!(matches!(
            restore,
            Err(BackupError::Io(error))
                if error.kind() == std::io::ErrorKind::PermissionDenied
                    && error.to_string() == "primary backup failure"
        ));
        crate::helpers::swallowed_test::assert_one_report(
            &trace,
            "storage.postgres.backup.restore.rollback",
        );
    }

    // reason: drives the Postgres dialect's `export_database` directly with a
    // destination that lacks the `db/` subdir the public API always creates, so
    // the first `export_table` File::create fails mid-transaction and the export
    // ROLLBACK arm runs. The SQLite analog lives in sqlite/backup.rs.
    #[apply(postgres_only)]
    #[tokio::test]
    async fn export_database_rolls_back_on_write_failure(#[case] backend: Backend) {
        let env = backend.setup().await;
        let CloseablePool::Postgres(pool) = env.base.pool() else {
            unreachable!("postgres_only yields a Postgres pool")
        };

        // A fresh temp dir with no `db/` subdir: `export_table`'s
        // File::create(destination/db/<table>.ndjson) fails, forcing the
        // transaction into the ROLLBACK arm.
        let destination = tempfile::TempDir::new().expect("tempdir");

        let error = export_database(pool, destination.path(), BackupMode::Directory).await;
        assert!(
            error.is_err(),
            "export into a missing db/ dir must fail and roll back"
        );
    }

    // reason: drives the Postgres dialect's restore directly with a backup whose
    // users.ndjson carries a non-numeric `user_id`. `import_table`'s
    // `CAST($n AS BIGINT)` then raises SQLSTATE 22P02 (class 22, a data exception —
    // not a class-23 constraint violation), so `map_restore_error` takes its `None`
    // arm and yields `BackupError::Sqlx`. That arm is unreachable through the public
    // restore interface, so it is exercised at the dialect level here.
    #[apply(postgres_only)]
    #[tokio::test]
    async fn restore_maps_non_constraint_error_to_sqlx(
        #[case] backend: Backend,
    ) -> Result<(), BackupError> {
        let source = backend.setup().await;
        let CloseablePool::Postgres(source_pool) = source.base.pool() else {
            unreachable!("postgres_only yields a Postgres pool")
        };
        SeedUser::new()
            .seed(
                std::sync::Arc::clone(&source.users()),
                source.write_scope().clone(),
            )
            .await;

        // Export a real backup so its manifest's schema version/checksum match the
        // fresh target, and users.ndjson has a complete row to corrupt.
        let temp = tempfile::TempDir::new().expect("tempdir");
        let backup = temp.path().join("backup");
        std::fs::create_dir_all(backup.join("db"))?;
        let manifest = export_database(source_pool, &backup, BackupMode::Directory).await?;

        // Replace the integer `user_id` with a non-numeric string. Row 0 still
        // carries every column, so `column_names` includes `user_id`; the bind then
        // trips `CAST('abc' AS BIGINT)` -> SQLSTATE 22P02 during the INSERT.
        let users_ndjson = backup.join("db").join("users.ndjson");
        let mut rows: Vec<serde_json::Map<String, serde_json::Value>> =
            std::fs::read_to_string(&users_ndjson)?
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(serde_json::from_str)
                .collect::<Result<_, _>>()?;
        assert!(!rows.is_empty(), "expected an exported user row");
        rows[0].insert("user_id".to_owned(), serde_json::json!("abc"));
        let mut corrupted = String::new();
        for row in &rows {
            corrupted.push_str(&serde_json::to_string(row)?);
            corrupted.push('\n');
        }
        std::fs::write(&users_ndjson, corrupted)?;

        let target = backend.setup().await;
        let CloseablePool::Postgres(target_pool) = target.base.pool() else {
            unreachable!("postgres_only yields a Postgres pool")
        };
        let error = restore_database(target_pool, &backup, &manifest)
            .await
            .expect_err("restore should fail casting a non-numeric user_id");

        assert!(
            matches!(error, BackupError::Sqlx(_)),
            "non-constraint (class 22) restore error must map to Sqlx, got {error:?}"
        );
        Ok(())
    }

    // reason: validates PostgreSQL restore's exact text encoding for real and JSON cells
    #[apply(postgres_only)]
    #[tokio::test]
    async fn restore_bind_values_preserve_real_and_json_text(
        #[case] backend: Backend,
    ) -> Result<(), Error> {
        let env = backend.setup().await;
        let CloseablePool::Postgres(pool) = env.base.pool() else {
            unreachable!("postgres_only yields a Postgres pool")
        };

        let real = bind_restore_value(
            sqlx::query("SELECT $1::text AS value"),
            RestoreBindValue::from_json(&serde_json::json!(1.25)),
        )
        .fetch_one(pool)
        .await?
        .try_get::<RestoreText, _>("value")?;
        assert_eq!(real.as_str(), "1.25");

        let json = bind_restore_value(
            sqlx::query("SELECT $1::text AS value"),
            RestoreBindValue::from_json(&serde_json::json!({"items": [1, true]})),
        )
        .fetch_one(pool)
        .await?
        .try_get::<RestoreText, _>("value")?;
        assert_eq!(json.as_str(), r#"{"items":[1,true]}"#);

        Ok(())
    }

    // reason: drives the public dialect preflight and committing restore paths
    // against the same explicit-ID backup, proving rollback-only preflight does
    // not leak PostgreSQL's nontransactional `setval` while committed imports do.
    #[apply(postgres_only)]
    #[tokio::test]
    async fn restore_preflight_does_not_advance_sequences_but_commit_does(
        #[case] backend: Backend,
    ) -> Result<(), BackupError> {
        let source = backend.setup().await;
        let CloseablePool::Postgres(source_pool) = source.base.pool() else {
            unreachable!("postgres_only yields a Postgres pool")
        };
        SeedUser::new()
            .seed(
                std::sync::Arc::clone(&source.users()),
                source.write_scope().clone(),
            )
            .await;
        let temp = tempfile::TempDir::new().expect("tempdir");
        let backup = temp.path().join("backup");
        std::fs::create_dir_all(backup.join("db"))?;
        let manifest = export_database(source_pool, &backup, BackupMode::Directory).await?;

        let preflight_target = backend.setup().await;
        let CloseablePool::Postgres(preflight_pool) = preflight_target.base.pool() else {
            unreachable!("postgres_only yields a Postgres pool")
        };
        preflight_restore_database(preflight_pool, &backup, &manifest).await?;
        let preflight_next: UserId =
            sqlx::query_scalar("SELECT nextval(pg_get_serial_sequence('users', 'user_id'))")
                .fetch_one(preflight_pool)
                .await?;
        assert_eq!(
            preflight_next,
            UserId::from(1),
            "preflight must not advance user IDs"
        );

        let commit_target = backend.setup().await;
        let CloseablePool::Postgres(commit_pool) = commit_target.base.pool() else {
            unreachable!("postgres_only yields a Postgres pool")
        };
        restore_database(commit_pool, &backup, &manifest).await?;
        let committed_next: UserId =
            sqlx::query_scalar("SELECT nextval(pg_get_serial_sequence('users', 'user_id'))")
                .fetch_one(commit_pool)
                .await?;
        assert_eq!(
            committed_next,
            UserId::from(2),
            "committed restore advances user IDs"
        );
        Ok(())
    }

    // reason: executes the catalog-driven sequence repair on a live PostgreSQL
    // table after an explicit-id insert, proving the next generated value advances.
    #[apply(postgres_only)]
    #[tokio::test]
    async fn repair_sequences_advances_sequence_after_explicit_id(
        #[case] backend: Backend,
    ) -> Result<(), BackupError> {
        let env = backend.setup().await;
        let CloseablePool::Postgres(pool) = env.base.pool() else {
            unreachable!("postgres_only yields a Postgres pool")
        };
        sqlx::query("CREATE TABLE sequence_repair_probe (post_id BIGSERIAL)")
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO sequence_repair_probe (post_id) VALUES ($1)")
            .bind_storage(common::ids::PostId::from(41))
            .execute(pool)
            .await?;

        let mut connection = pool.acquire().await?;
        repair_sequences(&mut connection).await?;
        let next: common::ids::PostId = sqlx::query_scalar(
            "INSERT INTO sequence_repair_probe DEFAULT VALUES RETURNING post_id",
        )
        .fetch_one(&mut *connection)
        .await?;
        assert_eq!(next, common::ids::PostId::from(42));
        Ok(())
    }

    #[test]
    fn json_select_orders_by_all_columns() {
        let sql = json_select(
            "post_tags",
            &[
                ColumnInfo {
                    name: "post_id".to_owned(),
                    type_name: "int8".to_owned(),
                },
                ColumnInfo {
                    name: "tag_id".to_owned(),
                    type_name: "int8".to_owned(),
                },
            ],
        );

        assert!(sql.contains("to_jsonb(export_row)::text"));
        assert!(sql.contains("ORDER BY \"post_id\", \"tag_id\""));
    }

    #[test]
    fn date_columns_restore_through_their_catalog_type() {
        let column = ColumnInfo {
            name: "permalink_date".to_owned(),
            type_name: "date".to_owned(),
        };

        assert_eq!(restore_type(&column), "DATE");
    }

    #[test]
    fn binary_columns_use_deterministic_hex_wire_form_and_bytea_restore_type() {
        let column = ColumnInfo {
            name: "payload".to_owned(),
            type_name: "bytea".to_owned(),
        };

        let sql = json_select("binary_probe", std::slice::from_ref(&column));
        assert!(
            sql.contains("jsonb_build_object('$jaunder_binary_hex', encode(\"payload\", 'hex'))")
        );
        assert_eq!(restore_type(&column), "BYTEA");
    }
}
