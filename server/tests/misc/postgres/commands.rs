use host::telemetry::{TelemetryConfig, TelemetryRawConfig};

use std::path::Path;

use jaunder::cli::{AppTarget, BootstrapDb, PgBootstrapArgs, StorageArgs};
use jaunder::commands::{ServeCapturePaths, cmd_create_pg_db, cmd_init, prepare_server};
use sqlx::{AssertSqlSafe, Connection};
use tempfile::TempDir;

use storage::test_support::{PostgresTestConfig, nonexistent_postgres_url};

// These test-generated database and role names become PostgreSQL identifiers,
// not values. Double-quote them at the construction seam before approving the
// resulting structural utility statement.
fn quote_postgres_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

#[test]
fn quote_postgres_identifier_doubles_delimiters() {
    assert_eq!(
        quote_postgres_identifier("jaunder\"role"),
        "\"jaunder\"\"role\""
    );
}

/// `create-pg-db` arguments whose application role password file, written into
/// `dir`, holds `file_contents`.
fn pg_bootstrap_args(
    bootstrap_db: BootstrapDb,
    app_db: AppTarget,
    dir: &Path,
    file_contents: &str,
) -> PgBootstrapArgs {
    let app_role_password_file = dir.join("app-role-password");
    std::fs::write(&app_role_password_file, file_contents).unwrap();
    PgBootstrapArgs {
        bootstrap_db,
        bootstrap_password_file: None,
        app_db,
        app_role_password_file,
    }
}

fn test_host_config() -> (TelemetryConfig, Option<ServeCapturePaths>) {
    let telemetry = TelemetryConfig::from_raw(
        false,
        TelemetryRawConfig {
            log_filter: Ok(None),
            rust_log: Ok(None),
            log_format: Ok(None),
            jaunder_otlp_endpoint: Ok(None),
            otlp_endpoint: Ok(None),
            slow_op_ms: Ok(None),
            e2e_seed_process: Ok(None),
        },
    );
    (telemetry, None)
}

// guard:low-level-db — provisions a Postgres role/database via bootstrap admin; no standard backend fixture
#[tokio::test]
async fn cmd_create_pg_db_provisions_role_and_database() {
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let role_name = format!("jaunder_role_{suffix}");
    let db_name = format!("jaunder_db_{suffix}");

    let config = PostgresTestConfig::from_env();
    let bootstrap = config.bootstrap_url();
    let app = config.bootstrap_url_as(&role_name, &db_name);

    let mut admin_conn = sqlx::PgConnection::connect(bootstrap).await.unwrap();
    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {}",
        quote_postgres_identifier(&db_name)
    )))
    .execute(&mut admin_conn)
    .await
    .unwrap();
    sqlx::query(AssertSqlSafe(format!(
        "DROP ROLE IF EXISTS {}",
        quote_postgres_identifier(&role_name)
    )))
    .execute(&mut admin_conn)
    .await
    .unwrap();

    // MD5 makes the stored verifier a function of only the password and role, so
    // it can be checked. Logging in proves nothing: the cluster trusts everyone.
    let separator = if bootstrap.contains('?') { '&' } else { '?' };
    let md5_bootstrap = format!("{bootstrap}{separator}options[password_encryption]=md5");
    let secrets = TempDir::new().unwrap();
    cmd_create_pg_db(&pg_bootstrap_args(
        md5_bootstrap.parse().unwrap(),
        app.parse().unwrap(),
        secrets.path(),
        "app-role-secret \n",
    ))
    .await
    .unwrap();

    let password_stored = sqlx::query_scalar::<_, Option<bool>>(
        "SELECT rolpassword = 'md5' || md5('app-role-secret' || rolname)
         FROM pg_authid WHERE rolname = $1",
    )
    .bind(&role_name)
    .fetch_one(&mut admin_conn)
    .await
    .unwrap();
    assert_eq!(password_stored, Some(true));

    let role_exists =
        sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pg_roles WHERE rolname = $1)")
            .bind(&role_name)
            .fetch_one(&mut admin_conn)
            .await
            .unwrap();
    assert!(role_exists);

    let owner = sqlx::query_scalar::<_, Option<String>>(
        "SELECT owner.rolname
         FROM pg_database db
         JOIN pg_roles owner ON owner.oid = db.datdba
         WHERE db.datname = $1",
    )
    .bind(&db_name)
    .fetch_optional(&mut admin_conn)
    .await
    .unwrap()
    .flatten();
    assert_eq!(owner.as_deref(), Some(role_name.as_str()));

    let storage_path = TempDir::new().unwrap();
    let args = StorageArgs {
        storage_path: storage_path.path().join("storage"),
        db: app.parse().unwrap(),
    };
    cmd_init(&args, false).await.unwrap();

    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {}",
        quote_postgres_identifier(&db_name)
    )))
    .execute(&mut admin_conn)
    .await
    .unwrap();
    sqlx::query(AssertSqlSafe(format!(
        "DROP ROLE IF EXISTS {}",
        quote_postgres_identifier(&role_name)
    )))
    .execute(&mut admin_conn)
    .await
    .unwrap();
}

