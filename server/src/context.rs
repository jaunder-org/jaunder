//! Helpers for placing server dependencies in Leptos request context.
//!
//! The server composition roots own storage construction. They provide only
//! the exact contexts their route setup requires.

use std::sync::Arc;

use axum::Router;

use common::mailer::MailAvailability;
use host::theme_operations::ThemeOperationCoordinator;
use leptos::prelude::provide_context;
use storage::{
    AudienceStorage, EmailVerificationStorage, InviteStorage, MediaContentLocks, MediaManager,
    MediaStorage, PasskeyStorage, PasswordResetStorage, PostMediaOwnership, PostStorage,
    SessionStorage, SiteConfigStorage, SubscriptionStorage, ThemeAssetManager, ThemeManager,
    ThemeStorage, UserConfigStorage, UserStorage, WriteScope,
    job_queue::{DeadLetterQueue, JobQueue},
};
use web::password_reset::PasswordResetAdmission;

/// Places the shared media filesystem coordinator in the current Leptos
/// request context.
pub fn provide_media_content_locks_context(content_locks: &Arc<MediaContentLocks>) {
    provide_context(Arc::clone(content_locks));
}

/// Places the shared media operation manager in the current Leptos request context.
pub fn provide_media_manager_context(manager: &Arc<MediaManager>) {
    provide_context(Arc::clone(manager));
}

/// Places immutable Theme content lifecycle operations in the request context.
pub fn provide_theme_asset_manager_context(manager: &Arc<ThemeAssetManager>) {
    provide_context(Arc::clone(manager));
}

/// Places theme binding/removal orchestration in the request context.
pub fn provide_theme_manager_context(manager: &Arc<ThemeManager>) {
    provide_context(Arc::clone(manager));
}

/// Places principal-scoped Theme Package admission in the request context.
pub fn provide_theme_operation_coordinator_context(coordinator: &Arc<ThemeOperationCoordinator>) {
    provide_context(Arc::clone(coordinator));
}

/// Places the process's password-reset admission limit in the request context.
pub fn provide_password_reset_admission_context(admission: &Arc<PasswordResetAdmission>) {
    provide_context(Arc::clone(admission));
}

/// Places in the request context whether mail can be sent, which a server function
/// whose mail is sent later checks first.
pub fn provide_mail_availability_context(availability: MailAvailability) {
    provide_context(availability);
}

/// Captures account-related storage handles, and the process's password-reset
/// admission limit, for one server-function request.
pub fn account_context_provider(
    users: Arc<dyn UserStorage>,
    sessions: Arc<dyn SessionStorage>,
    invites: Arc<dyn InviteStorage>,
    email_verifications: Arc<dyn EmailVerificationStorage>,
    password_resets: Arc<dyn PasswordResetStorage>,
    jobs: Arc<dyn JobQueue>,
    password_reset_admission: Arc<PasswordResetAdmission>,
) -> impl Fn() + Clone + Send + Sync + 'static {
    move || {
        provide_context::<Arc<dyn UserStorage>>(users.clone());
        provide_context::<Arc<dyn SessionStorage>>(sessions.clone());
        provide_context::<Arc<dyn InviteStorage>>(invites.clone());
        provide_context::<Arc<dyn EmailVerificationStorage>>(email_verifications.clone());
        provide_context::<Arc<dyn PasswordResetStorage>>(password_resets.clone());
        provide_context::<Arc<dyn JobQueue>>(jobs.clone());
        provide_password_reset_admission_context(&password_reset_admission);
    }
}

/// Captures post-publication storage handles, and the dead letters of the feed
/// jobs that publication starts, for one server-function request.
pub fn publication_context_provider(
    posts: Arc<dyn PostStorage>,
    write_scope: WriteScope,
    subscriptions: Arc<dyn SubscriptionStorage>,
    audiences: Arc<dyn AudienceStorage>,
    dead_letters: Arc<dyn DeadLetterQueue>,
) -> impl Fn() + Clone + Send + Sync + 'static {
    move || {
        provide_context::<Arc<dyn PostStorage>>(posts.clone());
        provide_context(write_scope.clone());
        provide_context::<Arc<dyn SubscriptionStorage>>(subscriptions.clone());
        provide_context::<Arc<dyn AudienceStorage>>(audiences.clone());
        provide_context::<Arc<dyn DeadLetterQueue>>(dead_letters.clone());
    }
}

