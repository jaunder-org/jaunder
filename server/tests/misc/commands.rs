use std::{
    collections::BTreeSet, fmt::Write as _, io::Read as _, net::SocketAddr, path::Path, sync::Arc,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::Mutex,
};

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use clap::Parser;
use common::{
    content_license::ContentLicense,
    display_name::DisplayName,
    email::Email,
    invite::InviteTtlHours,
    pagination::PageSize,
    registration::RegistrationPolicy,
    session_label::SessionLabel,
    test_support::{parse_email, parse_invite_ttl_hours, parse_session_label},
    time::UtcInstant,
    username::Username,
    visibility::ViewerIdentity,
};
use host::{
    config_key::{SiteConfigKey, UserConfigKey},
    password::Password,
};
use jaunder::cli::{
    Cli, Commands, JobDeadLetterAction, JobQueueAction, SiteConfigAction, StorageArgs,
};
use jaunder::commands::{
    CommandOutput, ServeCapturePaths, app_password_create, cmd_backup, cmd_init, cmd_restore,
    cmd_serve, prepare_server,
};
use jaunder::listener::{BindAddress, ServeListener};
use sqlx::{postgres::PgPoolOptions, sqlite::SqlitePoolOptions};
use std::os::unix::net::UnixListener as StdUnixListener;
use storage::{
    BackupError, BackupManifest, BackupMode, OperatorStatus, ProvenLocalMediaRefs,
    ThemeAssetManager, ThemeOwner, job_queue::FailureClass, open_database, open_existing_database,
    open_existing_database_with_observer,
};
use tempfile::TempDir;
use tower::ServiceExt;

use rstest::*;
use rstest_reuse::*;

use crate::misc::backup_fixture::{
    assert_backup_fixture_restored, assert_target_unmodified, populate_backup_fixture,
};
use storage::test_support::{
    Backend, PostgresDbGuard, PostgresTestConfig, SeedUser, UpdateRawPost, backends,
    backends_matrix, bury, compiled_theme_fixture, confirmed, create_site_theme,
    job_queue::{Letter, letter},
    nonexistent_postgres_url, raw_media_filename_exists, rewrite_media_filename_in_backup,
    sqlite_url, theme_quota_limits, unique_postgres_url,
};

fn default_host_config() -> (host::telemetry::TelemetryConfig, Option<ServeCapturePaths>) {
    (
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
        ),
        None,
    )
}

async fn execute_command(command: Commands) -> anyhow::Result<CommandOutput> {
    let (telemetry, capture) = default_host_config();
    command.execute(&telemetry, false, capture).await
}

#[derive(Clone, Debug, Default)]
struct RecordedSmtpMail {
    recipients: Vec<String>,
    data: String,
}

struct PlainSmtpFixture {
    addr: SocketAddr,
    received: Arc<Mutex<Vec<RecordedSmtpMail>>>,
    task: tokio::task::JoinHandle<()>,
}

impl PlainSmtpFixture {
    async fn start() -> Self {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind SMTP fixture");
        let addr = listener.local_addr().expect("SMTP fixture local addr");
        let received = Arc::new(Mutex::new(Vec::new()));
        let task_received = Arc::clone(&received);
        let task = tokio::spawn(async move {
            while let Ok((stream, _peer)) = listener.accept().await {
                let connection_received = Arc::clone(&task_received);
                tokio::spawn(async move {
                    let _ = handle_plain_smtp_connection(stream, connection_received).await;
                });
            }
        });

        Self {
            addr,
            received,
            task,
        }
    }

    fn host() -> &'static str {
        "127.0.0.1"
    }

    fn port(&self) -> u16 {
        self.addr.port()
    }

    async fn assert_recipient(&self, expected: &str) {
        let received = self.received.lock().await;
        assert_eq!(received.len(), 1, "expected exactly one delivered message");
        let message = &received[0];
        assert!(
            message
                .recipients
                .iter()
                .any(|recipient| recipient == expected),
            "expected recipient {expected}, got {:?}",
            message.recipients
        );
        assert!(
            !message.data.is_empty(),
            "expected delivered message to contain DATA"
        );
    }
}

impl Drop for PlainSmtpFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle_plain_smtp_connection(
    stream: TcpStream,
    received: Arc<Mutex<Vec<RecordedSmtpMail>>>,
) -> std::io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    let mut current = RecordedSmtpMail::default();

    writer.write_all(b"220 jaunder-test ESMTP\r\n").await?;

    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 {
            break;
        }
        let command = line.trim_end_matches(['\r', '\n']);
        let upper = command.to_ascii_uppercase();

        if upper.starts_with("EHLO ") || upper.starts_with("HELO ") {
            writer
                .write_all(b"250-localhost\r\n250-AUTH PLAIN LOGIN\r\n250 OK\r\n")
                .await?;
        } else if upper.starts_with("AUTH PLAIN") {
            writer
                .write_all(b"235 Authentication succeeded\r\n")
                .await?;
        } else if upper == "AUTH LOGIN" {
            writer.write_all(b"334 VXNlcm5hbWU6\r\n").await?;
            line.clear();
            reader.read_line(&mut line).await?;
            writer.write_all(b"334 UGFzc3dvcmQ6\r\n").await?;
            line.clear();
            reader.read_line(&mut line).await?;
            writer
                .write_all(b"235 Authentication succeeded\r\n")
                .await?;
        } else if upper.starts_with("MAIL FROM:") {
            current = RecordedSmtpMail::default();
            writer.write_all(b"250 Sender OK\r\n").await?;
        } else if upper.starts_with("RCPT TO:") {
            if let Some(recipient) = parse_rcpt_to(command) {
                current.recipients.push(recipient);
            }
            writer.write_all(b"250 Recipient OK\r\n").await?;
        } else if upper == "DATA" {
            writer
                .write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                .await?;
            let mut data = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).await? == 0 {
                    break;
                }
                if line.trim_end_matches(['\r', '\n']) == "." {
                    break;
                }
                data.push_str(&line);
            }
            current.data = data;
            received.lock().await.push(current.clone());
            writer.write_all(b"250 Message accepted\r\n").await?;
        } else if upper == "RSET" {
            current = RecordedSmtpMail::default();
            writer.write_all(b"250 OK\r\n").await?;
        } else if upper == "NOOP" {
            writer.write_all(b"250 OK\r\n").await?;
        } else if upper == "QUIT" {
            writer.write_all(b"221 Bye\r\n").await?;
            break;
        } else {
            writer.write_all(b"502 Command not implemented\r\n").await?;
        }
    }

    Ok(())
}

fn parse_rcpt_to(command: &str) -> Option<String> {
    let recipient = command.get("RCPT TO:".len()..)?.trim();
    let recipient = recipient
        .split_ascii_whitespace()
        .next()
        .unwrap_or(recipient)
        .trim_matches(['<', '>']);
    Some(recipient.to_owned())
}

async fn execute_user_create(
    storage: &StorageArgs,
    username: &Username,
    password: Option<Password>,
    display_name: Option<&DisplayName>,
    operator: bool,
) -> anyhow::Result<()> {
    execute_command(Commands::UserCreate {
        storage: storage.clone(),
        username: username.clone(),
        password,
        display_name: display_name.cloned(),
        operator,
    })
    .await
    .map(|_| ())
}

async fn execute_app_password_create(
    storage: &StorageArgs,
    username: &Username,
    label: &SessionLabel,
) -> anyhow::Result<()> {
    execute_command(Commands::AppPasswordCreate {
        storage: storage.clone(),
        username: username.clone(),
        label: label.clone(),
    })
    .await
    .map(|_| ())
}

async fn execute_user_invite(
    storage: &StorageArgs,
    expires_in: Option<InviteTtlHours>,
) -> anyhow::Result<()> {
    execute_command(Commands::UserInvite {
        storage: storage.clone(),
        expires_in,
    })
    .await
    .map(|_| ())
}

async fn execute_smtp_test(storage: &StorageArgs, to: &Email) -> anyhow::Result<()> {
    execute_command(Commands::SmtpTest {
        storage: storage.clone(),
        to: to.clone(),
    })
    .await
    .map(|_| ())
}

async fn storage_args(backend: Backend, base: &TempDir) -> (StorageArgs, Option<PostgresDbGuard>) {
    let storage_path = base.path().join("storage");
    let (db, guard) = match backend {
        Backend::Sqlite => (sqlite_url(base), None),
        Backend::Postgres => {
            let config = PostgresTestConfig::from_env();
            let (db, guard) = unique_postgres_url(&config).await;
            (db, Some(guard))
        }
    };
    (StorageArgs { storage_path, db }, guard)
}

/// Owns initialized command storage and its backend resources for a test's lifetime.
struct InitializedCommandEnv {
    args: StorageArgs,
    base: TempDir,
    _postgres: Option<PostgresDbGuard>,
}

impl InitializedCommandEnv {
    async fn new(backend: Backend) -> Self {
        let base = TempDir::new().unwrap();
        let (args, postgres) = storage_args(backend, &base).await;
        cmd_init(&args, false).await.unwrap();
        Self {
            args,
            base,
            _postgres: postgres,
        }
    }
}

#[apply(backends)]
#[tokio::test]
async fn content_license_persists_after_closing_and_reopening(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let user_id = {
        let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
            .await
            .expect("open database");
        let user_id = SeedUser::new()
            .seed(factory.users(), factory.write_scope())
            .await
            .user_id;
        let user_config = factory.user_config();
        confirmed(
            factory
                .write_scope()
                .run(move |transaction| {
                    Box::pin(async move {
                        user_config
                            .set(
                                transaction,
                                user_id,
                                UserConfigKey::ContentLicense,
                                ContentLicense::CcByNcSa4_0.as_ref(),
                            )
                            .await
                    })
                })
                .await
                .expect("store content license"),
        );
        user_id
    };

    let reopened = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("reopen database");
    assert_eq!(
        reopened
            .user_config()
            .get_content_license(user_id)
            .await
            .expect("read reopened content license"),
        ContentLicense::CcByNcSa4_0
    );
}

fn uninitialized_storage_args(backend: Backend, base: &TempDir) -> StorageArgs {
    let storage_path = base.path().join("storage");
    let db = match backend {
        Backend::Sqlite => sqlite_url(base),
        Backend::Postgres => {
            let config = PostgresTestConfig::from_env();
            nonexistent_postgres_url(&config)
        }
    };
    StorageArgs { storage_path, db }
}

async fn enable_cli_invites(args: &StorageArgs) {
    let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("open db");
    let site_config = factory.site_config();
    confirmed(
        factory
            .write_scope()
            .run(move |transaction| {
                Box::pin(async move {
                    site_config
                        .set_registration_policy(transaction, RegistrationPolicy::OperatorInvites)
                        .await
                })
            })
            .await
            .expect("set registration policy"),
    );
}

