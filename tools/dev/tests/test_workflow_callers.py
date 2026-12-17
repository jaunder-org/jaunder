"""The Git hooks and CI aggregates keep a failure a failure.

Each test guards a way the verification could pass when it should fail: a
hook that loses `dev`'s exit status, a required aggregate that is skipped
(which branch protection accepts) or that passes a failed lane, and a
measurement step whose failure is continued, and a mutants report that
reads trace artifacts as shard results. The Mutants jobs that run `dev`
also keep their traces, as the validation lanes do. The hooks and the aggregates'
verdict scripts run for real under bash. It needs the repository's
`.githooks/` and `.github/`, so CI's host lane runs it, not
`checks.dev-python`.
"""

import os
import subprocess
from fnmatch import fnmatchcase
from pathlib import Path
from typing import Any

import pytest
from conftest import REPOSITORY, load_workflow, require

pytestmark = pytest.mark.repository


@pytest.mark.parametrize(
    ("hook", "workflow"), [("pre-commit", "precommit"), ("pre-push", "prepush")]
)
@pytest.mark.parametrize("status", [0, 17])
def test_hooks_invoke_only_their_dev_workflow_and_preserve_its_status(
    tmp_path: Path, hook: str, workflow: str, status: int
) -> None:
    script = REPOSITORY / ".githooks" / hook
    require(script.is_file(), f"the repository's .githooks/{hook}")
    fake = tmp_path / "dev"
    fake.write_text(
        '#!/bin/sh\nprintf \'%s\\n\' "$@" > "$HOOK_ARGS"\nexit "$HOOK_STATUS"\n',
        encoding="utf-8",
    )
    fake.chmod(0o755)
    arguments = tmp_path / "args"
    result = subprocess.run(
        ["bash", str(script)],
        cwd=tmp_path,
        env=os.environ
        | {
            "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
            "HOOK_ARGS": str(arguments),
            "HOOK_STATUS": str(status),
            "SKIP_PRE_COMMIT": "0",
            "SKIP_PRE_PUSH": "0",
        },
        capture_output=True,
        check=False,
    )
    assert result.returncode == status, result
    assert arguments.read_text() == f"{workflow}\n"


def test_required_aggregates_run_even_when_a_lane_fails() -> None:
    jobs = load_workflow("ci.yml")["jobs"]
    # A job whose `needs` failed is skipped unless its `if:` holds a status
    # function, and branch protection accepts a skipped required check.
    for name in ["validate-no-e2e", "e2e-gate"]:
        assert "!cancelled()" in jobs[name]["if"], name
    # The aggregates skip a push of a merge-queue-tested commit; a pull
    # request or merge-queue run must never count as tested.
    tested = jobs["merge-queue-verdict"]["outputs"]["tested"]
    assert tested.startswith("${{ github.event_name == 'push' && "), tested


# The jobs an aggregate's script reads the results of.
AGGREGATED = [
    "validate-docs",
    "validate-host",
    "validate-hermetic",
    "validate-test-checks",
    "validate-coverage",
    "e2e-lane",
    "e2e-reconcile",
]


def verdict(script: str, merge_queue: str, docs_only: bool, results: list[str]) -> bool:
    """Whether an aggregate's script passes under bash, as the runner runs it,
    given the verdict job's result and `docs_only` output and the other jobs'
    results (`job=result` by the job's name without `validate-`; unlisted
    ones skipped)."""
    run = script.replace("${{ needs.merge-queue-verdict.result }}", merge_queue)
    run = run.replace(
        "${{ needs.merge-queue-verdict.outputs.docs_only }}",
        "true" if docs_only else "false",
    )
    given = dict(entry.split("=") for entry in results)
    for job in AGGREGATED:
        result = given.get(job.removeprefix("validate-"), "skipped")
        run = run.replace(f"${{{{ needs.{job}.result }}}}", result)
    assert "${{" not in run, f"unsubstituted: {run}"
    output = subprocess.run(["bash", "-e", "-c", run], capture_output=True, check=False)
    return output.returncode == 0


EVERY_LANE = ["host=success", "test-checks=success", "coverage=success"]


@pytest.mark.parametrize(
    ("merge_queue", "docs_only", "results", "passes"),
    [
        ("success", True, ["docs=success"], True),
        ("success", True, ["docs=failure"], False),
        ("success", True, ["docs=skipped"], False),
        ("success", False, [*EVERY_LANE, "hermetic=success"], True),
        ("success", False, [*EVERY_LANE, "hermetic=skipped"], False),
        ("failure", False, ["host=success"], False),
    ],
)
def test_validate_no_e2e_passes_only_when_its_lanes_succeed(
    merge_queue: str, docs_only: bool, results: list[str], passes: bool
) -> None:
    script = load_workflow("ci.yml")["jobs"]["validate-no-e2e"]["steps"][0]["run"]
    assert verdict(script, merge_queue, docs_only, results) == passes


@pytest.mark.parametrize(
    ("merge_queue", "docs_only", "results", "passes"),
    [
        ("success", True, ["e2e-lane=skipped", "e2e-reconcile=skipped"], True),
        ("success", True, ["e2e-lane=success", "e2e-reconcile=skipped"], False),
        ("success", False, ["e2e-lane=success", "e2e-reconcile=success"], True),
        ("success", False, ["e2e-lane=skipped", "e2e-reconcile=skipped"], False),
        ("failure", False, [], False),
    ],
)
def test_e2e_gate_passes_only_when_its_lanes_succeed(
    merge_queue: str, docs_only: bool, results: list[str], passes: bool
) -> None:
    script = load_workflow("ci.yml")["jobs"]["e2e-gate"]["steps"][0]["run"]
    assert verdict(script, merge_queue, docs_only, results) == passes