/// Captures media settings storage handles for one server-function request.
pub fn media_configuration_context_provider(
    media: Arc<dyn MediaStorage>,
    user_config: Arc<dyn UserConfigStorage>,
    site_config: Arc<dyn SiteConfigStorage>,
    passkeys: Arc<dyn PasskeyStorage>,
) -> impl Fn() + Clone + Send + Sync + 'static {
    move || {
        provide_context::<Arc<dyn MediaStorage>>(media.clone());
        provide_context::<Arc<dyn UserConfigStorage>>(user_config.clone());
        provide_context::<Arc<dyn SiteConfigStorage>>(site_config.clone());
        provide_context::<Arc<dyn PasskeyStorage>>(passkeys.clone());
    }
}

/// Captures Theme storage for one server-function request.
pub fn theme_context_provider(
    themes: Arc<dyn ThemeStorage>,
    system_inventory: Arc<host::system_theme::SystemArtifactInventory>,
) -> impl Fn() + Clone + Send + Sync + 'static {
    move || {
        provide_context::<Arc<dyn ThemeStorage>>(themes.clone());
        provide_context(Arc::clone(&system_inventory));
    }
}

/// Captures server-owned operation services for one server-function request.
pub fn service_context_provider(
    mail_availability: MailAvailability,
    content_locks: Arc<MediaContentLocks>,
    media_manager: Arc<MediaManager>,
    theme_asset_manager: Arc<ThemeAssetManager>,
    theme_operation_coordinator: Arc<ThemeOperationCoordinator>,
    theme_manager: Arc<ThemeManager>,
    secure_cookies: bool,
) -> impl Fn() + Clone + Send + Sync + 'static {
    move || {
        provide_mail_availability_context(mail_availability);
        provide_media_content_locks_context(&content_locks);
        provide_media_manager_context(&media_manager);
        provide_theme_asset_manager_context(&theme_asset_manager);
        provide_theme_operation_coordinator_context(&theme_operation_coordinator);
        provide_theme_manager_context(&theme_manager);
        provide_context(web::auth::CookieSettings {
            secure: secure_cookies,
        });
    }
}

/// Extends `services` with the backup runner the manual **Back Up Now**
/// trigger reaches.
pub fn with_backup_context(
    services: impl Fn() + Clone + Send + Sync + 'static,
    backup: Arc<dyn web::backup::ManualBackupRunner>,
) -> impl Fn() + Clone + Send + Sync + 'static {
    move || {
        services();
        provide_context(Arc::clone(&backup));
    }
}

/// Captures the publisher's concrete service and web-facing capability.
pub fn publisher_context_provider(
    publisher: Arc<crate::publisher::PublisherService>,
    site_config: Arc<dyn SiteConfigStorage>,
    passkeys: Arc<dyn PasskeyStorage>,
) -> impl Fn() + Clone + Send + Sync + 'static {
    let identity_publisher = Arc::new(crate::publisher::SiteIdentityPublisherOperation::new(
        Arc::clone(&publisher),
        site_config,
        passkeys,
    ));
    move || {
        provide_context(Arc::clone(&publisher));
        provide_context::<Arc<dyn web::websub::WebsubPublisher>>(publisher.clone());
        provide_context::<Arc<dyn web::site::SiteIdentityPublisher>>(identity_publisher.clone());
    }
}

/// Captures media-reference ownership resolution for one server-function request.
pub fn post_media_ownership_context_provider(
    ownership: PostMediaOwnership,
) -> impl Fn() + Clone + Send + Sync + 'static {
    move || provide_context(ownership.clone())
}

/// Adds filesystem and ownership extensions used by media handlers.
pub fn with_media_extensions(
    app: Router,
    ownership: PostMediaOwnership,
    manager: Arc<MediaManager>,
    content_locks: Arc<MediaContentLocks>,
    storage_path: Arc<std::path::PathBuf>,
) -> Router {
    app.layer(axum::Extension(ownership))
        .layer(axum::Extension(manager))
        .layer(axum::Extension(content_locks))
        .layer(axum::Extension(storage_path))
}

