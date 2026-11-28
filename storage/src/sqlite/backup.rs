use std::{
    fs::File,
    io::{BufWriter, Write},
    path::Path,
    sync::Arc,
};

use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, Row, SqliteConnection, SqlitePool, error::ErrorKind};

use crate::backup::{
    self, BINARY_WIRE_KEY, BackupError, BackupManifest, BackupMode, BackupRowJson,
    CatalogColumnName, CatalogDefinition, CatalogTableName, CatalogTypeName, ColumnInfo,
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
    rollback: Result<(), sqlx::Error>,
) -> Result<BackupManifest, BackupError> {
    helpers::preserve_after_secondary(
        primary,
        rollback,
        host::error::ErrorKind::Storage,
        host::error::ErrorClass::Transient,
        "storage.sqlite.backup.export.rollback",
    )
}

fn finish_restore_rollback<T>(
    primary: Result<T, BackupError>,
    rollback: Result<(), sqlx::Error>,
) -> Result<T, BackupError> {
    helpers::preserve_after_secondary(
        primary,
        rollback,
        host::error::ErrorKind::Storage,
        host::error::ErrorClass::Transient,
        "storage.sqlite.backup.restore.rollback",
    )
}

fn finish_foreign_key_restore<T>(
    primary: Result<T, BackupError>,
    foreign_keys: Result<(), sqlx::Error>,
) -> Result<T, BackupError> {
    helpers::preserve_after_secondary(
        primary,
        foreign_keys,
        host::error::ErrorKind::Storage,
        host::error::ErrorClass::Transient,
        "storage.sqlite.backup.restore.foreign_keys_restore",
    )
}
/// Keep the public restore error category independent of which live schema
/// constraint rejected a raw backup value. Non-constraint database failures
/// remain infrastructure errors.
fn map_restore_error(error: sqlx::Error) -> BackupError {
    let constraint_message = error
        .as_database_error()
        .filter(|db| {
            db.is_unique_violation()
                || db.is_foreign_key_violation()
                || db.kind() == ErrorKind::NotNullViolation
                || db.is_check_violation()
        })
        .map(|db| db.message().to_owned());
    match constraint_message {
        Some(message) => BackupError::ConstraintViolation(message),
        None => BackupError::Sqlx(error),
    }
}

pub(crate) async fn export_database(
    pool: &SqlitePool,
    destination_path: &Path,
    mode: BackupMode,
) -> Result<BackupManifest, BackupError> {
    let mut connection = pool.acquire().await?;
    // BEGIN IMMEDIATE takes the write lock up front so the export reads one
    // consistent snapshot: no writer can interleave across the multi-table read.
    // (Postgres gets the same guarantee from a REPEATABLE READ snapshot.)
    sqlx::query("BEGIN IMMEDIATE")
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
        // with postgres/backup.rs.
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
    pool: &SqlitePool,
    source_path: &Path,
    manifest: &BackupManifest,
) -> Result<RestoreValidationReport, BackupError> {
    restore_database_transaction(pool, source_path, manifest, true).await
}

pub(crate) async fn preflight_restore_database(
    pool: &SqlitePool,
    source_path: &Path,
    manifest: &BackupManifest,
) -> Result<(), BackupError> {
    restore_database_transaction(pool, source_path, manifest, false)
        .await
        .map(|_| ())
}