#[apply(backends)]
#[tokio::test]
async fn cmd_init_on_fresh_dir_creates_structure_and_valid_db(#[case] backend: Backend) {
    let base = TempDir::new().unwrap();
    let (args, _pg) = storage_args(backend, &base).await;

    cmd_init(&args, false).await.unwrap();

    assert!(args.storage_path.is_dir());
    assert!(args.storage_path.join("media").is_dir());
    assert!(args.storage_path.join("backups").is_dir());
    open_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .unwrap();
}

#[apply(backends)]
#[tokio::test]
async fn cmd_init_second_time_returns_error(#[case] backend: Backend) {
    let base = TempDir::new().unwrap();
    let (args, _pg) = storage_args(backend, &base).await;

    cmd_init(&args, false).await.unwrap();
    let result = cmd_init(&args, false).await;
    assert!(result.is_err());
}

#[apply(backends)]
#[tokio::test]
async fn cmd_init_skip_if_exists_succeeds_on_already_initialized(#[case] backend: Backend) {
    let base = TempDir::new().unwrap();
    let (args, _pg) = storage_args(backend, &base).await;

    cmd_init(&args, false).await.unwrap();
    cmd_init(&args, true).await.unwrap();
}

#[apply(backends)]
#[tokio::test]
async fn cmd_init_fails_on_invalid_path(#[case] backend: Backend) {
    let base = TempDir::new().unwrap();
    let (args, _pg) = storage_args(backend, &base).await;
    // A storage path under a non-existent parent makes directory creation fail.
    let args = StorageArgs {
        storage_path: base.path().join("nonexistent").join("storage"),
        db: args.db,
    };

    let result = cmd_init(&args, false).await;
    assert!(result.is_err());
}

// A non-Postgres bootstrap URL is unrepresentable — `PgBootstrapArgs.bootstrap_db`
// is a `PgConnectOptions`, so clap rejects it at argument parsing; pinned by
// `create_pg_db_rejects_a_non_postgres_bootstrap_url` in `server/src/cli.rs`.

// cmd_serve fails with an appropriate error when the storage path has
// not been initialized.
#[apply(backends)]
#[tokio::test]
async fn cmd_serve_fails_when_not_initialized(#[case] backend: Backend) {
    let base = TempDir::new().unwrap();
    let expected = match &backend {
        Backend::Sqlite => "jaunder init",
        Backend::Postgres => "jaunder create-pg-db",
    };
    let args = uninitialized_storage_args(backend, &base);
    let bind: BindAddress = "127.0.0.1:0".parse().unwrap();

    let (telemetry, capture) = default_host_config();
    let result = cmd_serve(&args, &bind, true, &telemetry, false, capture.as_ref()).await;
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains(expected),
        "expected error to mention '{expected}', got: {msg}"
    );
}

fn assert_database_open_source(error: &anyhow::Error, command: &str) {
    assert!(
        error.to_string().contains("run `jaunder init` first"),
        "{command} must retain initialization guidance: {error:#}"
    );
    assert!(
        error
            .chain()
            .any(|source| source.downcast_ref::<sqlx::Error>().is_some()),
        "{command} must retain its typed SQLx source: {error:#}"
    );
}

#[apply(backends)]
#[tokio::test]
async fn command_source_chain_cmd_user_create_open(#[case] backend: Backend) {
    let base = TempDir::new().expect("temp dir");
    let args = uninitialized_storage_args(backend, &base);
    let username: Username = "alice".parse().expect("username");
    let password: Password = "password123".parse().expect("password");

    let error = execute_user_create(&args, &username, Some(password), None, false)
        .await
        .unwrap_err();

    assert_database_open_source(&error, "cmd_user_create");
}

#[apply(backends)]
#[tokio::test]
async fn command_source_chain_cmd_app_password_create_open(#[case] backend: Backend) {
    let base = TempDir::new().expect("temp dir");
    let args = uninitialized_storage_args(backend, &base);
    let username: Username = "alice".parse().expect("username");

    let error = execute_app_password_create(&args, &username, &parse_session_label("integration"))
        .await
        .unwrap_err();

    assert_database_open_source(&error, "cmd_app_password_create");
}

#[apply(backends)]
#[tokio::test]
async fn command_source_chain_cmd_user_invite_open(#[case] backend: Backend) {
    let base = TempDir::new().expect("temp dir");
    let args = uninitialized_storage_args(backend, &base);

    let error = execute_user_invite(&args, None).await.unwrap_err();

    assert_database_open_source(&error, "cmd_user_invite");
}

#[apply(backends)]
#[tokio::test]
async fn command_source_chain_cmd_smtp_test_open(#[case] backend: Backend) {
    let base = TempDir::new().expect("temp dir");
    let args = uninitialized_storage_args(backend, &base);

    let error = execute_smtp_test(&args, &parse_email("to@example.com"))
        .await
        .unwrap_err();

    assert_database_open_source(&error, "cmd_smtp_test");
}

#[apply(backends)]
#[tokio::test]
async fn command_source_chain_cmd_smtp_test_quoted_sender_reaches_send(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("open");
    crate::helpers::set_site_config(
        factory.site_config(),
        factory.write_scope(),
        SiteConfigKey::SmtpHost,
        "mail.example.com",
    )
    .await
    .expect("set host");
    crate::helpers::set_site_config(
        factory.site_config(),
        factory.write_scope(),
        SiteConfigKey::SmtpSender,
        "Acme, Inc <noreply@example.com>",
    )
    .await
    .expect("set sender");

    let error = execute_smtp_test(&args, &parse_email("to@example.com"))
        .await
        .unwrap_err();

    assert_eq!(error.to_string(), "failed to send test email");
    assert!(
        error.chain().any(|source| source
            .downcast_ref::<lettre::transport::smtp::Error>()
            .is_some()),
        "quoted display sender must build and reach SMTP send: {error:#}"
    );
}

#[apply(backends)]
#[tokio::test]
async fn command_source_chain_cmd_smtp_test_send(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("open");
    for (key, value) in [
        (SiteConfigKey::SmtpHost, "127.0.0.1"),
        (SiteConfigKey::SmtpPort, "1"),
        (SiteConfigKey::SmtpTlsMode, "plain"),
    ] {
        crate::helpers::set_site_config(factory.site_config(), factory.write_scope(), key, value)
            .await
            .expect("set SMTP config");
    }

    let error = execute_smtp_test(&args, &parse_email("to@example.com"))
        .await
        .unwrap_err();

    assert_eq!(error.to_string(), "failed to send test email");
    assert!(
        error.chain().any(|source| source
            .downcast_ref::<lettre::transport::smtp::Error>()
            .is_some()),
        "cmd_smtp_test must retain the send source: {error:#}"
    );
}

fn job_queue(action: JobDeadLetterAction) -> Commands {
    Commands::JobQueue {
        action: JobQueueAction::DeadLetters { action },
    }
}

#[apply(backends)]
#[tokio::test]
async fn jobs_dispatch_lists_and_redrives_the_exact_selection(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args.clone();
    let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("open initialized database");
    let now = UtcInstant::now();
    let ids = bury::<Letter>(
        factory.whole_job_queue(),
        &factory.write_scope(),
        vec![letter("a"), letter("b")],
        FailureClass::Rejected.into(),
        now,
    )
    .await;
    let dead = async || {
        let queue = factory.whole_job_queue();
        let page = queue.dead_letters(None, None, PageSize::default()).await;
        let jobs = page.expect("inspect dead letters").jobs;
        jobs.iter().map(|job| job.id).collect::<Vec<_>>()
    };

    let list = JobDeadLetterAction::List {
        storage: args.clone(),
        kind: None,
        cursor: None,
        page_size: PageSize::default(),
    };
    let output = execute_command(job_queue(list)).await.expect("list");
    assert!(matches!(output, CommandOutput::None));
    assert_eq!(dead().await.len(), 2, "listing changes nothing");

    let redrive = JobDeadLetterAction::Redrive {
        storage: args,
        ids: vec![ids[0]],
    };
    let output = execute_command(job_queue(redrive)).await.expect("redrive");
    assert!(matches!(output, CommandOutput::None));
    assert_eq!(dead().await, [ids[1]], "only the selected job is redriven");
}

// After cmd_init, the server responds to a simple health-check request.
// Uses open_existing_database (the path cmd_serve takes) to build the router.
#[apply(backends)]
#[tokio::test]
async fn after_init_server_responds_to_health_check(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;

    let (telemetry, _capture) = default_host_config();
    let router = prepare_server(
        &args,
        &"127.0.0.1:0".parse().expect("loopback socket address"),
        true,
        &telemetry,
        false,
        None,
    )
    .await
    .expect("initialized database prepares a server")
    .router;

    let response = router
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

// Covers cmd_serve's setup path deterministically: open DB, start the backup +
// feed workers, build the router, and bind the listener. The blocking
// `axum::serve` loop is the only line cmd_serve adds on top, so we exercise the
// setup via `prepare_server` directly rather than spawning cmd_serve and
// aborting it mid-flight (whose async-region coverage was nondeterministic —
// jaunder-uox1).
#[apply(backends)]
#[tokio::test]
async fn prepare_server_binds_and_builds_serving_router(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;

    // Pre-bind port 0 for a free port, then release it so prepare_server can
    // bind the same address.
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind = probe.local_addr().unwrap();
    drop(probe);

    let (telemetry, capture) = default_host_config();
    let prepared = prepare_server(
        &args,
        &BindAddress::Tcp(bind),
        true,
        &telemetry,
        false,
        capture.as_ref(),
    )
    .await
    .expect("prepare_server should succeed after init");
    let ServeListener::Tcp(listener) = &prepared.listener else {
        unreachable!("a TCP bind yields a TCP listener")
    };
    assert_eq!(
        listener.local_addr().unwrap(),
        bind,
        "listener should be bound to the requested address"
    );

    // The router serves; drive it directly (no real socket needed).
    let response = prepared
        .router
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

// prepare_server writes the runtime-info file with the bound address, and the
// guard removes it when the PreparedServer is dropped (ADR-0035).
#[apply(backends)]
#[tokio::test]
async fn prepare_server_writes_then_removes_runtime_file(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;

    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind = probe.local_addr().unwrap();
    drop(probe);

    let rt_path = args.storage_path.join("runtime.json");
    let (telemetry, capture) = default_host_config();
    let prepared = prepare_server(
        &args,
        &BindAddress::Tcp(bind),
        true,
        &telemetry,
        false,
        capture.as_ref(),
    )
    .await
    .expect("prepare_server should succeed after init");

    assert!(
        rt_path.exists(),
        "prepare_server should write the runtime file"
    );
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&rt_path).unwrap()).unwrap();
    assert_eq!(v["port"], bind.port());

    drop(prepared);
    assert!(
        !rt_path.exists(),
        "dropping PreparedServer should remove the runtime file"
    );
}

