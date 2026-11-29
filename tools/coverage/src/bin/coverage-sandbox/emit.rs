use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use coverage::status::{
    self, CoverageStatus, Population, ProcessOutcome, RequiredStage, StageResult, StatusCategory,
    TestCensus,
};
use serde_json::Value;

/// Where the `coverage` nextest profile writes JUnit, relative to the workspace
/// root `emit` runs in (`.config/nextest.toml`).
const JUNIT_PATH: &str = "target/nextest/coverage/junit.xml";
const LLVM_COV_ENVIRONMENT_SCRIPT: &str = r#"environment="$(cargo llvm-cov show-env --export-prefix)" || exit; eval "$environment" || exit; exec "$@""#;

#[derive(Debug)]
struct CommandSpec {
    stage: RequiredStage,
    program: &'static str,
    arguments: Vec<&'static str>,
}

#[derive(Debug)]
struct CapturedCommand {
    status: ExitStatus,
    stdout: String,
    output: String,
}

/// `sh` arguments that run `command` in the environment `show-env` sets, so that
/// every coverage command agrees on the target directory.
fn in_llvm_cov_environment(command: &[&'static str]) -> Vec<&'static str> {
    [&["-c", LLVM_COV_ENVIRONMENT_SCRIPT, "--"], command].concat()
}

fn required_stage_commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            stage: RequiredStage::WorkspaceResolution,
            program: "cargo",
            arguments: vec![
                "metadata",
                "--manifest-path",
                "Cargo.toml",
                "--format-version",
                "1",
                "--no-deps",
            ],
        },
        CommandSpec {
            stage: RequiredStage::TestCensus,
            program: "sh",
            arguments: in_llvm_cov_environment(&[
                "cargo",
                "nextest",
                "list",
                "--workspace",
                "--message-format",
                "json",
                // The census is the workspace's instrumented build; its HTML
                // timings attribute compile time per unit (stable, unlike JSON).
                "--timings",
            ]),
        },
        CommandSpec {
            stage: RequiredStage::InstrumentedTestRun,
            program: "sh",
            arguments: in_llvm_cov_environment(&[
                "cargo",
                "nextest",
                "run",
                "--workspace",
                "--profile",
                "coverage",
                "--no-fail-fast",
            ]),
        },
    ]
}

fn coverage_report_arguments(format: &'static str) -> Vec<&'static str> {
    in_llvm_cov_environment(&["cargo", "llvm-cov", "report", format])
}

/// Removes every earlier profile and workspace binary: the report reads all it
/// finds, and attributes hits to the lines each binary recorded (#2221).
/// cargo-llvm-cov only warns when its inner `cargo clean` fails, so this command
/// denies warnings; `show-env` always prints one, so it must not.
fn cleanup_arguments() -> Vec<&'static str> {
    in_llvm_cov_environment(&[
        "env",
        "CARGO_LLVM_COV_DENY_WARNINGS=1",
        "cargo",
        "llvm-cov",
        "clean",
        "--workspace",
    ])
}

fn new_status() -> CoverageStatus {
    CoverageStatus {
        version: status::COVERAGE_STATUS_VERSION,
        category: StatusCategory::Infra,
        stages: RequiredStage::ALL
            .into_iter()
            .map(|stage| StageResult {
                stage,
                outcome: ProcessOutcome::NotRun,
                duration_ms: None,
                started_unix_ms: None,
            })
            .collect(),
        population: Population {
            expected: 0,
            executed: 0,
            ignored: 0,
        },
        failed_tests: vec![],
        missing_tests: vec![],
        infra_detail: Some("coverage producer did not complete".into()),
    }
}

fn set_stage(status: &mut CoverageStatus, stage: RequiredStage, outcome: ProcessOutcome) {
    status
        .stages
        .iter_mut()
        .find(|result| result.stage == stage)
        .expect("required stage")
        .outcome = outcome;
}

/// When a stage started, by both clocks: the monotonic one times the stage, and
/// the wall clock lets `dev` place it in the run's trace.
#[derive(Clone, Copy)]
struct Started {
    instant: Instant,
    wall: SystemTime,
}

impl Started {
    fn now() -> Self {
        Self {
            instant: Instant::now(),
            wall: SystemTime::now(),
        }
    }
}