async fn restore_database_transaction(
    pool: &SqlitePool,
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
    crate::code_migrations::check_sqlite_enforcement(&mut connection, pending.into_bool()).await?;
    // Disable FK enforcement for the bulk import so rows need not be inserted in
    // referential order; integrity is verified once at the end via
    // `foreign_key_check`. FKs are re-enabled on every exit path below, since the
    // connection returns to the pool.
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *connection)
        .await?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *connection)
        .await?;

    let result = async {
        let mut validation_report = RestoreValidationReport::default();
        // Clear every live portable table before loading any, including tables
        // introduced after an older supported manifest. This keeps restore
        // authoritative across format versions and preserves backend parity
        // (docs/adr/0115-clear-then-load-restore.md).
        // Table names originate in the validated catalog and are SQLite-quoted.
        let live_tables = existing_export_tables(&mut connection).await?;
        for table in &live_tables {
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
        crate::code_migrations::validate_sqlite_population(&mut connection).await?;
        let (pending,): (crate::sql::Exists,) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM pending_code_migrations WHERE operation = 'normalize_comparable_instants_v1')").fetch_one(&mut *connection).await?;
        crate::code_migrations::check_sqlite_enforcement(&mut connection, pending.into_bool()).await?;
        // Validate FKs *before* committing so a violation rolls the whole restore
        // back rather than leaving invalid data committed. `foreign_key_check`
        // scans for violations and works with `foreign_keys = OFF`, so it runs
        // correctly here inside the transaction.
        validate_foreign_keys(&mut connection).await?;
        Ok(validation_report)
    }
    .await;

    match result {
        Ok(validation_report) => {
            if commit {
                sqlx::query("COMMIT").execute(&mut *connection).await?;
            } else {
                sqlx::query("ROLLBACK").execute(&mut *connection).await?;
            }
            sqlx::query("PRAGMA foreign_keys = ON")
                .execute(&mut *connection)
                .await?;
            Ok(validation_report)
        }
        Err(error) => {
            let primary = finish_restore_rollback(
                Err(error),
                sqlx::query("ROLLBACK")
                    .execute(&mut *connection)
                    .await
                    .map(|_| ()),
            );
            finish_foreign_key_restore(
                primary,
                sqlx::query("PRAGMA foreign_keys = ON")
                    .execute(&mut *connection)
                    .await
                    .map(|_| ()),
            )
        }
    }
}

