//! Mail from its producer to its recipient, through the job runner that the server
//! composes, with only the mailer and the clock replaced.

use common::{
    ids::JobId, mailer::EmailMessage, pagination::PageSize,
    password_reset::PasswordResetIdentifier, test_support::parse_email,
};
use rstest::*;
use rstest_reuse::*;
use storage::{
    BackupExportOptions, BackupMode, StorageFactory,
    job_queue::{Failure, JobAttempts},
    mail_jobs::{PasswordResetRequest, VerificationMail},
    test_support::{
        Backend, SeededUser, backends, job_queue::Fixture, recorded_postgres_url, sqlite_url,
    },
};

use super::{
    tests::{invitation_job, seed_verified_user, shutdown_prepared_server, test_telemetry},
    *,
};
use crate::{
    commands::job_queue as commands,
    job_queue::{
        Handler,
        mail::{
            ResetRequestHandler,
            fixture::{ScriptedMailer, token},
        },
    },
    test_support::{trace_capture_at, trace_text},
    websub::NoopWebSubClient,
};

/// A database that the server composes its runner over, and a queue fixture over
/// the same database.
struct World {
    jobs: Fixture,
    args: StorageArgs,
    factory: StorageFactory,
}

impl World {
    async fn new(backend: Backend) -> Self {
        let jobs = Fixture::new(backend).await;
        let base = &jobs.env.base;
        let args = StorageArgs {
            storage_path: base.path().to_path_buf(),
            db: match backend {
                Backend::Sqlite => sqlite_url(base),
                Backend::Postgres => recorded_postgres_url(base).parse().expect("PostgreSQL URL"),
            },
        };
        let factory = storage::open_existing_database(&args.db, &StorageRuntimeConfig::default())
            .await
            .expect("open database");
        Self {
            jobs,
            args,
            factory,
        }
    }

    /// Runs jobs as of `clock` until `mailer` has been given `attempts` messages
    /// and each attempt has ended.
    async fn run(&self, mailer: &Arc<ScriptedMailer>, clock: fn() -> UtcInstant, attempts: u32) {
        let guard = self.start(Arc::clone(mailer) as _, clock);
        mailer.started(attempts).await;
        guard.shutdown().await;
    }

    fn start(&self, mailer: Arc<dyn MailSender>, clock: fn() -> UtcInstant) -> JobRunnerGuard {
        let publisher = publisher_service(
            self.args.storage_path.clone(),
            self.factory.publisher(),
            self.factory.write_scope(),
        );
        let hubless = Arc::new(NoopWebSubClient);
        let storage_path = Arc::new(self.args.storage_path.clone());
        let instance_id = self.jobs.env.base.instance_id().clone();
        let media = compose_media_services(&self.factory, storage_path, instance_id);
        let media = media.expect("media services").manager;
        let dependencies = ServeStorage::from_factory(&self.factory);
        job_runner(&dependencies, &publisher, mailer, hubless, media, clock)
            .expect("job runner")
            .start(Duration::from_millis(1))
            .expect("start")
    }

    /// Performs a reset request as its job's first attempt, outside the runner so
    /// that the mail it enqueues is all there is.
    async fn perform_reset_request(
        &self,
        identifier: PasswordResetIdentifier,
    ) -> Result<(), Failure> {
        let handler = ResetRequestHandler::new(
            self.factory.users(),
            self.factory.job_queue(),
            self.factory.write_scope(),
            UtcInstant::now,
        );
        let request = PasswordResetRequest { identifier };
        handler.perform(&request, JobAttempts::saturating(1)).await
    }

    /// What `jaunder job-queue dead-letters list` prints.
    async fn listed(&self) -> String {
        let queue = self.factory.dead_letter_queue();
        commands::dead_letter_page(queue.as_ref(), None, None, PageSize::default())
            .await
            .expect("list")
    }

    async fn redrive(&self, ids: &[JobId]) -> anyhow::Result<()> {
        let scope = self.factory.write_scope();
        commands::cmd_dead_letters_redrive(self.factory.dead_letter_queue(), &scope, ids).await
    }

