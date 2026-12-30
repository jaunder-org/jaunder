use std::path::Path;

use anyhow::{Result, anyhow, bail};
use clap::Parser;
use host::image_privacy::{Claim, WORKER_ARGUMENT, run_worker};
use jaunder::cli::Cli;

fn inherited(name: &str) -> Result<Option<String>, std::env::VarError> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error),
    }
}

fn telemetry_config(verbose: bool) -> host::telemetry::TelemetryConfig {
    host::telemetry::TelemetryConfig::from_raw(
        verbose,
        host::telemetry::TelemetryRawConfig {
            log_filter: inherited("JAUNDER_LOG_FILTER"),
            rust_log: inherited("RUST_LOG"),
            log_format: inherited("JAUNDER_LOG_FORMAT"),
            jaunder_otlp_endpoint: inherited("JAUNDER_OTEL_EXPORTER_OTLP_ENDPOINT"),
            otlp_endpoint: inherited("OTEL_EXPORTER_OTLP_ENDPOINT"),
            slow_op_ms: inherited("JAUNDER_SLOW_OP_MS"),
            e2e_seed_process: inherited("JAUNDER_E2E_SEED_PROCESS"),
        },
    )
}

#[tokio::main]
async fn main() -> Result<()> {
    // Only the metadata-only worker may precede the cheap-KDF guard. This mode
    // cannot open application storage, authenticate, serve HTTP or start logging.
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if arguments.first().is_some_and(|arg| arg == WORKER_ARGUMENT) {
        if arguments.len() != 3 {
            bail!("invalid private image worker invocation");
        }
        let claim = arguments[2]
            .to_str()
            .and_then(Claim::from_arg)
            .ok_or_else(|| anyhow!("invalid worker claim"))?;
        if !run_worker(Path::new(&arguments[1]), claim)? {
            std::process::exit(1);
        }
        return Ok(());
    }
    // Fail-closed: a production binary must never link host password hashing
    // with cheap test KDF parameters. Feature isolation keeps this false in
    // production; if it is ever true, refuse to start rather than hash weakly.
    if host::CHEAP_KDF_ENABLED {
        eprintln!(
            "FATAL: jaunder built with cheap-kdf (test-only password hashing); refusing to start"
        );
        std::process::exit(1);
    } // cov:ignore: process::exit(1) diverges before this compiler-inserted closing edge.
    // cov:ignore-start: Host test binaries exit at the cheap-KDF guard before CLI parsing can run.
    let cli =
        Cli::try_parse_inherited_from(std::env::args_os()).unwrap_or_else(|error| error.exit());
    run(cli).await
    // cov:ignore-stop
}