/// Format-1 backups predate Passkey handles. Create one for every imported
/// user before the restore transaction can commit and expose them. A
/// format-1 manifest that already names the table keeps its imported handles.
async fn backfill_legacy_passkey_user_handles(
    connection: &mut SqliteConnection,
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

async fn existing_export_tables(
    connection: &mut SqliteConnection,
) -> Result<Vec<String>, BackupError> {
    let rows = sqlx::query("SELECT name FROM sqlite_master WHERE type = 'table'")
        .fetch_all(&mut *connection)
        .await?;
    let names = rows
        .into_iter()
        .map(|row| {
            row.try_get::<CatalogTableName, _>("name")
                .map(CatalogTableName::into_inner)
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(backup::table_set(names))
}

async fn import_table(
    connection: &mut SqliteConnection,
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
        .map(|column| column.name.clone())
        .collect::<Vec<_>>();
    let insert = Arc::new(insert_sql(table, &column_names));
    // The validated catalog contributes only quoted table/column names and generated placeholders.

    let mut bound_rows = Vec::with_capacity(rows.len());
    for row in &rows {
        backup::validate_restore_row(table, row, validation_report);
        let values = column_names
            .iter()
            .map(|column_name| {
                let Some(column) = columns.iter().find(|column| column.name == *column_name) else {
                    unreachable!("restore column names are selected from the catalog")
                };
                // The first row selects these names and equal key sets were
                // validated above, so no later row can lack a selected cell.
                let value = &row[column_name];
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

fn insert_sql(table: &str, columns: &[String]) -> String {
    let column_list = columns
        .iter()
        .map(|column| sql::quote_identifier(column))
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = (1..=columns.len())
        .map(|index| format!("${index}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "INSERT INTO {} ({column_list}) VALUES ({placeholders})",
        sql::quote_identifier(table)
    )
}

/// Binds the closed set of backup NDJSON cell roles for `SQLite` restore.
fn bind_restore_value(
    query: sqlx::query::Query<'_, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
    value: RestoreBindValue,
) -> sqlx::query::Query<'_, sqlx::Sqlite, sqlx::sqlite::SqliteArguments> {
    match value {
        RestoreBindValue::Null => query.bind_storage(Option::<RestoreText>::None),
        RestoreBindValue::Instant(value) => query.bind_storage(value),
        RestoreBindValue::Boolean(value) => query.bind_storage(value),
        RestoreBindValue::Integer(value) => query.bind_storage(value),
        RestoreBindValue::Real { value, .. } => query.bind_storage(value),
        RestoreBindValue::Text(value) => query.bind_storage(value),
        RestoreBindValue::Json(value) => query.bind_storage(value),
        RestoreBindValue::Binary(value) => query.bind_storage(value),
    }
}

async fn validate_foreign_keys(connection: &mut SqliteConnection) -> Result<(), BackupError> {
    let rows = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(&mut *connection)
        .await?;
    if rows.is_empty() {
        Ok(())
    } else {
        Err(BackupError::ConstraintViolation(format!(
            "sqlite foreign_key_check returned {} violation(s)",
            rows.len()
        )))
    }
}

async fn columns(
    connection: &mut SqliteConnection,
    table: &CatalogTableName,
) -> Result<Vec<ColumnInfo>, BackupError> {
    // SQLite accepts no PRAGMA placeholder here, so this validated catalog identifier is quoted.
    let sql = format!(
        "PRAGMA table_info({})",
        sql::quote_identifier(table.as_str())
    );
    let rows = sqlx::query(AssertSqlSafe(sql))
        .fetch_all(&mut *connection)
        .await?;
    rows.into_iter()
        .map(|row| {
            // `ColumnInfo` is a plain struct, so its field types police nothing — the
            // turbofish is what makes this decode visible to `sqlx-newtype-decode`. (The
            // `type` read below already carried one, and its `.to_ascii_lowercase()` puts
            // it outside field position anyway.)
            Ok(ColumnInfo {
                name: row.try_get::<CatalogColumnName, _>("name")?.into_inner(),
                type_name: row
                    .try_get::<CatalogTypeName, _>("type")?
                    .into_inner()
                    .to_ascii_lowercase(),
            })
        })
        .collect()
}

async fn export_table(
    connection: &mut SqliteConnection,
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
        writer.write_all(json.as_bytes())?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;
    Ok(())
}

fn json_select(table: &str, columns: &[ColumnInfo]) -> String {
    let json_args = columns
        .iter()
        .map(|column| {
            let name = sql::quote_literal(&column.name);
            let column_name = sql::quote_identifier(&column.name);
            let value = if is_binary_column(column) {
                format!(
                    "CASE WHEN {column_name} IS NULL THEN NULL ELSE json_object('{BINARY_WIRE_KEY}', lower(hex({column_name}))) END"
                )
            } else if is_bool_column(column) {
                format!(
                    "CASE WHEN {column_name} IS NULL THEN NULL WHEN {column_name} THEN json('true') ELSE json('false') END"
                )
            } else {
                column_name
            };
            format!("{name}, {value}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT json_object({json_args}) FROM {} ORDER BY {}",
        sql::quote_identifier(table),
        backup::order_by_clause(columns, sql::quote_identifier)
    )
}

fn is_bool_column(column: &ColumnInfo) -> bool {
    column.type_name.contains("bool")
}

async fn schema_version(connection: &mut SqliteConnection) -> Result<i64, BackupError> {
    Ok(sqlx::query_scalar::<_, Option<MigrationVersion>>(
        "SELECT MAX(version) FROM _sqlx_migrations",
    )
    .fetch_one(&mut *connection)
    .await?
    .map_or(0, MigrationVersion::into_i64))
}

async fn schema_checksum(connection: &mut SqliteConnection) -> Result<String, BackupError> {
    let rows = sqlx::query(
        "SELECT name, sql
         FROM sqlite_master
         WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name <> '_sqlx_migrations'
         ORDER BY name",
    )
    .fetch_all(&mut *connection)
    .await?;
    let mut hasher = Sha256::new();
    for row in rows {
        let name = row.try_get::<CatalogTableName, _>("name")?.into_inner();
        let sql: CatalogDefinition = row.try_get("sql")?;
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(sql.as_bytes());
        hasher.update(b"\0");
    }
    Ok(lowercase_hex(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Backend, CloseablePool, sqlite_only};
    use rstest::*;
    use rstest_reuse::*;

    // reason: SQLite text can be rewritten by a target trigger after checked
    // binding. Final population validation must reject it before restore commits.
    #[apply(sqlite_only)]
    #[tokio::test]
    async fn canonical_instants_verification_rejects_trigger_rewritten_cells(
        #[case] backend: Backend,
    ) {
        let source = backend.setup().await;
        let CloseablePool::Sqlite(source_pool) = source.base.pool() else {
            unreachable!("sqlite_only supplies a SQLite pool")
        };
        sqlx::query("INSERT INTO feed_events (feed_url, next_attempt_at, created_at) VALUES ('/feed.atom', '2005-01-02T01:59:00.000000000Z', '2005-01-02T01:59:00.000000000Z')")
            .execute(source_pool).await.unwrap();
        sqlx::query("INSERT INTO pending_code_migrations (operation) VALUES ('normalize_comparable_instants_v1')")
            .execute(source_pool).await.unwrap();
        let backup = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(backup.path().join("db")).unwrap();
        let manifest = export_database(source_pool, backup.path(), BackupMode::Directory)
            .await
            .unwrap();
        let target = backend.setup().await;
        let CloseablePool::Sqlite(pool) = target.base.pool() else {
            unreachable!("sqlite_only supplies a SQLite pool")
        };
        // A pending, uninstalled enforcement set is a supported restore target.
        sqlx::query("INSERT INTO pending_code_migrations (operation) VALUES ('normalize_comparable_instants_v1')")
            .execute(pool).await.unwrap();
        let drops = sqlx::query_scalar::<_, crate::backup::CatalogDefinition>(
            "SELECT 'DROP TRIGGER \"' || name || '\"' FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'canonical_instants_v1_*'"
        ).fetch_all(pool).await.unwrap();
        for ddl in drops {
            sqlx::query(sqlx::AssertSqlSafe(ddl.into_inner()))
                .execute(pool)
                .await
                .unwrap();
        }
        sqlx::query("CREATE TRIGGER rewrite_imported_instant AFTER INSERT ON feed_events BEGIN UPDATE feed_events SET created_at = '2005-01-02T01:59:00Z' WHERE id = NEW.id; END")
            .execute(pool).await.unwrap();
        let error = restore_database(pool, backup.path(), &manifest)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("noncanonical comparable instant in feed_events rowid="),
            "{error}"
        );
        let (remaining,): (crate::sql::RowCount,) =
            sqlx::query_as("SELECT COUNT(*) FROM feed_events")
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(
            remaining.into_u64(),
            0,
            "failed validation rolls back imported cells"
        );
        sqlx::query("DROP TRIGGER rewrite_imported_instant")
            .execute(pool)
            .await
            .unwrap();
        restore_database(pool, backup.path(), &manifest)
            .await
            .unwrap();
        let (remaining,): (crate::sql::RowCount,) =
            sqlx::query_as("SELECT COUNT(*) FROM feed_events")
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

    fn assert_primary_io_error(result: Result<(), BackupError>) {
        assert!(matches!(
            result,
            Err(BackupError::Io(error))
                if error.kind() == std::io::ErrorKind::PermissionDenied
                    && error.to_string() == "primary backup failure"
        ));
    }

    #[test]
    fn map_restore_error_preserves_non_database_failures() {
        assert!(matches!(
            map_restore_error(sqlx::Error::RowNotFound),
            BackupError::Sqlx(sqlx::Error::RowNotFound)
        ));
    }

    #[test]
    fn continuation_reporting_secondary_failures_preserve_backup_primary_sources_and_report_once() {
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
            "storage.sqlite.backup.export.rollback",
        );

        let (restore, trace) = crate::helpers::swallowed_test::capture(|| {
            finish_restore_rollback::<()>(Err(primary_io_error()), Err(sqlx::Error::PoolClosed))
        });
        assert_primary_io_error(restore);
        crate::helpers::swallowed_test::assert_one_report(
            &trace,
            "storage.sqlite.backup.restore.rollback",
        );

        let (restore, trace) = crate::helpers::swallowed_test::capture(|| {
            finish_foreign_key_restore(Err(primary_io_error()), Err(sqlx::Error::PoolClosed))
        });
        assert_primary_io_error(restore);
        crate::helpers::swallowed_test::assert_one_report(
            &trace,
            "storage.sqlite.backup.restore.foreign_keys_restore",
        );
    }

    // reason: drives the SQLite dialect's `export_database` directly with a
    // destination that lacks the `db/` subdir the public API always creates, so
    // the first `export_table` File::create fails mid-transaction and the export
    // ROLLBACK arm runs. The Postgres analog lives in postgres/backup.rs.
    #[apply(sqlite_only)]
    #[tokio::test]
    async fn export_database_rolls_back_on_write_failure(#[case] backend: Backend) {
        let env = backend.setup().await;
        let CloseablePool::Sqlite(pool) = env.base.pool() else {
            unreachable!("sqlite_only yields a SQLite pool")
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

    #[test]
    fn json_select_marks_boolean_values_as_json_booleans() {
        let sql = json_select(
            "users",
            &[
                ColumnInfo {
                    name: "user_id".to_owned(),
                    type_name: "integer".to_owned(),
                },
                ColumnInfo {
                    name: "binary".to_owned(),
                    type_name: "blob".to_owned(),
                },
                ColumnInfo {
                    name: "is_operator".to_owned(),
                    type_name: "boolean".to_owned(),
                },
            ],
        );

        assert!(sql.contains("json('true')"));
        assert!(sql.contains("ORDER BY \"user_id\""));
        assert!(sql.contains("json_object('$jaunder_binary_hex', lower(hex(\"binary\")))"));
    }

    #[test]
    fn insert_sql_uses_numbered_placeholders() {
        let sql = insert_sql(
            "users",
            &[
                "user_id".to_owned(),
                "username".to_owned(),
                "is_operator".to_owned(),
            ],
        );

        assert_eq!(
            sql,
            "INSERT INTO \"users\" (\"user_id\", \"username\", \"is_operator\") VALUES ($1, $2, $3)"
        );
    }

    // reason: SQLite executes the generated dialect SQL against quote-bearing identifiers.
    #[apply(sqlite_only)]
    #[tokio::test]
    async fn insert_sql_executes_with_quote_bearing_identifiers(#[case] backend: Backend) {
        let env = backend.setup().await;
        let CloseablePool::Sqlite(pool) = env.base.pool() else {
            unreachable!("sqlite_only yields a SQLite pool")
        };
        sqlx::query("CREATE TABLE \"quoted\"\"table\" (\"value\"\"column\" TEXT NOT NULL)")
            .execute(pool)
            .await
            .expect("create quote-bearing fixture table");

        let insert = insert_sql("quoted\"table", &["value\"column".to_owned()]);
        bind_restore_value(
            sqlx::query(AssertSqlSafe(insert)),
            RestoreBindValue::from_json(&serde_json::json!("stored")),
        )
        .execute(pool)
        .await
        .expect("insert through quote-bearing structural SQL");

        let stored: RestoreText =
            sqlx::query_scalar("SELECT \"value\"\"column\" FROM \"quoted\"\"table\"")
                .fetch_one(pool)
                .await
                .expect("read quote-bearing fixture row");
        assert_eq!(stored.as_str(), "stored");
    }

    #[test]
    fn restore_bind_value_accepts_all_json_shapes() {
        for value in [
            serde_json::Value::Null,
            serde_json::json!(true),
            serde_json::json!(42),
            serde_json::json!(42_u64),
            serde_json::json!(3.5),
            serde_json::json!("text"),
            serde_json::json!(["a"]),
            serde_json::json!({"key": "value"}),
        ] {
            let query = sqlx::query("SELECT ?1");
            let _query = bind_restore_value(query, RestoreBindValue::from_json(&value));
        }
    }
}
