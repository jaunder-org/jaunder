use axum::http::StatusCode;
use common::backup::{BackupConfig, BackupMode};
use host::config_key::SiteConfigKey;
use server_fn::ServerFn;

use rstest::*;
use rstest_reuse::*;

use crate::helpers::{create_operator_and_session, create_user_and_session, make_app, post_form};
use storage::test_support::{Backend, backends, backends_matrix};

#[apply(backends)]
#[tokio::test]
async fn operator_gets_default_backup_settings(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::GetSettings as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    let settings: BackupConfig = serde_json::from_str(&body).unwrap();
    assert_eq!(settings.destination_path, None);
    assert_eq!(settings.schedule, "0 0 0 * * *");
    assert_eq!(settings.retention_count.value(), 7);
    assert_eq!(settings.mode, BackupMode::Directory);
}

#[apply(backends)]
#[tokio::test]
async fn operator_gets_configured_backup_settings(#[case] backend: Backend) {
    let backup = BackupConfig {
        destination_path: Some("/srv/backups".parse().unwrap()),
        schedule: "0 30 2 * * *".parse().unwrap(),
        retention_count: "4".parse().unwrap(),
        mode: BackupMode::Archive,
    };
    let env = backend.setup().backup(backup).await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::GetSettings as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    let settings: BackupConfig = serde_json::from_str(&body).unwrap();
    assert_eq!(settings.destination_path.as_deref(), Some("/srv/backups"));
    assert_eq!(settings.schedule, "0 30 2 * * *");
    assert_eq!(settings.retention_count.value(), 4);
    assert_eq!(settings.mode, BackupMode::Archive);
}

#[apply(backends)]
#[tokio::test]
async fn operator_gets_defaults_for_invalid_backup_settings(#[case] backend: Backend) {
    let backup = BackupConfig {
        destination_path: Some("/srv/backups".parse().unwrap()),
        ..BackupConfig::default()
    };
    let env = backend.setup().backup(backup).await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    env.inject_invalid_site_config(SiteConfigKey::BackupSchedule, "not-a-schedule")
        .await
        .unwrap();
    env.inject_invalid_site_config(SiteConfigKey::BackupRetentionCount, "daily")
        .await
        .unwrap();
    env.inject_invalid_site_config(SiteConfigKey::BackupMode, "surprise")
        .await
        .unwrap();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::GetSettings as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    let settings: BackupConfig = serde_json::from_str(&body).unwrap();
    assert_eq!(settings.destination_path.as_deref(), Some("/srv/backups"));
    assert_eq!(settings.schedule, "0 0 0 * * *");
    assert_eq!(settings.retention_count.value(), 7);
    assert_eq!(settings.mode, BackupMode::Directory);
}

#[apply(backends)]
#[tokio::test]
async fn operator_can_update_backup_settings(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::UpdateSettings as ServerFn>::PATH,
        "destination_path=%2Fsrv%2Fbackups&schedule=0+0+0+*+*+*&retention_count=5&mode=directory",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        env.site_config()
            .get_raw(SiteConfigKey::BackupDestinationPath)
            .await
            .unwrap()
            .as_deref(),
        Some("/srv/backups")
    );
    assert_eq!(
        env.site_config()
            .get_raw(SiteConfigKey::BackupSchedule)
            .await
            .unwrap()
            .as_deref(),
        Some("0 0 0 * * *")
    );
    assert_eq!(
        env.site_config()
            .get_raw(SiteConfigKey::BackupRetentionCount)
            .await
            .unwrap()
            .as_deref(),
        Some("5")
    );
    assert_eq!(
        env.site_config()
            .get_raw(SiteConfigKey::BackupMode)
            .await
            .unwrap()
            .as_deref(),
        Some("directory")
    );
}

#[apply(backends)]
#[tokio::test]
async fn operator_can_update_backup_settings_to_archive_mode(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::UpdateSettings as ServerFn>::PATH,
        "destination_path=%2Fsrv%2Fbackups&schedule=0+0+0+*+*+*&retention_count=5&mode=archive",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        env.site_config()
            .get_raw(SiteConfigKey::BackupMode)
            .await
            .unwrap()
            .as_deref(),
        Some("archive")
    );
}

