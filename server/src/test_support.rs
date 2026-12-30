//! Test-only construction seams for the `server` crate.
//!
//! Integration tests compile `server` as a dependency, so their router seam must
//! remain externally reachable. It lives here rather than expanding the
//! production router API at the crate root.
//!
//! The in-crate helpers build a migrated `SQLite` database and hand back the
//! *narrow* storage handles a test needs. A test for a constructor-injected
//! subsystem should construct exactly the handles that subsystem (and its
//! fixtures) touch — see [ADR-0016]. Integration tests
//! (`server/tests/`) otherwise use the backend-parametric
//! `storage::test_support::Backend`, which exercises `SQLite` and `PostgreSQL`.
//!
//! [ADR-0016]: ../../docs/adr/0016-dependency-injection-and-appstate.md

#[cfg(test)]
use std::sync::Arc;
use std::{io, path::Path};

use reqwest::Client;
#[cfg(test)]
use serde_json::{Value, from_str};

#[cfg(test)]
use storage::{DbConnectOptions, SiteConfigStorage, SqliteSiteConfigStorage};
use tempfile::{Builder, TempDir};

#[cfg(test)]
/// Opens a `SQLite` pool at `db_path` and runs migrations, returning the pool.
pub(crate) async fn migrated_sqlite_pool(db_path: &Path) -> sqlx::SqlitePool {
    let pool = sqlx::SqlitePool::connect_with(
        format!("sqlite:{}", db_path.display())
            .parse::<sqlx::sqlite::SqliteConnectOptions>()
            .expect("sqlite options")
            .create_if_missing(true),
    )
    .await
    .expect("connect sqlite");
    sqlx::migrate!("../storage/migrations/sqlite")
        .run(&pool)
        .await
        .expect("run migrations");
    pool
}

#[cfg(test)]
/// Connect options for `jaunder.db` inside `dir`.
pub(crate) fn sqlite_db_options(dir: &Path) -> DbConnectOptions {
    format!("sqlite:{}", dir.join("jaunder.db").display())
        .parse()
        .expect("db options")
}

#[cfg(test)]
/// Creates a migrated `jaunder.db` inside `dir`, returning its connect options
/// (for handing to a subsystem that opens its own connection, e.g. the backup
/// worker) alongside an open pool (for building storage handles on the same DB).
pub(crate) async fn migrated_sqlite_db(dir: &Path) -> (DbConnectOptions, sqlx::SqlitePool) {
    let db_path = dir.join("jaunder.db");
    let options = sqlite_db_options(dir);
    let pool = migrated_sqlite_pool(&db_path).await;
    (options, pool)
}

#[cfg(test)]
/// The site-config store on `pool`.
pub(crate) fn site_config(pool: &sqlx::SqlitePool) -> Arc<dyn SiteConfigStorage> {
    Arc::new(SqliteSiteConfigStorage::new(pool.clone()))
}

#[cfg(test)]
#[derive(Clone)]
struct SharedWriter(Arc<std::sync::Mutex<Vec<u8>>>);

#[cfg(test)]
impl std::io::Write for SharedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("trace lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
impl<'writer> tracing_subscriber::fmt::MakeWriter<'writer> for SharedWriter {
    type Writer = Self;

    fn make_writer(&'writer self) -> Self::Writer {
        self.clone()
    }
}

/// Captures this thread's trace as JSON lines until the guard is dropped.
#[cfg(test)]
pub(crate) fn trace_capture() -> (
    tracing::subscriber::DefaultGuard,
    Arc<std::sync::Mutex<Vec<u8>>>,
) {
    trace_capture_at(tracing::Level::INFO)
}

/// Captures this thread's trace down to `level`.
#[cfg(test)]
pub(crate) fn trace_capture_at(
    level: tracing::Level,
) -> (
    tracing::subscriber::DefaultGuard,
    Arc<std::sync::Mutex<Vec<u8>>>,
) {
    let output = Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_ansi(false)
        .with_max_level(level)
        .with_writer(SharedWriter(output.clone()))
        .finish();
    (tracing::subscriber::set_default(subscriber), output)
}

#[cfg(test)]
pub(crate) fn trace_text(output: &Arc<std::sync::Mutex<Vec<u8>>>) -> String {
    std::io::Write::flush(&mut SharedWriter(output.clone())).expect("flush trace");
    String::from_utf8(output.lock().expect("trace lock").clone()).expect("utf8 trace")
}

/// The fields, without the message, of each event in `output` whose message is
/// `message`; each must come from `target`.
#[cfg(test)]
pub(crate) fn trace_events(
    output: &Arc<std::sync::Mutex<Vec<u8>>>,
    target: &str,
    message: &str,
) -> Vec<Value> {
    trace_text(output)
        .lines()
        .map(|line| from_str::<Value>(line).expect("JSON event"))
        .filter(|event| event["fields"]["message"] == message)
        .map(|mut event| {
            assert_eq!(event["target"], target);
            let fields = event["fields"].as_object_mut().expect("fields");
            fields.remove("message");
            event["fields"].take()
        })
        .collect()
}

/// A directory for test sockets, short enough for `sun_path` (107 bytes): the
/// checkout-local temp directory can be too long, so this one is under `/tmp`.
/// Shared with the integration tests.
///
/// # Errors
///
/// Returns the I/O error from creating the directory.
pub fn short_socket_dir() -> io::Result<TempDir> {
    Builder::new().prefix("jd").tempdir_in("/tmp")
}

/// An HTTP client that connects every request to the Unix socket at `path`.
/// Shared with the integration tests.
///
/// # Errors
///
/// Returns the client builder's error.
pub fn unix_client(path: &Path) -> reqwest::Result<Client> {
    Client::builder().unix_socket(path).build()
}
