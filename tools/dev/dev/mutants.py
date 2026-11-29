"""cargo-mutants, run one way by the scheduled scan and the local per-file check.

Every setting was learned by getting a wrong answer, not an error; see
`.mutants-loop/PROTOCOL.md`. Each mutant runs the whole workspace's tests, so
they get what test-local gives them: without it, tests that need the image
worker fail for every mutant, which cargo-mutants counts as caught.
"""

import contextlib
import os
import shutil
from pathlib import Path

from dev import forwarding, gates, steps
from dev.mutants_report import examine
from dev.steps import Declaration


def _scratch() -> Path:
    # cargo-mutants builds a copy of the tree per job in TMPDIR; a workspace
    # build outgrows a tmpfs /tmp and dies with ENOSPC mid-run.
    scratch = Path(
        os.environ.get("TMPDIR_MUTANTS") or Path.home() / ".cache/cargo-mutants-tmp"
    )
    scratch.mkdir(parents=True, exist_ok=True)
    return scratch


def _scan(bundle: str, output: Path, jobs: int, *selection: str) -> int:
    """Runs cargo-mutants into `output`; returns its exit status, a verdict for
    the caller to judge with the evidence (2 means survivors, or misuse)."""
    # A run that dies early must not leave an earlier run's evidence.
    with contextlib.suppress(FileNotFoundError):
        shutil.rmtree(output / "mutants.out")
    output.mkdir(parents=True, exist_ok=True)
    argv = [
        "pg-run",
        "cargo",
        "mutants",
        # A hosted runner has few cores, and competing jobs there cause false
        # timeouts.
        f"--jobs={jobs}",
        "--no-shuffle",
        # The copied tree needs no ignored file, and some (a test run's leavings
        # under the checkout's .tmp) cannot be read.
        "--gitignore=true",
        # nextest gives each test a process: under `cargo test` host's metrics
        # tests share a global recorder and fail the baseline.
        "--test-tool=nextest",
        # Feature unification: package-scoped, code behind default-off
        # features is never compiled, and its mutants all "survive".
        "--test-workspace=true",
        # Well past the slowest whole-workspace pass, so a survivor is not
        # mistaken for a hang.
        "--timeout=900",
        *selection,
        f"--output={output}",
    ]
    environment = {**gates.test_environment(bundle), "TMPDIR": str(_scratch())}
    try:
        steps.run("cargo-mutants", argv, environment=environment, compiles=True)
    except steps.StepFailed as failure:
        if failure.signalled:
            raise
        return failure.code
    return 0


def shard(package: str, index: int, total: int, output: str) -> Declaration:
    """One slice of a package's mutants; fails unless its evidence is complete."""

    def body(bundle: str) -> Declaration:
        def scan() -> None:
            out = Path(output)
            # Round-robin: neighbouring mutants are similarly slow, so the
            # default consecutive slices give one shard all of a slow file.
            selection = (
                f"--package={package}",
                f"--shard={index}/{total}",
                "--sharding=round-robin",
            )
            _scan(bundle, out, 1, *selection)
            problem = examine(out / "mutants.out").problem
            if problem:
                steps.refuse(f"mutants {package} {index}/{total}: {problem}")

        return (gates.image_worker(bundle), scan)

    return gates.against_csr_bundle(body)


def verify(package: str, file: str) -> Declaration:
    """Every mutant of one file, judged by `coverage-check mutants-verify`."""

    def body(bundle: str) -> Declaration:
        def scan() -> None:
            out = _scratch() / f"verify-{file.replace('/', '-').replace('.', '-')}"
            status = _scan(bundle, out, 2, f"--package={package}", f"--file={file}")
            forwarding.coverage_check(
                [
                    "mutants-verify",
                    f"--package={package}",
                    f"--file={file}",
                    f"--output={out}",
                    f"--producer-status={status}",
                ]
            )

        return (gates.image_worker(bundle), scan)

    return gates.against_csr_bundle(body)
