use std::fmt;
use std::num::{NonZeroU64, ParseIntError};

use std::str::FromStr;
use std::{net::SocketAddr, path::PathBuf};

use axum_client_addr::IpCidr;
use clap::{
    Args, CommandFactory, FromArgMatches, Parser, Subcommand,
    error::ErrorKind,
    parser::{ArgMatches, ValueSource},
};
use sqlx::{Error, postgres::PgConnectOptions};

use common::backup::BackupMode;
use common::display_name::DisplayName;
use common::email::Email;
use common::ids::{FeedEventId, JobId};
use common::invite::InviteTtlHours;
use common::pagination::PageSize;
use common::pg_identifier::{InvalidPgDatabaseName, InvalidPgRoleName, PgDatabaseName, PgRoleName};
use common::session_label::SessionLabel;
use common::time::{InvalidInstant, UtcInstant};
use common::username::Username;
use host::config_key::SiteConfigKey;
use host::feed::FeedEventPhase;
use host::password::Password;
use storage::{DbConnectOptions, FeedEventDeadLetterCursor, job_queue::JobKind};

#[derive(Parser, Clone)]
#[command(name = "jaunder", version, about = "A self-hosted social reader")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Enable verbose logging (DEBUG level for application crates).
    #[arg(long, global = true, env = "JAUNDER_VERBOSE")]
    pub verbose: bool,
}

/// Arguments shared by subcommands that need access to the storage directory.
#[derive(Args, Clone)]
pub struct StorageArgs {
    /// Path to the storage directory (media, backups).
    #[arg(long, env = "JAUNDER_STORAGE_PATH", default_value = "./data")]
    pub storage_path: PathBuf,

    /// Database URL.
    ///
    /// Supports `sqlite:` and `postgres://` URLs.
    /// `PostgreSQL` passwords may also be supplied via `JAUNDER_DB_PASSWORD` or
    /// `JAUNDER_DB_PASSWORD_FILE`.
    #[arg(long, env = "JAUNDER_DB", default_value = "sqlite:./data/jaunder.db")]
    pub db: DbConnectOptions,
}

/// A URL whose scheme is not `PostgreSQL`.
#[derive(Debug, thiserror::Error)]
#[error("{flag} must be a PostgreSQL URL")]
pub struct InvalidPgUrl {
    flag: &'static str,
}

/// Rejects a URL whose scheme is not `PostgreSQL`.
///
/// **sqlx does not do this.** `PgConnectOptions::from_str("sqlite:/tmp/jaunder.db")`
/// *succeeds*: with no authority the username falls back to the OS user and the path
/// becomes the database, yielding `role="mdorman", database="tmp/jaunder.db"`. So a
/// mistyped scheme would silently provision a role named after whoever ran the command.
/// The scheme check in [`DbConnectOptions::from_str`] is load-bearing, and anything that
/// parses straight to `PgConnectOptions` has to repeat it.
fn require_postgres_scheme(s: &str, flag: &'static str) -> Result<(), InvalidPgUrl> {
    if storage::is_postgres_url(s) {
        Ok(())
    } else {
        Err(InvalidPgUrl { flag })
    }
}

/// The superuser connection `create-pg-db` provisions with — the only argument whose
/// full connection options the command actually needs, because it is the one we connect
/// with. See [`require_postgres_scheme`] for why this is a newtype and not a bare
/// `PgConnectOptions`.
///
/// No `Debug`: `PgConnectOptions` carries the bootstrap password.
#[derive(Clone)]
pub struct BootstrapDb(PgConnectOptions);

impl BootstrapDb {
    /// The superuser connection options.
    #[must_use]
    pub fn options(&self) -> &PgConnectOptions {
        &self.0
    }
}

/// Why a `--bootstrap-db` value is unusable.
#[derive(Debug, thiserror::Error)]
pub enum InvalidBootstrapDb {
    /// Not a `PostgreSQL` scheme.
    #[error(transparent)]
    Scheme(#[from] InvalidPgUrl),
    /// Right scheme, but unparseable.
    #[error("--bootstrap-db must be a PostgreSQL URL: {0}")]
    Url(#[from] Error),
}

impl FromStr for BootstrapDb {
    type Err = InvalidBootstrapDb;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        require_postgres_scheme(s, "--bootstrap-db")?;
        Ok(BootstrapDb(s.parse()?))
    }
}

/// The application role and database named by `--app-db`.
///
/// The URL is parsed here, at the CLI boundary, and **only these two identifiers are
/// kept**: `create-pg-db` never connects to the application database — it creates a
/// database and a role to own it, and reads nothing else from that URL. Holding a whole
/// `PgConnectOptions` would carry several hundred bytes of connection state the command
/// never touches, and would let a non-`PostgreSQL` URL, or one with no database name,
/// survive until the command rejected it a layer later.
///
/// A useful consequence: because the URL is discarded, `AppTarget` **cannot** carry the
/// password an `--app-db` URL may contain, so `Debug` here is safe to derive.
#[derive(Clone, Debug)]
pub struct AppTarget {
    role: PgRoleName,
    database: PgDatabaseName,
}

impl AppTarget {
    /// The role that will own the application database.
    #[must_use]
    pub fn role(&self) -> &PgRoleName {
        &self.role
    }