/// A socket path under a short directory: session temp paths can exceed
/// `sun_path`.
fn short_socket_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("jd")
        .tempdir_in("/tmp")
        .expect("short socket directory")
}

// A Unix-socket serve answers HTTP over the socket, names it in the runtime
// file, and removes it when the prepared server drops.
#[apply(backends)]
#[tokio::test]
async fn prepare_server_serves_over_a_unix_socket(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let socket_dir = short_socket_dir();
    let socket = socket_dir.path().join("j.sock");

    let (telemetry, capture) = default_host_config();
    {
        let prepared = prepare_server(
            &args,
            &BindAddress::Unix(socket.clone()),
            true,
            &telemetry,
            false,
            capture.as_ref(),
        )
        .await
        .expect("prepare_server binds the Unix socket");
        let runtime: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(args.storage_path.join("runtime.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(runtime["socket"], socket.to_str().unwrap());

        // The rest of `prepared`, socket guard included, drops at block end.
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(
            prepared
                .listener
                .serve(prepared.router.clone(), async move {
                    let _ = stopped.await;
                }),
        );
        let response = reqwest::Client::builder()
            .unix_socket(socket.as_path())
            .build()
            .unwrap()
            .get("http://localhost/")
            .send()
            .await
            .expect("request over the Unix socket");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        stop.send(()).unwrap();
        server.await.unwrap().expect("graceful serve");
    }
    assert!(
        std::fs::symlink_metadata(&socket).is_err(),
        "dropping PreparedServer removes the socket it bound"
    );
}

// Startup clears a stale socket left by an unclean exit, but refuses a path
// held by a live listener or by something other than a socket, leaving it.
#[apply(backends)]
#[tokio::test]
async fn prepare_server_replaces_only_a_stale_socket(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let socket_dir = short_socket_dir();
    let socket = socket_dir.path().join("j.sock");
    let bind = BindAddress::Unix(socket.clone());
    let (telemetry, capture) = default_host_config();

    drop(StdUnixListener::bind(&socket).unwrap());
    let prepared = prepare_server(&args, &bind, true, &telemetry, false, capture.as_ref())
        .await
        .expect("a stale socket is replaced");
    drop(prepared);

    let live = StdUnixListener::bind(&socket).unwrap();
    let error = prepare_server(&args, &bind, true, &telemetry, false, capture.as_ref())
        .await
        .err()
        .expect("a live listener refuses startup");
    assert!(
        error.to_string().contains("another server is listening"),
        "{error:#}"
    );
    drop(live);
    std::fs::remove_file(&socket).unwrap();

    std::fs::write(&socket, "not a socket").unwrap();
    let error = prepare_server(&args, &bind, true, &telemetry, false, capture.as_ref())
        .await
        .err()
        .expect("a regular file refuses startup");
    assert!(error.to_string().contains("is not a socket"), "{error:#}");
    assert_eq!(std::fs::read(&socket).unwrap(), b"not a socket");
}

// app-password-create mints a usable token for an existing user, and errors for
// an unknown user (covers both branches of app_password_create via the wrapper).
#[apply(backends)]
#[tokio::test]
async fn cmd_app_password_create_succeeds_for_existing_user(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let username: Username = "alice".parse().unwrap();
    let password: Password = "password123".parse().unwrap();
    execute_user_create(&args, &username, Some(password), None, false)
        .await
        .unwrap();

    execute_app_password_create(&args, &username, &parse_session_label("ert"))
        .await
        .expect("minting an app password for an existing user should succeed");
}

/// The `--label` default is applied by **clap**, so nothing below
/// `cmd_app_password_create` can observe it — the function only ever sees a label that
/// someone already chose. Drive argv through the parser, hand the parsed label to the
/// command, and read the session back: that is what pins the default end to end, as
/// opposed to merely asserting the literal parses (`cli.rs`' test does that).
#[apply(backends)]
#[tokio::test]
async fn app_password_create_records_the_default_label(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let username: Username = "alice".parse().unwrap();
    let password: Password = "password123".parse().unwrap();
    execute_user_create(&args, &username, Some(password), None, false)
        .await
        .unwrap();

    // No `--label`: clap supplies the default.
    let cli = Cli::try_parse_from(["jaunder", "app-password-create", "--username", "alice"])
        .expect("app-password-create must parse without --label");
    let Commands::AppPasswordCreate { label, .. } = cli.command.expect("subcommand") else {
        unreachable!("parse yields Commands::AppPasswordCreate")
    };

    execute_app_password_create(&args, &username, &label)
        .await
        .expect("minting with the default label should succeed");

    let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("reopen");
    let user = factory
        .users()
        .get_user_by_username(&username)
        .await
        .unwrap()
        .expect("alice exists");
    let sessions = factory
        .sessions()
        .list_sessions(user.user_id)
        .await
        .unwrap();
    assert_eq!(sessions.len(), 1, "one app password was minted");
    assert_eq!(sessions[0].label, "app-password");
    assert_eq!(sessions[0].kind, storage::SessionKind::Machine);
}

#[apply(backends)]
#[tokio::test]
async fn cmd_app_password_create_errors_for_unknown_user(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let username: Username = "ghost".parse().unwrap();

    assert!(
        execute_app_password_create(&args, &username, &parse_session_label("ert"))
            .await
            .is_err()
    );
}

#[apply(backends)]
#[tokio::test]
async fn typed_account_command_source_app_password_lookup(#[case] backend: Backend) {
    let env = backend.setup().await;
    env.base.close_pool().await;
    let username: Username = "alice".parse().expect("valid username");
    let label = parse_session_label("CLI");

    let error = app_password_create(
        &env.write_scope(),
        env.users().as_ref(),
        Arc::clone(&env.sessions()),
        &username,
        label,
    )
    .await
    .unwrap_err();

    assert_eq!(error.to_string(), "failed to look up user");
    assert!(
        error
            .chain()
            .any(|source| source.downcast_ref::<sqlx::Error>().is_some())
    );
}

#[apply(backends)]
#[tokio::test]
async fn typed_account_command_source_app_password_session_create(#[case] backend: Backend) {
    let env = backend.setup().await;
    let user = SeedUser::new()
        .seed(std::sync::Arc::clone(&env.users()), env.write_scope())
        .await;
    env.base
        .pool()
        .execute("ALTER TABLE sessions RENAME TO sessions_broken")
        .await
        .unwrap();
    let label = parse_session_label("CLI");

    let error = app_password_create(
        &env.write_scope(),
        env.users().as_ref(),
        Arc::clone(&env.sessions()),
        &user.username,
        label,
    )
    .await
    .unwrap_err();

    assert_eq!(error.to_string(), "failed to create app password");
    assert!(
        error
            .chain()
            .any(|source| source.downcast_ref::<sqlx::Error>().is_some())
    );
}

#[apply(backends)]
#[tokio::test]
async fn cmd_user_create_creates_retrievable_user(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let username: Username = "alice".parse().expect("valid username");
    let password: Password = "password123".parse().expect("valid password");
    execute_user_create(&args, &username, Some(password), None, false)
        .await
        .expect("user create");

    let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("open db");
    let user = factory
        .users()
        .get_user_by_username(&username)
        .await
        .expect("db query");
    assert!(user.is_some(), "user should exist after creation");
    assert_eq!(user.expect("user present").username, "alice");
}

#[apply(backends)]
#[tokio::test]
async fn typed_account_command_source_cmd_user_create(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let username: Username = "alice".parse().expect("valid username");
    let password: Password = "force-hash-error-for-test-coverage"
        .parse()
        .expect("valid password");

    let error = execute_user_create(&args, &username, Some(password), None, false)
        .await
        .unwrap_err();

    assert_eq!(error.to_string(), "failed to create user");
    assert_eq!(
        error
            .chain()
            .find_map(|source| source.downcast_ref::<argon2::password_hash::Error>()),
        Some(&argon2::password_hash::Error::Version)
    );
}

// Creating a user with --operator sets is_operator to true.
#[apply(backends)]
#[tokio::test]
async fn cmd_user_create_with_operator_flag_sets_is_operator(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let username: Username = "admin".parse().expect("valid username");
    let password: Password = "password123".parse().expect("valid password");
    execute_user_create(&args, &username, Some(password), None, true)
        .await
        .expect("user create");

    let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("open db");
    let user = factory
        .users()
        .get_user_by_username(&username)
        .await
        .expect("db query")
        .expect("user should exist");
    assert_eq!(
        user.is_operator,
        OperatorStatus::OPERATOR,
        "is_operator should be true for operator user"
    );
}

#[apply(backends)]
#[tokio::test]
async fn cmd_user_invite_creates_retrievable_invite(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    enable_cli_invites(&args).await;
    execute_user_invite(&args, Some(parse_invite_ttl_hours("48")))
        .await
        .expect("user invite");

    let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("open db");
    let invites = factory
        .invites()
        .list_invites()
        .await
        .expect("list invites");
    assert_eq!(invites.len(), 1, "exactly one invite should exist");
}

#[apply(backends)]
#[tokio::test]
async fn cmd_user_invite_default_expires_in(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    enable_cli_invites(&args).await;
    execute_user_invite(&args, None).await.expect("user invite");

    let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("open db");
    let invites = factory
        .invites()
        .list_invites()
        .await
        .expect("list invites");
    assert_eq!(invites.len(), 1, "exactly one invite should exist");
}

// #582: an out-of-range `--expires-in` is refused by `InviteTtlHours`' clap
// `FromStr` parse, upstream of `cmd_user_invite`, and is covered by the newtype's
// unit test. A valid explicit TTL is covered by
// `cmd_user_invite_creates_retrievable_invite`.

// ADR-0064: every live table is included unless the format denylist deliberately
// excludes it. This exercises the public command seam on both backends.
#[apply(backends)]
#[tokio::test]
async fn cmd_backup_covers_every_table_or_deliberately_excludes_it(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let base = &env.base;
    let backup_path = base.path().join("backup");
    cmd_backup(&args, BackupMode::Directory, Some(backup_path.clone()))
        .await
        .expect("backup");

    let mut tables = serde_json::from_str::<BackupManifest>(
        &std::fs::read_to_string(backup_path.join("manifest.json")).expect("read manifest"),
    )
    .expect("parse manifest")
    .tables;
    tables.sort();
    assert_eq!(
        tables,
        [
            "audience_members",
            "audiences",
            "channels",
            "email_verifications",
            "idempotency_keys",
            "instance_identity",
            "invites",
            "job_queue",
            "media",
            "passkey_credentials",
            "passkey_user_handles",
            "password_resets",
            "pending_code_migrations",
            "post_audiences",
            "post_media",
            "post_permalink_aliases",
            "post_revision_audiences",
            "post_revision_tags",
            "post_revisions",
            "post_tags",
            "posts",
            "publisher_state",
            "sessions",
            "site_config",
            "subscription_statuses",
            "subscriptions",
            "system_application_current",
            "system_theme_content_references",
            "system_theme_current",
            "system_theme_revision_assets",
            "system_theme_revisions",
            "tags",
            "target_kinds",
            "theme_content_eligibility",
            "theme_draft_assets",
            "theme_draft_charges",
            "theme_draft_content_charges",
            "theme_drafts",
            "theme_header_pool",
            "theme_owner_quotas",
            "theme_retained_content_charges",
            "theme_revision_assets",
            "theme_revisions",
            "theme_role_bindings",
            "theme_selections",
            "theme_site_quota",
            "themes",
            "user_config",
            "users",
        ]
    );

    let live_table_count: i64 = match &args.db {
        storage::DbConnectOptions::Sqlite(options) => {
            let pool = SqlitePoolOptions::new()
                .connect_with(options.clone())
                .await
                .expect("connect SQLite");
            sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        )
        .fetch_one(&pool)
        .await
        .expect("count SQLite tables")
        }
        storage::DbConnectOptions::Postgres { options, .. } => {
            let pool = PgPoolOptions::new()
                .connect_with(options.clone())
                .await
                .expect("connect Postgres");
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM information_schema.tables \
             WHERE table_schema = 'public' AND table_type = 'BASE TABLE'",
            )
            .fetch_one(&pool)
            .await
            .expect("count Postgres tables")
        }
    };
    // SQLite's Post ID allocator is a migration-seeded table; PostgreSQL
    // reserves IDs through a sequence instead.
    let expected_table_count = match &args.db {
        storage::DbConnectOptions::Sqlite(_) => 55,
        storage::DbConnectOptions::Postgres { .. } => 54,
    };
    assert_eq!(
        live_table_count, expected_table_count,
        "a table was added or removed — update the golden set and denylist deliberately"
    );
}