/// Records a stage's start and duration together, as `validate` requires; a
/// wall clock that cannot be expressed in Unix milliseconds records neither.
fn record_duration(status: &mut CoverageStatus, stage: RequiredStage, started: Started) {
    let result = status
        .stages
        .iter_mut()
        .find(|result| result.stage == stage)
        .expect("required stage");
    result.started_unix_ms = started
        .wall
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_millis()).ok());
    result.duration_ms = result
        .started_unix_ms
        .map(|_| started.instant.elapsed().as_millis());
}

#[cfg(test)]
fn status_for_required_stage_failure(
    stage: RequiredStage,
    outcome: ProcessOutcome,
) -> CoverageStatus {
    let mut status = new_status();
    set_stage(&mut status, stage, outcome);
    status.infra_detail = Some(format!("{} failed", stage.as_str()));
    status
}

fn record_infra(status: &mut CoverageStatus, stage: RequiredStage, detail: &str) {
    status.category = StatusCategory::Infra;
    status.infra_detail = Some(format!("{}: {detail}", stage.as_str()));
}

fn record_evidence_error(status: &mut CoverageStatus, stage: RequiredStage, detail: &str) {
    set_stage(
        status,
        stage,
        ProcessOutcome::EvidenceError {
            evidence_error: detail.into(),
        },
    );
    record_infra(status, stage, detail);
}

fn command_outcome(status: ExitStatus) -> ProcessOutcome {
    match status.code() {
        Some(0) => ProcessOutcome::success(),
        Some(exit_code) => ProcessOutcome::ExitCode { exit_code },
        None => ProcessOutcome::Signal,
    }
}

fn final_category(
    instrumented_outcome: &ProcessOutcome,
    failed_tests: &[String],
) -> StatusCategory {
    if instrumented_outcome.is_success() {
        StatusCategory::TestsOk
    } else if matches!(
        instrumented_outcome,
        ProcessOutcome::ExitCode { exit_code } if *exit_code != 0
    ) && !failed_tests.is_empty()
    {
        StatusCategory::TestFailure
    } else {
        StatusCategory::Infra
    }
}
fn complete_status(status: &mut CoverageStatus, outcome: &ProcessOutcome, infra_detail: &str) {
    match final_category(outcome, &status.failed_tests) {
        category @ (StatusCategory::TestsOk | StatusCategory::TestFailure) => {
            status.category = category;
            status.infra_detail = None;
        }
        StatusCategory::Infra => {
            record_infra(status, RequiredStage::InstrumentedTestRun, infra_detail);
        }
    }
}

fn run_capture(command: &mut Command) -> Result<CapturedCommand> {
    let output = command
        .output()
        .with_context(|| format!("spawning {command:?}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let mut combined = stdout.clone();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok(CapturedCommand {
        status: output.status,
        stdout,
        output: combined,
    })
}

fn write_status(out: &Path, status: &CoverageStatus) -> Result<()> {
    status.validate().context("validating coverage status")?;
    fs::write(out.join("status.json"), status.to_json())
        .with_context(|| format!("writing {}/status.json", out.display()))
}

fn write_diagnostic(diag: &Path, name: &str, output: &str) {
    let _ = fs::write(diag.join(name), output);
}

fn command_failure(
    status: &mut CoverageStatus,
    stage: RequiredStage,
    command: Result<CapturedCommand>,
    diag: &Path,
    log_name: &str,
) -> Option<CapturedCommand> {
    match command {
        Ok(command) => {
            write_diagnostic(diag, log_name, &command.output);
            let outcome = command_outcome(command.status);
            set_stage(status, stage, outcome.clone());
            if outcome.is_success() {
                Some(command)
            } else {
                record_infra(status, stage, "command exited unsuccessfully");
                None
            }
        }
        Err(_) => {
            set_stage(
                status,
                stage,
                ProcessOutcome::SpawnError {
                    spawn_error: "could not spawn command".into(),
                },
            );
            record_infra(status, stage, "could not spawn command");
            None
        }
    }
}

fn load_junit_census() -> Result<TestCensus> {
    status::parse_junit_census(&fs::read_to_string(JUNIT_PATH).context("reading JUnit report")?)
}

fn report_command(
    stage: RequiredStage,
    command: &mut Command,
    status: &mut CoverageStatus,
    diag: &Path,
    name: &str,
) -> Option<String> {
    command_failure(status, stage, run_capture(command), diag, name).map(|command| command.stdout)
}