// `schedule` (`BackupSchedule`, #453), `mode` (`BackupMode`, #454), and `retention_count`
// (`RetentionCount`, #455) are all typed wire args (ADR-0065): an invalid value is rejected when
// the request struct deserializes — before the fn body — so the guard is the type, not an
// in-body validation string. Assert the request is refused (non-OK), not a specific message,
// since the message is now the framework's, not ours. `retention_count=0` is rejected because
// `RetentionCount`'s min-1 invariant makes the prune-everything footgun unrepresentable.
// (`destination_path` is *not* here: it is optional, and an empty value decodes to `None` — a
// clear, not a rejection — covered by the two clear tests below.)
#[apply(backends_matrix)]
#[case::empty_schedule(
    "destination_path=%2Fsrv%2Fbackups&schedule=+++&retention_count=5&mode=directory"
)]
#[case::invalid_schedule(
    "destination_path=%2Fsrv%2Fbackups&schedule=not-a-schedule&retention_count=5&mode=directory"
)]
#[case::invalid_mode(
    "destination_path=%2Fsrv%2Fbackups&schedule=0+0+0+*+*+*&retention_count=5&mode=surprise"
)]
#[case::invalid_retention_count(
    "destination_path=%2Fsrv%2Fbackups&schedule=0+0+0+*+*+*&retention_count=bogus&mode=directory"
)]
#[case::zero_retention_count(
    "destination_path=%2Fsrv%2Fbackups&schedule=0+0+0+*+*+*&retention_count=0&mode=directory"
)]
#[tokio::test]
async fn operator_update_backup_settings_rejects_invalid_typed_arg(
    backend: Backend,
    #[case] form: &str,
) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::UpdateSettings as ServerFn>::PATH,
        form,
        Some(&cookie),
    )
    .await;

    assert_ne!(status, StatusCode::OK, "body: {body}");
}

#[apply(backends)]
#[tokio::test]
async fn non_operator_cannot_update_backup_settings(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::UpdateSettings as ServerFn>::PATH,
        "destination_path=%2Fsrv%2Fbackups&schedule=0+0+0+*+*+*&retention_count=5&mode=directory",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert!(body.contains("operator access required"));
}

#[apply(backends)]
#[tokio::test]
async fn backup_warning_visible_for_operator_without_destination(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::IsWarningVisible as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body, "true");
}

#[apply(backends)]
#[tokio::test]
async fn backup_warning_hidden_when_destination_configured(#[case] backend: Backend) {
    let backup = BackupConfig {
        destination_path: Some("/srv/backups".parse().unwrap()),
        ..BackupConfig::default()
    };
    let env = backend.setup().backup(backup).await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::IsWarningVisible as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body, "false");
}

#[apply(backends)]
#[tokio::test]
async fn backup_warning_visible_when_configured_schedule_is_invalid(#[case] backend: Backend) {
    let backup = BackupConfig {
        destination_path: Some("/srv/backups".parse().unwrap()),
        ..BackupConfig::default()
    };
    let env = backend.setup().backup(backup).await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();
    env.inject_invalid_site_config(SiteConfigKey::BackupSchedule, "not-a-schedule")
        .await
        .unwrap();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::IsWarningVisible as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    // When the schedule is invalid, get_backup_config() returns defaults (no destination)
    assert_eq!(body, "false");
}

#[apply(backends)]
#[tokio::test]
async fn backup_warning_hidden_for_non_operator(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::IsWarningVisible as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body, "false");
}

#[apply(backends)]
#[tokio::test]
async fn backup_warning_hidden_without_authentication(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);

    let (status, body) = post_form(
        app.clone(),
        <web::backup::IsWarningVisible as ServerFn>::PATH,
        "",
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body, "false");
}