    /// The application database to create.
    #[must_use]
    pub fn database(&self) -> &PgDatabaseName {
        &self.database
    }
}

/// Why an `--app-db` value is not a usable [`AppTarget`].
#[derive(Debug, thiserror::Error)]
pub enum InvalidAppTarget {
    /// Not a `PostgreSQL` scheme.
    #[error(transparent)]
    Scheme(#[from] InvalidPgUrl),
    /// Right scheme, but unparseable.
    #[error("--app-db must be a PostgreSQL URL: {0}")]
    Url(#[from] Error),
    /// Parseable, but names no database.
    #[error("--app-db must include a PostgreSQL database name")]
    MissingDatabase,
    /// The role name failed its invariant.
    #[error(transparent)]
    Role(#[from] InvalidPgRoleName),
    /// The database name failed its invariant.
    #[error(transparent)]
    Database(#[from] InvalidPgDatabaseName),
}

impl FromStr for AppTarget {
    type Err = InvalidAppTarget;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        require_postgres_scheme(s, "--app-db")?;
        let options: PgConnectOptions = s.parse()?;
        Ok(AppTarget {
            role: options.get_username().parse()?,
            database: options
                .get_database()
                .ok_or(InvalidAppTarget::MissingDatabase)?
                .parse()?,
        })
    }
}

/// The URLs say where and who; each password stays in a file the administrator names, so
/// neither has to appear on the command line (docs/adr/0280-create-pg-db-password-files.md).
/// The command reads the files; parsing only records their paths.
///
/// Only `bootstrap_db` carries connection options, because it is the only one we connect
/// with. See [`AppTarget`] for why `--app-db` keeps two identifiers instead.
#[derive(Args, Clone)]
pub struct PgBootstrapArgs {
    /// `PostgreSQL` URL for a bootstrap/superuser role.
    ///
    /// This command only supports `PostgreSQL` URLs.
    #[arg(long)]
    pub bootstrap_db: BootstrapDb,

    /// File holding the bootstrap role's password.
    ///
    /// Trailing whitespace is trimmed. Overrides any password in
    /// `--bootstrap-db`. Omit it when the bootstrap role needs no password,
    /// such as with peer authentication.
    #[arg(long)]
    pub bootstrap_password_file: Option<PathBuf>,

    /// `PostgreSQL` URL for the long-term application role and target database.
    #[arg(long = "app-db")]
    pub app_db: AppTarget,

    /// File holding the password to set on the application role being created.
    ///
    /// Trailing whitespace is trimmed, as for `JAUNDER_DB_PASSWORD_FILE`, so
    /// one file can serve both.
    #[arg(long)]
    pub app_role_password_file: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum CliBackupMode {
    Directory,
    Archive,
}

impl From<CliBackupMode> for BackupMode {
    fn from(m: CliBackupMode) -> Self {
        match m {
            CliBackupMode::Directory => BackupMode::Directory,
            CliBackupMode::Archive => BackupMode::Archive,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum DeploymentEnv {
    Dev,
    Prod,
}

impl DeploymentEnv {
    #[must_use]
    pub fn is_prod(self) -> bool {
        matches!(self, DeploymentEnv::Prod)
    }
}

/// One trusted-proxy configuration member as Clap received it.
#[derive(Clone, Debug)]
pub enum TrustedProxyEntry {
    /// A trim-empty whole value, which alone means the default empty trust set.
    Empty,
    /// One configured proxy address or CIDR.
    Proxy(IpCidr),
}

fn parse_trusted_proxy(value: &str) -> Result<TrustedProxyEntry, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(TrustedProxyEntry::Empty);
    }
    value
        .parse()
        .map(TrustedProxyEntry::Proxy)
        .map_err(|error| format!("invalid trusted proxy {value:?}: {error}"))
}

impl Cli {
    /// Parse arguments with the same inherited-environment semantics as the executable.
    ///
    /// # Errors
    ///
    /// Returns Clap's parse error when an argument or inherited environment
    /// value is invalid, including a blank explicit trusted-proxy flag.
    pub fn try_parse_inherited_from<I, T>(arguments: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let command = Self::command();
        let matches = command.try_get_matches_from(arguments)?;
        reject_blank_trusted_proxy_flag(&matches)?;
        Self::from_arg_matches(&matches)
    }
}

fn reject_blank_trusted_proxy_flag(matches: &ArgMatches) -> Result<(), clap::Error> {
    let Some(("serve", serve)) = matches.subcommand() else {
        return Ok(());
    };
    if serve.value_source("trusted_proxies") == Some(ValueSource::CommandLine)
        && serve
            .get_many::<TrustedProxyEntry>("trusted_proxies")
            .is_some_and(|mut entries| {
                entries.any(|entry| matches!(entry, TrustedProxyEntry::Empty))
            })
    {
        return Err(clap::Error::raw(
            ErrorKind::InvalidValue,
            "--trusted-proxy must be a nonempty IP address or CIDR",
        ));
    }
    Ok(())
}

impl fmt::Display for DeploymentEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeploymentEnv::Dev => write!(f, "dev"),
            DeploymentEnv::Prod => write!(f, "prod"),
        }
    }
}

#[derive(Subcommand, Clone)]
pub enum Commands {
    /// Initialize the storage directory and database.
    ///
    /// Creates the storage directory, required subdirectories (media/, backups/),
    /// creates the configured database where supported by the selected backend,
    /// and applies the initial schema. Run this once before starting the
    /// server for the first time.
    Init {
        #[command(flatten)]
        storage: StorageArgs,

        /// Succeed silently if the instance is already initialized.
        /// Useful in scripts and container entrypoints.
        #[arg(long)]
        skip_if_exists: bool,
    },
    /// Create a `PostgreSQL` application role and database using bootstrap credentials.
    ///
    /// Intended for one-time administrative provisioning. This is separate from
    /// `jaunder init`, which assumes the target database already exists and only
    /// initializes storage plus schema state. Fails if the requested role or
    /// database already exists rather than trying to repair or modify them.
    CreatePgDb {
        #[command(flatten)]
        pg: PgBootstrapArgs,
    },
    /// Start the HTTP server.
    ///
    /// The storage directory must already be initialized via `jaunder init`.
    Serve {
        #[command(flatten)]
        storage: StorageArgs,

        /// Address and port to bind to.
        #[arg(long, env = "JAUNDER_BIND", default_value = "127.0.0.1:3000")]
        bind: SocketAddr,

        /// Deployment environment.
        #[arg(long, env = "JAUNDER_ENV", default_value_t = DeploymentEnv::Dev)]
        environment: DeploymentEnv,

        /// Proxy address or CIDR trusted to supply client-address forwarding headers.
        #[arg(
            long = "trusted-proxy",
            env = "JAUNDER_TRUSTED_PROXIES",
            value_delimiter = ',',
            value_parser = parse_trusted_proxy
        )]
        trusted_proxies: Vec<TrustedProxyEntry>,
    },

    /// Gracefully shut down the instance owning the selected storage directory (Linux only).
    ///
    /// Waits for that exact instance to exit and for its runtime identity to no
    /// longer name it, rather than merely reporting signal delivery. Refuses
    /// missing, malformed, dead, start-time-mismatched, or starting runtime
    /// identities. Graceful shutdown takes a final backup when a backup
    /// destination is saved, so completion can take minutes. On timeout, returns
    /// an error without escalation. Non-Linux platforms should use normal
    /// terminal/service process control.
    ShutDown {
        #[command(flatten)]
        storage: StorageArgs,

        /// Maximum seconds to wait for full shutdown completion, including the
        /// final backup (default: 900).
        ///
        /// Timeout returns an error without sending an escalation signal.
        #[arg(long, default_value = "900")]
        timeout: NonZeroU64,
    },

    /// Create a user account directly, bypassing the registration policy.
    ///
    /// Intended for bootstrapping an initial operator account. The storage
    /// directory must already be initialized via `jaunder init`.
    UserCreate {
        #[command(flatten)]
        storage: StorageArgs,

        /// Username for the new account (must match [a-z0-9_-]+).
        #[arg(long)]
        username: Username,

        /// Password for the new account. If omitted, you will be prompted
        /// interactively (input is hidden).
        #[arg(long)]
        password: Option<Password>,

        /// Optional display name.
        #[arg(long)]
        display_name: Option<DisplayName>,

        /// Mark the user as an operator with administrative privileges.
        #[arg(long)]
        operator: bool,
    },

    /// Mint an app password (session token) for a user and print it to stdout.
    ///
    /// The storage directory must already be initialized via `jaunder init`.
    AppPasswordCreate {
        #[command(flatten)]
        storage: StorageArgs,

        /// Username to mint the app password for.
        #[arg(long)]
        username: Username,

        /// Label recorded with the session (shown in the sessions UI).
        // Typed so the rule is enforced here, at parse time, rather than after the
        // database is opened (#690). `default_value` goes through the same value parser,
        // so the default is validated by the rule it defaults into.
        #[arg(long, default_value = "app-password")]
        label: SessionLabel,
    },

    /// Generate an invite code.
    ///
    /// The storage directory must already be initialized via `jaunder init`.
    UserInvite {
        #[command(flatten)]
        storage: StorageArgs,

        /// Hours until the invite code expires (1..=336). Defaults to 168 (7 days).
        #[arg(long)]
        expires_in: Option<InviteTtlHours>,
    },

    /// Send a test email via the configured SMTP relay.
    ///
    /// Loads SMTP configuration from the database and sends a test message to
    /// the given address. Returns an error if SMTP is not configured.
    /// The storage directory must already be initialized via `jaunder init`.
    SmtpTest {
        #[command(flatten)]
        storage: StorageArgs,

        /// Email address to send the test message to.
        #[arg(long)]
        to: Email,
    },