async fn execute_statements(database: &storage::DbConnectOptions, statements: &[&'static str]) {
    match database {
        storage::DbConnectOptions::Sqlite(options) => {
            let pool = SqlitePoolOptions::new()
                .connect_with(options.clone())
                .await
                .unwrap();
            for statement in statements {
                sqlx::query(*statement).execute(&pool).await.unwrap();
            }
        }
        storage::DbConnectOptions::Postgres { options, .. } => {
            let pool = PgPoolOptions::new()
                .connect_with(options.clone())
                .await
                .unwrap();
            for statement in statements {
                sqlx::query(*statement).execute(&pool).await.unwrap();
            }
        }
    }
}

/// Stores an Org Post whose rendered HTML predates the current renderer.
async fn seed_stale_post(database: &storage::DbConnectOptions) {
    execute_statements(
        database,
        &[
            "INSERT INTO users (username, password_hash, created_at) VALUES ('portable-author', 'hash', CURRENT_TIMESTAMP)",
            "INSERT INTO posts (user_id, slug, body, format, rendered_html, created_at, updated_at)
             SELECT user_id, 'portable-org', 'A---B...', 'org', '<p>A---B...</p>', '2026-01-02T03:04:05.000000000Z', '2026-01-02T03:04:05.000000000Z'
             FROM users WHERE username = 'portable-author'",
        ],
    )
    .await;
}

async fn seed_pending_render_rebuild(database: &storage::DbConnectOptions) {
    seed_stale_post(database).await;
    execute_statements(
        database,
        &["INSERT INTO pending_code_migrations (operation) VALUES ('rebuild_rendered_posts')"],
    )
    .await;
}

async fn reject_pending_delete(database: &storage::DbConnectOptions) {
    match database {
        storage::DbConnectOptions::Sqlite(options) => {
            let pool = SqlitePoolOptions::new()
                .connect_with(options.clone())
                .await
                .unwrap();
            sqlx::query(
                "CREATE TRIGGER fail_pending_delete BEFORE DELETE ON pending_code_migrations
                 BEGIN SELECT RAISE(ABORT, 'injected offline rollback'); END",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        storage::DbConnectOptions::Postgres { options, .. } => {
            let pool = PgPoolOptions::new()
                .connect_with(options.clone())
                .await
                .unwrap();
            sqlx::query(
                "CREATE FUNCTION fail_pending_delete() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN RAISE EXCEPTION 'injected offline rollback'; END; $$",
            )
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "CREATE TRIGGER fail_pending_delete BEFORE DELETE ON pending_code_migrations
                 FOR EACH ROW EXECUTE FUNCTION fail_pending_delete()",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
    }
}

async fn allow_pending_delete(database: &storage::DbConnectOptions) {
    match database {
        storage::DbConnectOptions::Sqlite(options) => {
            let pool = SqlitePoolOptions::new()
                .connect_with(options.clone())
                .await
                .unwrap();
            sqlx::query("DROP TRIGGER fail_pending_delete")
                .execute(&pool)
                .await
                .unwrap();
        }
        storage::DbConnectOptions::Postgres { options, .. } => {
            let pool = PgPoolOptions::new()
                .connect_with(options.clone())
                .await
                .unwrap();
            sqlx::query("DROP TRIGGER fail_pending_delete ON pending_code_migrations")
                .execute(&pool)
                .await
                .unwrap();
        }
    }
}

async fn pending_rebuild_and_rendered_html(database: &storage::DbConnectOptions) -> (i64, String) {
    const QUERY: &str = "SELECT (SELECT COUNT(*) FROM pending_code_migrations),
        (SELECT rendered_html FROM posts WHERE slug = 'portable-org')";
    match database {
        storage::DbConnectOptions::Sqlite(options) => {
            let pool = SqlitePoolOptions::new()
                .connect_with(options.clone())
                .await
                .unwrap();
            sqlx::query_as(QUERY).fetch_one(&pool).await.unwrap()
        }
        storage::DbConnectOptions::Postgres { options, .. } => {
            let pool = PgPoolOptions::new()
                .connect_with(options.clone())
                .await
                .unwrap();
            sqlx::query_as(QUERY).fetch_one(&pool).await.unwrap()
        }
    }
}

// Pending work is portable backup data. Exercise the public CLI command seams
// in both cross-backend directions at the exact current schema version.
#[apply(backends)]
#[tokio::test]
async fn cli_backup_restores_pending_rebuild_across_backends_before_next_open(
    #[case] source_backend: Backend,
) {
    let target_backend = match source_backend {
        Backend::Sqlite => Backend::Postgres,
        Backend::Postgres => Backend::Sqlite,
    };
    let source = InitializedCommandEnv::new(source_backend).await;
    seed_pending_render_rebuild(&source.args.db).await;
    assert_eq!(
        pending_rebuild_and_rendered_html(&source.args.db).await,
        (1, "<p>A---B...</p>".to_owned())
    );
    let pre_attempt = source.base.path().join("pending-before-attempt");
    cmd_backup(
        &source.args,
        BackupMode::Directory,
        Some(pre_attempt.clone()),
    )
    .await
    .expect("export before an attempt preserves pending work");
    reject_pending_delete(&source.args.db).await;
    let Err(error) = execute_command(Commands::SiteConfig {
        action: SiteConfigAction::List {
            storage: source.args.clone(),
        },
    })
    .await
    else {
        panic!("a failed offline rebuild prevents ordinary CLI use");
    };
    assert!(format!("{error:#}").contains("injected offline rollback"));
    assert_eq!(
        pending_rebuild_and_rendered_html(&source.args.db).await,
        (1, "<p>A---B...</p>".to_owned()),
        "failed rebuild rolls back with the queue row"
    );
    allow_pending_delete(&source.args.db).await;
    let backup_path = source.base.path().join("pending-after-rollback");
    cmd_backup(
        &source.args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("export must preserve pending work without draining it");
    let source_after_export = pending_rebuild_and_rendered_html(&source.args.db).await;
    assert_eq!(source_after_export.0, 1);
    for table in ["pending_code_migrations", "posts"] {
        let filename = format!("db/{table}.ndjson");
        assert_eq!(
            std::fs::read_to_string(pre_attempt.join(&filename)).unwrap(),
            std::fs::read_to_string(backup_path.join(&filename)).unwrap(),
            "a failed attempt leaves a portable pending row and unchanged data"
        );
    }
    let target = InitializedCommandEnv::new(target_backend).await;
    cmd_restore(&target.args, &backup_path)
        .await
        .expect("exact-schema cross-backend restore retains pending queue row");
    assert_eq!(
        pending_rebuild_and_rendered_html(&target.args.db).await,
        source_after_export,
        "restore keeps both pending operation and old rendering"
    );
    execute_command(Commands::SiteConfig {
        action: SiteConfigAction::List {
            storage: target.args.clone(),
        },
    })
    .await
    .expect("ordinary CLI open drains the restored queue before use");
    let (remaining, rendered) = pending_rebuild_and_rendered_html(&target.args.db).await;
    assert_eq!(remaining, 0);
    assert!(
        rendered.contains("A—B…"),
        "restored Post is rebuilt: {rendered}"
    );
}

// A pristine restore replaces the target's bootstrap identity with the identity
// from the source backup on both supported storage backends.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_adopts_backup_instance_identity(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let source_base = &source_env.base;
    let source_identity = open_existing_database_with_observer(
        &source_args.db,
        &storage::StorageRuntimeConfig::default(),
    )
    .await
    .expect("open source")
    .instance_id;
    let backup_path = source_base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");
    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let bootstrap_identity = open_existing_database_with_observer(
        &target_args.db,
        &storage::StorageRuntimeConfig::default(),
    )
    .await
    .expect("open target")
    .instance_id;
    assert_ne!(source_identity, bootstrap_identity);

    cmd_restore(&target_args, &backup_path)
        .await
        .expect("restore");
    let restored_identity = open_existing_database_with_observer(
        &target_args.db,
        &storage::StorageRuntimeConfig::default(),
    )
    .await
    .expect("reopen target")
    .instance_id;
    assert_eq!(restored_identity, source_identity);
}

#[apply(backends)]
#[tokio::test]
async fn cmd_backup_propagates_media_mirror_failure(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let base = &env.base;
    let media_path = args.storage_path.join("media");
    std::fs::remove_dir_all(&media_path).expect("remove media directory");
    std::fs::write(&media_path, "not a directory").expect("replace media with file");

    let error = cmd_backup(
        &args,
        BackupMode::Directory,
        Some(base.path().join("backup")),
    )
    .await
    .expect_err("backup propagates media traversal failure");
    assert!(matches!(
        error.downcast_ref::<BackupError>(),
        Some(BackupError::Io(_))
    ));
}

// Backups from migration 0026 omit both instance identity and later Post
// revision tables. Restore rejects that incompatible schema before mutation.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_rejects_pre_identity_backup(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let source_base = &source_env.base;
    populate_backup_fixture(&source_args).await;
    let backup_path = source_base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let manifest_path = backup_path.join("manifest.json");
    let mut manifest: BackupManifest =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    let target_schema_version = manifest.schema_version;
    manifest.schema_version = 26;
    manifest.tables.retain(|table| table != "instance_identity");
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");
    std::fs::remove_file(backup_path.join("db").join("instance_identity.ndjson"))
        .expect("remove instance identity export");
    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let error = cmd_restore(&target_args, &backup_path)
        .await
        .expect_err("legacy schema must be rejected");
    assert!(matches!(
        error.downcast_ref::<BackupError>(),
        Some(BackupError::SchemaVersionMismatch {
            backup_version: 26,
            target_version
        }) if *target_version == target_schema_version
    ));
    assert_target_unmodified(&target_args).await;
}

// Backup/restore preserves the fixture's exact microsecond-precision timestamp
// on both backends.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_preserves_microsecond_fixture_timestamp(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let source_base = &source_env.base;
    let ids = populate_backup_fixture(&source_args).await;
    let backup_path = source_base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");
    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    cmd_restore(&target_args, &backup_path)
        .await
        .expect("restore");
    assert_backup_fixture_restored(&target_args, &ids).await;
}

// A row with a missing column is a malformed backup, and restore must roll back
// the rows loaded before it on both backends.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_rejects_row_missing_a_column(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let source_base = &source_env.base;
    populate_backup_fixture(&source_args).await;
    let backup_path = source_base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let users_ndjson = backup_path.join("db").join("users.ndjson");
    let mut rows: Vec<serde_json::Map<String, serde_json::Value>> =
        std::fs::read_to_string(&users_ndjson)
            .expect("read users export")
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()
            .expect("parse users rows");
    let missing_column = rows[0]
        .keys()
        .next()
        .expect("exported user has columns")
        .clone();
    rows.last_mut()
        .expect("exported users")
        .remove(&missing_column);
    let contents = rows
        .iter()
        .map(serde_json::to_string)
        .collect::<Result<Vec<_>, _>>()
        .expect("serialize users rows")
        .join("\n");
    std::fs::write(&users_ndjson, format!("{contents}\n")).expect("write corrupt users export");
    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let error = cmd_restore(&target_args, &backup_path)
        .await
        .expect_err("restore rejects missing-column row");
    assert!(matches!(
        error.downcast_ref::<BackupError>(),
        Some(BackupError::InvalidBackup(_))
    ));
    assert_target_unmodified(&target_args).await;
}

