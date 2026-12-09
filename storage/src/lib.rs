//! Persistence layer for Jaunder.

// `mockall`'s `#[automock]` generates matcher code taking `&Option<&T>` for the
// traits with `Option<&…Cursor>`/`Option<&str>` args (PostStorage/UserStorage/
// MediaStorage), tripping `clippy::ref_option_ref` under `-D warnings`. The generated
// `Mock*` structs are module-level siblings of the traits, so the allow is scoped at
// the crate root and gated to the same `any(test, feature = "test-utils")` as the mocks
// (`storage`'s own `cfg(test)` build now uses them too, #517). No production code uses
// `&Option<&T>`, so nothing genuine is masked (#245).
// lint-suppression:allow approved in #294; cfg-gated mockall-generated matcher signature suppression
#![cfg_attr(any(test, feature = "test-utils"), expect(clippy::ref_option_ref))]

pub mod account_mutations;
mod audiences;
mod backend;
mod backup;
mod code_migrations;
mod database_lock;
mod db;
mod email;
mod error;
mod feed_cache;
mod feed_events;
pub mod feed_jobs;
mod helpers;
mod instance_identity;
mod invites;
pub mod job_queue;
pub mod mail_jobs;
mod media;
mod media_content_locks;
mod media_manager;
mod media_ownership;
#[cfg(test)]
mod migrations;
mod passkeys;
mod password;
mod post_service;
mod postgres;
mod posts;
mod public_theme;
mod publisher;
mod role_instant;
mod sessions;
mod site_config;
mod smtp;
pub mod sql;
mod sqlite;
mod storage_factory;
mod subscriptions;
mod system_themes;
mod theme_asset_manager;
mod theme_manager;
mod themes;
mod user_config;
mod users;
mod write_scope;

#[cfg(any(test, feature = "seed-themes", feature = "test-support"))]
pub mod seed_theme_fixture;

// Both-backend test harness (ADR-0033): available to `storage`'s own tests via
// `cfg(test)` and to external test crates (`server`) via the `test-support`
// feature.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use account_mutations::*;
pub use audiences::*;
pub use backend::*;
pub use backup::{
    BackupError, BackupExportOptions, BackupManifest, BackupMode, BackupRestoreOptions,
    BackupRestoreOutcome, RestoreValidationIssue, RestoreValidationReport, export_backup,
    restore_backup,
};
#[cfg(any(test, feature = "test-support"))]
pub use backup::{export_backup_paused_before_archive_publish, restore_backup_paused_after_import};
pub use database_lock::DatabaseLockGuard;
pub use db::*;
pub use email::*;
pub use error::{MissingRow, RequireRow};
pub use feed_cache::*;
pub use feed_events::*;
pub use instance_identity::*;
pub use invites::*;
pub use media::*;
pub use media_content_locks::MediaContentLocks;
#[cfg(any(test, feature = "test-utils"))]
pub use media_manager::ReclaimUnlinkGate;
pub use media_manager::{
    ManagedUpload, MediaDeletionResult, MediaError, MediaManager, MediaTemporaryDirectoryError,
};
#[cfg(any(test, feature = "test-utils"))]
pub use media_ownership::PostWriteGate;
pub use media_ownership::{
    ForeignEvidenceSink, LocalMediaSink, MediaReferenceOwnershipResolver, PostMediaOwnership,
    ProvenLocalMediaRefs, resolve_local_media_references, resolve_media_reference_ownership,
};
pub use passkeys::*;
pub use password::*;
pub use post_service::*;
pub use postgres::{
    PgBootstrapError, PostgresAudienceStorage, PostgresEmailVerificationStorage,
    PostgresFeedCacheStorage, PostgresFeedEventStorage, PostgresInviteStorage,
    PostgresMediaStorage, PostgresPasskeyStorage, PostgresPasswordResetStorage,
    PostgresPostStorage, PostgresSessionStorage, PostgresSiteConfigStorage,
    PostgresSubscriptionStorage, PostgresUserConfigStorage, PostgresUserStorage,
    create_postgres_database_and_role, resolved_postgres_options,
};
pub use posts::*;
pub use public_theme::*;
pub use publisher::*;
pub use sessions::*;
pub use site_config::*;
pub use smtp::*;
pub use sqlite::{
    SqliteAudienceStorage, SqliteEmailVerificationStorage, SqliteFeedCacheStorage,
    SqliteFeedEventStorage, SqliteInviteStorage, SqliteMediaStorage, SqlitePasskeyStorage,
    SqlitePasswordResetStorage, SqlitePostStorage, SqliteSessionStorage, SqliteSiteConfigStorage,
    SqliteSubscriptionStorage, SqliteUserConfigStorage, SqliteUserStorage,
};
pub use storage_factory::*;
pub use subscriptions::*;
pub use system_themes::{SystemThemeAdmission, SystemThemeContentReference, SystemThemeRevision};
pub use theme_asset_manager::{
    THEME_CONTENT_RETENTION_SECONDS, ThemeAssetError, ThemeAssetManager, ThemeContentReconciliation,
};
pub use theme_manager::{
    ThemeEditorChange, ThemeEditorSaved, ThemeManager, ThemePoolInput, ThemeRoleInput,
};
pub use themes::*;
pub use user_config::*;
pub use users::*;
pub use write_scope::*;