/// Adds post and account storage extensions used by request handlers.
pub fn with_post_account_extensions(
    app: Router,
    posts: Arc<dyn PostStorage>,
    audiences: Arc<dyn AudienceStorage>,
    users: Arc<dyn UserStorage>,
    user_config: Arc<dyn UserConfigStorage>,
) -> Router {
    app.layer(axum::Extension(posts))
        .layer(axum::Extension(audiences))
        .layer(axum::Extension(users))
        .layer(axum::Extension(user_config))
}

/// Adds Theme and media configuration extensions used by request handlers.
pub fn with_theme_media_extensions(
    app: Router,
    themes: Arc<dyn ThemeStorage>,
    site_config: Arc<dyn SiteConfigStorage>,
    media: Arc<dyn MediaStorage>,
    feed_cache: Arc<dyn storage::FeedCacheStorage>,
) -> Router {
    app.layer(axum::Extension(themes))
        .layer(axum::Extension(site_config))
        .layer(axum::Extension(media))
        .layer(axum::Extension(feed_cache))
}

/// Adds publisher and request-scoped storage extensions used by request handlers.
pub fn with_publisher_extensions(
    app: Router,
    publisher: Arc<crate::publisher::PublisherService>,
    jobs: Arc<dyn JobQueue>,
    sessions: Arc<dyn SessionStorage>,
    write_scope: WriteScope,
) -> Router {
    app.layer(axum::Extension(publisher))
        .layer(axum::Extension(jobs))
        .layer(axum::Extension(sessions))
        .layer(axum::Extension(write_scope))
}

#[cfg(test)]
mod tests {
    use super::*;
    use leptos::prelude::{Owner, expect_context};
    use storage::test_support::Backend;

    #[tokio::test]
    async fn storage_context_providers_publish_every_exact_handle() {
        let env = Backend::Sqlite.setup().await;
        let password_reset_admission = Arc::new(PasswordResetAdmission::default());
        let accounts = account_context_provider(
            env.users(),
            env.sessions(),
            env.invites(),
            env.email_verifications(),
            env.password_resets(),
            env.job_queue(),
            Arc::clone(&password_reset_admission),
        );
        let publication = publication_context_provider(
            env.posts(),
            env.write_scope(),
            env.subscriptions(),
            env.audiences(),
            env.job_queue_parts().2,
        );
        let media_configuration = media_configuration_context_provider(
            env.media(),
            env.user_config(),
            env.site_config(),
            env.passkeys(),
        );
        let themes = theme_context_provider(
            env.themes(),
            Arc::new(host::system_theme::compile_system_artifact_inventory().unwrap()),
        );
        let owner = Owner::new();

        owner.with(|| {
            accounts();
            publication();
            media_configuration();
            themes();

            expect_context::<Arc<dyn UserStorage>>();
            expect_context::<Arc<dyn SessionStorage>>();
            expect_context::<Arc<dyn InviteStorage>>();
            expect_context::<Arc<dyn EmailVerificationStorage>>();
            expect_context::<Arc<dyn PasswordResetStorage>>();
            expect_context::<Arc<dyn JobQueue>>();
            assert!(Arc::ptr_eq(
                &expect_context::<Arc<PasswordResetAdmission>>(),
                &password_reset_admission,
            ));
            expect_context::<Arc<dyn PostStorage>>();
            expect_context::<WriteScope>();
            expect_context::<Arc<dyn SubscriptionStorage>>();
            expect_context::<Arc<dyn AudienceStorage>>();
            expect_context::<Arc<dyn DeadLetterQueue>>();
            expect_context::<Arc<dyn MediaStorage>>();
            expect_context::<Arc<dyn PasskeyStorage>>();
            expect_context::<Arc<dyn UserConfigStorage>>();
            expect_context::<Arc<dyn SiteConfigStorage>>();
            expect_context::<Arc<dyn ThemeStorage>>();
        });
    }