def test_a_failed_performance_measurement_fails_the_job() -> None:
    steps = load_workflow("performance.yml")["jobs"]["performance"]["steps"]
    measurements = [step for step in steps if " dev perf" in step.get("run", "")]
    assert measurements, "no `dev perf` steps"
    for step in measurements:
        assert "continue-on-error" not in step, step["run"]


@pytest.mark.parametrize(
    ("dependencies", "arguments"),
    [("true", ["ci-validate-host", "--advisories"]), ("false", ["ci-validate-host"])],
)
def test_the_host_lane_checks_advisories_only_for_a_dependency_change(
    tmp_path: Path, dependencies: str, arguments: list[str]
) -> None:
    jobs = load_workflow("ci.yml")["jobs"]
    scope = jobs["merge-queue-verdict"]["outputs"]["dependencies"]
    assert scope == "${{ steps.scope.outputs.dependencies }}", scope
    (step,) = [
        step
        for step in jobs["validate-host"]["steps"]
        if "dev ci-validate-host" in step.get("run", "")
    ]
    assert step["env"]["DEPENDENCIES"] == (
        "${{ needs.merge-queue-verdict.outputs.dependencies }}"
    )
    # The step's script runs for real; a fake `nix` records what `dev` gets.
    fake = tmp_path / "nix"
    fake.write_text(
        '#!/bin/sh\nprintf \'%s\\n\' "$@" > "$NIX_ARGS"\n', encoding="utf-8"
    )
    fake.chmod(0o755)
    recorded = tmp_path / "args"
    result = subprocess.run(
        ["bash", "-e", "-c", step["run"]],
        env=os.environ
        | {
            "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}",
            "NIX_ARGS": str(recorded),
            "DEPENDENCIES": dependencies,
        },
        capture_output=True,
        check=False,
    )
    assert result.returncode == 0, result
    given = recorded.read_text().splitlines()
    assert given[: given.index("dev")] == [
        "develop",
        ".#ci",
        "--accept-flake-config",
        "-c",
    ]
    assert given[given.index("dev") + 1 :] == arguments


@pytest.mark.parametrize("command", ["advisory-scan", "unmaintained-scan"])
def test_the_advisory_scans_cannot_overlap_or_hide_their_failure(command: str) -> None:
    """Overlapping scans could each file the same advisory or record the same
    change; a continued scan would hide a failing `main`."""
    workflow = load_workflow("advisories.yml")
    assert workflow["concurrency"]["cancel-in-progress"] is False
    (scan,) = [
        step
        for step in workflow["jobs"]["scan"]["steps"]
        if f"dev {command}" in step.get("run", "")
    ]
    assert "continue-on-error" not in scan, scan


def test_each_advisory_scan_skips_only_the_other_scans_schedule() -> None:
    """Each step's `if` names the other's cron; editing a `cron` alone would
    make both run on it."""
    workflow = load_workflow("advisories.yml")
    daily, weekly = [entry["cron"] for entry in workflow[True]["schedule"]]
    steps = {
        command: step
        for step in workflow["jobs"]["scan"]["steps"]
        for command in ["advisory-scan", "unmaintained-scan"]
        if f"dev {command}" in step.get("run", "")
    }
    assert f"github.event.schedule != '{weekly}'" in steps["advisory-scan"]["if"]
    assert f"github.event.schedule != '{daily}'" in steps["unmaintained-scan"]["if"]


def uploads(steps: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """The `actions/upload-artifact` steps among `steps`, in order."""
    return [
        step
        for step in steps
        if step.get("uses", "").startswith("actions/upload-artifact@")
    ]


def test_the_mutants_report_downloads_only_the_shard_results() -> None:
    """A trace artifact the report fetched would sit beside the shards'
    results; its name must miss the download pattern."""
    jobs = load_workflow("mutants.yml")["jobs"]
    (download,) = [
        step
        for step in jobs["report"]["steps"]
        if step.get("uses", "").startswith("actions/download-artifact@")
    ]
    pattern = download["with"]["pattern"]
    names = [
        step["with"]["name"]
        for job in ["preflight", "shard"]
        for step in uploads(jobs[job]["steps"])
    ]
    matched = [name for name in names if fnmatchcase(name, pattern)]
    assert matched == ["mutants-${{ matrix.package }}-${{ matrix.shard }}"], names


@pytest.mark.parametrize(
    ("job", "command"),
    [("preflight", "dev test-local"), ("shard", "dev mutants-shard")],
)
def test_each_mutants_dev_job_summarizes_and_uploads_its_traces(
    job: str, command: str
) -> None:
    steps = load_workflow("mutants.yml")["jobs"][job]["steps"]
    runs = [step.get("run", "") for step in steps]
    (work,) = [index for index, run in enumerate(runs) if command in run]
    (summary,) = [
        index for index, run in enumerate(runs) if "dev trace summary --markdown" in run
    ]
    assert summary > work, job
    assert steps[summary]["if"] == "always()", job
    (upload,) = [
        step
        for step in uploads(steps[work:])
        if step["with"]["path"].strip() == ".xtask/run/"
    ]
    assert upload["if"] == "always()", job
    assert upload["continue-on-error"] is True, job
    assert upload["with"]["include-hidden-files"] is True, job