    /// Immediately run a backup.
    Backup {
        #[command(flatten)]
        storage: StorageArgs,

        /// Backup format to write.
        #[arg(long, value_enum, default_value = "directory")]
        mode: CliBackupMode,

        /// Destination directory or .tar.gz archive path for this backup.
        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Restore from a backup archive or directory.
    Restore {
        #[command(flatten)]
        storage: StorageArgs,

        /// Backup archive or directory to restore from.
        #[arg(required = true)]
        path: PathBuf,
    },

    /// Read or write `site_config` key/value entries (set/get/list).
    ///
    /// The storage directory must already be initialized via `jaunder init`.
    SiteConfig {
        #[command(subcommand)]
        action: SiteConfigAction,
    },

    /// Inspect and redrive terminal `WebSub` feed work.
    ///
    /// The storage directory must already be initialized via `jaunder init`.
    Websub {
        #[command(subcommand)]
        action: WebsubAction,
    },
    /// Inspect and redrive background jobs that failed for good.
    ///
    /// The storage directory must already be initialized via `jaunder init`.
    JobQueue {
        #[command(subcommand)]
        action: JobQueueAction,
    },
    /// Validate, package, or render a portable Theme Package repository without opening storage.
    Theme {
        #[command(subcommand)]
        action: ThemeAction,
    },
}

impl Commands {
    #[must_use]
    pub fn is_serve(&self) -> bool {
        matches!(self, Self::Serve { .. })
    }
}

/// `site-config` leaf actions. The key space is closed: `SiteConfigKey` is the
/// registry of every recognised key, so an unknown key is rejected at argument
/// parsing (which also lists the accepted keys). Values are validated too — each
/// key carries its value type's parser, and `set` refuses a value that key cannot
/// hold, before any row is written. Keys that treat the empty string as "unset"
/// accept `""`.
///
/// `list` is the exception, and deliberately so: it dumps every row physically
/// stored, annotating a key outside the registry as `UNKNOWN KEY` and a
/// recognised key holding an unparseable value as `INVALID`, so a legacy or
/// hand-written row stays visible rather than silently disappearing.
#[derive(Subcommand, Clone)]
pub enum SiteConfigAction {
    /// Set (upsert) a key to a value.
    Set {
        #[command(flatten)]
        storage: StorageArgs,

        /// The `site_config` key (e.g. `feeds.websub_hub_url`).
        key: SiteConfigKey,

        /// The value to store (free-form; a leading `-` is allowed).
        #[arg(allow_hyphen_values = true)]
        value: String,
    },

    /// Print the value for a key (nothing, and a non-zero exit, if unset).
    Get {
        #[command(flatten)]
        storage: StorageArgs,

        /// The `site_config` key to read.
        key: SiteConfigKey,
    },

    /// Print every entry as `key=value`, one per line, ordered by key.
    List {
        #[command(flatten)]
        storage: StorageArgs,
    },

    /// Delete a key. Idempotent: unsetting an absent key is a no-op (exit 0).
    Unset {
        #[command(flatten)]
        storage: StorageArgs,

        /// The `site_config` key to delete.
        key: SiteConfigKey,
    },
}

/// Repository-local Theme Package actions.
#[derive(Subcommand, Clone)]
pub enum ThemeAction {
    /// Validate and compile a theme repository.
    Check {
        /// Repository directory containing `theme.json` and `style.css`.
        repository: PathBuf,
    },
    /// Validate, compile, and atomically create a canonical Theme Package ZIP.
    Package {
        /// Repository directory containing `theme.json` and `style.css`.
        repository: PathBuf,

        /// New ZIP destination. Refuses to overwrite an existing path.
        #[arg(long)]
        output: PathBuf,
    },
    /// Render a canonical public Style Contract thumbnail with an explicit browser.
    Thumbnail {
        /// Repository directory containing `theme.json` and `style.css`.
        repository: PathBuf,

        /// Chromium-compatible executable to drive through its `DevTools` protocol.
        #[arg(long)]
        browser: PathBuf,

        /// PNG destination. Atomically replaces an existing path.
        #[arg(long)]
        output: PathBuf,
    },
}

/// `websub` actions for operator dead-letter recovery.
#[derive(Subcommand, Clone)]
pub enum WebsubAction {
    /// List or redrive terminal feed events.
    DeadLetters {
        #[command(subcommand)]
        action: DeadLetterAction,
    },
}

/// One bounded dead-letter operation.
#[derive(Subcommand, Clone)]
pub enum DeadLetterAction {
    /// Print one JSON page of terminal events for the selected failed phase.
    List {
        #[command(flatten)]
        storage: StorageArgs,

        /// Failed phase to inspect.
        phase: FeedEventPhase,

        /// Resume from the `next_cursor` emitted by the preceding page.
        #[arg(long)]
        cursor: Option<DeadLetterCursor<FeedEventId>>,

        /// Number of events to return (1 through 50; defaults to 50).
        #[arg(long, default_value_t = PageSize::default())]
        page_size: PageSize,
    },

    /// Atomically requeue the exact terminal event ids.
    Redrive {
        #[command(flatten)]
        storage: StorageArgs,

        /// One or more terminal feed-event ids. Any stale or invalid id rejects all.
        #[arg(required = true)]
        ids: Vec<FeedEventId>,
    },
}

/// `job-queue` actions for operator dead-letter recovery.
#[derive(Subcommand, Clone)]
pub enum JobQueueAction {
    /// List or redrive jobs that failed for good.
    DeadLetters {
        #[command(subcommand)]
        action: JobDeadLetterAction,
    },
}

/// One bounded job dead-letter operation.
#[derive(Subcommand, Clone)]
pub enum JobDeadLetterAction {
    /// Print one JSON page of dead-lettered jobs, newest first.
    ///
    /// A job's payload and key are never printed.
    List {
        #[command(flatten)]
        storage: StorageArgs,

        /// Only jobs of this kind, spelled as the list prints it.
        #[arg(long)]
        kind: Option<JobKind>,

        /// Resume from the `next_cursor` emitted by the preceding page.
        #[arg(long)]
        cursor: Option<DeadLetterCursor<JobId>>,

        /// Number of jobs to return (1 through 50; defaults to 50).
        #[arg(long, default_value_t = PageSize::default())]
        page_size: PageSize,
    },

    /// Atomically enqueue the exact dead-lettered jobs again.
    ///
    /// Each is replaced by a new job with a new id. It runs as it was first requested,
    /// even if a newer one has since finished.
    Redrive {
        #[command(flatten)]
        storage: StorageArgs,

        /// One or more dead-lettered job ids. Any that is absent, expired, or has
        /// newer work under its key rejects all.
        #[arg(required = true)]
        ids: Vec<JobId>,
    },
}

/// The textual keyset cursor exchanged by the `dead-letters list` commands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeadLetterCursor<I> {
    pub terminal_at: UtcInstant,
    pub id: I,
}

impl From<DeadLetterCursor<FeedEventId>> for FeedEventDeadLetterCursor {
    fn from(DeadLetterCursor { terminal_at, id }: DeadLetterCursor<FeedEventId>) -> Self {
        Self { terminal_at, id }
    }
}

impl<I: fmt::Display> fmt::Display for DeadLetterCursor<I> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{},{}", self.terminal_at, self.id)
    }
}