fn write_runtime_backup_fixture(storage_path: &Path) {
    let media = storage_path.join("media");
    for (path, bytes) in [
        (".locks/held", b"lock" as &[u8]),
        ("tmp/partial", b"partial"),
        ("cached/retained", b"cached"),
        ("nested/tmp/retained", b"nested tmp"),
        ("nested/.locks/retained", b"nested locks"),
        ("nested/.staging/retained", b"nested staging"),
        ("nested/ordinary.lock", b"nested lock"),
        ("ordinary.lock", b"ordinary lock"),
    ] {
        let file = media.join(path);
        std::fs::create_dir_all(file.parent().expect("fixture parent"))
            .expect("create media fixture parent");
        std::fs::write(file, bytes).expect("write media fixture");
    }
    for path in [".locks/empty", "tmp/empty", "cached/empty"] {
        std::fs::create_dir_all(media.join(path)).expect("create empty media fixture directory");
    }

    let themes = storage_path.join("themes");
    for (path, bytes) in [
        (".locks/held", b"theme lock" as &[u8]),
        (".staging/partial", b"theme partial"),
        ("nested/.locks/retained", b"nested theme locks"),
        ("nested/.staging/retained", b"nested theme staging"),
        ("nested/ordinary.lock", b"nested theme lock"),
    ] {
        let file = themes.join(path);
        std::fs::create_dir_all(file.parent().expect("fixture parent"))
            .expect("create theme fixture parent");
        std::fs::write(file, bytes).expect("write theme fixture");
    }
}

fn assert_runtime_paths_filtered(root: &Path) {
    for path in [
        "media/.locks",
        "media/tmp",
        "themes/.locks",
        "themes/.staging",
    ] {
        assert!(!root.join(path).exists(), "excluded path {path} is absent");
    }
    assert_durable_runtime_lookalikes(root);
}

fn assert_durable_runtime_lookalikes(root: &Path) {
    for (path, expected) in [
        ("media/cached/retained", b"cached" as &[u8]),
        ("media/nested/tmp/retained", b"nested tmp"),
        ("media/nested/.locks/retained", b"nested locks"),
        ("media/nested/.staging/retained", b"nested staging"),
        ("media/nested/ordinary.lock", b"nested lock"),
        ("media/ordinary.lock", b"ordinary lock"),
        ("themes/nested/.locks/retained", b"nested theme locks"),
        ("themes/nested/.staging/retained", b"nested theme staging"),
        ("themes/nested/ordinary.lock", b"nested theme lock"),
    ] {
        assert_eq!(
            std::fs::read(root.join(path)).expect("read retained path"),
            expected
        );
    }
    assert!(root.join("media/cached/empty").is_dir());
}

fn seed_theme_runtime_sentinels(storage_path: &Path) {
    for (path, bytes) in [
        ("themes/.locks/historical", b"target theme lock" as &[u8]),
        ("themes/.staging/historical", b"target theme staging"),
    ] {
        let file = storage_path.join(path);
        std::fs::create_dir_all(file.parent().expect("theme sentinel parent"))
            .expect("create theme sentinel parent");
        std::fs::write(file, bytes).expect("write theme sentinel");
    }
}

fn assert_historical_runtime_restore_state(storage_path: &Path) {
    for path in ["media/.locks/historical", "media/tmp/historical"] {
        assert!(
            !storage_path.join(path).exists(),
            "historical runtime entry {path} is not restored"
        );
    }
    for (path, expected) in [
        ("themes/.locks/historical", b"target theme lock" as &[u8]),
        ("themes/.staging/historical", b"target theme staging"),
    ] {
        assert_eq!(
            std::fs::read(storage_path.join(path)).expect("read target theme sentinel"),
            expected,
            "historical runtime entry {path} does not overwrite target state"
        );
    }
}

fn archive_inventory(path: &Path) -> BTreeSet<String> {
    let file = std::fs::File::open(path).expect("open archive");
    let decoder = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    archive
        .entries()
        .expect("read archive entries")
        .map(|entry| {
            let mut entry = entry.expect("read archive entry");
            let mut ignored = Vec::new();
            entry
                .read_to_end(&mut ignored)
                .expect("read archive entry bytes");
            entry
                .path()
                .expect("read archive entry path")
                .to_string_lossy()
                .trim_start_matches("./")
                .to_owned()
        })
        .collect()
}

fn package_archive(source: &Path, destination: &Path) {
    let file = std::fs::File::create(destination).expect("create archive");
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut archive = tar::Builder::new(encoder);
    archive
        .append_dir_all(".", source)
        .expect("package backup directory");
    archive
        .into_inner()
        .expect("finish archive entries")
        .finish()
        .expect("finish archive");
}

// ADR-0054: runtime filesystem filtering is a public backup/restore contract
// on both backends, including archive transport and prior-backup reuse.
#[apply(backends)]
#[tokio::test]
async fn cli_backup_filters_root_runtime_files_without_discarding_durable_lookalikes(
    #[case] backend: Backend,
) {
    let source = InitializedCommandEnv::new(backend).await;
    write_runtime_backup_fixture(&source.args.storage_path);
    let first_backup = source.base.path().join("backups/2026-10-09-first");
    cmd_backup(
        &source.args,
        BackupMode::Directory,
        Some(first_backup.clone()),
    )
    .await
    .expect("write initial directory backup");
    assert_runtime_paths_filtered(&first_backup);

    // A legacy sibling can contain excluded files, but reuse only links paths
    // visited by the current root-scoped walk.
    for path in [
        "media/.locks/historical",
        "media/tmp/historical",
        "themes/.locks/historical",
        "themes/.staging/historical",
    ] {
        let file = first_backup.join(path);
        std::fs::create_dir_all(file.parent().expect("historical parent"))
            .expect("create historical runtime parent");
        std::fs::write(file, b"historical").expect("write historical runtime file");
    }
    let reused_backup = source.base.path().join("backups/2026-10-09-second");
    cmd_backup(
        &source.args,
        BackupMode::Directory,
        Some(reused_backup.clone()),
    )
    .await
    .expect("write reused directory backup");
    assert_runtime_paths_filtered(&reused_backup);

    let archive_path = source.base.path().join("backup.tar.gz");
    cmd_backup(
        &source.args,
        BackupMode::Archive,
        Some(archive_path.clone()),
    )
    .await
    .expect("write archive backup");
    let inventory = archive_inventory(&archive_path);
    assert!(inventory.iter().all(|path| {
        !matches!(
            path.as_str(),
            "media/.locks" | "media/tmp" | "themes/.locks" | "themes/.staging"
        ) && !path.starts_with("media/.locks/")
            && !path.starts_with("media/tmp/")
            && !path.starts_with("themes/.locks/")
            && !path.starts_with("themes/.staging/")
    }));
    assert!(inventory.contains("media/cached/empty"));
    assert!(inventory.contains("media/nested/tmp/retained"));
    assert!(inventory.contains("media/nested/.locks/retained"));
    assert!(inventory.contains("media/nested/ordinary.lock"));

    let directory_target = InitializedCommandEnv::new(backend).await;
    seed_theme_runtime_sentinels(&directory_target.args.storage_path);
    cmd_restore(&directory_target.args, &first_backup)
        .await
        .expect("restore historical directory backup");
    assert_durable_runtime_lookalikes(&directory_target.args.storage_path);
    assert_historical_runtime_restore_state(&directory_target.args.storage_path);

    let historical_archive = source.base.path().join("historical.tar.gz");
    package_archive(&first_backup, &historical_archive);
    let archive_target = InitializedCommandEnv::new(backend).await;
    seed_theme_runtime_sentinels(&archive_target.args.storage_path);
    cmd_restore(&archive_target.args, &historical_archive)
        .await
        .expect("restore historical archive backup");
    assert_durable_runtime_lookalikes(&archive_target.args.storage_path);
    assert_historical_runtime_restore_state(&archive_target.args.storage_path);
}