// Clearing the destination has two equivalent wire forms, both decoding the optional
// `Option<DestinationPath>` arg to `None`: *omitting* `destination_path` (the dispatch-`None`
// path the browser client sends — this test) and an empty `destination_path=` value (the
// `clears_via_empty_destination` test below). Neither reaches a parse error. Mirrors
// `web_site.rs::update_site_identity_omits_base_url_as_none`.
#[apply(backends)]
#[tokio::test]
async fn operator_can_update_backup_settings_omits_destination_as_none(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::UpdateSettings as ServerFn>::PATH,
        "schedule=0+0+0+*+*+*&retention_count=5&mode=directory",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    let settings = post_form(
        app.clone(),
        <web::backup::GetSettings as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;
    assert_eq!(settings.0, StatusCode::OK);
    let config: BackupConfig = serde_json::from_str(&settings.1).unwrap();
    assert_eq!(config.destination_path, None);
}

// The other clear form: an empty `destination_path=` value (present, not omitted) also decodes
// the optional arg to `None` — so submitting the form with a blanked-out destination clears it
// rather than erroring.
#[apply(backends)]
#[tokio::test]
async fn operator_can_update_backup_settings_clears_via_empty_destination(
    #[case] backend: Backend,
) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::backup::UpdateSettings as ServerFn>::PATH,
        "destination_path=&schedule=0+0+0+*+*+*&retention_count=5&mode=directory",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    let (get_status, get_body) = post_form(
        app.clone(),
        <web::backup::GetSettings as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;
    assert_eq!(get_status, StatusCode::OK);
    let config: BackupConfig = serde_json::from_str(&get_body).unwrap();
    assert_eq!(config.destination_path, None);
}

#[apply(backends)]
#[tokio::test]
async fn backup_warning_visible_propagates_storage_error_during_auth(#[case] backend: Backend) {
    // Covers the Err(non-Unauthorized) branch: close the pool after session
    // creation so authenticate() returns Internal (not Unauthorized) → 500.
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    env.base.close_pool().await;

    let (status, _body) = post_form(
        app.clone(),
        <web::backup::IsWarningVisible as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
}

// #591: `session()` is the single reconcile fetch behind the shared session context
// — it reports the viewer's username + operator flag, or `null` when anonymous.
#[apply(backends)]
#[tokio::test]
async fn session_reports_username_and_operator(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let operator = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let member = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await;
    let operator_cookie = operator.cookie();
    let member_cookie = member.cookie();

    let (status, body) = post_form(
        app.clone(),
        <web::auth::GetSession as ServerFn>::PATH,
        "",
        Some(&operator_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(
        body.contains(&format!(r#""username":"{}""#, operator.username)),
        "body: {body}"
    );
    assert!(body.contains(r#""is_operator":true"#), "body: {body}");

    let (status, body) = post_form(
        app.clone(),
        <web::auth::GetSession as ServerFn>::PATH,
        "",
        Some(&member_cookie),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(
        body.contains(&format!(r#""username":"{}""#, member.username)),
        "body: {body}"
    );
    assert!(body.contains(r#""is_operator":false"#), "body: {body}");

    let (status, body) = post_form(
        app.clone(),
        <web::auth::GetSession as ServerFn>::PATH,
        "",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body.trim(), "null"); // Ok(None) serializes to JSON null
}

#[apply(backends)]
#[tokio::test]
async fn session_propagates_storage_error_during_auth(#[case] backend: Backend) {
    // Covers the Err(non-Unauthorized) branch: close the pool after session
    // creation so authenticate() returns Internal (not Unauthorized) → 500.
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    env.base.close_pool().await;

    let (status, _body) = post_form(
        app.clone(),
        <web::auth::GetSession as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
}

fn backup_config(destination: &std::path::Path, retention_count: &str) -> BackupConfig {
    BackupConfig {
        destination_path: Some(destination.to_str().expect("utf-8 path").parse().unwrap()),
        retention_count: retention_count.parse().unwrap(),
        ..BackupConfig::default()
    }
}

async fn operator_cookie(env: &storage::test_support::TestEnv) -> String {
    create_operator_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie()
}

fn web_error(body: &str) -> web::error::WebError {
    serde_json::from_str(body).unwrap_or_else(|error| panic!("{error}: {body}"))
}

#[apply(backends)]
#[tokio::test]
async fn operator_back_up_now_writes_a_backup_and_prunes_to_retention(#[case] backend: Backend) {
    let destination = tempfile::TempDir::new().unwrap();
    for name in ["backup-0001", "backup-0002"] {
        let old = destination.path().join(name);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("manifest.json"), "{}").unwrap();
    }
    let env = backend
        .setup()
        .backup(backup_config(destination.path(), "1"))
        .await;
    let app = make_app!(&env, &env.base);
    let cookie = operator_cookie(&env).await;

    let (status, body) = post_form(
        app,
        <web::backup::BackUpNow as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "body: {body}");
    let written = std::path::PathBuf::from(serde_json::from_str::<String>(&body).unwrap());
    assert_eq!(written.parent(), Some(destination.path()));
    assert!(written.join("manifest.json").is_file());
    let remaining: Vec<_> = std::fs::read_dir(destination.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(remaining, vec![written]);
}

#[apply(backends)]
#[tokio::test]
async fn non_operator_cannot_back_up_now(#[case] backend: Backend) {
    let destination = tempfile::TempDir::new().unwrap();
    let env = backend
        .setup()
        .backup(backup_config(destination.path(), "7"))
        .await;
    let app = make_app!(&env, &env.base);
    let cookie = create_user_and_session(
        std::sync::Arc::clone(&env.users()),
        std::sync::Arc::clone(&env.sessions()),
        env.write_scope(),
    )
    .await
    .cookie();

    let (status, body) = post_form(
        app,
        <web::backup::BackUpNow as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert_eq!(
        web_error(&body),
        web::error::WebError::forbidden("operator access required")
    );
    assert_eq!(std::fs::read_dir(destination.path()).unwrap().count(), 0);
}

#[apply(backends)]
#[tokio::test]
async fn back_up_now_without_a_saved_destination_is_a_validation_error(#[case] backend: Backend) {
    let env = backend.setup().await;
    let app = make_app!(&env, &env.base);
    let cookie = operator_cookie(&env).await;

    let (status, body) = post_form(
        app,
        <web::backup::BackUpNow as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(
        matches!(web_error(&body), web::error::WebError::Validation { .. }),
        "body: {body}"
    );
}

#[apply(backends)]
#[tokio::test]
async fn back_up_now_while_a_backup_runs_is_a_conflict(#[case] backend: Backend) {
    let destination = tempfile::TempDir::new().unwrap();
    let env = backend
        .setup()
        .backup(backup_config(destination.path(), "7"))
        .await;
    let runner = crate::helpers::backup_runner(env.site_config(), &env.base, env.base.path());
    let app = make_app!(&env, &env.base; backup_runner = runner.clone());
    let cookie = operator_cookie(&env).await;
    let running = runner.wait_for_run_slot().await;

    let (status, body) = post_form(
        app,
        <web::backup::BackUpNow as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;
    drop(running);

    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert_eq!(
        web_error(&body),
        web::error::WebError::conflict("a backup is already running")
    );
    assert_eq!(std::fs::read_dir(destination.path()).unwrap().count(), 0);
}

#[apply(backends)]
#[tokio::test]
async fn back_up_now_failure_returns_a_generic_server_error(#[case] backend: Backend) {
    let blocker = tempfile::NamedTempFile::new().unwrap();
    let env = backend
        .setup()
        .backup(backup_config(&blocker.path().join("backups"), "7"))
        .await;
    let app = make_app!(&env, &env.base);
    let cookie = operator_cookie(&env).await;

    let (status, body) = post_form(
        app,
        <web::backup::BackUpNow as ServerFn>::PATH,
        "",
        Some(&cookie),
    )
    .await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "body: {body}");
    assert_eq!(
        web_error(&body),
        web::error::WebError::server_message("server operation failed")
    );
}