/// Emit the shared merged-profile reports, retaining a valid red status on every
/// expected report or artifact failure.
fn emit_reports(
    out: &Path,
    diag: &Path,
    status: &mut CoverageStatus,
    coverage_root: &str,
    analysis_root: &str,
) -> Result<()> {
    let text_started = Started::now();
    let Some(text) = report_command(
        RequiredStage::TextReport,
        Command::new("sh").args(coverage_report_arguments("--text")),
        status,
        diag,
        "text-report.log",
    ) else {
        record_duration(status, RequiredStage::TextReport, text_started);
        return write_status(out, status);
    };
    if fs::write(
        out.join("coverage-report.txt"),
        coverage::pathnorm::normalize_report_text(&text, coverage_root),
    )
    .is_err()
    {
        record_evidence_error(
            status,
            RequiredStage::TextReport,
            "could not write text report",
        );
        record_duration(status, RequiredStage::TextReport, text_started);
        return write_status(out, status);
    }
    record_duration(status, RequiredStage::TextReport, text_started);

    let lcov_started = Started::now();
    let lcov = out.join("coverage-report.lcov");
    let Some(lcov_path) = lcov.to_str() else {
        record_evidence_error(
            status,
            RequiredStage::LcovReport,
            "invalid LCOV report path",
        );
        record_duration(status, RequiredStage::LcovReport, lcov_started);
        return write_status(out, status);
    };
    if report_command(
        RequiredStage::LcovReport,
        Command::new("sh")
            .args(coverage_report_arguments("--lcov"))
            .args(["--output-path", lcov_path]),
        status,
        diag,
        "lcov-report.log",
    )
    .is_none()
    {
        record_duration(status, RequiredStage::LcovReport, lcov_started);
        return write_status(out, status);
    }
    if coverage_root != analysis_root {
        let remapped = fs::read_to_string(&lcov)
            .map(|raw| remap_lcov_source_root(&raw, coverage_root, analysis_root));
        if remapped
            .and_then(|contents| fs::write(&lcov, contents))
            .is_err()
        {
            record_evidence_error(
                status,
                RequiredStage::LcovReport,
                "could not remap LCOV source paths",
            );
            record_duration(status, RequiredStage::LcovReport, lcov_started);
            return write_status(out, status);
        }
    }
    record_duration(status, RequiredStage::LcovReport, lcov_started);

    let crap_started = Started::now();
    let raw_crap = out.join("crap-report.raw.json");
    let Some(raw_crap_path) = raw_crap.to_str() else {
        record_evidence_error(
            status,
            RequiredStage::CrapReport,
            "invalid CRAP report path",
        );
        record_duration(status, RequiredStage::CrapReport, crap_started);
        return write_status(out, status);
    };
    if report_command(
        RequiredStage::CrapReport,
        Command::new("cargo").args([
            "crap",
            "--workspace",
            "--lcov",
            lcov_path,
            "--exclude",
            "**/tests/**",
            "--format",
            "json",
            "--output",
            raw_crap_path,
        ]),
        status,
        diag,
        "crap-report.log",
    )
    .is_none()
    {
        record_duration(status, RequiredStage::CrapReport, crap_started);
        return write_status(out, status);
    }
    let crap = match fs::read_to_string(&raw_crap)
        .ok()
        .and_then(|raw| normalize_crap_paths(&raw, analysis_root).ok())
    {
        Some(crap) => crap,
        None => {
            record_evidence_error(status, RequiredStage::CrapReport, "invalid CRAP report");
            record_duration(status, RequiredStage::CrapReport, crap_started);
            return write_status(out, status);
        }
    };
    if fs::write(out.join("crap-report.json"), crap).is_err() {
        record_evidence_error(
            status,
            RequiredStage::CrapReport,
            "could not write CRAP report",
        );
        record_duration(status, RequiredStage::CrapReport, crap_started);
        return write_status(out, status);
    }
    record_duration(status, RequiredStage::CrapReport, crap_started);
    Ok(())
}