/// Executes the application logic based on the provided CLI arguments.
///
/// # Errors
///
/// Returns an error if the command execution fails.
pub async fn run(cli: Cli) -> Result<()> {
    let Some(command) = cli.command else {
        // `jaunder` with no subcommand is not runnable — re-parse to trigger
        // clap's built-in help/usage, which prints and exits.
        // cov:ignore-start: Clap prints help and exits the process instead of returning from this parse.
        Cli::parse_from(["jaunder", "--help"]);
        // cov:ignore-stop
        unreachable!("Cli::parse_from([\"jaunder\", \"--help\"]) prints help and exits the process")
    };
    let telemetry = telemetry_config(cli.verbose);
    if command.is_serve() {
        let capture =
            host::capture::CaptureDirectory::from_raw(std::env::var_os(host::capture::DIR_ENV))?;
        let diag_path = capture
            .as_ref()
            .map(|directory| directory.path(host::capture::Stream::Diag));
        let capture_paths = capture.map(|directory| jaunder::commands::ServeCapturePaths {
            mail: directory.path(host::capture::Stream::Mail),
            websub: directory.path(host::capture::Stream::WebSub),
        });
        let telemetry_guard = jaunder::observability::init_server_tracing(&telemetry, diag_path);
        command
            .execute(
                &telemetry,
                telemetry_guard.otel_tracing_enabled(),
                capture_paths,
            )
            .await
            .map(drop)
    } else {
        let telemetry_guard = host::telemetry::init_tracing(&telemetry);
        command
            .execute(&telemetry, telemetry_guard.otel_tracing_enabled(), None)
            .await
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Error;
    use common::test_support::{parse_email, parse_session_label};
    use host::config_key::SiteConfigKey;
    use jaunder::cli::{
        Cli, CliBackupMode, Commands, PgBootstrapArgs, SiteConfigAction, StorageArgs,
    };
    use jaunder::listener::BindAddress;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt as _;
    use tempfile::TempDir;

    #[test]
    fn subprocess_preserves_inherited_local_log_policy() {
        use host::test_support::telemetry::{LOCAL_LOG_CHILD, local_log_scenarios};
        if let Some(scenario) = std::env::var_os(LOCAL_LOG_CHILD) {
            let config = telemetry_config(true);
            assert_eq!(
                config.local_log_filter().to_string(),
                if scenario == "override" {
                    "warn"
                } else {
                    "off"
                }
            );
            return;
        }
        let executable = std::env::current_exe().expect("test binary");
        for scenario in local_log_scenarios() {
            let output = scenario
                .command(&executable)
                .output()
                .expect("configuration child");
            let diagnostic = child_diagnostic(&output.stderr);
            assert!(output.status.success(), "{}: {diagnostic}", scenario.name);
            assert!(diagnostic.is_empty(), "{diagnostic}");
        }
    }

    fn child_diagnostic(output: &[u8]) -> String {
        String::from_utf8_lossy(output).into_owned()
    }

    fn test_storage_args(base: &TempDir) -> StorageArgs {
        StorageArgs {
            storage_path: base.path().join("storage"),
            db: format!("sqlite:{}", base.path().join("test.db").display())
                .parse()
                .unwrap(),
        }
    }
    fn test_cli(command: Commands) -> Cli {
        Cli {
            command: Some(command),
            verbose: false,
        }
    }

    async fn initialized_storage(base: &TempDir) -> StorageArgs {
        let storage = test_storage_args(base);
        run(test_cli(Commands::Init {
            storage: storage.clone(),
            skip_if_exists: false,
        }))
        .await
        .unwrap();
        storage
    }

    #[tokio::test]
    async fn run_init_triggers_tracing() {
        let base = TempDir::new().unwrap();
        let cli = Cli {
            command: Some(Commands::Init {
                storage: test_storage_args(&base),
                skip_if_exists: false,
            }),
            verbose: true,
        };
        run(cli).await.unwrap();
    }

    #[tokio::test]
    async fn run_user_create() {
        let base = TempDir::new().unwrap();
        let storage = initialized_storage(&base).await;

        let cli = test_cli(Commands::UserCreate {
            storage,
            username: "alice".parse().unwrap(),
            password: Some(host::test_support::parse_password("password123")),
            display_name: None,
            operator: false,
        });
        run(cli).await.unwrap();
    }

    #[tokio::test]
    async fn run_user_invite() {
        let base = TempDir::new().unwrap();
        let storage = initialized_storage(&base).await;
        run(test_cli(Commands::SiteConfig {
            action: SiteConfigAction::Set {
                storage: storage.clone(),
                key: SiteConfigKey::SiteRegistrationPolicy,
                value: "operator_invites".to_string(),
            },
        }))
        .await
        .expect("enable operator-issued invitations");

        let cli = test_cli(Commands::UserInvite {
            storage,
            expires_in: None,
        });
        run(cli).await.unwrap();
    }

    #[tokio::test]
    async fn run_site_config_set_get_list_unset_dispatch() {
        let base = TempDir::new().unwrap();
        let storage = initialized_storage(&base).await;

        // set dispatches and upserts through the real storage path.
        run(test_cli(Commands::SiteConfig {
            action: SiteConfigAction::Set {
                storage: storage.clone(),
                key: SiteConfigKey::SiteRegistrationPolicy,
                value: "open".to_string(),
            },
        }))
        .await
        .unwrap();

        // get of a set key dispatches and succeeds.
        run(test_cli(Commands::SiteConfig {
            action: SiteConfigAction::Get {
                storage: storage.clone(),
                key: SiteConfigKey::SiteRegistrationPolicy,
            },
        }))
        .await
        .expect("get of a set key succeeds");

        // get of an unset key dispatches and errors (→ non-zero exit). Every key is a
        // registry variant, so "unset" means "no row written", not "not a key".
        let missing = run(test_cli(Commands::SiteConfig {
            action: SiteConfigAction::Get {
                storage: storage.clone(),
                key: SiteConfigKey::SiteTitle,
            },
        }))
        .await;
        assert!(missing.is_err(), "get of an unset key must error");

        // list dispatches and succeeds.
        run(test_cli(Commands::SiteConfig {
            action: SiteConfigAction::List {
                storage: storage.clone(),
            },
        }))
        .await
        .expect("list succeeds");

        // unset of a present key dispatches and removes it (the removed branch).
        run(test_cli(Commands::SiteConfig {
            action: SiteConfigAction::Unset {
                storage: storage.clone(),
                key: SiteConfigKey::SiteRegistrationPolicy,
            },
        }))
        .await
        .expect("unset of a present key succeeds");

        // get now errors: the key is gone.
        let after_unset = run(test_cli(Commands::SiteConfig {
            action: SiteConfigAction::Get {
                storage: storage.clone(),
                key: SiteConfigKey::SiteRegistrationPolicy,
            },
        }))
        .await;
        assert!(after_unset.is_err(), "unset key must read as unset");

        // unset of an absent key is an idempotent no-op (the no-op branch).
        run(test_cli(Commands::SiteConfig {
            action: SiteConfigAction::Unset {
                storage,
                key: SiteConfigKey::SiteRegistrationPolicy,
            },
        }))
        .await
        .expect("unset of an absent key is a no-op success");
    }

    #[test]
    fn run_site_config_ignores_broken_capture_configuration() {
        const CHILD: &str = "JAUNDER_TEST_SITE_CONFIG_TELEMETRY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let base = TempDir::new().expect("db dir");
            tokio::runtime::Runtime::new()
                .expect("runtime")
                .block_on(async {
                    let storage = initialized_storage(&base).await;
                    run(test_cli(Commands::SiteConfig {
                        action: SiteConfigAction::Set {
                            storage,
                            key: SiteConfigKey::SiteRegistrationPolicy,
                            value: "open".to_string(),
                        },
                    }))
                    .await
                    .expect("site-config set");
                });
            println!("MAIN_TEST_CHILD_COMPLETED");
            return;
        }

        let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "tests::run_site_config_ignores_broken_capture_configuration",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env(
                host::capture::DIR_ENV,
                std::ffi::OsString::from_vec(vec![0xff]),
            )
            .env(
                "JAUNDER_LOG_FILTER",
                std::ffi::OsString::from_vec(vec![0xff]),
            )
            .env(
                "JAUNDER_OTEL_EXPORTER_OTLP_ENDPOINT",
                "not a valid endpoint",
            )
            .output()
            .expect("run isolated root-wiring test");
        let stderr = child_diagnostic(&output.stderr);
        let stdout = child_diagnostic(&output.stdout);
        let success_message = format!("child status: {}; stderr: {stderr}", output.status);
        let projection_message = format!("child did not complete root wiring: {stdout}");
        assert!(output.status.success(), "{success_message}");
        assert!(
            stdout.contains("MAIN_TEST_CHILD_COMPLETED"),
            "{projection_message}"
        );
    }
    #[cfg(unix)]
    #[test]
    fn run_resolves_capture_only_for_serve_and_fails_fast_when_configured() {
        const CHILD: &str = "JAUNDER_TEST_SERVE_CAPTURE_CHILD";
        if let Some(scenario) = std::env::var_os(CHILD) {
            let base = TempDir::new().expect("storage dir");
            let storage = test_storage_args(&base);
            let result = tokio::runtime::Runtime::new()
                .expect("runtime")
                .block_on(run(test_cli(Commands::Serve {
                    storage,
                    bind: "127.0.0.1:0".parse().expect("bind"),
                    environment: jaunder::cli::DeploymentEnv::Prod,
                    trusted_proxies: vec![],
                })));
            match scenario.to_string_lossy().as_ref() {
                "absent" | "valid" => assert!(
                    result
                        .is_err_and(|error| error.to_string().contains("run `jaunder init` first")),
                    "capture must reach ordinary server startup"
                ),
                "nonunicode" | "file" => assert!(
                    result.is_err_and(|error| error.to_string().contains("capture directory")),
                    "configured capture must fail before server startup"
                ),
                _ => unreachable!("parent supplies a closed capture scenario set"),
            }
            return;
        }

        let file = tempfile::NamedTempFile::new().expect("capture file");
        let capture_root = TempDir::new().expect("capture root");
        let valid_capture = capture_root.path().join("capture");
        for scenario in ["absent", "nonunicode", "file", "valid"] {
            let mut command =
                std::process::Command::new(std::env::current_exe().expect("test executable"));
            command.args([
                "--exact",
                "tests::run_resolves_capture_only_for_serve_and_fails_fast_when_configured",
                "--nocapture",
            ]);
            command
                .env(CHILD, scenario)
                .env_remove(host::capture::DIR_ENV);
            match scenario {
                "nonunicode" => {
                    command.env(
                        host::capture::DIR_ENV,
                        std::ffi::OsString::from_vec(vec![0xff]),
                    );
                }
                "file" => {
                    command.env(host::capture::DIR_ENV, file.path());
                }
                "absent" => {}
                "valid" => {
                    command.env(host::capture::DIR_ENV, &valid_capture);
                }
                _ => unreachable!("closed capture scenario set"),
            }
            assert!(
                command
                    .status()
                    .expect("spawn capture configuration child")
                    .success(),
                "capture child scenario {scenario} must succeed"
            );
        }
        assert!(
            valid_capture.is_dir(),
            "valid capture directory must be prepared"
        );
        assert!(
            valid_capture.join("diag.log").is_file(),
            "serve must project the diagnostic capture leaf"
        );
    }

    #[tokio::test]
    async fn run_smtp_test_fails_when_smtp_not_configured() {
        let base = TempDir::new().unwrap();
        let storage = initialized_storage(&base).await;

        let cli = test_cli(Commands::SmtpTest {
            storage,
            to: parse_email("alice@example.com"),
        });
        let result = run(cli).await;
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("SMTP is not configured"),
            "expected 'SMTP is not configured', got: {msg}"
        );
    }

    #[tokio::test]
    async fn run_app_password_create_mints_for_existing_user() {
        let base = TempDir::new().unwrap();
        let storage = initialized_storage(&base).await;
        run(test_cli(Commands::UserCreate {
            storage: storage.clone(),
            username: "alice".parse().unwrap(),
            password: Some(host::test_support::parse_password("password123")),
            display_name: None,
            operator: false,
        }))
        .await
        .unwrap();

        run(test_cli(Commands::AppPasswordCreate {
            storage,
            username: "alice".parse().unwrap(),
            label: parse_session_label("ert"),
        }))
        .await
        .expect("app-password-create should succeed for an existing user");
    }

    #[tokio::test]
    async fn run_serve() {
        let base = TempDir::new().unwrap();
        let storage = initialized_storage(&base).await;
        let runtime_path = storage.storage_path.join("runtime.json");

        let bind: BindAddress = "127.0.0.1:0".parse().unwrap();
        let cli = test_cli(Commands::Serve {
            storage,
            bind,
            environment: jaunder::cli::DeploymentEnv::Dev,
            trusted_proxies: vec![],
        });

        let mut task = tokio::spawn(run(cli));

        // A nonzero runtime port observes Serve preparation and listener binding.
        let ready = async {
            loop {
                if serve_runtime_is_ready(&runtime_path)? {
                    return Ok::<(), Error>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        };
        let readiness = tokio::select! {
            biased;
            result = &mut task => panic!("Serve exited before readiness: {result:?}"),
            result = tokio::time::timeout(std::time::Duration::from_secs(5), ready) => result,
        };
        task.abort();
        let shutdown = task.await;
        // Join before reporting readiness failures, without letting cleanup mask them.
        readiness
            .expect("Serve must publish readiness within five seconds")
            .expect("read Serve runtime readiness");
        assert!(
            matches!(&shutdown, Err(error) if error.is_cancelled()),
            "Serve must cancel and join after readiness observation: {shutdown:?}"
        );
    }

    // Covers the `Commands::CreatePgDb` dispatch arm.
    //
    // The arguments are *valid* (an invalid bootstrap URL is unrepresentable —
    // `BootstrapDb` rejects a non-PostgreSQL scheme at parse time, pinned by
    // `create_pg_db_rejects_a_non_postgres_bootstrap_url` in `cli.rs`); the bootstrap
    // URL simply points at a closed port, and the command fails fast at the admin
    // connection. That exercises the dispatch without provisioning anything.
    #[tokio::test]
    async fn run_create_pg_db_dispatches() {
        let base = TempDir::new().unwrap();
        let password_file = base.path().join("app-role-password");
        std::fs::write(&password_file, "hunter2\n").unwrap();
        let cli = test_cli(Commands::CreatePgDb {
            pg: PgBootstrapArgs {
                bootstrap_db: "postgres://postgres@localhost:1/postgres".parse().unwrap(),
                bootstrap_password_file: None,
                app_db: "postgres://jaunder@localhost/jaunder".parse().unwrap(),
                app_role_password_file: password_file,
            },
        });

        let err = run(cli).await.expect_err("a closed port must fail");

        // Assert *which* failure: a bare `is_err()` would also pass if the arguments were
        // rejected, which would mean the dispatch this test exists to cover never ran.
        let msg = err.to_string();
        for argument_rejection in [
            "must be a PostgreSQL URL",
            "must include a PostgreSQL database name",
            "--app-role-password-file",
        ] {
            assert!(
                !msg.contains(argument_rejection),
                "arguments are valid; the failure must come from the connection: {msg}"
            );
        }
    }

    #[tokio::test]
    async fn run_init_fails_on_invalid_path() {
        let base = TempDir::new().unwrap();
        // Create a file where the storage directory should be
        let storage_path = base.path().join("file");
        std::fs::write(&storage_path, "not a dir").unwrap();

        let cli = test_cli(Commands::Init {
            storage: StorageArgs {
                storage_path: storage_path.clone(),
                db: format!("sqlite:{}", base.path().join("test.db").display())
                    .parse()
                    .unwrap(),
            },
            skip_if_exists: false,
        });
        let err = run(cli).await.unwrap_err();
        assert!(
            err.to_string().contains("Not a directory") || err.to_string().contains("File exists")
        );
    }

    #[tokio::test]
    async fn run_serve_prod_fails_when_uninitialized() {
        let base = TempDir::new().unwrap();
        let storage = test_storage_args(&base);
        let cli = test_cli(Commands::Serve {
            storage,
            bind: "127.0.0.1:0".parse().unwrap(),
            environment: jaunder::cli::DeploymentEnv::Prod,
            trusted_proxies: vec![],
        });
        let err = run(cli).await.unwrap_err();
        assert!(err.to_string().contains("run `jaunder init` first"));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn run_shut_down_dispatches_missing_runtime_identity_refusal() {
        let base = TempDir::new().expect("storage root");
        let error = run(test_cli(Commands::ShutDown {
            storage: test_storage_args(&base),
            timeout: std::num::NonZeroU64::new(1).expect("positive timeout"),
        }))
        .await
        .expect_err("shutdown without a runtime identity must refuse");

        let message = error.to_string();
        assert!(
            message.contains("missing runtime identity") || message.contains("Linux-only"),
            "dispatch must preserve the shutdown command's refusal: {error:#}"
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn run_shut_down_dispatches_unsupported_platform_refusal() {
        let base = TempDir::new().expect("storage root");
        let error = run(test_cli(Commands::ShutDown {
            storage: test_storage_args(&base),
            timeout: std::num::NonZeroU64::new(1).expect("positive timeout"),
        }))
        .await
        .expect_err("identity-verified shutdown requires Linux pidfds");

        assert!(
            error.to_string().contains("Linux-only"),
            "dispatch must preserve the unsupported-platform refusal: {error:#}"
        );
    }

    fn serve_runtime_is_ready(path: &Path) -> Result<bool> {
        #[derive(serde::Deserialize)]
        struct RuntimeAddress {
            port: u16,
        }

        match std::fs::read(path) {
            Ok(contents) => {
                let runtime: RuntimeAddress = serde_json::from_slice(&contents)?;
                Ok(runtime.port != 0)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    #[test]
    fn serve_runtime_read_error_is_propagated() {
        let base = TempDir::new().unwrap();
        let runtime_path = base.path().join("runtime.json");
        // A directory cannot be read as a runtime publication, even with root privileges.
        std::fs::create_dir(&runtime_path).unwrap();
        let expected = std::fs::read(&runtime_path).unwrap_err();
        assert_ne!(expected.kind(), std::io::ErrorKind::NotFound);

        let error = serve_runtime_is_ready(&runtime_path).unwrap_err();
        let source = error.downcast_ref::<std::io::Error>().unwrap();
        assert_eq!(source.kind(), expected.kind());
        assert_eq!(source.raw_os_error(), expected.raw_os_error());
    }

    #[tokio::test]
    async fn run_serve_dev_auto_inits() {
        let base = TempDir::new().unwrap();
        let storage = test_storage_args(&base);
        let runtime_path = storage.storage_path.join("runtime.json");
        let bind: BindAddress = "127.0.0.1:0".parse().unwrap();
        let cli = test_cli(Commands::Serve {
            storage,
            bind,
            environment: jaunder::cli::DeploymentEnv::Dev,
            trusted_proxies: vec![],
        });

        let mut task = tokio::spawn(run(cli));

        // Port zero is a startup reservation; a bound port is published only
        // after Serve preparation.
        let ready = async {
            loop {
                if serve_runtime_is_ready(&runtime_path)? {
                    return Ok::<(), Error>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        };
        let readiness = tokio::select! {
            biased;
            result = &mut task => panic!("Serve exited before readiness: {result:?}"),
            result = tokio::time::timeout(std::time::Duration::from_secs(5), ready) => result,
        };
        task.abort();
        let shutdown = task.await;
        assert!(
            matches!(&shutdown, Err(error) if error.is_cancelled()),
            "Serve must cancel and join after readiness observation: {shutdown:?}"
        );
        readiness
            .expect("Serve must publish readiness within five seconds")
            .expect("read Serve runtime readiness");

        // Verify that the database was created by auto-init.
        assert!(base.path().join("test.db").exists());
    }

    #[tokio::test]
    async fn run_backup_creates_artifact() {
        let base = TempDir::new().unwrap();
        let storage = initialized_storage(&base).await;

        // `cmd_backup` creates the artifact itself, so no prior backup is needed.
        let backup_path = base.path().join("backup");
        run(test_cli(Commands::Backup {
            storage,
            mode: CliBackupMode::Directory,
            path: Some(backup_path.clone()),
        }))
        .await
        .expect("backup dispatch should succeed");
        assert!(backup_path.exists());
    }

    #[tokio::test]
    async fn run_restore_from_backup() {
        // Produce a backup from an initialized source storage...
        let source_base = TempDir::new().unwrap();
        let source = initialized_storage(&source_base).await;
        let backup_path = source_base.path().join("backup");
        run(test_cli(Commands::Backup {
            storage: source,
            mode: CliBackupMode::Directory,
            path: Some(backup_path.clone()),
        }))
        .await
        .unwrap();

        // ...then restore it into a fresh (empty) target storage.
        let target_base = TempDir::new().unwrap();
        let target = initialized_storage(&target_base).await;
        run(test_cli(Commands::Restore {
            storage: target,
            path: backup_path,
        }))
        .await
        .expect("restore dispatch should succeed");
    }

    #[test]
    fn child_diagnostic_preserves_non_utf8_output() {
        assert_eq!(child_diagnostic(b"child \xff"), "child �");
    }
}