#[apply(backends)]
#[tokio::test]
async fn cmd_backup_writes_directory_backup(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let base = &env.base;
    let username: Username = "backupuser".parse().expect("valid username");
    let password: Password = "password123".parse().expect("valid password");
    execute_user_create(&args, &username, Some(password), None, false)
        .await
        .expect("user create");

    let media_path = args.storage_path.join("media");
    std::fs::write(media_path.join("avatar.txt"), "media").expect("write media");

    let backup_path = base.path().join("manual-backup");
    let written_path = cmd_backup(&args, BackupMode::Directory, Some(backup_path.clone()))
        .await
        .expect("backup");

    assert_eq!(written_path, backup_path);
    assert!(written_path.join("manifest.json").is_file());
    assert!(written_path.join("db").join("users.ndjson").is_file());
    assert_eq!(
        std::fs::read_to_string(written_path.join("media").join("avatar.txt")).expect("read media"),
        "media"
    );
}

// Backup command defaults to storage/backups.
#[apply(backends)]
#[tokio::test]
async fn cmd_backup_without_path_writes_under_storage_backups(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let written_path = cmd_backup(&args, BackupMode::Directory, None)
        .await
        .expect("backup");

    assert!(written_path.starts_with(args.storage_path.join("backups")));
    assert!(written_path.join("manifest.json").is_file());
}

// Restore refuses missing backup paths before checking target state.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_refuses_missing_backup_path(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let base = &env.base;
    let err = cmd_restore(&args, &base.path().join("missing"))
        .await
        .expect_err("restore fails");

    assert!(err.to_string().contains("backup path does not exist"));
}

// Restore refuses to run if the media directory contains files.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_refuses_nonempty_media_directory(#[case] backend: Backend) {
    for (path, bytes) in [
        ("file.txt", b"media" as &[u8]),
        (".locks/sentinel", b"lock"),
        ("tmp/sentinel", b"temporary"),
    ] {
        let env = InitializedCommandEnv::new(backend).await;
        let file = env.args.storage_path.join("media").join(path);
        std::fs::create_dir_all(file.parent().expect("media sentinel parent"))
            .expect("create media sentinel parent");
        std::fs::write(&file, bytes).expect("write media sentinel");

        let backup_path = env.base.path().join("backup");
        std::fs::create_dir(&backup_path).expect("backup dir");
        let err = cmd_restore(&env.args, &backup_path)
            .await
            .expect_err("restore fails");

        assert!(err.to_string().contains("non-empty media directory"));
        assert_eq!(
            std::fs::read(&file).expect("read unchanged media sentinel"),
            bytes,
            "restore refusal leaves {path} unchanged"
        );
    }
}

// An empty target passes safety checks and validates the backup layout.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_empty_target_rejects_invalid_backup(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let base = &env.base;
    let backup_path = base.path().join("backup");
    std::fs::create_dir(&backup_path).expect("backup dir");
    let err = cmd_restore(&args, &backup_path)
        .await
        .expect_err("restore fails");

    assert!(err.to_string().contains("missing manifest"));
}

#[apply(backends)]
#[tokio::test]
async fn cmd_restore_session_kind_compatibility_is_closed(#[case] backend: Backend) {
    let source = InitializedCommandEnv::new(backend).await;
    let username: Username = "kindbackup".parse().unwrap();
    execute_user_create(
        &source.args,
        &username,
        Some("password123".parse().unwrap()),
        None,
        false,
    )
    .await
    .unwrap();
    execute_app_password_create(&source.args, &username, &parse_session_label("Browser"))
        .await
        .unwrap();
    let backup_path = source.base.path().join("backup");
    cmd_backup(
        &source.args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .unwrap();
    let path = backup_path.join("db/sessions.ndjson");
    let mut row: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(row["kind"], "machine");
    row["kind"] = serde_json::json!("invalid");
    std::fs::write(&path, format!("{row}\n")).unwrap();
    let target = InitializedCommandEnv::new(backend).await;
    let error = cmd_restore(&target.args, &backup_path)
        .await
        .expect_err("unknown kind is not grandfathered");
    assert!(error.to_string().contains("invalid session kind"));
    let factory =
        open_existing_database(&target.args.db, &storage::StorageRuntimeConfig::default())
            .await
            .unwrap();
    assert!(
        factory
            .users()
            .get_user_by_username(&username)
            .await
            .unwrap()
            .is_none()
    );
    row.as_object_mut().unwrap().remove("kind");
    std::fs::write(&path, format!("{row}\n")).unwrap();
    cmd_restore(&target.args, &backup_path)
        .await
        .expect("absent historical kind restores");
    let user = factory
        .users()
        .get_user_by_username(&username)
        .await
        .unwrap()
        .unwrap();
    let sessions = factory
        .sessions()
        .list_sessions(user.user_id)
        .await
        .unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].kind, storage::SessionKind::Unknown);
    assert_eq!(sessions[0].label, "Browser");
}

// Backup/restore round-trips database records and media.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_restores_directory_backup(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let base = &source_env.base;
    let ids = populate_backup_fixture(&source_args).await;

    let backup_path = base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");
    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let outcome = cmd_restore(&target_args, &backup_path)
        .await
        .expect("restore");
    assert!(
        outcome.validation_report.is_empty(),
        "canonical encoded media.filename should not report validation issues: {:?}",
        outcome.validation_report.issues()
    );

    assert_backup_fixture_restored(&target_args, &ids).await;
}

/// Runs everything `serve` does before accepting traffic, then stops it.
async fn serve_once(args: &StorageArgs) {
    let (telemetry, _) = default_host_config();
    let prepared = prepare_server(
        args,
        &"127.0.0.1:0".parse().expect("loopback socket address"),
        true,
        &telemetry,
        false,
        None,
    )
    .await
    .expect("initialized database prepares a server");
    // Restore needs the startup lock this owns.
    drop(prepared);
}

/// Initializes a target that `serve` has run on but that holds no user data.
async fn served_target(backend: Backend) -> InitializedCommandEnv {
    let target = InitializedCommandEnv::new(backend).await;
    serve_once(&target.args).await;
    target
}

// A host whose service started at boot is still a fresh restore target.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_accepts_served_target_without_user_data(#[case] backend: Backend) {
    let source = InitializedCommandEnv::new(backend).await;
    let ids = populate_backup_fixture(&source.args).await;
    let backup_path = source.base.path().join("backup");
    cmd_backup(
        &source.args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let target = served_target(backend).await;
    cmd_restore(&target.args, &backup_path)
        .await
        .expect("restore onto a served target");

    assert_backup_fixture_restored(&target.args, &ids).await;
    serve_once(&target.args).await;
}

// The target's own completed refresh says nothing about the Posts it restores.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_refreshes_stale_posts_on_served_target(#[case] backend: Backend) {
    let source = InitializedCommandEnv::new(backend).await;
    seed_stale_post(&source.args.db).await;
    let backup_path = source.base.path().join("backup");
    cmd_backup(
        &source.args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let target = served_target(backend).await;
    // A target that once held Posts has also moved its cursor past these IDs.
    execute_statements(
        &target.args.db,
        &["UPDATE post_projection_refresh_progress SET cursor_post_id = 1000"],
    )
    .await;
    cmd_restore(&target.args, &backup_path)
        .await
        .expect("restore onto a served target");
    let (_, restored) = pending_rebuild_and_rendered_html(&target.args.db).await;
    assert_eq!(
        restored, "<p>A---B...</p>",
        "restore itself does not render"
    );

    serve_once(&target.args).await;
    let (_, refreshed) = pending_rebuild_and_rendered_html(&target.args.db).await;
    assert!(
        refreshed.contains("A—B…"),
        "the next serve start refreshes the restored Post: {refreshed}"
    );
}

async fn assert_restore_refuses_database(target: &InitializedCommandEnv) {
    let backup_path = target.base.path().join("backup");
    std::fs::create_dir(&backup_path).expect("backup dir");
    let error = cmd_restore(&target.args, &backup_path)
        .await
        .expect_err("restore fails");
    assert!(
        error.to_string().contains("non-empty database"),
        "{error:#}"
    );
}

// Restore refuses to run if the target database is populated.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_refuses_served_target_with_user(#[case] backend: Backend) {
    let target = served_target(backend).await;
    execute_user_create(
        &target.args,
        &"restoreuser".parse().expect("valid username"),
        Some("password123".parse().expect("valid password")),
        None,
        false,
    )
    .await
    .expect("user create");

    assert_restore_refuses_database(&target).await;
}

#[apply(backends)]
#[tokio::test]
async fn cmd_restore_refuses_served_target_with_site_config(#[case] backend: Backend) {
    let target = served_target(backend).await;
    execute_command(Commands::SiteConfig {
        action: SiteConfigAction::Set {
            storage: target.args.clone(),
            key: SiteConfigKey::SiteTitle,
            value: "Configured".to_owned(),
        },
    })
    .await
    .expect("set site title");

    assert_restore_refuses_database(&target).await;
}

// Custom content shares an exempt table with the built-in themes, so removing
// its theme must not make the target look fresh while content is retained.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_refuses_served_target_with_retained_custom_theme(#[case] backend: Backend) {
    let target = served_target(backend).await;
    let factory =
        open_existing_database(&target.args.db, &storage::StorageRuntimeConfig::default())
            .await
            .expect("open target");
    let compiled = compiled_theme_fixture();
    let theme_id = create_site_theme(factory.themes(), factory.write_scope(), &compiled).await;
    let now = jiff::Timestamp::now().as_second();
    let published = ThemeAssetManager::new(
        factory.themes(),
        factory.write_scope(),
        Arc::new(target.args.storage_path.clone()),
    )
    .publish(
        ThemeOwner::Site,
        theme_id,
        &compiled,
        theme_quota_limits(i64::MAX),
        now,
    )
    .await
    .expect("publish custom theme");
    confirmed(published);
    let themes = factory.themes();
    let removed = factory
        .write_scope()
        .run(move |transaction| {
            Box::pin(async move {
                themes
                    .remove_theme(
                        transaction,
                        ThemeOwner::Site,
                        theme_id,
                        now + storage::THEME_CONTENT_RETENTION_SECONDS,
                    )
                    .await
            })
        })
        .await
        .expect("remove custom theme");
    confirmed(removed);
    // The owner's quota row also blocks restore; leave only the content charges.
    execute_statements(&target.args.db, &["DELETE FROM theme_owner_quotas"]).await;

    assert_restore_refuses_database(&target).await;
}

