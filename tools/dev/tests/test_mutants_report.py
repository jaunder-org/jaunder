"""The scheduled mutation scan's verdict, on the artifact shapes CI produced.

`end_time` is null for a shard the job cap cut off (run 45022948790, host), and
a failed baseline leaves a finished `outcomes.json` with no mutants (the same
run, storage).
"""

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

from dev import mutants_report

MATRIX = {"include": [{"package": "host", "shard": k, "shards": 2} for k in (0, 1)]}


def name(line: int) -> str:
    return f"host/src/capture.rs:{line}:9: replace || with && in instance_index"


def outcome(scenario: object, summary: str) -> dict[str, Any]:
    return {"scenario": scenario, "summary": summary, "phase_results": []}


def shard(
    results: Path,
    index: int,
    summaries: tuple[str, ...] = ("CaughtMutant", "Unviable"),
    baseline: str = "Success",
    ended: bool = True,
    listed: int | None = None,
    package: str = "host",
) -> Path:
    """One shard's downloaded artifact; `listed` defaults to what was tested."""
    out = results / f"mutants-{package}-{index}" / f"{package}-{index}" / "mutants.out"
    out.mkdir(parents=True)
    outcomes = [outcome("Baseline", baseline)] + [
        outcome({"Mutant": {"name": name(line)}}, summary)
        for line, summary in enumerate(summaries)
    ]
    end = "2026-11-22T20:20:47Z" if ended else None
    (out / "outcomes.json").write_text(
        json.dumps({"outcomes": outcomes, "end_time": end})
    )
    count = len(summaries) if listed is None else listed
    (out / "mutants.json").write_text(
        json.dumps([{"name": name(line)} for line in range(count)])
    )
    return out


def judge(results: Path, **jobs: str) -> tuple[bool, str]:
    verdict = mutants_report.judge(
        results,
        json.dumps(MATRIX),
        {"plan": "success", "preflight": "success"} | jobs,
    )
    return verdict.passed, verdict.summary


def test_a_complete_scan_without_findings_passes(tmp_path: Path) -> None:
    shard(tmp_path, 0)
    shard(tmp_path, 1)
    passed, summary = judge(tmp_path)
    assert passed, summary
    assert "2 caught, 2 unviable" in summary


def test_a_cut_off_shard_is_incomplete_with_its_untested_count(tmp_path: Path) -> None:
    shard(tmp_path, 0)
    shard(tmp_path, 1, ended=False, listed=46)
    passed, summary = judge(tmp_path)
    assert not passed
    assert "`host` 1/2: cut off, 44 of 46 mutants untested" in summary


def test_a_failed_baseline_is_incomplete(tmp_path: Path) -> None:
    shard(tmp_path, 0, summaries=(), baseline="Failure", listed=140)
    shard(tmp_path, 1)
    passed, summary = judge(tmp_path)
    assert not passed
    assert "`host` 0/2: baseline failed, 140 of 140 mutants untested" in summary


def test_an_ended_shard_that_skipped_a_listed_mutant_is_incomplete(
    tmp_path: Path,
) -> None:
    shard(tmp_path, 0, listed=3)
    shard(tmp_path, 1)
    passed, summary = judge(tmp_path)
    assert not passed
    assert "`host` 0/2: 1 of 3 mutants untested" in summary


@pytest.mark.parametrize("summaries", [(), ("CaughtMutant",)], ids=["none", "unlisted"])
def test_results_that_do_not_match_the_list_are_incomplete(
    tmp_path: Path, summaries: tuple[str, ...]
) -> None:
    """An empty list is a misselection: a full scan gives every shard mutants."""
    shard(tmp_path, 0, summaries=summaries, listed=0)
    shard(tmp_path, 1)
    passed, summary = judge(tmp_path)
    assert not passed
    assert "`host` 0/2:" in summary


def test_a_mutant_tested_twice_is_incomplete(tmp_path: Path) -> None:
    out = shard(tmp_path, 0)
    path = out / "outcomes.json"
    lab = json.loads(path.read_text())
    lab["outcomes"].append(lab["outcomes"][-1])
    path.write_text(json.dumps(lab))
    shard(tmp_path, 1)
    assert not judge(tmp_path)[0]


