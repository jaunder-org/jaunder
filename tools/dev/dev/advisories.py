"""The scheduled RustSec advisory scans of `main`
(`.github/workflows/advisories.yml`).

CI checks advisories only for a change to either Cargo workspace's
dependencies (`dev.scope`), so an advisory published against a dependency
already on `main` fails no pull request. The daily scan reports it instead: it
checks both workspaces, the product and `tools/`, and keeps one open issue per
advisory, commented on each day it still fails
(docs/adr/0276-ci-checks-advisories-on-dependency-change.md). cargo-deny reads
the root `deny.toml` for both, so their ignores and unmaintained scope are the
gate's.

The gate fails on an unmaintained crate only when a workspace crate depends on
it directly. The weekly scan widens that one scope to every crate either
workspace reaches, and records the set of those advisories on one standing
issue, commenting only when the set changes so that a human judges each new
one (#1994).
"""

import json
import os
import re
import sys
import tempfile
from collections.abc import Callable, Mapping
from dataclasses import dataclass, replace
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from dev import static, steps
from dev.issues import REPO

LABELS = "security,dependencies,needs-triage"
# Each Cargo workspace, by name, with the arguments that select it.
WORKSPACES: dict[str, tuple[str, ...]] = {
    "product": (),
    "tools": static.TOOLS_MANIFEST,
}
STANDING = "chore(deps): transitive unmaintained advisories"
STANDING_LABELS = "security,dependencies"
MILESTONE = "Dependency security automation"
# The gate's unmaintained scope, which the weekly scan widens to "all".
GATE_SCOPE = re.compile(r'^unmaintained = "workspace"$', re.MULTILINE)
# The machine-readable record of the set on the standing issue.
MARKER = re.compile(r"<!-- unmaintained-advisories: (\[.*?\]) -->")


@dataclass(frozen=True)
class Place:
    """A crate version an advisory affects, in one workspace, with the direct
    dependencies of that workspace that reach it (name and version)."""

    crate: str
    version: str
    workspace: str
    through: tuple[tuple[str, str], ...] = ()

    def described(self) -> str:
        place = f"`{self.crate}` {self.version} in the {self.workspace} workspace"
        if not self.through:
            return place
        reached = ", ".join(f"`{name}` {version}" for name, version in self.through)
        return f"{place}, through {reached}"


@dataclass(frozen=True)
class Advisory:
    id: str
    crate: str
    summary: str
    found: tuple[Place, ...]

    @property
    def title(self) -> str:
        return f"fix(deps): {self.id} {self.crate}: {self.summary}"

    @property
    def link(self) -> str:
        return f"[{self.id}](https://rustsec.org/advisories/{self.id}.html)"


@dataclass(frozen=True)
class Checked:
    """One workspace's advisory check: cargo-deny's status and JSON report."""

    workspace: str
    code: int
    report: bytes


Fields = Mapping[str, Any]


def failing(fields: Fields) -> bool:
    """A diagnostic the daily scan reports: an advisory that fails the gate."""
    return fields.get("severity") == "error" and bool(fields.get("advisory"))


def unmaintained(fields: Fields) -> bool:
    """A diagnostic the weekly scan records: an unmaintained advisory."""
    return fields.get("code") == "unmaintained" and bool(fields.get("advisory"))


def findings(
    report: bytes,
    workspace: str,
    selects: Callable[[Fields], bool] = failing,
    members: frozenset[str] = frozenset(),
) -> list[Advisory]:
    """Each diagnostic `selects` takes in cargo-deny's JSON `report` on
    `workspace`, as one finding at the crate version it names, in order, through
    the direct dependencies of `members` that reach it.

    Anything else files nothing; the scan's status still reports a failure.
    """
    found = []
    for line in report.splitlines():
        if not line.strip():
            continue
        record = json.loads(line)
        fields = record.get("fields", {})
        if record.get("type") != "diagnostic" or not selects(fields):
            continue
        advisory = fields["advisory"]
        graph = fields["graphs"][0]
        crate = graph["Krate"]
        place = Place(
            crate["name"], crate["version"], workspace, _through(graph, members)
        )
        found.append(
            Advisory(advisory["id"], crate["name"], advisory["title"], (place,))
        )
    return found


