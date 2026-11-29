"""The scheduled mutation scan's verdict, judged on cargo-mutants' artifacts.

cargo-mutants' exit status cannot carry it: 2 means both "found surviving
mutants" and "invalid argument". Nor can the existence of `outcomes.json`,
which is written during the run and after a failed baseline alike. A shard
counts only when its baseline passed, its run ended, and every mutant in
`mutants.json`, the list it set out to test, has exactly one result.

The workflow's report job runs this with the slim image's own Python (3.12),
from a sparse checkout, so it imports only the standard library and keeps to
that grammar:

    PYTHONPATH=tools/dev python3 -m dev.mutants_report results
"""

import json
import os
import sys
from collections import Counter
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

# What decoding unexpected JSON raises. Named, because the formatter drops the
# parentheses Python 3.12 needs around an inline `except` tuple.
_MALFORMED = (ValueError, KeyError, TypeError)
_RESULTS = ("CaughtMutant", "MissedMutant", "Unviable", "Timeout")


@dataclass(frozen=True)
class Evidence:
    """What one shard's `mutants.out` shows; `problem` is why it is incomplete."""

    problem: str | None
    results: Mapping[str, str]

    def names(self, summary: str) -> list[str]:
        return sorted(name for name, found in self.results.items() if found == summary)


@dataclass(frozen=True)
class Verdict:
    passed: bool
    summary: str


def _read(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def _examine(out: Path) -> Evidence:
    listed = [mutant["name"] for mutant in _read(out / "mutants.json")]
    try:
        lab = _read(out / "outcomes.json")
        return _compare(listed, lab)
    except FileNotFoundError:
        problem = "no outcomes.json"
    except _MALFORMED:
        problem = "unreadable outcomes.json"
    return Evidence(f"{problem}, {len(listed)} of {len(listed)} mutants untested", {})


def _compare(listed: list[str], lab: Any) -> Evidence:
    baselines = []
    results: list[tuple[str, str]] = []
    for outcome in lab["outcomes"]:
        if outcome["scenario"] == "Baseline":
            baselines.append(outcome["summary"])
        else:
            results.append((outcome["scenario"]["Mutant"]["name"], outcome["summary"]))
    tested = Counter(name for name, _ in results)
    untested = sum((Counter(listed) - tested).values())
    shortfall = f"{untested} of {len(listed)} mutants untested"

    problem = None
    if any(baseline != "Success" for baseline in baselines):
        problem = f"baseline failed, {shortfall}"
    elif lab["end_time"] is None:
        problem = f"cut off, {shortfall}"
    elif len(baselines) != 1:
        problem = f"no single baseline, {shortfall}"
    elif not listed:
        problem = "no mutants selected"
    elif untested:
        problem = shortfall
    elif tested != Counter(listed):
        problem = "results do not match the listed mutants"
    elif any(summary not in _RESULTS for _, summary in results):
        problem = "unknown mutant result"
    return Evidence(problem, dict(results))


def examine(out: Path) -> Evidence:
    """The evidence in `out`, a `mutants.out`; unreadable evidence is a problem."""
    try:
        return _examine(out)
    except FileNotFoundError:
        return Evidence("no mutants.json", {})
    except _MALFORMED:
        return Evidence("unreadable mutants.json", {})


def _collect(results: Path, package: str, shard: int) -> Evidence:
    # upload-artifact roots an artifact at its search pattern's non-wildcard
    # prefix, so how deep `mutants.out` lies inside one is not ours to assume.
    found = list((results / f"mutants-{package}-{shard}").rglob("mutants.out"))
    if len(found) != 1:
        return Evidence("no results" if not found else "ambiguous results", {})
    return examine(found[0])


def _details(title: str, names: list[str]) -> list[str]:
    return [
        "",
        f"<details><summary>{title}</summary>",
        "",
        "```",
        *names,
        "```",
        "",
        "</details>",
    ]


def judge(results: Path, matrix: str, jobs: Mapping[str, str]) -> Verdict:
    """The scan's verdict and Markdown summary.

    `matrix` is the plan's job matrix, the shards that must have reported;
    `jobs` are the results of the jobs the shards depend on.
    """
    problems = [
        f"{job}: {result}" for job, result in jobs.items() if result != "success"
    ]
    try:
        expected = [
            (entry["package"], entry["shard"], entry["shards"])
            for entry in json.loads(matrix)["include"]
        ]
    except _MALFORMED:
        expected = []
    if not expected:
        problems.append("no shards were planned")

    missed: dict[str, list[str]] = {}
    timeouts: dict[str, list[str]] = {}
    caught = unviable = 0
    for package, shard, shards in expected:
        evidence = _collect(results, package, shard)
        if evidence.problem:
            problems.append(f"`{package}` {shard}/{shards}: {evidence.problem}")
        missed.setdefault(package, []).extend(evidence.names("MissedMutant"))
        timeouts.setdefault(package, []).extend(evidence.names("Timeout"))
        caught += len(evidence.names("CaughtMutant"))
        unviable += len(evidence.names("Unviable"))

    survivors = sorted(name for names in missed.values() for name in names)
    unresolved = sorted(name for names in timeouts.values() for name in names)
    lines = [
        f"### mutants: {len(survivors)} surviving, {len(unresolved)} timed out",
        "",
        f"{caught} caught, {unviable} unviable",
    ]
    if problems:
        lines += ["", "**Incomplete scan:** some mutants were never examined.", ""]
        lines += [f"- {problem}" for problem in problems]
    lines.append("")
    lines += [
        f"- `{package}`: {len(missed[package])} surviving, "
        f"{len(timeouts[package])} timed out"
        for package in sorted(missed)
    ]
    if survivors:
        lines += _details(f"All {len(survivors)} surviving mutants", survivors)
    if unresolved:
        # A hole, not a finding: neither caught nor missed.
        lines += _details(f"All {len(unresolved)} timed-out mutants", unresolved)
    return Verdict(not (problems or survivors or unresolved), "\n".join(lines) + "\n")


def main() -> None:
    verdict = judge(
        Path(sys.argv[1]),
        os.environ["MATRIX"],
        {"plan": os.environ["PLAN"], "preflight": os.environ["PREFLIGHT"]},
    )
    print(verdict.summary, end="")
    if not verdict.passed:
        print(
            "::error::the mutation scan is incomplete or found mutants", file=sys.stderr
        )
        sys.exit(1)


if __name__ == "__main__":
    main()