/// Why a dead-letter cursor cannot resume a stable keyset page.
#[derive(Debug, thiserror::Error)]
pub enum InvalidDeadLetterCursor {
    /// The cursor does not contain its timestamp and id components.
    #[error("dead-letter cursor must be RFC 3339 terminal time followed by ',' and an id")]
    Shape,
    /// The terminal time is not RFC 3339.
    #[error("dead-letter cursor has an invalid terminal time: {0}")]
    TerminalAt(#[from] InvalidInstant),
    /// The id is invalid.
    #[error("dead-letter cursor has an invalid id: {0}")]
    Id(#[source] ParseIntError),
}

impl<I: FromStr<Err = ParseIntError>> FromStr for DeadLetterCursor<I> {
    type Err = InvalidDeadLetterCursor;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (terminal_at, id) = value
            .split_once(',')
            .ok_or(InvalidDeadLetterCursor::Shape)?;
        if terminal_at.is_empty() || id.is_empty() || id.contains(',') {
            return Err(InvalidDeadLetterCursor::Shape);
        }
        Ok(Self {
            terminal_at: terminal_at.parse()?,
            id: id.parse().map_err(InvalidDeadLetterCursor::Id)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderName, HeaderValue};
    use common::session_label::MAX_SESSION_LABEL_CHARS;
    use common::test_support::{parse_display_name, parse_email, parse_invite_ttl_hours};

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_inherited_from(std::iter::once("jaunder").chain(args.iter().copied()))
            .expect("parse failed")
    }

    fn serve_trusted_proxies(cli: Cli) -> Option<Vec<TrustedProxyEntry>> {
        let Some(Commands::Serve {
            trusted_proxies, ..
        }) = cli.command
        else {
            return None;
        };
        Some(trusted_proxies)
    }

    const CLI_ENV_NAMES: &[&str] = &[
        "JAUNDER_VERBOSE",
        "JAUNDER_STORAGE_PATH",
        "JAUNDER_DB",
        "JAUNDER_BIND",
        "JAUNDER_ENV",
        "JAUNDER_TRUSTED_PROXIES",
    ];

    fn child_failure_diagnostic(stderr: &[u8]) -> String {
        String::from_utf8_lossy(stderr).into_owned()
    }

    fn child_projection(stdout: Vec<u8>) -> String {
        String::from_utf8(stdout)
            .expect("child stdout is UTF-8")
            .lines()
            .find_map(|line| line.strip_prefix("CLI_TEST_PROJECTION="))
            .expect("child emitted CLI projection")
            .to_owned()
    }

    fn parse_in_child(scenario: &str, environment: &[(&str, &str)]) -> String {
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("test executable"));
        command.args([
            "--exact",
            "cli::tests::clap_environment_child",
            "--nocapture",
        ]);
        command.env("JAUNDER_TEST_CLI_SCENARIO", scenario);
        for name in CLI_ENV_NAMES {
            command.env_remove(name);
        }
        for (name, value) in environment {
            command.env(name, value);
        }

        let output = command.output().expect("spawn CLI parser child");
        let stderr = child_failure_diagnostic(&output.stderr);
        assert!(output.status.success(), "CLI parser child failed: {stderr}");
        child_projection(output.stdout)
    }

    fn parse_in_child_failure(scenario: &str, environment: &[(&str, &str)]) -> String {
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("test executable"));
        command.args([
            "--exact",
            "cli::tests::clap_environment_child",
            "--nocapture",
        ]);
        command.env("JAUNDER_TEST_CLI_SCENARIO", scenario);
        for name in CLI_ENV_NAMES {
            command.env_remove(name);
        }
        for (name, value) in environment {
            command.env(name, value);
        }

        let output = command.output().expect("spawn CLI parser child");
        assert!(
            !output.status.success(),
            "CLI parser child unexpectedly succeeded"
        );
        child_failure_diagnostic(&output.stderr)
    }

    #[test]
    fn serve_trusted_proxies_distinguishes_other_commands() {
        assert!(serve_trusted_proxies(parse(&["init"])).is_none());
        assert_eq!(
            serve_trusted_proxies(parse(&["serve"]))
                .expect("serve")
                .len(),
            0
        );
    }

    #[test]
    fn child_failure_diagnostic_preserves_non_utf8_output() {
        assert_eq!(
            child_failure_diagnostic(b"parser \xff failed"),
            "parser � failed"
        );
    }

    #[test]
    fn child_projection_extracts_the_child_output() {
        assert_eq!(
            child_projection(b"noise\nCLI_TEST_PROJECTION=ready\n".to_vec()),
            "ready"
        );
    }

    #[test]
    fn clap_environment_child() {
        let Ok(scenario) = std::env::var("JAUNDER_TEST_CLI_SCENARIO") else {
            return;
        };
        let projection = match scenario.as_str() {
            "storage-default" => {
                let Commands::Init { storage, .. } = parse(&["init"]).command.expect("subcommand")
                else {
                    unreachable!("parse yields Commands::Init")
                };
                format!("storage_path={}", storage.storage_path.display())
            }
            "storage-env" => {
                let Commands::Init { storage, .. } = parse(&["init"]).command.expect("subcommand")
                else {
                    unreachable!("parse yields Commands::Init")
                };
                format!("storage_path={}", storage.storage_path.display())
            }
            "storage-flag" => {
                let Commands::Init { storage, .. } =
                    parse(&["init", "--storage-path", "/tmp/from_flag"])
                        .command
                        .expect("subcommand")
                else {
                    unreachable!("parse yields Commands::Init")
                };
                format!("storage_path={}", storage.storage_path.display())
            }
            "bind-env" => {
                let Commands::Serve { bind, .. } = parse(&["serve"]).command.expect("subcommand")
                else {
                    unreachable!("parse yields Commands::Serve")
                };
                format!("bind={bind}")
            }
            "environment-env" => {
                let Commands::Serve { environment, .. } =
                    parse(&["serve"]).command.expect("subcommand")
                else {
                    unreachable!("parse yields Commands::Serve")
                };
                format!("environment={environment}")
            }
            "trusted-proxies-env" | "trusted-proxies-flag" | "trusted-proxies-blank-flag" => {
                let args = match scenario.as_str() {
                    "trusted-proxies-flag" => vec!["serve", "--trusted-proxy", "10.0.0.2"],
                    "trusted-proxies-blank-flag" => vec!["serve", "--trusted-proxy", ""],
                    _ => vec!["serve"],
                };
                let trusted_proxies =
                    serve_trusted_proxies(parse(&args)).expect("trusted-proxy scenarios serve");
                let config = crate::commands::resolve_trusted_proxies(trusted_proxies)
                    .expect("trusted proxy configuration");
                config
                    .resolve(
                        &HeaderMap::from_iter([(
                            HeaderName::from_static("x-forwarded-for"),
                            HeaderValue::from_static("203.0.113.10"),
                        )]),
                        Some("10.0.0.2:443".parse().expect("peer")),
                    )
                    .outcome
                    .as_str()
                    .to_owned()
            }
            "db-flag" => {
                let Commands::Init { storage, .. } =
                    parse(&["init", "--db", "sqlite:/tmp/from_flag.db"])
                        .command
                        .expect("subcommand")
                else {
                    unreachable!("parse yields Commands::Init")
                };
                format!("db={}", storage.db)
            }
            "db-env" => {
                let Commands::Init { storage, .. } = parse(&["init"]).command.expect("subcommand")
                else {
                    unreachable!("parse yields Commands::Init")
                };
                format!("db={}", storage.db)
            }
            _ => unreachable!("parent owns the closed CLI parser child scenario set"),
        };
        println!("\nCLI_TEST_PROJECTION={projection}");
    }

    // --- storage_path precedence ---

