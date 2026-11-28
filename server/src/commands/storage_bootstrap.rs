use std::{fs, io, path::Path};

use anyhow::Context;
use common::pg_role_password::PgRolePassword;
use sqlx::postgres::PgConnectOptions;
use storage::DatabaseLockGuard;

use crate::cli::{BootstrapDb, PgBootstrapArgs, StorageArgs};

use super::support;

/// Initializes the application's storage directory and database.
///
/// # Errors
///
/// Returns an error if the storage directory cannot be created, or if the
/// database cannot be initialized.
pub async fn cmd_init(storage: &StorageArgs, skip_if_exists: bool) -> anyhow::Result<()> {
    match storage::init_storage(&storage.storage_path) {
        Ok(()) => {}
        Err(e) if skip_if_exists && e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let runtime = support::storage_runtime_config(&storage.db)?;
    let _database_lock = DatabaseLockGuard::acquire(&storage.storage_path).await?;
    storage::open_database_authorizing_drain(&storage.db, &runtime, &|| {
        support::authorize_cli_code_migration(&storage.storage_path)
    })
    .await?;
    println!(
        "Initialized: storage={} db={}",
        storage.storage_path.display(),
        storage.db,
    );
    Ok(())
}

/// Maps a [`storage::PgBootstrapError`] to a user-facing CLI error.
fn describe_bootstrap_error(err: storage::PgBootstrapError) -> anyhow::Error {
    match err {
        storage::PgBootstrapError::RoleExists(role) => anyhow::anyhow!(
            "application role '{role}' already exists; refusing to modify existing role state"
        ),
        storage::PgBootstrapError::DatabaseExists(name) => anyhow::anyhow!(
            "database '{name}' already exists; refusing to modify existing database state"
        ),
        storage::PgBootstrapError::Sqlx(err) => err.into(),
    }
}

/// Reads the password in the file that `flag` named.
///
/// Trims trailing whitespace exactly as `JAUNDER_DB_PASSWORD_FILE` does, so one
/// file can provision the role and then serve the instance. Errors name the flag
/// and path, because the administrator may have named two files, but never the
/// contents.
fn read_password_file(flag: &str, path: &Path) -> anyhow::Result<PgRolePassword> {
    let contents = fs::read_to_string(path)
        .with_context(|| format!("{flag} {} could not be read", path.display()))?;
    contents
        .trim_end()
        .parse()
        .with_context(|| format!("{flag} {} holds no password", path.display()))
}

/// The bootstrap connection, with the password file (when named) overriding any
/// password the URL carries or sqlx resolved from its environment.
fn bootstrap_options(
    bootstrap_db: &BootstrapDb,
    password_file: Option<&Path>,
) -> anyhow::Result<PgConnectOptions> {
    let options = bootstrap_db.options().clone();
    let Some(path) = password_file else {
        return Ok(options);
    };
    let password = read_password_file("--bootstrap-password-file", path)?;
    Ok(options.password(password.as_ref()))
}

/// Bootstraps a `PostgreSQL` database and application role.
///
/// The URLs are validated at argument parsing (#693). The password files are read
/// here, before any connection.
///
/// # Errors
///
/// Returns an error if a password file cannot be read or holds no password, if
/// the bootstrap connection fails, or if the role or database already exists.
pub async fn cmd_create_pg_db(pg: &PgBootstrapArgs) -> anyhow::Result<()> {
    let bootstrap = bootstrap_options(&pg.bootstrap_db, pg.bootstrap_password_file.as_deref())?;
    let app_role_password =
        read_password_file("--app-role-password-file", &pg.app_role_password_file)?;
    let app_role = pg.app_db.role();
    let database_name = pg.app_db.database();

    storage::create_postgres_database_and_role(
        &bootstrap,
        app_role,
        &app_role_password,
        database_name,
    )
    .await
    .map_err(describe_bootstrap_error)?;

    println!("PostgreSQL ready: role='{app_role}' database='{database_name}' owner='{app_role}'");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use sqlx::ConnectOptions;
    use tempfile::TempDir;

    /// The password the bootstrap connection would use.
    fn bootstrap_password(url: &str, password_file: Option<&Path>) -> Option<String> {
        let bootstrap_db: BootstrapDb = url.parse().expect("bootstrap URL");
        bootstrap_options(&bootstrap_db, password_file)
            .expect("bootstrap options")
            .to_url_lossy()
            .password()
            .map(str::to_owned)
    }

    #[test]
    fn bootstrap_password_file_overrides_the_url_password() {
        let dir = TempDir::new().expect("temp dir");
        let file = dir.path().join("bootstrap");
        fs::write(&file, "fromfile \n").expect("password fixture");

        assert_eq!(
            bootstrap_password(
                "postgres://postgres:fromurl@localhost/postgres",
                Some(&file)
            )
            .as_deref(),
            Some("fromfile")
        );
    }

    #[test]
    fn bootstrap_keeps_the_url_password_without_a_file() {
        assert_eq!(
            bootstrap_password("postgres://postgres:fromurl@localhost/postgres", None).as_deref(),
            Some("fromurl")
        );
    }

    /// Runs `create-pg-db` with the given password files against a closed port, so
    /// an attempted connection yields a connection error instead of a file error.
    async fn create_pg_db_error(bootstrap_file: &Path, app_role_file: &Path) -> anyhow::Error {
        cmd_create_pg_db(&PgBootstrapArgs {
            bootstrap_db: "postgres://postgres@localhost:1/postgres".parse().unwrap(),
            bootstrap_password_file: Some(bootstrap_file.to_owned()),
            app_db: "postgres://jaunder@localhost/jaunder".parse().unwrap(),
            app_role_password_file: app_role_file.to_owned(),
        })
        .await
        .expect_err("the command must fail")
    }

    #[tokio::test]
    async fn create_pg_db_rejects_unusable_password_files_before_connecting() {
        let dir = TempDir::new().expect("temp dir");
        let good = dir.path().join("good");
        fs::write(&good, "good-password\n").expect("password fixture");
        let blank = dir.path().join("blank");
        fs::write(&blank, " \n").expect("blank fixture");
        let not_utf8 = dir.path().join("not-utf8");
        fs::write(&not_utf8, b"hunter2\xff").expect("non-UTF-8 fixture");

        let cases: [(PathBuf, &str); 4] = [
            (dir.path().join("missing"), "could not be read"),
            (dir.path().to_owned(), "could not be read"),
            (not_utf8, "could not be read"),
            (blank, "holds no password"),
        ];
        for (bad, reason) in &cases {
            for (flag, error) in [
                (
                    "--bootstrap-password-file",
                    create_pg_db_error(bad, &good).await,
                ),
                (
                    "--app-role-password-file",
                    create_pg_db_error(&good, bad).await,
                ),
            ] {
                assert_eq!(
                    error.to_string(),
                    format!("{flag} {} {reason}", bad.display())
                );
                let chain = format!("{error:?}");
                assert!(
                    !chain.contains("hunter2") && !chain.contains("good-password"),
                    "file contents must not be reported: {chain}"
                );
            }
        }
    }

    #[test]
    fn describe_bootstrap_error_role_exists_message() {
        let msg =
            describe_bootstrap_error(storage::PgBootstrapError::RoleExists("alice".to_owned()))
                .to_string();
        assert!(msg.contains("application role 'alice' already exists"));
        assert!(msg.contains("refusing to modify existing role state"));
    }

    #[test]
    fn describe_bootstrap_error_database_exists_message() {
        let msg =
            describe_bootstrap_error(storage::PgBootstrapError::DatabaseExists("blog".to_owned()))
                .to_string();
        assert!(msg.contains("database 'blog' already exists"));
        assert!(msg.contains("refusing to modify existing database state"));
    }

    #[test]
    fn describe_bootstrap_error_sqlx_passes_through_source_message() {
        let expected = sqlx::Error::PoolClosed.to_string();
        let err =
            describe_bootstrap_error(storage::PgBootstrapError::Sqlx(sqlx::Error::PoolClosed));
        assert_eq!(err.to_string(), expected);
    }
}