#[apply(backends)]
#[tokio::test]
async fn cmd_restore_propagates_theme_placement_failure_before_database_import(
    #[case] backend: Backend,
) {
    let source = InitializedCommandEnv::new(backend).await;
    populate_backup_fixture(&source.args).await;
    let backup_path = source.base.path().join("backup");
    cmd_backup(
        &source.args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let target = InitializedCommandEnv::new(backend).await;
    let theme_path = target.args.storage_path.join("themes");
    std::fs::write(&theme_path, b"target theme obstruction").expect("write theme obstruction");
    let error = cmd_restore(&target.args, &backup_path)
        .await
        .expect_err("theme placement fails");

    assert!(matches!(
        error.downcast_ref::<BackupError>(),
        Some(BackupError::Io(_))
    ));
    assert_eq!(
        std::fs::read(&theme_path).expect("read unchanged theme obstruction"),
        b"target theme obstruction"
    );
    assert_target_unmodified(&target.args).await;
}

#[apply(backends)]
#[tokio::test]
async fn cmd_restore_propagates_media_placement_failure_after_database_import(
    #[case] backend: Backend,
) {
    let source = InitializedCommandEnv::new(backend).await;
    populate_backup_fixture(&source.args).await;
    let backup_path = source.base.path().join("backup");
    cmd_backup(
        &source.args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let target = InitializedCommandEnv::new(backend).await;
    let media_path = target.args.storage_path.join("media").join("avatar.txt");
    std::fs::create_dir(&media_path).expect("create empty media obstruction");
    let error = cmd_restore(&target.args, &backup_path)
        .await
        .expect_err("media placement fails");

    assert!(matches!(
        error.downcast_ref::<BackupError>(),
        Some(BackupError::Io(_))
    ));
    assert!(media_path.is_dir(), "media obstruction remains a directory");
    assert!(
        std::fs::read_dir(&media_path)
            .expect("read media obstruction")
            .next()
            .is_none(),
        "media obstruction is unchanged"
    );
    let factory =
        open_existing_database(&target.args.db, &storage::StorageRuntimeConfig::default())
            .await
            .expect("open target after media placement failure");
    let username: Username = "backupuser".parse().expect("fixture username");
    assert!(
        factory
            .users()
            .get_user_by_username(&username)
            .await
            .expect("read imported user")
            .is_some(),
        "database import completes before Media placement"
    );
}

// Legacy manifests predate format_version but are format 1 by definition.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_accepts_manifest_without_format_version(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let base = &source_env.base;
    let ids = populate_backup_fixture(&source_args).await;
    let backup_path = base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let manifest_path = backup_path.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    assert!(
        manifest
            .as_object_mut()
            .expect("manifest object")
            .remove("format_version")
            .is_some(),
        "new exports include their format version"
    );
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).expect("serialize legacy manifest"),
    )
    .expect("write legacy manifest");

    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let outcome = cmd_restore(&target_args, &backup_path)
        .await
        .expect("restore legacy format");
    assert!(
        outcome.validation_report.is_empty(),
        "legacy manifest should not report validation issues: {:?}",
        outcome.validation_report.issues()
    );
    assert_backup_fixture_restored(&target_args, &ids).await;
}

#[apply(backends)]
#[tokio::test]
async fn cmd_restore_ignores_older_and_newer_package_versions(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let base = &source_env.base;
    let ids = populate_backup_fixture(&source_args).await;
    let backup_path = base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let manifest_path = backup_path.join("manifest.json");
    let mut manifest: BackupManifest =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    for version in ["0.0.1", "999.0.0"] {
        manifest.version = version.to_owned();
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
        )
        .expect("write manifest");

        let target_env = InitializedCommandEnv::new(backend).await;
        let target_args = target_env.args;
        let outcome = cmd_restore(&target_args, &backup_path)
            .await
            .expect("restore package-version-compatible backup");
        assert!(
            outcome.validation_report.is_empty(),
            "package version {version} should not report validation issues: {:?}",
            outcome.validation_report.issues()
        );
        assert_backup_fixture_restored(&target_args, &ids).await;
    }
}

#[apply(backends)]
#[tokio::test]
async fn cmd_restore_rejects_unsupported_format_before_mutating_target(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let base = &source_env.base;
    populate_backup_fixture(&source_args).await;
    let backup_path = base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let manifest_path = backup_path.join("manifest.json");
    let mut manifest: BackupManifest =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    manifest.format_version = 4;
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");

    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let error = cmd_restore(&target_args, &backup_path)
        .await
        .expect_err("unsupported format must be rejected");
    assert!(matches!(
        error.downcast_ref::<BackupError>(),
        Some(BackupError::UnsupportedFormatVersion {
            backup_version: 4,
            current_version: 3
        })
    ));
    assert_target_unmodified(&target_args).await;
}

#[apply(backends)]
#[tokio::test]
async fn cmd_restore_classifies_malformed_format_as_invalid_backup(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let base = &source_env.base;
    populate_backup_fixture(&source_args).await;
    let backup_path = base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let manifest_path = backup_path.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    manifest["format_version"] = serde_json::json!("1");
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).expect("serialize malformed manifest"),
    )
    .expect("write malformed manifest");

    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let error = cmd_restore(&target_args, &backup_path)
        .await
        .expect_err("malformed format version must be rejected");
    assert!(matches!(
        error.downcast_ref::<BackupError>(),
        Some(BackupError::InvalidBackup(_))
    ));
    assert_target_unmodified(&target_args).await;
}

#[apply(backends)]
#[tokio::test]
async fn cmd_restore_reports_invalid_content_license_and_typed_reads_fail_closed(
    #[case] backend: Backend,
) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let ids = populate_backup_fixture(&source_args).await;
    let backup_path = source_env.base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let user_config_path = backup_path.join("db/user_config.ndjson");
    let rewritten = std::fs::read_to_string(&user_config_path)
        .expect("read user config backup rows")
        .lines()
        .map(|line| {
            let mut row: serde_json::Value =
                serde_json::from_str(line).expect("parse user config backup row");
            if row["key"] == "content.license" {
                row["value"] = serde_json::json!("MIT");
            }
            serde_json::to_string(&row).expect("serialize user config backup row")
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&user_config_path, format!("{rewritten}\n"))
        .expect("write invalid content license backup row");

    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let outcome = cmd_restore(&target_args, &backup_path)
        .await
        .expect("restore validates malformed content license");
    assert!(outcome.validation_report.issues().iter().any(|issue| {
        issue.table == "user_config"
            && issue.column == "value"
            && issue.value_class == "user config value"
    }));
    let factory =
        open_existing_database(&target_args.db, &storage::StorageRuntimeConfig::default())
            .await
            .expect("open restored database");
    assert!(
        factory
            .user_config()
            .get_content_license(ids.author)
            .await
            .is_err()
    );
}

#[apply(backends)]
#[tokio::test]
async fn cmd_restore_reports_invalid_rendered_title_and_typed_reads_reject_it(
    #[case] backend: Backend,
) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let ids = populate_backup_fixture(&source_args).await;
    seed_backup_revision(&source_args, ids.public_post, ids.author, "backup-revision").await;
    let backup_path = source_env.base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");
    let posts_path = backup_path.join("db/posts.ndjson");
    let public_id = serde_json::to_value(ids.public_post).expect("serialize public post id");
    let rewritten = std::fs::read_to_string(&posts_path)
        .expect("read post backup rows")
        .lines()
        .map(|line| {
            let mut row: serde_json::Value =
                serde_json::from_str(line).expect("parse post backup row");
            if row["post_id"] == public_id {
                row["rendered_title"] = serde_json::json!("<script>untrusted</script>");
            }
            serde_json::to_string(&row).expect("serialize post backup row")
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&posts_path, format!("{rewritten}\n")).expect("write invalid post backup rows");
    let revisions_path = backup_path.join("db/post_revisions.ndjson");
    let rewritten = std::fs::read_to_string(&revisions_path)
        .expect("read revision backup rows")
        .lines()
        .map(|line| {
            let mut row: serde_json::Value =
                serde_json::from_str(line).expect("parse revision backup row");
            row["rendered_title"] = serde_json::json!("<script>untrusted</script>");
            serde_json::to_string(&row).expect("serialize revision backup row")
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&revisions_path, format!("{rewritten}\n"))
        .expect("write invalid revision backup rows");

    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let outcome = cmd_restore(&target_args, &backup_path)
        .await
        .expect("ADR-0174 restore reports typed Rendered Title diagnostics");
    for table in ["posts", "post_revisions"] {
        assert!(outcome.validation_report.issues().iter().any(|issue| {
            issue.table == table
                && issue.column == "rendered_title"
                && issue.value_class == "rendered post title"
        }));
    }
    let factory =
        open_existing_database(&target_args.db, &storage::StorageRuntimeConfig::default())
            .await
            .expect("open restored database");
    let error = factory
        .posts()
        .get_post_by_id(ids.public_post, &ViewerIdentity::local(ids.author))
        .await
        .expect_err("invalid Rendered Title bytes must fail typed current reads");
    assert!(matches!(
        error,
        sqlx::Error::ColumnDecode { .. } | sqlx::Error::Decode(_)
    ));
    let revision = factory
        .posts()
        .list_post_revision_history(ids.author, ids.public_post, None, PageSize::default())
        .await
        .expect("list restored revision metadata")
        .expect("restored revision history")
        .revisions
        .into_iter()
        .next()
        .expect("restored revision");
    let error = factory
        .posts()
        .get_post_revision_detail(ids.author, ids.public_post, revision.revision_id)
        .await
        .expect_err("invalid Rendered Title bytes must fail typed revision detail reads");
    assert!(matches!(
        error,
        sqlx::Error::ColumnDecode { .. } | sqlx::Error::Decode(_)
    ));
}

async fn seed_backup_revision(
    args: &StorageArgs,
    post_id: common::ids::PostId,
    author: common::ids::UserId,
    slug: &str,
) {
    let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("open backup fixture database");
    let posts = factory.posts();
    let input = UpdateRawPost::new(slug).title(slug).build();
    confirmed(
        factory
            .write_scope()
            .run(move |transaction| {
                Box::pin(async move {
                    posts
                        .update_post(
                            transaction,
                            post_id,
                            author,
                            &input,
                            &ProvenLocalMediaRefs::default(),
                        )
                        .await
                })
            })
            .await
            .expect("create backup fixture revision"),
    );
}

// Give independent structural mismatches their own budget on disk-backed,
// instrumented runs without relaxing the restore assertions or durability.
#[apply(backends_matrix)]
#[case::post_title("posts", "title")]
#[case::post_rendered_title("posts", "rendered_title")]
#[case::revision_title("post_revisions", "title")]
#[case::revision_rendered_title("post_revisions", "rendered_title")]
#[tokio::test]
async fn cmd_restore_reports_rendered_title_presence_mismatches(
    backend: Backend,
    #[case] table: &str,
    #[case] null_column: &str,
) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let ids = populate_backup_fixture(&source_args).await;
    seed_backup_revision(
        &source_args,
        ids.public_post,
        ids.author,
        "presence-revision",
    )
    .await;
    let backup_path = source_env.base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");
    let path = backup_path.join("db").join(format!("{table}.ndjson"));
    let rewritten = std::fs::read_to_string(&path)
        .expect("read backup rows")
        .lines()
        .enumerate()
        .map(|(index, line)| {
            let mut row: serde_json::Value = serde_json::from_str(line).expect("parse backup row");
            if index == 0 {
                row[null_column] = serde_json::Value::Null;
            }
            serde_json::to_string(&row).expect("serialize backup row")
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&path, format!("{rewritten}\n")).expect("write mismatch backup row");

    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let error = cmd_restore(&target_args, &backup_path)
        .await
        .expect_err("presence mismatch must fail structurally before restore");
    assert!(matches!(
        error.downcast_ref::<BackupError>(),
        Some(BackupError::InvalidBackup(message))
            if message.contains(table) && message.contains("rendered_title")
    ));
    assert_target_unmodified(&target_args).await;
}

#[apply(backends)]
#[tokio::test]
async fn cmd_restore_reports_invalid_media_filename_from_differing_package_version(
    #[case] backend: Backend,
) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let base = &source_env.base;
    populate_backup_fixture(&source_args).await;

    let backup_path = base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");
    let manifest_path = backup_path.join("manifest.json");
    let mut manifest: BackupManifest =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    manifest.version = "999.0.0".to_owned();
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");
    rewrite_media_filename_in_backup(&backup_path, "my photo.jpg");
    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let outcome = cmd_restore(&target_args, &backup_path)
        .await
        .expect("restore with diagnostics");
    assert!(
        outcome.validation_report.issues().iter().any(|issue| {
            issue.table == "media"
                && issue.column == "filename"
                && issue.value_class == "filename"
                && issue.reason.contains("canonical percent-encoded")
        }),
        "restore report should name media.filename canonicity: {:?}",
        outcome.validation_report.issues()
    );
    assert!(
        raw_media_filename_exists(&target_args.db, "my photo.jpg").await,
        "invalid backup media row should still be restored"
    );
    assert_eq!(
        std::fs::read_to_string(target_args.storage_path.join("media").join("avatar.txt"))
            .expect("read restored media"),
        "media"
    );
}

