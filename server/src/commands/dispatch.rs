use std::path::PathBuf;

use anyhow::Context;
use common::{
    display_name::DisplayName, email::Email, invite::InviteTtlHours, session_label::SessionLabel,
    tagged_url::HubUrl, username::Username,
};
use host::{config_key::SiteConfigKey, password::Password};
use storage::{BackupRestoreOutcome, DatabaseLockGuard, FeedWindowMutation, StorageFactory};

use crate::{
    cli::{
        Commands, DeadLetterAction, JobDeadLetterAction, JobQueueAction, SiteConfigAction,
        StorageArgs, ThemeAction, TrustedProxyEntry, WebsubAction,
    },
    publisher::SiteIdentityMutation,
};

use super::{
    account, backup, job_queue,
    lifecycle::{self, ServeCapturePaths},
    shut_down, site_config, storage_bootstrap, support, websub,
};

pub enum CommandOutput {
    None,
    Backup(PathBuf),
    Restore(BackupRestoreOutcome),
}

pub(crate) fn resolve_trusted_proxies(
    entries: Vec<TrustedProxyEntry>,
) -> anyhow::Result<crate::trusted_proxy::TrustedProxyConfig> {
    let empty = entries
        .iter()
        .any(|entry| matches!(entry, TrustedProxyEntry::Empty));
    if empty && entries.len() != 1 {
        anyhow::bail!("trusted proxy addresses and CIDRs must not contain empty members");
    }
    let proxies = entries.into_iter().filter_map(|entry| match entry {
        TrustedProxyEntry::Empty => None,
        TrustedProxyEntry::Proxy(proxy) => Some(proxy),
    });
    crate::trusted_proxy::TrustedProxyConfig::new(proxies).map_err(Into::into)
}

async fn open_existing_storage(storage: &StorageArgs) -> anyhow::Result<StorageFactory> {
    let runtime = support::storage_runtime_config(&storage.db)?;
    let _database_lock = DatabaseLockGuard::acquire(&storage.storage_path).await?;
    Ok(
        storage::open_existing_database_authorizing_drain(&storage.db, &runtime, &|| {
            support::authorize_cli_code_migration(&storage.storage_path)
        })
        .await?,
    )
}

async fn open_account_storage(storage: &StorageArgs) -> anyhow::Result<StorageFactory> {
    let runtime = support::storage_runtime_config(&storage.db)?;
    let _database_lock = DatabaseLockGuard::acquire(&storage.storage_path).await?;
    storage::open_existing_database_authorizing_drain(&storage.db, &runtime, &|| {
        support::authorize_cli_code_migration(&storage.storage_path)
    })
    .await
    .context(support::INIT_FIRST_CONTEXT)
}

async fn execute_user_create(
    storage: StorageArgs,
    username: Username,
    password: Option<Password>,
    display_name: Option<DisplayName>,
    operator: bool,
) -> anyhow::Result<()> {
    let factory = open_account_storage(&storage).await?;
    account::cmd_user_create(
        factory.users(),
        &factory.write_scope(),
        &username,
        password,
        display_name.as_ref(),
        operator,
    )
    .await
}

async fn execute_app_password_create(
    storage: StorageArgs,
    username: Username,
    label: SessionLabel,
) -> anyhow::Result<()> {
    let factory = open_account_storage(&storage).await?;
    account::cmd_app_password_create(
        factory.users(),
        factory.sessions(),
        &factory.write_scope(),
        &username,
        &label,
    )
    .await
}

async fn execute_user_invite(
    storage: StorageArgs,
    expires_in: Option<InviteTtlHours>,
) -> anyhow::Result<()> {
    let factory = open_account_storage(&storage).await?;
    account::cmd_user_invite(
        factory.site_config().as_ref(),
        factory.invites(),
        &factory.write_scope(),
        expires_in,
    )
    .await
}

async fn execute_smtp_test(storage: StorageArgs, to: Email) -> anyhow::Result<()> {
    let factory = open_account_storage(&storage).await?;
    account::cmd_smtp_test(factory.site_config().as_ref(), &to).await
}