def _through(graph: Fields, members: frozenset[str]) -> tuple[tuple[str, str], ...]:
    """Each crate in cargo-deny's inclusion `graph` that is not one of `members`
    but that one of them depends on: the direct dependencies reaching its root.

    A repeated node carries no parents; its edges are at its first occurrence.
    """
    direct = set()
    pending = [graph]
    while pending:
        node = pending.pop()
        parents = node.get("parents", [])
        crate = node["Krate"]
        if crate["name"] not in members and any(
            parent["Krate"]["name"] in members for parent in parents
        ):
            direct.add((crate["name"], crate["version"]))
        pending.extend(parents)
    return tuple(sorted(direct))


def merged(found: list[Advisory]) -> list[Advisory]:
    """One advisory per ID, first seen first, found at every distinct place any
    finding for it named."""
    advisories: dict[str, Advisory] = {}
    for finding in found:
        known = advisories.setdefault(finding.id, replace(finding, found=()))
        places = known.found + tuple(p for p in finding.found if p not in known.found)
        advisories[finding.id] = replace(known, found=places)
    return list(advisories.values())


def _run_link() -> str:
    run = os.environ.get("GITHUB_RUN_ID")
    if not run:
        return "a local run"
    server, repository = (
        os.environ["GITHUB_SERVER_URL"],
        os.environ["GITHUB_REPOSITORY"],
    )
    return f"{server}/{repository}/actions/runs/{run}"


def _body(advisory: Advisory, today: str, link: str) -> str:
    places = "".join(f"- {place.described()}\n" for place in advisory.found)
    return (
        f"cargo-deny reports {advisory.link} on `main`:\n\n"
        f"{places}\n"
        f"Found on {today} by {link}. The daily advisory scan "
        "(`.github/workflows/advisories.yml`) comments here each day it still "
        "fails. Resolve it by updating the dependency, or by ignoring the "
        "advisory in `deny.toml` with its reason.\n"
    )


def _titled(title: str, state: str, matches: Callable[[str], bool]) -> int | None:
    """The oldest issue in `state` that a search for `title` finds and whose
    title `matches`, if any."""
    # Unquoted, the search reads a conventional-commit scope such as
    # `chore(deps):` as syntax and finds nothing.
    listed = steps.output(
        "issue-search",
        [
            "gh",
            "issue",
            "list",
            "--repo",
            REPO,
            "--state",
            state,
            "--search",
            f'"{title}" in:title',
            "--json",
            "number,title",
        ],
    )
    # The search is fuzzy, so `matches` decides. Should two match, the oldest
    # is the one the scan filed and keeps.
    return min(
        (issue["number"] for issue in json.loads(listed) if matches(issue["title"])),
        default=None,
    )


def _comment(number: int, body: str) -> None:
    steps.run(
        "issue-comment",
        ["gh", "issue", "comment", str(number), "--repo", REPO, "--body", body],
    )


def _report(advisory: Advisory, today: str, link: str) -> None:
    """Comments on the open issue for `advisory`, or opens one."""
    number = _titled(advisory.id, "open", lambda title: advisory.id in title)
    if number is not None:
        _comment(number, f"Still reported on {today} by {link}.")
        return
    steps.run(
        "issue-create",
        [
            "gh",
            "issue",
            "create",
            "--repo",
            REPO,
            "--title",
            advisory.title,
            "--label",
            LABELS,
            "--body",
            _body(advisory, today, link),
        ],
    )


def _fail_on(checked: list[Checked]) -> None:
    """Fails whenever cargo-deny did on either workspace."""
    failed = [check for check in checked if check.code]
    if failed:
        # A report is a failure's only account, such as a database that could
        # not be fetched, so each failing one reaches the run's log.
        for check in failed:
            sys.stderr.buffer.write(check.report)
        sys.stderr.flush()
        raise steps.StepFailed(failed[0].code, False)


def scan() -> None:
    """Checks both workspaces' advisories and reports each failing one; fails
    whenever cargo-deny does on either."""
    checked = [_check(workspace, args) for workspace, args in WORKSPACES.items()]
    today, link = datetime.now(UTC).date().isoformat(), _run_link()
    found = [f for check in checked for f in findings(check.report, check.workspace)]
    for advisory in merged(found):
        _report(advisory, today, link)
    _fail_on(checked)


def _check(
    workspace: str, args: tuple[str, ...], options: tuple[str, ...] = ()
) -> Checked:
    code, _, report = steps.captured(
        f"cargo-deny-advisories-{workspace}",
        ["cargo", "deny", *args, "--format", "json", "check", *options, "advisories"],
    )
    return Checked(workspace, code, report)