// #857 / ADR-0054: restore re-enters through the live schema, so a zero-length
// subscriber reference is a uniform constraint violation and the import stays
// transactional on both backends.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_rejects_zero_length_subscriber_ref(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let base = &source_env.base;
    populate_backup_fixture(&source_args).await;

    let backup_path = base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    let subscriptions = backup_path.join("db").join("subscriptions.ndjson");
    let mut rows = std::fs::read_to_string(&subscriptions)
        .expect("read exported subscriptions")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(line)
                .expect("parse exported subscription")
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1, "fixture exports one subscription");
    rows[0].insert(
        "subscriber_ref".to_owned(),
        serde_json::Value::String(String::new()),
    );
    let corrupted = rows
        .iter()
        .map(|row| serde_json::to_string(row).expect("serialize corrupted subscription"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(&subscriptions, corrupted).expect("write corrupted subscriptions");
    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let error = cmd_restore(&target_args, &backup_path)
        .await
        .expect_err("restore rejects a zero-length subscriber reference");
    assert!(
        matches!(
            error.downcast_ref::<BackupError>(),
            Some(BackupError::ConstraintViolation(_))
        ),
        "expected BackupError::ConstraintViolation, got: {error:#}"
    );
    assert_target_unmodified(&target_args).await;
}

// #136: a backup with a dangling foreign key is rejected uniformly (DEC-C) —
// ConstraintViolation + target unmodified, on both backends.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_rejects_dangling_foreign_key(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let base = &source_env.base;
    let ids = populate_backup_fixture(&source_args).await;

    let backup_path = base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    // Append a post_tags row referencing a nonexistent tag_id → dangling FK. The row
    // MUST carry every column of the real exported row (post_id, tag_id, and the
    // NOT NULL tag_display) — import_table derives its column set from the first row
    // and rejects a row missing a column with InvalidBackup *before* inserting, which
    // would mask the FK violation.
    let post_tags = backup_path.join("db").join("post_tags.ndjson");
    let mut contents = std::fs::read_to_string(&post_tags).expect("read post_tags");
    writeln!(
        contents,
        "{{\"post_id\":{},\"tag_id\":999999,\"tag_display\":\"Dangling\"}}",
        ids.public_post
    )
    .expect("append dangling row");
    std::fs::write(&post_tags, contents).expect("write tampered post_tags");
    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let err = cmd_restore(&target_args, &backup_path)
        .await
        .expect_err("restore rejects dangling FK");
    assert!(
        err.to_string().contains("failed constraint validation"),
        "expected ConstraintViolation, got: {err}"
    );

    // Rollback: nothing from the backup landed in the target.
    assert_target_unmodified(&target_args).await;
}

// #136: a backup with a malformed row is rejected and rolls back cleanly on both backends.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_rolls_back_on_malformed_row(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let base = &source_env.base;
    populate_backup_fixture(&source_args).await;

    let backup_path = base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    // Corrupt a NON-first table (posts, export index 6) with a non-object row, so an
    // earlier table (users, index 1) is inserted before the read fails — proving the
    // transaction rolls the earlier inserts back.
    let posts = backup_path.join("db").join("posts.ndjson");
    let mut contents = std::fs::read_to_string(&posts).expect("read posts");
    contents.push_str("[1, 2, 3]\n");
    std::fs::write(&posts, contents).expect("write tampered posts");
    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let err = cmd_restore(&target_args, &backup_path)
        .await
        .expect_err("restore rejects malformed row");
    assert!(
        err.to_string().contains("non-object row"),
        "expected InvalidBackup, got: {err}"
    );

    assert_target_unmodified(&target_args).await;
}

// #136: a backup missing its db/ directory is rejected (InvalidBackup) on both backends.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_rejects_missing_db_directory(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let base = &source_env.base;
    populate_backup_fixture(&source_args).await;

    let backup_path = base.path().join("backup");
    cmd_backup(
        &source_args,
        BackupMode::Directory,
        Some(backup_path.clone()),
    )
    .await
    .expect("backup");

    std::fs::remove_dir_all(backup_path.join("db")).expect("remove db dir");
    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    let err = cmd_restore(&target_args, &backup_path)
        .await
        .expect_err("restore rejects missing db dir");
    assert!(
        err.to_string().contains("missing db directory"),
        "expected InvalidBackup, got: {err}"
    );
}

// #136: backup/restore round-trips in Archive mode on both backends.
#[apply(backends)]
#[tokio::test]
async fn cmd_restore_restores_archive_backup(#[case] backend: Backend) {
    let source_env = InitializedCommandEnv::new(backend).await;
    let source_args = source_env.args;
    let base = &source_env.base;
    let ids = populate_backup_fixture(&source_args).await;

    let archive_path = base.path().join("backup.tar.gz");
    cmd_backup(
        &source_args,
        BackupMode::Archive,
        Some(archive_path.clone()),
    )
    .await
    .expect("backup");
    assert!(archive_path.is_file(), "archive backup is a single file");
    let target_env = InitializedCommandEnv::new(backend).await;
    let target_args = target_env.args;
    cmd_restore(&target_args, &archive_path)
        .await
        .expect("restore");

    assert_backup_fixture_restored(&target_args, &ids).await;
}

#[apply(backends)]
#[tokio::test]
async fn cmd_smtp_test_fails_when_not_initialized(#[case] backend: Backend) {
    let base = TempDir::new().expect("temp dir");
    let args = uninitialized_storage_args(backend, &base);

    let result = execute_smtp_test(&args, &parse_email("alice@example.com")).await;
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("jaunder init"),
        "expected error to mention 'jaunder init', got: {msg}"
    );
}

#[apply(backends)]
#[tokio::test]
async fn cmd_smtp_test_fails_when_smtp_not_configured(#[case] backend: Backend) {
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let result = execute_smtp_test(&args, &parse_email("alice@example.com")).await;
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("SMTP is not configured"),
        "expected 'SMTP is not configured', got: {msg}"
    );
}

#[apply(backends)]
#[tokio::test]
async fn cmd_smtp_test_succeeds_with_mock_server(#[case] backend: Backend) {
    let server = PlainSmtpFixture::start().await;
    let env = InitializedCommandEnv::new(backend).await;
    let args = env.args;
    let factory = open_existing_database(&args.db, &storage::StorageRuntimeConfig::default())
        .await
        .expect("open db");
    crate::helpers::set_site_config(
        factory.site_config(),
        factory.write_scope(),
        SiteConfigKey::SmtpHost,
        PlainSmtpFixture::host(),
    )
    .await
    .expect("set host");
    crate::helpers::set_site_config(
        factory.site_config(),
        factory.write_scope(),
        SiteConfigKey::SmtpPort,
        &server.port().to_string(),
    )
    .await
    .expect("set port");
    crate::helpers::set_site_config(
        factory.site_config(),
        factory.write_scope(),
        SiteConfigKey::SmtpTlsMode,
        "plain",
    )
    .await
    .expect("set tls_mode");
    crate::helpers::set_site_config(
        factory.site_config(),
        factory.write_scope(),
        SiteConfigKey::SmtpSender,
        "noreply@example.com",
    )
    .await
    .expect("set sender");
    crate::helpers::set_site_config(
        factory.site_config(),
        factory.write_scope(),
        SiteConfigKey::SmtpUsername,
        "user",
    )
    .await
    .expect("set username");
    crate::helpers::set_site_config(
        factory.site_config(),
        factory.write_scope(),
        SiteConfigKey::SmtpPassword,
        "password",
    )
    .await
    .expect("set password");

    execute_smtp_test(&args, &parse_email("alice@example.com"))
        .await
        .expect("smtp test should succeed");

    server.assert_recipient("alice@example.com").await;
}