async fn execute_site_config_set(
    storage: StorageArgs,
    key: SiteConfigKey,
    value: String,
) -> anyhow::Result<()> {
    key.validate(&value)?;
    let identity_mutation = SiteIdentityMutation::set(key, &value)?;
    let factory = open_existing_storage(&storage).await?;
    if let Some(mutation) = identity_mutation {
        site_config::cmd_site_identity_set(
            storage.storage_path,
            factory.publisher(),
            factory.write_scope(),
            factory.site_config(),
            factory.passkeys(),
            mutation,
        )
        .await?;
        eprintln!("set site_config {key} = {value}");
        return Ok(());
    }
    match key {
        SiteConfigKey::FeedsMinItems => {
            site_config::cmd_feed_window_set(
                storage.storage_path,
                factory.publisher(),
                factory.write_scope(),
                FeedWindowMutation::SetMinItems(value.parse()?),
                key,
                &value,
            )
            .await
        }
        SiteConfigKey::FeedsMinDays => {
            site_config::cmd_feed_window_set(
                storage.storage_path,
                factory.publisher(),
                factory.write_scope(),
                FeedWindowMutation::SetMinDays(value.parse()?),
                key,
                &value,
            )
            .await
        }
        SiteConfigKey::FeedsWebsubHubUrl => {
            let hub = if value.is_empty() {
                None
            } else {
                Some(value.parse::<HubUrl>()?)
            };
            site_config::cmd_websub_hub_set(
                storage.storage_path,
                factory.publisher(),
                factory.write_scope(),
                hub.as_ref(),
                &value,
            )
            .await
        }
        _ => {
            site_config::cmd_site_config_set(
                factory.site_config(),
                &factory.write_scope(),
                key,
                &value,
            )
            .await
        }
    }
}

async fn execute_site_config_unset(storage: StorageArgs, key: SiteConfigKey) -> anyhow::Result<()> {
    let identity_mutation = SiteIdentityMutation::unset(key);
    let factory = open_existing_storage(&storage).await?;
    if let Some(mutation) = identity_mutation {
        return site_config::cmd_site_identity_unset(
            storage.storage_path,
            factory.publisher(),
            factory.write_scope(),
            factory.site_config(),
            factory.passkeys(),
            mutation,
            key,
        )
        .await;
    }
    match key {
        SiteConfigKey::FeedsMinItems => {
            site_config::cmd_feed_window_unset(
                storage.storage_path,
                factory.publisher(),
                factory.write_scope(),
                FeedWindowMutation::UnsetMinItems,
                key,
            )
            .await
        }
        SiteConfigKey::FeedsMinDays => {
            site_config::cmd_feed_window_unset(
                storage.storage_path,
                factory.publisher(),
                factory.write_scope(),
                FeedWindowMutation::UnsetMinDays,
                key,
            )
            .await
        }
        SiteConfigKey::FeedsWebsubHubUrl => {
            site_config::cmd_websub_hub_unset(
                storage.storage_path,
                factory.publisher(),
                factory.write_scope(),
            )
            .await
        }
        _ => {
            site_config::cmd_site_config_unset(factory.site_config(), &factory.write_scope(), key)
                .await
        }
    }
}

impl Commands {
    /// Dispatch this parsed subcommand to its handler. Each non-serve storage
    /// arm is a CLI composition root: it opens the factory, mints only the
    /// selected command's dependencies, and injects them into the handler.
    ///
    /// # Errors
    ///
    /// Propagates the selected command's failure.
    pub async fn execute(
        self,
        telemetry: &host::telemetry::TelemetryConfig,
        otel_tracing_enabled: bool,
        capture: Option<ServeCapturePaths>,
    ) -> anyhow::Result<CommandOutput> {
        match self {
            Commands::Init {
                storage,
                skip_if_exists,
            } => storage_bootstrap::cmd_init(&storage, skip_if_exists)
                .await
                .map(|()| CommandOutput::None),
            Commands::CreatePgDb { pg } => storage_bootstrap::cmd_create_pg_db(&pg)
                .await
                .map(|()| CommandOutput::None),
            Commands::Serve {
                storage,
                bind,
                environment,
                trusted_proxies,
            } => lifecycle::cmd_serve_with_trusted_proxies(
                &storage,
                bind,
                environment.is_prod(),
                telemetry,
                otel_tracing_enabled,
                capture.as_ref(),
                resolve_trusted_proxies(trusted_proxies)?,
            )
            .await
            .map(|()| CommandOutput::None),
            Commands::ShutDown { storage, timeout } => {
                shut_down::cmd_shut_down(&storage, std::time::Duration::from_secs(timeout.get()))
                    .map(|()| CommandOutput::None)
            }
            Commands::UserCreate {
                storage,
                username,
                password,
                display_name,
                operator,
            } => execute_user_create(storage, username, password, display_name, operator)
                .await
                .map(|()| CommandOutput::None),
            Commands::AppPasswordCreate {
                storage,
                username,
                label,
            } => execute_app_password_create(storage, username, label)
                .await
                .map(|()| CommandOutput::None),
            Commands::UserInvite {
                storage,
                expires_in,
            } => execute_user_invite(storage, expires_in)
                .await
                .map(|()| CommandOutput::None),
            Commands::SmtpTest { storage, to } => execute_smtp_test(storage, to)
                .await
                .map(|()| CommandOutput::None),
            Commands::Backup {
                storage,
                mode,
                path,
            } => backup::cmd_backup(&storage, mode.into(), path)
                .await
                .map(CommandOutput::Backup),
            Commands::Restore { storage, path } => backup::cmd_restore(&storage, &path)
                .await
                .map(CommandOutput::Restore),
            // Nested groups delegate to their sibling leaf dispatchers, preserving the
            // low-CRAP one-arm-per-command dispatch shape.
            Commands::SiteConfig { action } => action.execute().await.map(|()| CommandOutput::None),
            Commands::Theme { action } => action.execute().await.map(|()| CommandOutput::None),
            Commands::Websub { action } => action.execute().await.map(|()| CommandOutput::None),
            Commands::JobQueue { action } => action.execute().await.map(|()| CommandOutput::None),
        }
    }
}