def _all_unmaintained(directory: str) -> str:
    """Writes the gate's `deny.toml` with its one unmaintained scope widened to
    every crate, in `directory`, and returns its path; nothing else changes, so
    the gate's ignores stay the scan's."""
    gate = Path("deny.toml").read_text(encoding="utf-8")
    if len(GATE_SCOPE.findall(gate)) != 1:
        steps.refuse(
            'deny.toml must state `unmaintained = "workspace"` on exactly one '
            "line for the weekly scan to widen it"
        )
    config = Path(directory) / "deny.toml"
    config.write_text(GATE_SCOPE.sub('unmaintained = "all"', gate), encoding="utf-8")
    return str(config)


def _members(workspace: str, args: tuple[str, ...]) -> frozenset[str]:
    metadata = steps.output(
        f"cargo-metadata-{workspace}",
        ["cargo", "metadata", *args, "--no-deps", "--format-version", "1"],
    )
    return frozenset(package["name"] for package in json.loads(metadata)["packages"])


def _recorded(number: int) -> set[str]:
    """The set last recorded on standing issue `number`; empty if none is."""
    viewed = steps.output(
        "issue-comments",
        ["gh", "issue", "view", str(number), "--repo", REPO, "--json", "comments"],
    )
    records = [
        record
        for comment in json.loads(viewed)["comments"]
        for record in MARKER.findall(comment["body"])
    ]
    return set(json.loads(records[-1])) if records else set()


def _standing(today: str, link: str) -> tuple[int, set[str]]:
    """The standing issue and the set last recorded on it, opening it if none
    exists in any state (closing it would otherwise reset the set)."""
    number = _titled(STANDING, "all", lambda title: title == STANDING)
    if number is not None:
        return number, _recorded(number)
    created = steps.output(
        "issue-create",
        [
            "gh",
            "issue",
            "create",
            "--repo",
            REPO,
            "--title",
            STANDING,
            "--label",
            STANDING_LABELS,
            "--milestone",
            MILESTONE,
            "--body",
            (
                "The weekly unmaintained scan (`dev unmaintained-scan`, "
                "`.github/workflows/advisories.yml`) records here every "
                "unmaintained advisory either Cargo workspace of `main` reaches, "
                "transitive ones included, and comments whenever that set "
                f"changes. Opened on {today} by {link}.\n"
            ),
        ],
    )
    # `gh issue create` prints the new issue's URL, which ends in its number.
    return int(created.decode().strip().rsplit("/", 1)[1]), set()


def _change(
    found: list[Advisory], recorded: set[str], today: str, link: str
) -> str | None:
    """The comment reporting how `found` differs from `recorded`, if it does."""
    current = {advisory.id for advisory in found}
    added = [advisory for advisory in found if advisory.id not in recorded]
    gone = sorted(recorded - current)
    if not added and not gone:
        return None
    body = f"The unmaintained advisories `main` reaches changed, found on {today} by {link}.\n"
    if added:
        body += "\nAdded:\n\n"
        for advisory in added:
            body += f"- {advisory.link} `{advisory.crate}`: {advisory.summary}\n"
            body += "".join(f"  - {place.described()}\n" for place in advisory.found)
    if gone:
        body += "\nGone:\n\n" + "".join(f"- {advisory}\n" for advisory in gone)
    if added:
        body += (
            "\nReply for each added advisory: **accept** it with a reason (for "
            'example "compile-time only"), or **replace** the direct dependency '
            "by filing an issue to move off it, and link that issue.\n"
        )
    return f"{body}\n<!-- unmaintained-advisories: {json.dumps(sorted(current))} -->\n"


def unmaintained_scan() -> None:
    """Checks both workspaces for every unmaintained advisory they reach and
    comments on the standing issue when that set has changed; posts nothing
    when cargo-deny fails on either, since its report would read as empty."""
    with tempfile.TemporaryDirectory() as directory:
        config = ("--config", _all_unmaintained(directory))
        # `-W` keeps a finding from failing cargo-deny, so a failure is the
        # scan's own (such as a fetch) or an advisory the daily scan reports.
        checked = [
            _check(workspace, (*args, *config), ("-W", "unmaintained"))
            for workspace, args in WORKSPACES.items()
        ]
    _fail_on(checked)
    found = merged(
        [
            finding
            for check, args in zip(checked, WORKSPACES.values(), strict=True)
            for finding in findings(
                check.report,
                check.workspace,
                unmaintained,
                _members(check.workspace, args),
            )
        ]
    )
    today, link = datetime.now(UTC).date().isoformat(), _run_link()
    number, recorded = _standing(today, link)
    body = _change(found, recorded, today, link)
    if body is not None:
        _comment(number, body)