    #[tokio::test]
    async fn service_context_providers_publish_every_exact_service() {
        let env = Backend::Sqlite.setup().await;
        let storage_path = Arc::new(env.base.path().to_path_buf());
        let content_locks = Arc::new(MediaContentLocks::new(Arc::clone(&storage_path)));
        let resolver: Arc<dyn storage::MediaReferenceOwnershipResolver> =
            Arc::new(crate::media_ownership::LiveMediaReferenceOwnershipResolver::new());
        let ownership = PostMediaOwnership::new(
            resolver.clone(),
            env.base.instance_id().clone(),
            env.site_config(),
        );
        let media_manager = Arc::new(
            env.media_manager(
                Arc::clone(&content_locks),
                env.base.instance_id().clone(),
                resolver,
                host::image_privacy::UploadPreparer::new(
                    std::env::var_os("JAUNDER_TEST_EXECUTABLE")
                        .expect("test launcher supplies Jaunder executable")
                        .into(),
                ),
            ),
        );
        let theme_asset_manager = Arc::new(ThemeAssetManager::new(
            env.themes(),
            env.write_scope(),
            storage_path,
        ));
        let theme_manager = Arc::new(ThemeManager::new(
            env.themes(),
            env.media(),
            env.write_scope(),
            Arc::clone(&content_locks),
        ));
        let theme_operation_coordinator = Arc::new(ThemeOperationCoordinator::new());
        let publisher = Arc::new(crate::publisher::PublisherService::new(
            env.base.path().to_path_buf(),
            env.publisher(),
            env.write_scope(),
        ));
        let services = service_context_provider(
            MailAvailability::Available,
            Arc::clone(&content_locks),
            Arc::clone(&media_manager),
            Arc::clone(&theme_asset_manager),
            Arc::clone(&theme_operation_coordinator),
            Arc::clone(&theme_manager),
            true,
        );
        let publisher_context =
            publisher_context_provider(Arc::clone(&publisher), env.site_config(), env.passkeys());
        let ownership_context = post_media_ownership_context_provider(ownership);
        let owner = Owner::new();

        owner.with(|| {
            services();
            publisher_context();
            ownership_context();

            assert_eq!(
                expect_context::<MailAvailability>(),
                MailAvailability::Available
            );
            assert!(Arc::ptr_eq(
                &expect_context::<Arc<MediaContentLocks>>(),
                &content_locks,
            ));
            assert!(Arc::ptr_eq(
                &expect_context::<Arc<MediaManager>>(),
                &media_manager,
            ));
            assert!(Arc::ptr_eq(
                &expect_context::<Arc<ThemeAssetManager>>(),
                &theme_asset_manager,
            ));
            assert!(Arc::ptr_eq(
                &expect_context::<Arc<ThemeOperationCoordinator>>(),
                &theme_operation_coordinator,
            ));
            assert!(Arc::ptr_eq(
                &expect_context::<Arc<ThemeManager>>(),
                &theme_manager,
            ));
            assert!(expect_context::<web::auth::CookieSettings>().secure);
            assert!(Arc::ptr_eq(
                &expect_context::<Arc<crate::publisher::PublisherService>>(),
                &publisher,
            ));
            expect_context::<Arc<dyn web::websub::WebsubPublisher>>();
            expect_context::<PostMediaOwnership>();
        });
    }

    #[tokio::test]
    async fn backup_context_extends_services_with_the_runner() {
        let env = Backend::Sqlite.setup().await;
        let backup: Arc<dyn web::backup::ManualBackupRunner> =
            Arc::new(crate::backup::BackupRunner::new(
                env.site_config(),
                storage::test_support::sqlite_url(&env.base),
                storage::StorageRuntimeConfig::default(),
                env.base.path(),
            ));
        let services_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let services = {
            let services_ran = Arc::clone(&services_ran);
            move || services_ran.store(true, std::sync::atomic::Ordering::SeqCst)
        };
        let provide = with_backup_context(services, Arc::clone(&backup));

        Owner::new().with(|| {
            provide();
            assert!(services_ran.load(std::sync::atomic::Ordering::SeqCst));
            assert!(Arc::ptr_eq(
                &expect_context::<Arc<dyn web::backup::ManualBackupRunner>>(),
                &backup,
            ));
        });
    }
}
