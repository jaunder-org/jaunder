"""`dev mutants-shard` and `dev mutants-verify`: what cargo-mutants is given, and
how its evidence becomes the command's status."""

import json
import os
import subprocess
from pathlib import Path
from typing import Any

import pytest
from conftest import Checkout

# `cargo build` records nothing but its argv. `cargo mutants` records what it
# was given, copies $EVIDENCE to the output as `mutants.out` when set, and
# exits $MUTANTS_CODE.
CARGO = """\
import json, shutil
args = sys.argv[1:]
if args[0] == "mutants":
    pathlib.Path("mutants.json").write_text(json.dumps({
        "args": args,
        "bundle": os.environ.get("JAUNDER_CSR_BUNDLE_DIR"),
        "executable": os.environ.get("JAUNDER_TEST_EXECUTABLE"),
        "tmpdir": os.environ.get("TMPDIR"),
    }))
    (out,) = [a.partition("=")[2] for a in args if a.startswith("--output=")]
    if os.environ.get("EVIDENCE"):
        shutil.copytree(os.environ["EVIDENCE"], out + "/mutants.out")
    sys.exit(int(os.environ.get("MUTANTS_CODE", "0")))
"""
PG_RUN = "os.execvp(sys.argv[1], sys.argv[1:])"
NIX = """\
if "--derivation" in sys.argv:
    print("/nix/store/fake.drv")
elif sys.argv[1] == "path-info":
    sys.exit(1)
else:
    print(os.environ["FAKE_TOOL_OUT"])
"""
# Records its argv, reports like the real tool, and exits $CHECK_CODE.
COVERAGE_CHECK = """\
import json
pathlib.Path("check.json").write_text(json.dumps(sys.argv[1:]))
code = int(os.environ.get("CHECK_CODE", "0"))
print(json.dumps({"command": "mutants-verify-evidence", "ok": not code,
                  "duration_ms": 1, "steps": []}))
sys.exit(code)
"""
FLAGS = [
    "--no-shuffle",
    "--gitignore=true",
    "--test-tool=nextest",
    "--test-workspace=true",
    "--timeout=900",
]
SHARD = ("mutants-shard", "storage", "3", "48", "out/storage-3")
VERIFY = ("mutants-verify", "common", "common/src/render.rs")


@pytest.fixture
def mutants(checkout: Checkout) -> Checkout:
    checkout.tool("cargo", CARGO)
    checkout.tool("pg-run", PG_RUN)
    checkout.tool("nix", NIX)
    checkout.built("coverage-check", COVERAGE_CHECK)
    (checkout.root.parent / "bundle").mkdir()
    return checkout


def run(
    checkout: Checkout, command: tuple[str, ...], **extra: str
) -> subprocess.CompletedProcess[bytes]:
    parent = checkout.root.parent
    environment = checkout.environment(
        JAUNDER_CSR_BUNDLE_DIR=str(parent / "bundle"),
        TMPDIR_MUTANTS=str(parent / "scratch"),
        **extra,
    )
    return checkout.run(checkout.command(*command), environment)


def given(checkout: Checkout) -> dict[str, Any]:
    recorded: dict[str, Any] = json.loads((checkout.root / "mutants.json").read_text())
    return recorded


def evidence(directory: Path, ended: bool = True, baseline: str = "Success") -> str:
    directory.mkdir()
    mutant = {"name": "a.rs:1:1: replace f with ()"}
    (directory / "mutants.json").write_text(json.dumps([mutant]))
    (directory / "outcomes.json").write_text(
        json.dumps(
            {
                "outcomes": [
                    {"scenario": "Baseline", "summary": baseline},
                    {"scenario": {"Mutant": mutant}, "summary": "MissedMutant"},
                ],
                "end_time": "2026-11-28T00:00:00Z" if ended else None,
            }
        )
    )
    return str(directory)


@pytest.mark.parametrize(
    ("command", "jobs", "selection"),
    [
        (
            SHARD,
            "--jobs=1",
            ["--package=storage", "--shard=3/48", "--sharding=round-robin"],
        ),
        (VERIFY, "--jobs=2", ["--package=common", "--file=common/src/render.rs"]),
    ],
    ids=["shard", "verify"],
)
def test_the_scan_runs_with_a_cluster_and_the_tests_environment(
    mutants: Checkout, command: tuple[str, ...], jobs: str, selection: list[str]
) -> None:
    run(mutants, command, EVIDENCE=evidence(mutants.root.parent / "evidence"))
    recorded = given(mutants)
    *args, output = recorded["args"]
    assert args == ["mutants", jobs, *FLAGS, *selection]
    assert output.startswith("--output=")
    parent = mutants.root.parent
    assert recorded["bundle"] == os.path.realpath(parent / "bundle")
    assert recorded["executable"] == str(
        mutants.root.resolve() / "target" / "debug" / "jaunder"
    )
    assert recorded["tmpdir"] == str(parent / "scratch")
    order = mutants.order().splitlines()
    worker = order.index("cargo build --locked -p jaunder --bin jaunder")
    (scan,) = [i for i, line in enumerate(order) if line.startswith("pg-run cargo mut")]
    assert worker < scan


# 2 is survivors, 3 a timeout: both are the report's findings, not a broken scan.
@pytest.mark.parametrize("code", ["0", "2", "3"])
def test_a_shard_with_complete_evidence_passes_whatever_it_found(
    mutants: Checkout, code: str
) -> None:
    found = evidence(mutants.root.parent / "evidence")
    result = run(mutants, SHARD, EVIDENCE=found, MUTANTS_CODE=code)
    assert result.returncode == 0, result
    assert (mutants.root / "out/storage-3/mutants.out/outcomes.json").is_file()


@pytest.mark.parametrize(
    ("shape", "reason"),
    [
        (None, b"no mutants.json"),
        ({"ended": False}, b"cut off"),
        ({"baseline": "Failure"}, b"baseline failed"),
    ],
    ids=["nothing", "cut-off", "baseline"],
)
def test_a_shard_with_incomplete_evidence_fails(
    mutants: Checkout, shape: dict[str, Any] | None, reason: bytes
) -> None:
    found = "" if shape is None else evidence(mutants.root.parent / "e", **shape)
    result = run(mutants, SHARD, EVIDENCE=found)
    assert result.returncode == 1, result
    assert reason in result.stderr


def test_a_shard_never_judges_an_earlier_runs_evidence(mutants: Checkout) -> None:
    found = evidence(mutants.root.parent / "evidence")
    assert run(mutants, SHARD, EVIDENCE=found).returncode == 0
    assert run(mutants, SHARD, MUTANTS_CODE="1").returncode == 1


@pytest.mark.parametrize("status", ["0", "2", "4"])
@pytest.mark.parametrize("verdict", ["0", "5"])
def test_verify_hands_the_evidence_and_status_to_the_native_check(
    mutants: Checkout, status: str, verdict: str
) -> None:
    result = run(mutants, VERIFY, MUTANTS_CODE=status, CHECK_CODE=verdict)
    assert result.returncode == int(verdict), result
    output = mutants.root.parent / "scratch" / "verify-common-src-render-rs"
    assert json.loads((mutants.root / "check.json").read_text()) == [
        "mutants-verify",
        "--package=common",
        "--file=common/src/render.rs",
        f"--output={output}",
        f"--producer-status={status}",
    ]