/// The instrumented `jaunder` executable the census's workspace test build
/// produced for `CARGO_BIN_EXE_jaunder`. Reusing it avoids a second build with a
/// different feature set; nextest owns the target/profile layout.
fn census_executable(census: &str) -> Result<PathBuf> {
    let value: Value = serde_json::from_str(census).context("parsing nextest census")?;
    let meta = &value["rust-build-meta"];
    let target = census_target_directory(meta)?;
    let mut executable = None;
    for binaries in meta["non-test-binaries"]
        .as_object()
        .context("census has no non-test binaries")?
        .values()
    {
        for binary in binaries.as_array().context("invalid non-test binaries")? {
            if binary["name"] == "jaunder" && binary["kind"] == "bin-exe" {
                let path = binary["path"]
                    .as_str()
                    .context("non-test binary has no path")?;
                if executable.replace(target.join(path)).is_some() {
                    bail!("expected one instrumented Jaunder executable");
                }
            }
        }
    }
    executable.context("census did not list the instrumented Jaunder executable")
}

/// The census build's target directory, as nextest reports it: `llvm-cov
/// show-env` may redirect Cargo's, so the census is the authority.
fn census_target_directory(meta: &Value) -> Result<PathBuf> {
    meta["target-directory"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .context("census has no absolute target directory")
}

/// Copies Cargo's HTML timings for the census build into `diag`, best-effort:
/// a missing report is a diagnostic gap, never a stage failure.
fn copy_census_timings(census: &str, diag: &Path) {
    let target = serde_json::from_str::<Value>(census)
        .ok()
        .and_then(|value| census_target_directory(&value["rust-build-meta"]).ok());
    if let Some(target) = target {
        let _ = fs::copy(
            target.join("cargo-timings/cargo-timing.html"),
            diag.join("cargo-timing.html"),
        );
    }
}

/// Run the instrumented suite and emit reports + status + diagnostics into `out`.
///
/// Required stages always leave a validated, red `status.json` when they can be
/// started. Raw process output is diagnostic-only; it never supplies success.
pub fn run(out: &str) -> Result<()> {
    let out = Path::new(out);
    let diag = out.join("diagnostics");
    fs::create_dir_all(&diag).with_context(|| format!("creating {}", diag.display()))?;
    let abs_root = std::env::current_dir()?.to_string_lossy().into_owned();
    let mut status = new_status();
    let commands = required_stage_commands();

    let metadata = &commands[0];
    let metadata_started = Started::now();
    let mut command = Command::new(metadata.program);
    command.args(&metadata.arguments);
    let metadata_result = command_failure(
        &mut status,
        metadata.stage,
        run_capture(&mut command),
        &diag,
        "metadata.log",
    );
    record_duration(&mut status, metadata.stage, metadata_started);
    let Some(_) = metadata_result else {
        write_status(out, &status)?;
        return Ok(());
    };

    let cleanup_started = Started::now();
    let cleanup = run_capture(Command::new("sh").args(cleanup_arguments()));
    let cleanup_result = command_failure(
        &mut status,
        RequiredStage::ProfileCleanup,
        cleanup,
        &diag,
        "profile-cleanup.log",
    );
    let Some(_) = cleanup_result else {
        record_duration(&mut status, RequiredStage::ProfileCleanup, cleanup_started);
        write_status(out, &status)?;
        return Ok(());
    };
    if let Err(error) = fs::remove_file(JUNIT_PATH)
        && error.kind() != ErrorKind::NotFound
    {
        record_evidence_error(
            &mut status,
            RequiredStage::ProfileCleanup,
            "could not clear JUnit report",
        );
        record_duration(&mut status, RequiredStage::ProfileCleanup, cleanup_started);
        write_status(out, &status)?;
        return Ok(());
    }
    record_duration(&mut status, RequiredStage::ProfileCleanup, cleanup_started);

    let census = &commands[1];
    let census_started = Started::now();
    let mut command = Command::new(census.program);
    command.args(&census.arguments);
    let census_result = command_failure(
        &mut status,
        census.stage,
        run_capture(&mut command),
        &diag,
        "nextest-list.json",
    );
    let Some(census_output) = census_result else {
        record_duration(&mut status, census.stage, census_started);
        write_status(out, &status)?;
        return Ok(());
    };
    copy_census_timings(&census_output.stdout, &diag);
    let census = status::parse_nextest_census(&census_output.stdout)
        .context("invalid nextest census")
        .and_then(|expected| Ok((expected, census_executable(&census_output.stdout)?)));
    let (expected, executable) = match census {
        Ok(census) => census,
        Err(error) => {
            record_evidence_error(
                &mut status,
                RequiredStage::TestCensus,
                &format!("{error:#}"),
            );
            record_duration(&mut status, RequiredStage::TestCensus, census_started);
            write_status(out, &status)?;
            return Ok(());
        }
    };
    status.population.expected = expected.expected.len();
    record_duration(&mut status, RequiredStage::TestCensus, census_started);

    let run = &commands[2];
    let test_run_started = Started::now();
    // The PostgreSQL URLs are inherited from the enclosing `pg-run`.
    let test_run = run_capture(
        Command::new(run.program)
            .args(&run.arguments)
            .env("JAUNDER_TEST_EXECUTABLE", &executable),
    );
    let instrumented_outcome = match test_run {
        Ok(test_run) => {
            let outcome = command_outcome(test_run.status);
            write_diagnostic(&diag, "nextest.log", &test_run.output);
            set_stage(&mut status, run.stage, outcome.clone());
            record_duration(&mut status, run.stage, test_run_started);
            outcome
        }
        Err(_) => {
            set_stage(
                &mut status,
                run.stage,
                ProcessOutcome::SpawnError {
                    spawn_error: "could not spawn command".into(),
                },
            );
            record_infra(
                &mut status,
                RequiredStage::InstrumentedTestRun,
                "could not spawn command",
            );
            record_duration(&mut status, run.stage, test_run_started);
            write_status(out, &status)?;
            return Ok(());
        }
    };
    let test_run = instrumented_outcome.is_success();
    let _ = fs::copy(JUNIT_PATH, diag.join("nextest.junit.xml"));

    let reconciliation_started = Started::now();
    let actual = match load_junit_census() {
        Ok(actual) => actual,
        Err(_) => {
            record_evidence_error(
                &mut status,
                RequiredStage::PopulationReconciliation,
                "invalid JUnit census",
            );
            record_duration(
                &mut status,
                RequiredStage::PopulationReconciliation,
                reconciliation_started,
            );
            write_status(out, &status)?;
            return Ok(());
        }
    };
    status.population.executed = actual.executed.len();
    status.population.ignored = actual.ignored.len();
    status.failed_tests = actual.failed.clone();
    if let Err(error) = status::reconcile_test_census(&expected, &actual) {
        status.missing_tests = expected
            .expected
            .iter()
            .filter(|test| !actual.executed.contains(*test) && !actual.ignored.contains(*test))
            .cloned()
            .collect();
        let _ = error;
        record_evidence_error(
            &mut status,
            RequiredStage::PopulationReconciliation,
            "test population did not reconcile",
        );
        record_duration(
            &mut status,
            RequiredStage::PopulationReconciliation,
            reconciliation_started,
        );
        write_status(out, &status)?;
        return Ok(());
    }
    set_stage(
        &mut status,
        RequiredStage::PopulationReconciliation,
        ProcessOutcome::success(),
    );
    record_duration(
        &mut status,
        RequiredStage::PopulationReconciliation,
        reconciliation_started,
    );

    if !test_run && status.failed_tests.is_empty() {
        record_infra(
            &mut status,
            RequiredStage::InstrumentedTestRun,
            "unclassified test command failure",
        );
        write_status(out, &status)?;
        return Ok(());
    }
    if test_run && !status.failed_tests.is_empty() {
        record_evidence_error(
            &mut status,
            RequiredStage::InstrumentedTestRun,
            "JUnit reported failures after successful command",
        );
        write_status(out, &status)?;
        return Ok(());
    }

    emit_reports(out, &diag, &mut status, &abs_root, &abs_root)?;
    if status.stages.iter().any(|stage| {
        matches!(
            stage.stage,
            RequiredStage::TextReport | RequiredStage::LcovReport | RequiredStage::CrapReport
        ) && !stage.outcome.is_success()
    }) {
        return Ok(());
    }

    // Disk diagnostics are intentionally best-effort and cannot change status.
    if let Ok(disk) = run_capture(Command::new("df").arg("-h")) {
        write_diagnostic(&diag, "disk-usage.txt", &disk.output);
    }

    complete_status(
        &mut status,
        &instrumented_outcome,
        "test command did not exit normally",
    );
    write_status(out, &status)
}

fn remap_lcov_source_root(raw: &str, from: &str, to: &str) -> String {
    let prefix = format!("SF:{from}/");
    let replacement = format!("SF:{to}/");
    raw.lines()
        .map(|line| {
            line.strip_prefix(&prefix)
                .map_or_else(|| line.to_owned(), |path| format!("{replacement}{path}"))
        })
        .collect::<Vec<_>>()
        .join("\n")
        + if raw.ends_with('\n') { "\n" } else { "" }
}

/// Strip the absolute sandbox prefix from CRAP output paths.
fn normalize_crap_paths(raw: &str, abs_root: &str) -> Result<String> {
    let prefix = format!("{abs_root}/");
    let mut value: Value = serde_json::from_str(raw)?;
    let entries = value
        .get_mut("entries")
        .and_then(Value::as_array_mut)
        .context("missing CRAP entries")?;
    let mut normalized_entries = Vec::with_capacity(entries.len());
    for mut entry in std::mem::take(entries) {
        let file = entry
            .get("file")
            .and_then(Value::as_str)
            .context("missing CRAP entry file")?;
        let normalized_file = file.strip_prefix(&prefix).unwrap_or(file).to_owned();
        entry["file"] = Value::String(normalized_file);
        normalized_entries.push(entry);
    }
    *entries = normalized_entries;
    Ok(format!("{}\n", serde_json::to_string_pretty(&value)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn census_and_reports_do_not_require_a_test_runtime_executable() {
        for arguments in [
            required_stage_commands()[1].arguments.clone(),
            coverage_report_arguments("--text").to_vec(),
        ] {
            let script = format!(
                "cargo() {{ printf '%s\\n' 'export CARGO_LLVM_COV=1'; }}; {}",
                arguments[1]
            );
            let status = Command::new("sh")
                .args([
                    "-c",
                    &script,
                    "--",
                    "sh",
                    "-c",
                    "test \"$CARGO_LLVM_COV\" = 1 && test -z \"${JAUNDER_TEST_EXECUTABLE+x}\"",
                ])
                .env_remove("CARGO_TARGET_DIR")
                .env_remove("JAUNDER_TEST_EXECUTABLE")
                .status()
                .expect("run coverage environment script");
            assert!(status.success());
        }
    }

    fn census_with(target: &str, binaries: Value) -> String {
        serde_json::json!({
            "rust-build-meta": {
                "target-directory": target,
                "non-test-binaries": binaries,
            }
        })
        .to_string()
    }

    #[test]
    fn instrumented_worker_is_the_census_test_build_executable() {
        let binaries = serde_json::json!({
            "other 0.1.0": [{"name": "other", "kind": "bin-exe", "path": "debug/other"}],
            "jaunder 0.1.0": [
                {"name": "jaunder", "kind": "lib", "path": "debug/libjaunder.rlib"},
                {"name": "jaunder", "kind": "bin-exe", "path": "x86_64-unknown-linux-gnu/debug/jaunder"},
            ],
        });
        assert_eq!(
            census_executable(&census_with("/build/target", binaries.clone())).unwrap(),
            PathBuf::from("/build/target/x86_64-unknown-linux-gnu/debug/jaunder")
        );
        assert!(census_executable(&census_with("relative/target", binaries)).is_err());
        let jaunder =
            serde_json::json!({"name": "jaunder", "kind": "bin-exe", "path": "debug/jaunder"});
        assert!(
            census_executable(&census_with(
                "/build/target",
                serde_json::json!({"a": [jaunder.clone()], "b": [jaunder]})
            ))
            .is_err()
        );
        for invalid in [
            String::new(),
            "not json".into(),
            "{}".into(),
            census_with("/build/target", serde_json::json!({})),
        ] {
            assert!(census_executable(&invalid).is_err());
        }
    }

    #[test]
    fn copies_the_census_build_timings_into_diagnostics_when_present() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let diag = temp.path().join("diagnostics");
        fs::create_dir_all(target.join("cargo-timings")).unwrap();
        fs::create_dir_all(&diag).unwrap();
        let census = census_with(target.to_str().unwrap(), serde_json::json!({}));

        copy_census_timings(&census, &diag);
        assert!(!diag.join("cargo-timing.html").exists());

        fs::write(target.join("cargo-timings/cargo-timing.html"), "<html/>").unwrap();
        copy_census_timings(&census, &diag);
        assert_eq!(
            fs::read_to_string(diag.join("cargo-timing.html")).unwrap(),
            "<html/>"
        );

        fs::remove_file(diag.join("cargo-timing.html")).unwrap();
        copy_census_timings("not json", &diag);
        assert!(!diag.join("cargo-timing.html").exists());
    }

    #[test]
    fn recorded_stage_carries_its_wall_clock_start_with_its_duration() {
        let before = SystemTime::now();
        let started = Started::now();
        let after = SystemTime::now();
        let mut status = new_status();
        set_stage(
            &mut status,
            RequiredStage::WorkspaceResolution,
            ProcessOutcome::success(),
        );
        record_duration(&mut status, RequiredStage::WorkspaceResolution, started);

        let stage = &status.stages[0];
        let unix_ms = |time: SystemTime| {
            u64::try_from(time.duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
        };
        let start = stage.started_unix_ms.expect("start recorded");
        assert!((unix_ms(before)..=unix_ms(after)).contains(&start));
        assert!(stage.duration_ms.is_some());
        assert!(status.validate().is_ok());
    }

    #[test]
    fn report_commands_use_normal_llvm_cov_population_without_exclusions() {
        let text = coverage_report_arguments("--text");
        let lcov = coverage_report_arguments("--lcov");

        assert_eq!(
            text,
            [
                "-c",
                LLVM_COV_ENVIRONMENT_SCRIPT,
                "--",
                "cargo",
                "llvm-cov",
                "report",
                "--text",
            ]
        );
        assert_eq!(
            lcov,
            [
                "-c",
                LLVM_COV_ENVIRONMENT_SCRIPT,
                "--",
                "cargo",
                "llvm-cov",
                "report",
                "--lcov",
            ]
        );
        assert!(!text.contains(&"--ignore-filename-regex"));
        assert!(!lcov.contains(&"--ignore-filename-regex"));
    }

    #[test]
    fn cleanup_uses_the_build_s_target_and_denies_warnings_of_the_clean_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().unwrap();
        let cargo = temp.path().join("cargo");
        fs::write(
            &cargo,
            r#"#!/bin/sh
if test "$2" = show-env; then
    test -z "${CARGO_LLVM_COV_DENY_WARNINGS+x}" || exit 1
    echo 'export CARGO_LLVM_COV_TARGET_DIR=/build/target'
else
    echo "$CARGO_LLVM_COV_TARGET_DIR $CARGO_LLVM_COV_DENY_WARNINGS $*"
fi
"#,
        )
        .unwrap();
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            temp.path().display(),
            std::env::var("PATH").unwrap()
        );
        let output = run_capture(
            Command::new("sh")
                .args(cleanup_arguments())
                .env("PATH", path)
                .env_remove("CARGO_LLVM_COV_DENY_WARNINGS")
                .env_remove("CARGO_LLVM_COV_TARGET_DIR"),
        )
        .unwrap();

        assert!(output.status.success(), "{}", output.output);
        assert_eq!(
            output.stdout,
            "/build/target 1 llvm-cov clean --workspace\n"
        );
    }

    #[test]
    fn required_commands_use_root_workspace_coverage_profile_without_filters() {
        let commands = required_stage_commands();
        let metadata = commands
            .iter()
            .find(|command| command.stage == RequiredStage::WorkspaceResolution)
            .expect("metadata command");
        assert_eq!(metadata.program, "cargo");
        assert_eq!(
            metadata.arguments,
            [
                "metadata",
                "--manifest-path",
                "Cargo.toml",
                "--format-version",
                "1",
                "--no-deps"
            ]
        );

        let census = commands
            .iter()
            .find(|command| command.stage == RequiredStage::TestCensus)
            .expect("census command");
        assert_eq!(census.program, "sh");
        assert_eq!(
            census.arguments,
            [
                "-c",
                LLVM_COV_ENVIRONMENT_SCRIPT,
                "--",
                "cargo",
                "nextest",
                "list",
                "--workspace",
                "--message-format",
                "json",
                "--timings",
            ]
        );

        let run = commands
            .iter()
            .find(|command| command.stage == RequiredStage::InstrumentedTestRun)
            .expect("instrumented test command");
        assert_eq!(run.program, "sh");
        assert_eq!(
            run.arguments,
            [
                "-c",
                LLVM_COV_ENVIRONMENT_SCRIPT,
                "--",
                "cargo",
                "nextest",
                "run",
                "--workspace",
                "--profile",
                "coverage",
                "--no-fail-fast",
            ]
        );

        for arguments in [&census.arguments[3..], &run.arguments[3..]] {
            assert!(!arguments.iter().any(|argument| matches!(
                *argument,
                "-p" | "--package" | "--test" | "--partition" | "-E" | "--expr-filter"
            )));
        }
    }

    #[test]
    fn failed_census_is_authoritative_and_leaves_instrumented_run_not_run() {
        let status = status_for_required_stage_failure(
            RequiredStage::TestCensus,
            ProcessOutcome::ExitCode { exit_code: 1 },
        );

        assert_eq!(status.category, StatusCategory::Infra);
        assert_eq!(
            status
                .stages
                .iter()
                .find(|result| result.stage == RequiredStage::TestCensus)
                .expect("census stage")
                .outcome,
            ProcessOutcome::ExitCode { exit_code: 1 }
        );
        assert_eq!(
            status
                .stages
                .iter()
                .find(|result| result.stage == RequiredStage::InstrumentedTestRun)
                .expect("instrumented test stage")
                .outcome,
            ProcessOutcome::NotRun
        );
        assert!(status.validate().is_ok());
    }

    #[test]
    fn metadata_exit_101_without_a_fail_line_is_never_tests_ok() {
        let status = status_for_required_stage_failure(
            RequiredStage::WorkspaceResolution,
            ProcessOutcome::ExitCode { exit_code: 101 },
        );
        assert_eq!(status.category, StatusCategory::Infra);
        assert_ne!(status.category, StatusCategory::TestsOk);
        assert!(status.validate().is_ok());
    }

    #[test]
    fn checked_nonzero_and_spawn_outcomes_are_red_at_every_required_stage() {
        for stage in RequiredStage::ALL {
            for outcome in [
                ProcessOutcome::ExitCode { exit_code: 101 },
                ProcessOutcome::SpawnError {
                    spawn_error: "not-found".into(),
                },
            ] {
                let status = status_for_required_stage_failure(stage, outcome);
                assert_eq!(status.category, StatusCategory::Infra, "{}", stage.as_str());
                assert!(status.validate().is_ok(), "{}", stage.as_str());
            }
        }
    }

    #[test]
    fn classified_test_failure_clears_provisional_infrastructure_detail() {
        let mut status = new_status();
        status.failed_tests.push("server::failed".into());

        complete_status(
            &mut status,
            &ProcessOutcome::ExitCode { exit_code: 100 },
            "worker commands did not exit normally",
        );

        assert_eq!(status.category, StatusCategory::TestFailure);
        assert_eq!(status.infra_detail, None);
    }

    #[test]
    fn signaled_instrumented_run_with_junit_failures_is_infrastructure() {
        assert_eq!(
            final_category(&ProcessOutcome::Signal, &["server::interrupted".into()]),
            StatusCategory::Infra
        );
    }

    #[test]
    fn remaps_only_lcov_source_paths_under_the_compiled_workspace() {
        let raw = "TN:\nSF:/build/source/server/src/lib.rs\nDA:1,1\nSF:/nix/store/pkg/src/lib.rs\nend_of_record\n";

        assert_eq!(
            remap_lcov_source_root(raw, "/build/source", "/checkout"),
            "TN:\nSF:/checkout/server/src/lib.rs\nDA:1,1\nSF:/nix/store/pkg/src/lib.rs\nend_of_record\n"
        );
    }

    #[test]
    fn normalizes_crap_paths_without_excluding_removed_build_dependency_sources() {
        let raw = r#"{
            "entries": [
                {"file": "/build/source/tools/coverage/src/bin/coverage-sandbox/wasm.rs", "crap": 1.0},
                {"file": "/build/source/tools/coverage/src/bin/coverage-sandbox/diagnostic_build.rs", "crap": 2.0},
                {"file": "/build/source/server/src/a.rs", "crap": 4.0}
            ]
        }"#;

        let got = normalize_crap_paths(raw, "/build/source").expect("valid report");
        let value: Value = serde_json::from_str(&got).expect("normalized JSON");
        let files = value["entries"]
            .as_array()
            .expect("CRAP entries")
            .iter()
            .map(|entry| entry["file"].as_str().expect("CRAP entry file"))
            .collect::<Vec<_>>();

        assert_eq!(
            files,
            [
                "tools/coverage/src/bin/coverage-sandbox/wasm.rs",
                "tools/coverage/src/bin/coverage-sandbox/diagnostic_build.rs",
                "server/src/a.rs"
            ]
        );
        assert!(normalize_crap_paths("{}", "/build/source").is_err());
    }
}