// guard:low-level-db — provisions a Postgres role/database via bootstrap admin; no standard backend fixture
#[tokio::test]
async fn cmd_create_pg_db_fails_if_role_already_exists() {
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let role_name = format!("jaunder_role_{suffix}");
    let db_name = format!("jaunder_db_{suffix}");

    let config = PostgresTestConfig::from_env();
    let bootstrap = config.bootstrap_url();
    let app = config.bootstrap_url_as(&role_name, &db_name);

    let mut admin_conn = sqlx::PgConnection::connect(bootstrap).await.unwrap();
    sqlx::query(AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {}",
        quote_postgres_identifier(&db_name)
    )))
    .execute(&mut admin_conn)
    .await
    .unwrap();
    sqlx::query(AssertSqlSafe(format!(
        "DROP ROLE IF EXISTS {}",
        quote_postgres_identifier(&role_name)
    )))
    .execute(&mut admin_conn)
    .await
    .unwrap();
    sqlx::query(AssertSqlSafe(format!(
        "CREATE ROLE {} LOGIN",
        quote_postgres_identifier(&role_name)
    )))
    .execute(&mut admin_conn)
    .await
    .unwrap();

    let secrets = TempDir::new().unwrap();
    let err = cmd_create_pg_db(&pg_bootstrap_args(
        bootstrap.parse().unwrap(),
        app.parse().unwrap(),
        secrets.path(),
        "app-role-secret",
    ))
    .await
    .unwrap_err();
    assert!(err.to_string().contains("already exists"));

    let db_exists = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pg_database WHERE datname = $1)",
    )
    .bind(&db_name)
    .fetch_one(&mut admin_conn)
    .await
    .unwrap();
    assert!(!db_exists);

    sqlx::query(AssertSqlSafe(format!(
        "DROP ROLE IF EXISTS {}",
        quote_postgres_identifier(&role_name)
    )))
    .execute(&mut admin_conn)
    .await
    .unwrap();
}

// guard:low-level-db — verifies PostgreSQL startup classification against a real missing database
#[tokio::test]
async fn prepare_server_postgres_missing_database_preserves_3d000_guidance() {
    let base = TempDir::new().expect("temp dir");
    let storage_path = base.path().join("storage");
    let args = StorageArgs {
        storage_path: storage_path.clone(),
        db: {
            let config = PostgresTestConfig::from_env();
            nonexistent_postgres_url(&config)
        },
    };
    let bind = "127.0.0.1:0".parse().expect("bind address");

    let (telemetry, capture) = test_host_config();
    let error = prepare_server(&args, &bind, false, &telemetry, false, capture.as_ref())
        .await
        .err()
        .expect("missing PostgreSQL database must fail");

    assert!(
        error
            .to_string()
            .contains("run `jaunder create-pg-db` first"),
        "SQLSTATE 3D000 must carry PostgreSQL bootstrap guidance: {error:#}"
    );
    let source = error
        .chain()
        .find_map(|source| source.downcast_ref::<sqlx::Error>())
        .expect("typed SQLx source");
    assert!(
        matches!(
            source,
            sqlx::Error::Database(database)
                if database.code().as_deref() == Some("3D000")
        ),
        "expected SQLSTATE 3D000, got {source:?}"
    );
    assert!(
        storage_path.join("media/tmp").is_dir(),
        "transient upload cleanup must precede the database check"
    );
    assert!(
        !storage_path.join("runtime.json").exists(),
        "failed PostgreSQL startup must not publish a live runtime file"
    );
}