    #[test]
    fn create_pg_db_parses_bootstrap_and_target_urls() {
        let cli = parse(&[
            "create-pg-db",
            "--bootstrap-db",
            "postgres://postgres@localhost/postgres",
            "--bootstrap-password-file",
            "/run/secrets/bootstrap",
            "--app-db",
            "postgres://jaunder@localhost/jaunder",
            "--app-role-password-file",
            "/run/secrets/app-role",
        ]);
        let Commands::CreatePgDb { pg } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::CreatePgDb")
        };
        // Asserted on the parsed values, not a rendered URL — so this test has no
        // dependence on how a connection string is formatted or redacted.
        assert_eq!(pg.bootstrap_db.options().get_username(), "postgres");
        assert_eq!(pg.bootstrap_db.options().get_database(), Some("postgres"));
        assert_eq!(pg.app_db.role().to_string(), "jaunder");
        assert_eq!(pg.app_db.database().to_string(), "jaunder");
        assert_eq!(
            pg.bootstrap_password_file,
            Some(PathBuf::from("/run/secrets/bootstrap"))
        );
        assert_eq!(
            pg.app_role_password_file,
            PathBuf::from("/run/secrets/app-role")
        );
    }

    /// The error from parsing `create-pg-db` with valid URLs and `extra` arguments.
    fn create_pg_db_parse_error(extra: &[&str]) -> clap::Error {
        let mut arguments = vec![
            "jaunder",
            "create-pg-db",
            "--bootstrap-db",
            "postgres://postgres@localhost/postgres",
            "--app-db",
            "postgres://jaunder@localhost/jaunder",
        ];
        arguments.extend_from_slice(extra);
        Cli::try_parse_from(arguments)
            .err()
            .expect("arguments must be rejected")
    }

    #[test]
    fn create_pg_db_requires_an_app_role_password_file() {
        let error = create_pg_db_parse_error(&[]);
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
        assert!(error.to_string().contains("--app-role-password-file"));
    }

    // An inline password would be visible in the process list and shell history.
    #[test]
    fn create_pg_db_accepts_no_inline_app_role_password() {
        let error = create_pg_db_parse_error(&[
            "--app-role-password-file",
            "/run/secrets/app-role",
            "--app-role-password",
            "secret",
        ]);
        assert_eq!(error.kind(), ErrorKind::UnknownArgument);
    }

    #[test]
    fn app_target_extracts_role_and_database() {
        let target: AppTarget = "postgres://jaunder@localhost/jaunder_db".parse().unwrap();
        assert_eq!(target.role().to_string(), "jaunder");
        assert_eq!(target.database().to_string(), "jaunder_db");
    }

    // The rejection lives at the parse boundary: a non-PostgreSQL `--app-db` cannot
    // reach the command.
    //
    // The scheme check this drives is **not** redundant with sqlx. `PgConnectOptions`
    // parses "sqlite:/tmp/jaunder.db" *successfully* — with no authority it defaults the
    // role to the OS user and takes "tmp/jaunder.db" as the database. Without the explicit
    // check, this input would provision a role named after whoever ran the command.
    #[test]
    fn app_target_rejects_a_non_postgres_url() {
        let err = "sqlite:/tmp/jaunder.db".parse::<AppTarget>().unwrap_err();
        assert!(
            err.to_string()
                .contains("--app-db must be a PostgreSQL URL")
        );
    }

    #[test]
    fn bootstrap_db_rejects_a_non_postgres_url() {
        // `.err()` rather than `.unwrap_err()`: the latter needs `BootstrapDb: Debug`,
        // which it deliberately does not have — it holds the bootstrap password.
        let err = "sqlite:/tmp/bootstrap.db"
            .parse::<BootstrapDb>()
            .err()
            .expect("a sqlite URL is not a bootstrap URL");
        assert!(
            err.to_string()
                .contains("--bootstrap-db must be a PostgreSQL URL")
        );
    }

    #[test]
    fn app_target_rejects_a_url_with_no_database() {
        let err = "postgres://app@localhost".parse::<AppTarget>().unwrap_err();
        assert!(
            err.to_string()
                .contains("--app-db must include a PostgreSQL database name")
        );
    }

    // `bootstrap_db` is a `PgConnectOptions`, so a non-PostgreSQL bootstrap URL cannot
    // be constructed — clap rejects it during argument parsing rather than the command
    // rejecting it later.
    #[test]
    fn create_pg_db_rejects_a_non_postgres_bootstrap_url() {
        let result = Cli::try_parse_from([
            "jaunder",
            "create-pg-db",
            "--bootstrap-db",
            "sqlite:/tmp/bootstrap.db",
            "--app-db",
            "postgres://jaunder@localhost/jaunder",
            "--app-role-password-file",
            "/run/secrets/app-role",
        ]);
        let error = result.err().expect("a sqlite bootstrap URL is rejected");
        assert_eq!(error.kind(), ErrorKind::ValueValidation);
        assert!(
            error
                .to_string()
                .contains("--bootstrap-db must be a PostgreSQL URL")
        );
    }

    #[test]
    fn storage_path_default() {
        assert_eq!(
            parse_in_child("storage-default", &[]),
            "storage_path=./data"
        );
    }

    #[test]
    fn storage_path_from_flag() {
        let cli = parse(&["init", "--storage-path", "/tmp/mydata"]);
        let Commands::Init { storage, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::Init")
        };
        assert_eq!(storage.storage_path, PathBuf::from("/tmp/mydata"));
    }

    #[test]
    fn storage_path_flag_beats_env() {
        assert_eq!(
            parse_in_child("storage-flag", &[("JAUNDER_STORAGE_PATH", "/tmp/from_env")]),
            "storage_path=/tmp/from_flag"
        );
    }

    #[test]
    fn storage_path_env_beats_default() {
        assert_eq!(
            parse_in_child("storage-env", &[("JAUNDER_STORAGE_PATH", "/tmp/from_env")]),
            "storage_path=/tmp/from_env"
        );
    }

    #[test]
    fn bind_from_flag() {
        let cli = parse(&["serve", "--bind", "0.0.0.0:8080"]);
        let Commands::Serve { bind, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::Serve")
        };
        assert_eq!(bind, "0.0.0.0:8080".parse::<SocketAddr>().unwrap());
    }

    #[test]
    fn bind_env_beats_default() {
        assert_eq!(
            parse_in_child("bind-env", &[("JAUNDER_BIND", "0.0.0.0:9000")]),
            "bind=0.0.0.0:9000"
        );
    }

    #[test]
    fn environment_from_flag() {
        let cli = parse(&["serve", "--environment", "prod"]);
        let Commands::Serve { environment, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::Serve")
        };
        assert_eq!(environment, DeploymentEnv::Prod);
    }

    #[test]
    fn environment_env_beats_default() {
        assert_eq!(
            parse_in_child("environment-env", &[("JAUNDER_ENV", "prod")]),
            "environment=prod"
        );
    }

    #[test]
    fn trusted_proxies_environment_accepts_trimmed_comma_separated_values() {
        assert_eq!(
            parse_in_child(
                "trusted-proxies-env",
                &[("JAUNDER_TRUSTED_PROXIES", " 10.0.0.2 , 2001:db8::/32 ")],
            ),
            "forwarded"
        );
    }

    #[test]
    fn absent_trusted_proxies_environment_means_empty_trust_set() {
        assert_eq!(parse_in_child("trusted-proxies-env", &[]), "socket");
    }

    #[test]
    fn empty_trusted_proxies_environment_means_empty_trust_set() {
        assert_eq!(
            parse_in_child("trusted-proxies-env", &[("JAUNDER_TRUSTED_PROXIES", "")]),
            "socket"
        );
    }

    #[test]
    fn trusted_proxies_environment_treats_blank_whole_value_as_empty() {
        assert_eq!(
            parse_in_child(
                "trusted-proxies-env",
                &[("JAUNDER_TRUSTED_PROXIES", "  \t ")]
            ),
            "socket"
        );
    }

    #[test]
    fn blank_trusted_proxy_flag_is_invalid_configuration() {
        let stderr = parse_in_child_failure("trusted-proxies-blank-flag", &[]);
        assert!(
            stderr.contains("--trusted-proxy must be a nonempty IP address or CIDR"),
            "unexpected failure: {stderr}"
        );
    }

    #[test]
    fn trusted_proxy_environment_rejects_empty_members_and_invalid_ranges() {
        for value in [",10.0.0.2", "10.0.0.2,", "10.0.0.2,,192.0.2.1", "invalid"] {
            let stderr = parse_in_child_failure(
                "trusted-proxies-env",
                &[("JAUNDER_TRUSTED_PROXIES", value)],
            );
            assert!(
                stderr.contains("trusted proxy") || stderr.contains("invalid"),
                "unexpected failure for {value:?}: {stderr}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn trusted_proxy_environment_rejects_non_unicode_configuration() {
        use std::os::unix::ffi::OsStringExt as _;

        let mut command =
            std::process::Command::new(std::env::current_exe().expect("test executable"));
        command.args([
            "--exact",
            "cli::tests::clap_environment_child",
            "--nocapture",
        ]);
        command.env("JAUNDER_TEST_CLI_SCENARIO", "trusted-proxies-env");
        for name in CLI_ENV_NAMES {
            command.env_remove(name);
        }
        command.env(
            "JAUNDER_TRUSTED_PROXIES",
            std::ffi::OsString::from_vec(vec![0xff]),
        );
        let output = command.output().expect("spawn CLI parser child");
        assert!(
            !output.status.success(),
            "non-Unicode configuration must fail"
        );
        assert!(
            !child_failure_diagnostic(&output.stderr).is_empty(),
            "child must diagnose non-Unicode configuration"
        );
    }

    #[test]
    fn version_flag_reports_the_package_version() {
        let error = Cli::try_parse_inherited_from(["jaunder", "--version"])
            .err()
            .expect("--version must stop parsing");
        assert_eq!(error.kind(), ErrorKind::DisplayVersion);
        assert_eq!(
            error.to_string(),
            format!("jaunder {}\n", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn trusted_proxy_help_declares_only_the_supported_flag_and_environment() {
        use clap::CommandFactory as _;

        let help = Cli::command()
            .find_subcommand_mut("serve")
            .expect("serve subcommand")
            .render_long_help()
            .to_string();
        assert!(help.contains("--trusted-proxy"));
        assert!(help.contains("JAUNDER_TRUSTED_PROXIES"));
        assert!(!help.contains("trusted-proxies-environment"));
    }

    #[test]
    fn trusted_proxy_flags_accept_repeated_addresses_and_cidrs() {
        let Commands::Serve {
            trusted_proxies, ..
        } = parse(&[
            "serve",
            "--trusted-proxy",
            "10.0.0.2",
            "--trusted-proxy",
            "2001:db8::/32",
        ])
        .command
        .expect("subcommand")
        else {
            unreachable!("parse yields Commands::Serve")
        };
        assert_eq!(trusted_proxies.len(), 2);
    }

    #[test]
    fn trusted_proxy_flags_beat_environment() {
        assert_eq!(
            parse_in_child(
                "trusted-proxies-flag",
                &[("JAUNDER_TRUSTED_PROXIES", "192.0.2.0/24")],
            ),
            "forwarded"
        );
    }

    // --- skip_if_exists flag ---

    #[test]
    fn skip_if_exists_defaults_false() {
        let cli = parse(&["init"]);
        let Commands::Init { skip_if_exists, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::Init")
        };
        assert!(!skip_if_exists);
    }

    #[test]
    fn skip_if_exists_flag_sets_true() {
        let cli = parse(&["init", "--skip-if-exists"]);
        let Commands::Init { skip_if_exists, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::Init")
        };
        assert!(skip_if_exists);
    }

    // --- db precedence ---

    #[test]
    fn db_default() {
        assert_eq!(parse_in_child("db-env", &[]), "db=sqlite:./data/jaunder.db");
    }

    #[test]
    fn db_from_flag() {
        let cli = parse(&["init", "--db", "sqlite:/tmp/test.db"]);
        let Commands::Init { storage, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::Init")
        };
        assert_eq!(storage.db.to_string(), "sqlite:/tmp/test.db");
    }

    #[test]
    fn postgres_db_from_flag() {
        let cli = parse(&["init", "--db", "postgres://jaunder@localhost/testdb"]);
        let Commands::Init { storage, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::Init")
        };
        assert_eq!(
            storage.db.to_string(),
            "postgres://jaunder@localhost/testdb"
        );
    }

    #[test]
    fn db_flag_beats_env() {
        assert_eq!(
            parse_in_child("db-flag", &[("JAUNDER_DB", "sqlite:/tmp/from_env.db")]),
            "db=sqlite:/tmp/from_flag.db"
        );
    }

    #[test]
    fn db_env_beats_default() {
        assert_eq!(
            parse_in_child("db-env", &[("JAUNDER_DB", "sqlite:/tmp/from_env.db")]),
            "db=sqlite:/tmp/from_env.db"
        );
    }

    // --- user-create ---

    #[test]
    fn user_create_parses_username_and_password() {
        let cli = parse(&[
            "user-create",
            "--username",
            "alice",
            "--password",
            "secret123",
        ]);
        let Commands::UserCreate {
            username,
            password,
            display_name,
            ..
        } = cli.command.expect("subcommand")
        else {
            unreachable!("parse yields Commands::UserCreate")
        };
        assert_eq!(username, "alice");
        assert_eq!(password.as_ref().map(Password::as_ref), Some("secret123"));
        assert_eq!(display_name, None);
    }

    #[test]
    fn user_create_parses_display_name() {
        let cli = parse(&[
            "user-create",
            "--username",
            "alice",
            "--password",
            "secret123",
            "--display-name",
            "Alice Smith",
        ]);
        let Commands::UserCreate { display_name, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::UserCreate")
        };
        assert_eq!(display_name, Some(parse_display_name("Alice Smith")));
    }

    #[test]
    fn user_create_password_optional() {
        let cli = parse(&["user-create", "--username", "alice"]);
        let Commands::UserCreate { password, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::UserCreate")
        };
        assert!(password.is_none());
    }

    #[test]
    fn user_create_missing_username_is_clap_error() {
        let result = Cli::try_parse_from(["jaunder", "user-create", "--password", "secret123"]);
        assert!(result.is_err());
    }

    #[test]
    fn user_create_malformed_username_is_clap_error() {
        // The `Username` value parser rejects a bad username at parse time, before
        // any handler runs, rather than surfacing it as a later runtime error.
        let result = Cli::try_parse_from(["jaunder", "user-create", "--username", "bad name"]);
        assert!(result.is_err());
    }

    #[test]
    fn user_create_malformed_password_is_clap_error() {
        let result = Cli::try_parse_from([
            "jaunder",
            "user-create",
            "--username",
            "alice",
            "--password",
            "short",
        ]);
        let Err(err) = result else {
            unreachable!("an invalid password is rejected at parse")
        };
        assert!(
            err.to_string().contains("at least 8 characters"),
            "the clap error must name the password constraint; got: {err}"
        );
    }

    // --- app-password-create ---

    #[test]
    fn app_password_create_malformed_label_is_clap_error() {
        // The `SessionLabel` value parser rejects at parse time, before any handler
        // opens the database — a typo'd label must not pay a database connection
        // before being told it is invalid (#690).
        let over = "a".repeat(MAX_SESSION_LABEL_CHARS + 1);
        for bad in ["", over.as_str()] {
            let result = Cli::try_parse_from([
                "jaunder",
                "app-password-create",
                "--username",
                "alice",
                "--label",
                bad,
            ]);
            let Err(err) = result else {
                unreachable!("an invalid label is rejected at parse")
            };
            // The error must *name the constraint*: "invalid value" alone leaves an
            // operator with no idea what the rule is.
            assert!(
                err.to_string().contains("non-empty and at most"),
                "the clap error must name the constraint; got: {err}"
            );
        }
    }

    /// The `default_value` literal is itself parsed by `SessionLabel`, so a typo in it
    /// would otherwise fail only at runtime, on every invocation that omits `--label`.
    #[test]
    fn app_password_create_label_defaults_to_app_password() {
        let cli = parse(&["app-password-create", "--username", "alice"]);
        let Commands::AppPasswordCreate { label, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::AppPasswordCreate")
        };
        assert_eq!(label, "app-password");
    }

    // --- user-invite ---

    #[test]
    fn user_invite_parses_expires_in() {
        let cli = parse(&["user-invite", "--expires-in", "48"]);
        let Commands::UserInvite { expires_in, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::UserInvite")
        };
        assert_eq!(expires_in, Some(parse_invite_ttl_hours("48")));
    }

    #[test]
    fn user_invite_expires_in_optional() {
        let cli = parse(&["user-invite"]);
        let Commands::UserInvite { expires_in, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::UserInvite")
        };
        assert_eq!(expires_in, None);
    }

    // --- smtp-test ---

    #[test]
    fn smtp_test_parses_to() {
        let cli = parse(&["smtp-test", "--to", "alice@example.com"]);
        let Commands::SmtpTest { to, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::SmtpTest")
        };
        assert_eq!(to, parse_email("alice@example.com"));
    }

    #[test]
    fn smtp_test_missing_to_is_clap_error() {
        let result = Cli::try_parse_from(["jaunder", "smtp-test"]);
        assert!(result.is_err());
    }

    #[test]
    fn smtp_test_malformed_to_is_clap_error() {
        let result = Cli::try_parse_from(["jaunder", "smtp-test", "--to", "not-an-email"]);
        let Err(err) = result else {
            unreachable!("an invalid email is rejected at parse")
        };
        assert!(
            err.to_string().contains("invalid email address"),
            "the clap error must name the email constraint; got: {err}"
        );
    }

    // --- backup / restore ---

    #[test]
    fn backup_path_optional() {
        let cli = parse(&["backup"]);
        let Commands::Backup { mode, path, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::Backup")
        };
        assert_eq!(mode, CliBackupMode::Directory);
        assert_eq!(path, None);
    }

    #[test]
    fn backup_parses_path() {
        let cli = parse(&["backup", "--path", "/tmp/backup"]);
        let Commands::Backup { path, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::Backup")
        };
        assert_eq!(path, Some(PathBuf::from("/tmp/backup")));
    }

    #[test]
    fn backup_parses_archive_mode() {
        let cli = parse(&[
            "backup",
            "--mode",
            "archive",
            "--path",
            "/tmp/backup.tar.gz",
        ]);
        let Commands::Backup { mode, path, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::Backup")
        };
        assert_eq!(mode, CliBackupMode::Archive);
        assert_eq!(path, Some(PathBuf::from("/tmp/backup.tar.gz")));
    }

    #[test]
    fn restore_parses_required_path() {
        let cli = parse(&["restore", "/tmp/backup"]);
        let Commands::Restore { path, .. } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::Restore")
        };
        assert_eq!(path, PathBuf::from("/tmp/backup"));
    }

    #[test]
    fn restore_missing_path_is_clap_error() {
        let result = Cli::try_parse_from(["jaunder", "restore"]);
        assert!(result.is_err());
    }

    // --- site-config ---

    // --- websub dead-letters ---

    #[test]
    fn websub_dead_letters_list_parses_both_phases_and_a_stable_cursor() {
        for (phase_arg, expected_phase) in [
            ("regeneration", FeedEventPhase::Regeneration),
            ("publication", FeedEventPhase::Publication),
        ] {
            let cli = parse(&[
                "websub",
                "dead-letters",
                "list",
                phase_arg,
                "--cursor",
                "2026-09-03T12:00:00Z,42",
                "--page-size",
                "2",
            ]);
            let Commands::Websub {
                action:
                    WebsubAction::DeadLetters {
                        action:
                            DeadLetterAction::List {
                                phase,
                                cursor,
                                page_size,
                                ..
                            },
                    },
            } = cli.command.expect("subcommand")
            else {
                unreachable!("parse yields websub dead-letter list")
            };
            assert_eq!(phase, expected_phase);
            assert_eq!(page_size, PageSize::try_from(2).unwrap());
            assert_eq!(
                FeedEventDeadLetterCursor::from(cursor.expect("cursor")),
                FeedEventDeadLetterCursor {
                    terminal_at: "2026-09-03T12:00:00Z".parse().unwrap(),
                    id: FeedEventId::from(42),
                }
            );
        }
    }

    #[test]
    fn websub_dead_letters_list_rejects_invalid_page_size_and_cursor() {
        for args in [
            vec![
                "jaunder",
                "websub",
                "dead-letters",
                "list",
                "regeneration",
                "--page-size",
                "51",
            ],
            vec![
                "jaunder",
                "websub",
                "dead-letters",
                "list",
                "publication",
                "--cursor",
                "not-a-cursor",
            ],
            vec![
                "jaunder",
                "websub",
                "dead-letters",
                "list",
                "publication",
                "--cursor",
                ",42",
            ],
            vec![
                "jaunder",
                "websub",
                "dead-letters",
                "list",
                "publication",
                "--cursor",
                "2026-09-03T12:00:00Z,",
            ],
            vec![
                "jaunder",
                "websub",
                "dead-letters",
                "list",
                "publication",
                "--cursor",
                "2026-09-03T12:00:00Z,42,43",
            ],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }

    #[test]
    fn websub_dead_letters_redrive_parses_exact_ids() {
        let cli = parse(&["websub", "dead-letters", "redrive", "42", "43"]);
        let Commands::Websub {
            action:
                WebsubAction::DeadLetters {
                    action: DeadLetterAction::Redrive { ids, .. },
                },
        } = cli.command.expect("subcommand")
        else {
            unreachable!("parse yields websub dead-letter redrive")
        };
        assert_eq!(ids, vec![FeedEventId::from(42), FeedEventId::from(43)]);
    }

    // --- job-queue dead-letters ---

    fn job_dead_letters(args: &[&str]) -> Result<JobDeadLetterAction, clap::Error> {
        let all = ["jaunder", "job-queue", "dead-letters"]
            .into_iter()
            .chain(args.iter().copied());
        let Commands::JobQueue {
            action: JobQueueAction::DeadLetters { action },
        } = Cli::try_parse_from(all)?.command.expect("subcommand")
        else {
            unreachable!("parse yields job-queue dead-letters")
        };
        Ok(action)
    }

    #[test]
    fn job_dead_letters_parse_a_kind_a_stable_cursor_and_exact_ids() {
        let cursor = "2026-11-30T12:00:00Z,42";
        let list = ["list", "--kind", "test.letter", "--cursor", cursor];
        let Ok(JobDeadLetterAction::List {
            kind,
            cursor,
            page_size,
            ..
        }) = job_dead_letters(&list)
        else {
            unreachable!("parse yields a list")
        };
        assert_eq!(kind.expect("kind").to_string(), "test.letter");
        let cursor = cursor.expect("cursor").to_string();
        assert_eq!(cursor, "2026-11-30T12:00:00.000000000Z,42");
        assert_eq!(page_size, PageSize::default());

        let Ok(JobDeadLetterAction::Redrive { ids, .. }) =
            job_dead_letters(&["redrive", "42", "43"])
        else {
            unreachable!("parse yields a redrive")
        };
        assert_eq!(ids, [42, 43].map(JobId::from));
    }

    #[test]
    fn job_dead_letters_rejects_a_blank_kind_a_bad_cursor_and_no_ids() {
        for args in [
            &["list", "--kind", " "][..],
            &["list", "--cursor", "2026-11-30T12:00:00Z,one"],
            &["list", "--page-size", "51"],
            &["redrive"],
            &["redrive", "one"],
        ] {
            assert!(job_dead_letters(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn site_config_set_parses_positional_key_value() {
        let cli = parse(&["site-config", "set", "feeds.websub_hub_url", "https://h/"]);
        let Commands::SiteConfig { action } = cli.command.expect("subcommand") else {
            unreachable!("parse yields site-config")
        };
        let SiteConfigAction::Set { key, value, .. } = action else {
            unreachable!("parse yields set")
        };
        assert_eq!(key, SiteConfigKey::FeedsWebsubHubUrl);
        assert_eq!(value, "https://h/");
    }

    #[test]
    fn site_config_set_allows_hyphen_leading_value() {
        let cli = parse(&["site-config", "set", "site.title", "-dashy"]);
        let Commands::SiteConfig { action } = cli.command.expect("subcommand") else {
            unreachable!("parse yields site-config")
        };
        let SiteConfigAction::Set { value, .. } = action else {
            unreachable!("parse yields set")
        };
        assert_eq!(value, "-dashy");
    }

    #[test]
    fn site_config_set_accepts_db_flag_after_positionals() {
        // The allow_hyphen_values value must not swallow the flattened --db flag.
        let cli = parse(&[
            "site-config",
            "set",
            "site.title",
            "val",
            "--db",
            "sqlite:./x.db",
        ]);
        let Commands::SiteConfig { action } = cli.command.expect("subcommand") else {
            unreachable!("parse yields site-config")
        };
        let SiteConfigAction::Set { key, value, .. } = action else {
            unreachable!("parse yields set")
        };
        assert_eq!((key, value.as_str()), (SiteConfigKey::SiteTitle, "val"));
    }

    #[test]
    fn site_config_get_parses_key() {
        let cli = parse(&["site-config", "get", "site.title"]);
        let Commands::SiteConfig { action } = cli.command.expect("subcommand") else {
            unreachable!("parse yields site-config")
        };
        let SiteConfigAction::Get { key, .. } = action else {
            unreachable!("parse yields get")
        };
        assert_eq!(key, SiteConfigKey::SiteTitle);
    }

    #[test]
    fn site_config_list_parses() {
        let cli = parse(&["site-config", "list"]);
        assert!(matches!(
            cli.command,
            Some(Commands::SiteConfig {
                action: SiteConfigAction::List { .. },
            })
        ));
    }

    #[test]
    fn site_config_unset_parses_key() {
        let cli = parse(&["site-config", "unset", "site.title"]);
        let Commands::SiteConfig { action } = cli.command.expect("subcommand") else {
            unreachable!("parse yields site-config")
        };
        let SiteConfigAction::Unset { key, .. } = action else {
            unreachable!("parse yields unset")
        };
        assert_eq!(key, SiteConfigKey::SiteTitle);
    }

    // --- shut-down ---

    #[test]
    fn shut_down_parses_default_storage_and_timeout() {
        let cli = parse(&["shut-down"]);
        let Commands::ShutDown { storage, timeout } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::ShutDown")
        };
        assert_eq!(storage.storage_path, PathBuf::from("./data"));
        assert_eq!(timeout.get(), 900);
    }

    #[test]
    fn shut_down_parses_selected_storage_and_timeout() {
        let cli = parse(&[
            "shut-down",
            "--storage-path",
            "/tmp/shutdown-target",
            "--timeout",
            "45",
        ]);
        let Commands::ShutDown { storage, timeout } = cli.command.expect("subcommand") else {
            unreachable!("parse yields Commands::ShutDown")
        };
        assert_eq!(storage.storage_path, PathBuf::from("/tmp/shutdown-target"));
        assert_eq!(timeout.get(), 45);
    }

    #[test]
    fn shut_down_rejects_non_positive_timeout() {
        for timeout in ["0", "-1"] {
            assert!(
                Cli::try_parse_from(["jaunder", "shut-down", "--timeout", timeout]).is_err(),
                "{timeout} must not parse as a timeout"
            );
        }
    }

    #[test]
    fn shut_down_help_describes_operator_contract() {
        let help = Cli::try_parse_from(["jaunder", "shut-down", "--help"])
            .err()
            .expect("help exits through clap")
            .to_string();
        for topic in [
            "Linux only",
            "storage directory",
            "exit",
            "runtime identity",
            "missing",
            "malformed",
            "dead",
            "start-time-mismatched",
            "starting",
            "timeout",
            "escalation",
            "final backup",
            "900",
            "Non-Linux",
        ] {
            assert!(help.contains(topic), "help must describe {topic}: {help}");
        }
    }

    #[test]
    fn shut_down_is_not_a_serve_command() {
        let cli = parse(&["shut-down"]);
        assert!(!cli.command.expect("subcommand").is_serve());
    }

    #[test]
    fn serve_is_the_only_server_diagnostics_command() {
        let cli = parse(&["serve"]);
        let command = cli.command.expect("serve subcommand");
        assert!(command.is_serve());

        let cli = parse(&["site-config", "set", "site.title", "Title"]);
        let command = cli.command.expect("site-config subcommand");
        assert!(!command.is_serve());
    }

    #[test]
    fn theme_actions_parse_the_explicit_repository_and_output_operands() {
        let Commands::Theme {
            action: ThemeAction::Check { repository },
        } = parse(&["theme", "check", "/tmp/theme"])
            .command
            .expect("theme check")
        else {
            unreachable!("parse yields ThemeAction::Check")
        };
        assert_eq!(repository, PathBuf::from("/tmp/theme"));

        let Commands::Theme {
            action: ThemeAction::Package { repository, output },
        } = parse(&[
            "theme",
            "package",
            "/tmp/theme",
            "--output",
            "/tmp/theme.zip",
        ])
        .command
        .expect("theme package")
        else {
            unreachable!("parse yields ThemeAction::Package")
        };
        assert_eq!(repository, PathBuf::from("/tmp/theme"));
        assert_eq!(output, PathBuf::from("/tmp/theme.zip"));

        let Commands::Theme {
            action:
                ThemeAction::Thumbnail {
                    repository,
                    browser,
                    output,
                },
        } = parse(&[
            "theme",
            "thumbnail",
            "/tmp/theme",
            "--browser",
            "/usr/bin/chromium",
            "--output",
            "/tmp/preview.png",
        ])
        .command
        .expect("theme thumbnail")
        else {
            unreachable!("parse yields ThemeAction::Thumbnail")
        };
        assert_eq!(repository, PathBuf::from("/tmp/theme"));
        assert_eq!(browser, PathBuf::from("/usr/bin/chromium"));
        assert_eq!(output, PathBuf::from("/tmp/preview.png"));
        assert!(Cli::try_parse_from(["jaunder", "theme", "package", "/tmp/theme"]).is_err());
        assert!(Cli::try_parse_from(["jaunder", "theme", "thumbnail", "/tmp/theme"]).is_err());
    }

    #[test]
    fn site_config_set_missing_value_is_clap_error() {
        assert!(Cli::try_parse_from(["jaunder", "site-config", "set", "site.title"]).is_err());
    }

    /// The registry is closed at the CLI door (#687): a key it does not know is a clap
    /// parse failure, so an unknown key never reaches storage at all — and the message
    /// names the offending key so the operator can see which one it was.
    #[test]
    fn site_config_rejects_an_unknown_key() {
        for argv in [
            vec!["jaunder", "site-config", "set", "site.nope", "v"],
            vec!["jaunder", "site-config", "get", "site.nope"],
            vec!["jaunder", "site-config", "unset", "site.nope"],
        ] {
            // `.err()` rather than `unwrap_err()`: `Cli` is not `Debug`, so the `Ok`
            // side cannot be formatted for a panic message.
            let rendered = Cli::try_parse_from(&argv)
                .err()
                .expect("an unknown key must not parse")
                .to_string();
            assert!(
                rendered.contains("site.nope"),
                "the parse error must name the offending key: {rendered}"
            );
        }
    }

    #[test]
    fn test_deployment_env() {
        assert!(!DeploymentEnv::Dev.is_prod());
        assert!(DeploymentEnv::Prod.is_prod());
        assert_eq!(DeploymentEnv::Dev.to_string(), "dev");
        assert_eq!(DeploymentEnv::Prod.to_string(), "prod");
    }

    // --- backup_mode conversion ---

    #[test]
    fn cli_backup_mode_converts_directory() {
        assert_eq!(
            BackupMode::from(CliBackupMode::Directory),
            BackupMode::Directory
        );
    }

    #[test]
    fn cli_backup_mode_converts_archive() {
        assert_eq!(
            BackupMode::from(CliBackupMode::Archive),
            BackupMode::Archive
        );
    }
}
