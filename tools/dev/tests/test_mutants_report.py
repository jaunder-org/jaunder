"""The scheduled mutation scan's verdict, on the artifact shapes CI produced.

`end_time` is null for a shard the job cap cut off (run 45022948790, host), and
a failed baseline leaves a finished `outcomes.json` with no mutants (the same
run, storage).
"""

import ast
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest
from conftest import mutant_name, write_mutants

from dev import mutants_report

MATRIX = {"include": [{"package": "host", "shard": k, "shards": 2} for k in (0, 1)]}


name = mutant_name


def shard(results: Path, index: int, **shape: Any) -> Path:
    """One shard's downloaded artifact."""
    artifact = results / f"mutants-host-{index}" / f"host-{index}"
    return write_mutants(artifact / "mutants.out", **shape)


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


def test_an_extra_result_is_incomplete(tmp_path: Path) -> None:
    shard(tmp_path, 0, listed=1)
    shard(tmp_path, 1)
    passed, summary = judge(tmp_path)
    assert not passed
    assert "`host` 0/2: results do not match the listed mutants" in summary


def test_an_empty_shard_is_incomplete(tmp_path: Path) -> None:
    """With nothing selected, cargo-mutants writes no outcomes.json."""
    (shard(tmp_path, 0, summaries=()) / "outcomes.json").unlink()
    shard(tmp_path, 1)
    passed, summary = judge(tmp_path)
    assert not passed
    assert "`host` 0/2: no outcomes.json, 0 of 0 mutants untested" in summary


def test_a_shard_cut_off_before_its_baseline_is_cut_off(tmp_path: Path) -> None:
    out = shard(tmp_path, 0, summaries=(), ended=False, listed=7)
    lab = json.loads((out / "outcomes.json").read_text()) | {"outcomes": []}
    (out / "outcomes.json").write_text(json.dumps(lab))
    shard(tmp_path, 1)
    assert "`host` 0/2: cut off, 7 of 7 mutants untested" in judge(tmp_path)[1]


def test_a_shard_without_outcomes_still_counts_its_mutants(tmp_path: Path) -> None:
    (shard(tmp_path, 0, listed=9) / "outcomes.json").unlink()
    shard(tmp_path, 1)
    assert "no outcomes.json, 9 of 9 mutants untested" in judge(tmp_path)[1]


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


def test_it_keeps_to_the_slim_images_grammar() -> None:
    """ubuntu-slim's Python is 3.12 (ADR-0266); the formatter targets the
    devShell's newer one."""
    source = Path(mutants_report.__file__).read_text()
    ast.parse(source, feature_version=(3, 12))


def test_an_ended_shard_without_a_baseline_is_incomplete(tmp_path: Path) -> None:
    out = shard(tmp_path, 0)
    lab = json.loads((out / "outcomes.json").read_text())
    lab["outcomes"] = lab["outcomes"][1:]
    (out / "outcomes.json").write_text(json.dumps(lab))
    shard(tmp_path, 1)
    assert "`host` 0/2: no single baseline" in judge(tmp_path)[1]


@pytest.mark.parametrize(
    "isolated", [False, True], ids=["inherited-environment", "standard-library"]
)
@pytest.mark.parametrize("complete", [True, False])
def test_the_report_job_runs_it_as_a_module(
    tmp_path: Path, complete: bool, isolated: bool
) -> None:
    """Isolated, as on ubuntu-slim: no site-packages, and only this module
    checked out. Otherwise this package runs, for its coverage."""
    results = tmp_path / "results"
    shard(results, 0)
    if complete:
        shard(results, 1)
    package = Path(mutants_report.__file__).parent
    flags, environment = [], dict(os.environ)
    if isolated:
        sparse = tmp_path / "tools" / "dev"
        sparse.mkdir(parents=True)
        for module in ("__init__.py", "mutants_report.py"):
            (sparse / module).write_text((package / module).read_text())
        package, flags, environment = sparse, ["-S"], {"PATH": os.environ["PATH"]}
    result = subprocess.run(
        [sys.executable, *flags, "-m", "dev.mutants_report", str(results)],
        capture_output=True,
        text=True,
        check=False,
        env=environment
        | {
            "PYTHONPATH": str(package.parent),
            "MATRIX": json.dumps(MATRIX),
            "PLAN": "success",
            "PREFLIGHT": "success",
        },
    )
    assert result.returncode == (0 if complete else 1), result
    assert "### mutants" in result.stdout
    assert ("::error::" in result.stderr) != complete