impl SiteConfigAction {
    /// Dispatch a `site-config` leaf to its handler (mirrors [`Commands::execute`]).
    ///
    /// # Errors
    ///
    /// Propagates the selected leaf's failure.
    pub async fn execute(self) -> anyhow::Result<()> {
        match self {
            SiteConfigAction::Set {
                storage,
                key,
                value,
            } => execute_site_config_set(storage, key, value).await,
            SiteConfigAction::Get { storage, key } => {
                let factory = open_existing_storage(&storage).await?;
                site_config::cmd_site_config_get(factory.site_config().as_ref(), key).await
            }
            SiteConfigAction::List { storage } => {
                let factory = open_existing_storage(&storage).await?;
                site_config::cmd_site_config_list(factory.site_config().as_ref()).await
            }
            SiteConfigAction::Unset { storage, key } => {
                execute_site_config_unset(storage, key).await
            }
        }
    }
}

impl ThemeAction {
    /// Dispatch a storage-independent repository Theme Package action.
    ///
    /// # Errors
    ///
    /// Propagates the selected filesystem or package failure.
    pub async fn execute(self) -> anyhow::Result<()> {
        match self {
            ThemeAction::Check { repository } => super::cmd_theme_check(&repository),
            ThemeAction::Package { repository, output } => {
                super::cmd_theme_package(&repository, &output)
            }
            ThemeAction::Thumbnail {
                repository,
                browser,
                output,
            } => super::cmd_theme_thumbnail(&repository, &browser, &output).await,
        }
    }
}

impl WebsubAction {
    /// Dispatch a `websub` leaf group.
    ///
    /// # Errors
    ///
    /// Propagates the selected leaf's failure.
    pub async fn execute(self) -> anyhow::Result<()> {
        match self {
            WebsubAction::DeadLetters { action } => action.execute().await,
        }
    }
}

impl DeadLetterAction {
    /// Dispatch a `websub dead-letters` leaf.
    ///
    /// # Errors
    ///
    /// Propagates the selected leaf's failure.
    pub async fn execute(self) -> anyhow::Result<()> {
        match self {
            DeadLetterAction::List {
                storage,
                phase,
                cursor,
                page_size,
            } => {
                let factory = open_existing_storage(&storage).await?;
                websub::cmd_dead_letters_list(
                    factory.feed_events().as_ref(),
                    phase,
                    cursor.map(Into::into),
                    page_size,
                )
                .await
            }
            DeadLetterAction::Redrive { storage, ids } => {
                let factory = open_existing_storage(&storage).await?;
                websub::cmd_dead_letters_redrive(
                    factory.feed_events(),
                    &factory.write_scope(),
                    &ids,
                )
                .await
            }
        }
    }
}

impl JobQueueAction {
    /// Dispatch a `job-queue` leaf group.
    ///
    /// # Errors
    ///
    /// Propagates the selected leaf's failure.
    pub async fn execute(self) -> anyhow::Result<()> {
        match self {
            JobQueueAction::DeadLetters { action } => action.execute().await,
        }
    }
}