    /// Every row of every table, as a backup exports them.
    async fn every_row(&self) -> String {
        let backups = tempfile::TempDir::new().expect("backups");
        let destination = backups.path().join("backup");
        storage::export_backup(BackupExportOptions {
            database: &self.args.db,
            runtime: &StorageRuntimeConfig::default(),
            media_path: &self.args.storage_path,
            destination_path: &destination,
            mode: BackupMode::Directory,
        })
        .await
        .expect("backup");
        fs::read_dir(destination.join("db"))
            .expect("tables")
            .map(|table| fs::read_to_string(table.expect("table").path()).expect("rows"))
            .collect()
    }
}

fn after_first_backoff() -> UtcInstant {
    UtcInstant::now()
        .checked_add(Duration::from_secs(31))
        .expect("instant")
}

/// Every kind of mail that a stopped server leaves is sent by the next one, a reset
/// request by way of the mail it becomes.
#[apply(backends)]
#[tokio::test]
async fn mail_left_by_a_stopped_server_is_sent_when_it_is_reopened(#[case] backend: Backend) {
    let world = World::new(backend).await;
    let user = seed_verified_user(&world.factory, "alice@example.com").await;
    let user_id = user.user_id;
    let capture = ServeCapturePaths {
        mail: world.jobs.env.base.path().join("mail.jsonl"),
        websub: world.jobs.env.base.path().join("websub.jsonl"),
    };
    let telemetry = test_telemetry(None);
    let bind = BindAddress::Tcp("127.0.0.1:0".parse().expect("bind address"));
    let serve = || prepare_server(&world.args, &bind, false, &telemetry, false, Some(&capture));

    let first = serve().await.expect("prepare server");
    // Before its first poll.
    first.workers.stop();
    let now = UtcInstant::now();
    let address = parse_email("alice@example.com");
    let jobs = vec![
        PasswordResetRequest {
            identifier: PasswordResetIdentifier::Username(user.username),
        }
        .new_job(now)
        .expect("job"),
        VerificationMail { user_id, address }
            .new_job(now)
            .expect("job"),
        invitation_job(&world.factory).await,
    ];
    world.jobs.enqueue(jobs, now).await;
    shutdown_prepared_server(first).await;
    assert!(!capture.mail.exists(), "nothing was sent");
    assert_eq!(world.jobs.stored().await, 3);

    let subjects = || {
        let captured = fs::read_to_string(&capture.mail).unwrap_or_default();
        let mut subjects: Vec<String> = captured
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter_map(|mail| mail["subject"].as_str().map(str::to_owned))
            .collect();
        subjects.sort();
        subjects
    };
    let second = serve().await.expect("reopen server");
    tokio::time::timeout(Duration::from_secs(30), async {
        while subjects().len() < 3 {
            tokio::time::sleep(CAPTURE_POLL_INTERVAL).await;
        }
    })
    .await
    .expect("every job must be sent");
    shutdown_prepared_server(second).await;
    assert_eq!(
        subjects(),
        [
            "Reset your password",
            "Verify your email address",
            "You've been invited to Jaunder",
        ]
    );
    assert_eq!(world.jobs.stored().await, 0);
}

const ADDRESS: &str = "distinctive-address@example.com";

/// Attempts all three kinds of mail to `user`, each answered with `status`, and
/// again if that is only for now. Returns what was attempted.
async fn attempt_every_kind(
    world: &World,
    user: &SeededUser,
    status: Option<u16>,
) -> Vec<EmailMessage> {
    for identifier in [
        PasswordResetIdentifier::Email(parse_email(ADDRESS)),
        PasswordResetIdentifier::Username(user.username.clone()),
    ] {
        world
            .perform_reset_request(identifier)
            .await
            .expect("admitted");
    }
    let verification = VerificationMail {
        user_id: user.user_id,
        address: parse_email(ADDRESS),
    };
    let now = UtcInstant::now();
    let jobs = vec![
        verification.new_job(now).expect("job"),
        invitation_job(&world.factory).await,
    ];
    world.jobs.enqueue(jobs, now).await;
    let mailer = ScriptedMailer::refusing(status.map_or_else(Vec::new, |status| vec![status; 3]));
    world.run(&mailer, UtcInstant::now, 3).await;
    if status == Some(450) {
        world.run(&mailer, after_first_backoff, 3).await;
    }
    mailer.attempted()
}