@pytest.mark.parametrize("missing", ["outcomes.json", "mutants.json"])
@pytest.mark.parametrize("contents", [None, "{", "null", "[1]", '{"outcomes": 1}'])
def test_unreadable_evidence_is_incomplete(
    tmp_path: Path, missing: str, contents: str | None
) -> None:
    out = shard(tmp_path, 0)
    if contents is None:
        (out / missing).unlink()
    else:
        (out / missing).write_text(contents)
    shard(tmp_path, 1)
    passed, summary = judge(tmp_path)
    assert not passed
    assert "`host` 0/2:" in summary


def test_a_shard_without_an_artifact_is_named(tmp_path: Path) -> None:
    shard(tmp_path, 0)
    passed, summary = judge(tmp_path)
    assert not passed
    assert "`host` 1/2: no results" in summary


def test_another_shards_artifact_does_not_stand_in_for_a_missing_one(
    tmp_path: Path,
) -> None:
    """A count alone would accept these two."""
    shard(tmp_path, 0)
    shard(tmp_path, 10)
    assert not judge(tmp_path)[0]


@pytest.mark.parametrize("summary", ["MissedMutant", "Timeout"])
def test_a_survivor_and_a_timeout_each_fail(tmp_path: Path, summary: str) -> None:
    shard(tmp_path, 0, summaries=("CaughtMutant", summary))
    shard(tmp_path, 1)
    passed, text = judge(tmp_path)
    assert not passed
    assert name(1) in text


def test_an_unknown_summary_is_incomplete(tmp_path: Path) -> None:
    shard(tmp_path, 0, summaries=("Success",))
    shard(tmp_path, 1)
    assert not judge(tmp_path)[0]


def test_every_kind_of_problem_is_reported_together(tmp_path: Path) -> None:
    shard(tmp_path, 0, summaries=("MissedMutant", "Timeout"), ended=False, listed=5)
    passed, summary = judge(tmp_path)
    assert not passed
    for expected in (
        "`host` 0/2: cut off, 3 of 5 mutants untested",
        "`host` 1/2: no results",
        name(0),
        name(1),
        "`host`: 1 surviving, 1 timed out",
    ):
        assert expected in summary


@pytest.mark.parametrize("job", ["plan", "preflight"])
@pytest.mark.parametrize("result", ["failure", "cancelled", "skipped"])
def test_a_failed_prerequisite_fails_the_report(
    tmp_path: Path, job: str, result: str
) -> None:
    shard(tmp_path, 0)
    shard(tmp_path, 1)
    passed, summary = judge(tmp_path, **{job: result})
    assert not passed
    assert f"{job}: {result}" in summary


@pytest.mark.parametrize("matrix", ["", "{}", '{"include": []}', "["])
def test_a_missing_or_empty_matrix_fails(tmp_path: Path, matrix: str) -> None:
    """A failed plan leaves the output empty; no expectations is no pass."""
    verdict = mutants_report.judge(
        tmp_path, matrix, {"plan": "success", "preflight": "success"}
    )
    assert not verdict.passed


@pytest.mark.parametrize("complete", [True, False])
def test_the_report_job_runs_it_with_the_standard_library_alone(
    tmp_path: Path, complete: bool
) -> None:
    """As on ubuntu-slim: no site-packages, and only this module checked out."""
    results = tmp_path / "results"
    shard(results, 0)
    if complete:
        shard(results, 1)
    package = tmp_path / "tools" / "dev"
    package.mkdir(parents=True)
    source = Path(mutants_report.__file__).parent
    for module in ("__init__.py", "mutants_report.py"):
        (package / module).write_text((source / module).read_text())
    environment = {
        "PATH": os.environ["PATH"],
        "PYTHONPATH": str(package.parent),
        "MATRIX": json.dumps(MATRIX),
        "PLAN": "success",
        "PREFLIGHT": "success",
    }
    result = subprocess.run(
        [sys.executable, "-S", "-m", "dev.mutants_report", str(results)],
        capture_output=True,
        text=True,
        check=False,
        env=environment,
    )
    assert result.returncode == (0 if complete else 1), result
    assert "### mutants" in result.stdout
    assert ("::error::" in result.stderr) != complete