impl JobDeadLetterAction {
    /// Dispatch a `job-queue dead-letters` leaf.
    ///
    /// # Errors
    ///
    /// Propagates the selected leaf's failure.
    pub async fn execute(self) -> anyhow::Result<()> {
        match self {
            JobDeadLetterAction::List {
                storage,
                kind,
                cursor,
                page_size,
            } => {
                let factory = open_existing_storage(&storage).await?;
                let queue = factory.dead_letter_queue();
                let page =
                    job_queue::dead_letter_page(queue.as_ref(), kind, cursor, page_size).await?;
                println!("{page}");
                Ok(())
            }
            JobDeadLetterAction::Redrive { storage, ids } => {
                let factory = open_existing_storage(&storage).await?;
                job_queue::cmd_dead_letters_redrive(
                    factory.dead_letter_queue(),
                    &factory.write_scope(),
                    &ids,
                )
                .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cli_drain_refuses_live_server_but_allows_ordinary_reads() {
        let directory = tempfile::tempdir().expect("storage directory");
        let db: storage::DbConnectOptions =
            format!("sqlite:{}", directory.path().join("jaunder.db").display())
                .parse()
                .expect("SQLite URL");
        let storage = StorageArgs {
            storage_path: directory.path().to_owned(),
            db: db.clone(),
        };
        storage::open_database(&db, &storage::StorageRuntimeConfig::default())
            .await
            .expect("initialize and drain migration queue");
        let storage::DbConnectOptions::Sqlite(options) = &db else {
            unreachable!("fixture uses SQLite")
        };
        let pool = sqlx::SqlitePool::connect_with(options.clone())
            .await
            .unwrap();
        let server = crate::runtime_file::StartupLockGuard::acquire(directory.path())
            .expect("represent live server");
        open_existing_storage(&storage)
            .await
            .expect("a live server does not block ordinary CLI reads");
        sqlx::query("INSERT INTO pending_code_migrations (operation) VALUES ('backfill_post_media_references')")
            .execute(&pool)
            .await
            .unwrap();
        let error = open_existing_storage(&storage)
            .await
            .err()
            .expect("pending offline work must refuse a live server");
        assert!(format!("{error:#}").contains("stopping the live server"));
        let account_error = open_account_storage(&storage)
            .await
            .err()
            .expect("pending account command must refuse a live server");
        assert!(format!("{account_error:#}").contains("stopping the live server"));
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_code_migrations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 1, "refusal leaves the pending row untouched");
        drop(server);
        open_existing_storage(&storage)
            .await
            .expect("retry after the server stops drains offline work");
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_code_migrations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
    }

    fn test_telemetry() -> host::telemetry::TelemetryConfig {
        host::telemetry::TelemetryConfig::from_raw(
            false,
            host::telemetry::TelemetryRawConfig {
                log_filter: Ok(None),
                rust_log: Ok(None),
                log_format: Ok(None),
                jaunder_otlp_endpoint: Ok(None),
                otlp_endpoint: Ok(None),
                slow_op_ms: Ok(None),
                e2e_seed_process: Ok(None),
            },
        )
    }

    #[tokio::test]
    async fn theme_action_rejects_an_invalid_repository() {
        let repository = tempfile::tempdir().expect("repository");

        let error = ThemeAction::Check {
            repository: repository.path().to_owned(),
        }
        .execute()
        .await
        .expect_err("repository lacks theme package files");

        assert!(format!("{error:#}").contains("theme repository validation failed"));

        let package_error = ThemeAction::Package {
            repository: repository.path().to_owned(),
            output: repository.path().join("theme.zip"),
        }
        .execute()
        .await
        .expect_err("package rejects the invalid repository");
        assert!(format!("{package_error:#}").contains("theme repository validation failed"));

        let thumbnail_error = ThemeAction::Thumbnail {
            repository: repository.path().to_owned(),
            browser: repository.path().join("missing-browser"),
            output: repository.path().join("preview.png"),
        }
        .execute()
        .await
        .expect_err("thumbnail rejects the invalid repository before browser startup");
        assert!(format!("{thumbnail_error:#}").contains("theme repository validation failed"));
    }

    #[tokio::test]
    async fn top_level_theme_dispatch_rejects_an_invalid_repository() {
        let repository = tempfile::tempdir().expect("repository");

        let Err(error) = (Commands::Theme {
            action: ThemeAction::Check {
                repository: repository.path().to_owned(),
            },
        })
        .execute(&test_telemetry(), false, None)
        .await
        else {
            unreachable!("a repository without required package files cannot pass theme check");
        };

        assert!(format!("{error:#}").contains("theme repository validation failed"));
    }
}