/// Performs one reset request whose enqueue fails and one whose lookup does. The
/// database is of no use to a server afterwards.
async fn fail_reset_requests(world: &World, user: &SeededUser) {
    let env = &world.jobs.env;
    env.execute_raw_sql("ALTER TABLE job_queue RENAME TO hidden")
        .await;
    let enqueue = world.perform_reset_request(PasswordResetIdentifier::Email(parse_email(ADDRESS)));
    let enqueue = enqueue.await.expect_err("no queue");
    env.execute_raw_sql("ALTER TABLE users RENAME TO hidden_users")
        .await;
    let lookup =
        world.perform_reset_request(PasswordResetIdentifier::Username(user.username.clone()));
    let lookup = lookup.await.expect_err("no users");
    for failure in [enqueue, lookup] {
        assert!(failure.diagnostic.is_some(), "the operator is told why");
    }
}

async fn invitation_codes(world: &World) -> Vec<String> {
    let invites = world.factory.invites().list_invites().await;
    invites
        .expect("invites")
        .iter()
        .map(|invite| invite.code.as_ref().to_owned())
        .collect()
}

fn assert_has_none(place: &str, text: &str, secrets: &[String]) {
    for secret in secrets {
        assert!(!text.contains(secret), "{secret} in {place}: {text}");
    }
}

#[apply(backends)]
#[tokio::test]
async fn no_secret_reaches_a_log_the_cli_or_a_diagnostic_and_no_token_is_stored(
    #[case] backend: Backend,
) {
    let world = World::new(backend).await;
    let user = seed_verified_user(&world.factory, ADDRESS).await;

    let (trace, output) = trace_capture_at(tracing::Level::TRACE);
    let mut attempted = Vec::new();
    // All three kinds are sent, refused for now, and refused for good.
    for status in [None, Some(450), Some(550)] {
        attempted.extend(attempt_every_kind(&world, &user, status).await);
    }
    // Mail refused for good is dead, so nothing is kept to redrive.
    assert!(world.jobs.dead().await.is_empty());
    assert_eq!(world.jobs.stored().await, 0);
    let listed = world.listed().await;
    let refused = world.redrive(&[JobId::from(-1)]).await;
    let cli = format!("{listed} {:?}", refused.expect_err("an unknown id"));

    let rows = world.every_row().await;
    let tokens: Vec<String> = attempted
        .iter()
        .filter(|message| message.body_text.contains("?token="))
        .map(|message| token(message).to_owned())
        .collect();
    assert_eq!(tokens.len(), 2 * 4, "two kinds carry one, in four attempts");
    assert_has_none("a row", &rows, &tokens);
    let codes = invitation_codes(&world).await;
    assert_eq!(codes.len(), 3);
    // The dump does hold what is meant to be stored.
    assert!(rows.contains(ADDRESS));
    assert!(codes.iter().all(|code| rows.contains(code)));

    fail_reset_requests(&world, &user).await;
    drop(trace);

    let trace = trace_text(&output);
    assert!(trace.contains("job.attempt.ended"), "{trace}");
    assert_eq!(trace.matches("server.job_queue.mail.storage").count(), 2);
    // Each kind's death is logged, with what the server replied and whom it
    // named.
    let (deaths, others): (Vec<&str>, Vec<&str>) = trace
        .lines()
        .partition(|line| line.contains(r#""message":"job.dead""#));
    let (deaths, others) = (deaths.join("\n"), others.join("\n"));
    assert_eq!(
        deaths.matches(r#""failure":"rejected""#).count(),
        3,
        "{deaths}"
    );
    for logged in ["550 distinctive-reply for", ADDRESS, "invitee@example.com"] {
        assert!(deaths.contains(logged), "{logged} in {deaths}");
    }
    let mut secrets = vec![format!("\"{}\"", user.username)];
    secrets.extend(tokens);
    secrets.extend(codes);
    assert_has_none("CLI", &cli, &secrets);
    assert_has_none("a dead job's log", &deaths, &secrets);
    secrets.extend(["distinctive-reply", ADDRESS, "invitee@example.com"].map(str::to_owned));
    assert_has_none("trace", &others, &secrets);
}
