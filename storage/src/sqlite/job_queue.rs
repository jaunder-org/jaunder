use sqlx::Sqlite;

use crate::job_queue::JobDialect;

impl JobDialect for Sqlite {
    // A write scope holds SQLite's one writer lock, so no row is locked by
    // anyone else.
    const SKIP_LOCKED: &'static str = "";
    // SQLite compares text as bytes unless told otherwise.
    const KEY_ORDER: &'static str = "kind, job_key";
}
