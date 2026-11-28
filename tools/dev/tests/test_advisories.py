"""The daily advisory scan and the weekly unmaintained one: their reading of
cargo-deny's reports, and what they ask `gh` to do with the findings.

The fixtures are the pinned cargo-deny's stderr for
`--format json check advisories`: `url-2.5.8-advisories.jsonl` on the product
workspace with `url` held at 2.5.8 (RUSTSEC-2026-0592), and
`zip-9.0.4-tools-advisories.jsonl` on the tools workspace as `main` had it
(RUSTSEC-2026-0548). `unmaintained-all-advisories.jsonl` and
`unmaintained-all-tools-advisories.jsonl` are each workspace at b8e3728fe under
`unmaintained = "all"` with `-W unmaintained`. `dev advisory-scan` and
`dev unmaintained-scan` run for real against fake `cargo` and `gh`, which
replay those reports and record their arguments; live runs against the tracker
proved the filing and commenting themselves (#2147, #2163).
"""

import json
from collections.abc import Sequence
from pathlib import Path

import pytest
from conftest import Checkout

from dev.advisories import Advisory, Place, findings, merged, unmaintained

FIXTURES = Path(__file__).parent / "fixtures" / "cargo-deny"
REPORT = (FIXTURES / "url-2.5.8-advisories.jsonl").read_bytes()
TOOLS_REPORT = (FIXTURES / "zip-9.0.4-tools-advisories.jsonl").read_bytes()
UNMAINTAINED = (FIXTURES / "unmaintained-all-advisories.jsonl").read_bytes()
TOOLS_UNMAINTAINED = (FIXTURES / "unmaintained-all-tools-advisories.jsonl").read_bytes()
# Each workspace's members at b8e3728fe (`cargo metadata --no-deps`).
PRODUCT_MEMBERS = frozenset(
    [
        "client",
        "common",
        "macros",
        "csr",
        "web",
        "host",
        "storage",
        "jaunder",
        "test-support",
        "performance",
        "ux-sandbox",
    ]
)
TOOLS_MEMBERS = frozenset(
    [
        "coverage",
        "host-tool",
        "repository-policy",
        "diagnostic-coverage-runtime",
        "doctests",
        "perf-producer",
        "performance",
        "system-artifacts",
        "traced-run",
    ]
)
CURRENT = [
    "RUSTSEC-2024-0436",
    "RUSTSEC-2026-0173",
    "RUSTSEC-2026-0543",
    "RUSTSEC-2026-0555",
]
# A report with nothing to find: its summary record alone.
CLEAN = REPORT.splitlines()[1] + b"\n"
URL_PLACE = Place("url", "2.5.8", "product")
URL = Advisory(
    "RUSTSEC-2026-0592",
    "url",
    "Stack overflow in `Url::origin()` on nested `blob:` URLs",
    (URL_PLACE,),
)


def at_version(report: bytes, version: bytes) -> bytes:
    """`report` with its affected `url` at `version`."""
    return report.replace(b'"2.5.8"', b'"' + version + b'"')


def test_a_vulnerability_is_one_finding_in_its_workspace() -> None:
    assert findings(REPORT, "product") == [URL]
    (zip_advisory,) = findings(TOOLS_REPORT, "tools")
    assert (zip_advisory.id, zip_advisory.found) == (
        "RUSTSEC-2026-0548",
        (Place("zip", "9.0.4", "tools"),),
    )
    assert URL_PLACE.described() == "`url` 2.5.8 in the product workspace"


def test_the_title_names_the_advisory_crate_and_summary() -> None:
    assert URL.title == (
        "fix(deps): RUSTSEC-2026-0592 url: "
        "Stack overflow in `Url::origin()` on nested `blob:` URLs"
    )


def test_each_advisory_is_one_issue_at_each_distinct_version() -> None:
    """cargo-deny reports an advisory once per affected crate version, possibly
    more than once in a workspace; a blank line is not a record."""
    diagnostic = REPORT.splitlines()[0]
    older = at_version(diagnostic, b"2.5.7")
    other = json.loads(diagnostic)
    other["fields"]["advisory"]["id"] = "RUSTSEC-2026-9999"
    report = b"\n".join(
        [diagnostic, b"", older, diagnostic, json.dumps(other).encode()]
    )
    first, second = merged(findings(report, "product"))
    assert (first.id, first.found) == (
        "RUSTSEC-2026-0592",
        (URL_PLACE, Place("url", "2.5.7", "product")),
    )
    assert second.id == "RUSTSEC-2026-9999"


def test_only_errors_with_an_advisory_are_findings() -> None:
    """A warning, a note, the summary and a non-advisory error file nothing;
    the scan's red status still reports them."""
    diagnostic = json.loads(REPORT.splitlines()[0])
    warning = json.loads(REPORT.splitlines()[0])
    warning["fields"]["severity"] = "warning"
    unrelated = {"type": "diagnostic", "fields": {"severity": "error"}}
    del diagnostic["fields"]["advisory"]
    report = b"\n".join(
        json.dumps(record).encode() for record in [warning, unrelated, diagnostic]
    )
    assert findings(report + b"\n" + CLEAN, "product") == []


def test_an_advisory_in_both_workspaces_is_one_found_in_each() -> None:
    tools = findings(at_version(REPORT, b"2.5.7"), "tools")
    (both,) = merged([*findings(REPORT, "product"), *tools])
    assert both.found == (URL_PLACE, Place("url", "2.5.7", "tools"))


def test_an_unmaintained_finding_names_the_direct_dependencies_reaching_it() -> None:
    """A direct dependency is a non-member crate a member depends on: `rss`
    reaches `chrono` through `atom_syndication` 0.12, which is not one. In the
    tools workspace the product's own crates are direct dependencies."""
    found = findings(UNMAINTAINED, "product", unmaintained, PRODUCT_MEMBERS)
    assert sorted(advisory.id for advisory in found) == CURRENT
    (chrono,) = [advisory for advisory in found if advisory.crate == "chrono"]
    assert chrono.found == (
        Place(
            "chrono",
            "0.4.45",
            "product",
            (
                ("atom_syndication", "0.13.0"),
                ("axum-embed", "0.1.0"),
                ("croner", "4.0.0"),
                ("rss", "2.1.1"),
                ("tokio-cron-scheduler", "0.15.1"),
            ),
        ),
    )
    (tools,) = findings(TOOLS_UNMAINTAINED, "tools", unmaintained, TOOLS_MEMBERS)
    assert tools.found[0].described() == (
        "`chrono` 0.4.45 in the tools workspace, through "
        "`common` 0.1.0, `host` 0.1.0, `storage` 0.1.0"
    )


def test_only_unmaintained_advisories_are_unmaintained_findings() -> None:
    """A vulnerability is the daily scan's; the weekly set never holds it."""
    assert findings(REPORT, "product", unmaintained) == []
    assert findings(UNMAINTAINED, "product") == []


# Fakes that record each call's argv as one JSON line in `calls`. cargo replays
# the product or tools workspace's report (DENY_<WORKSPACE>_REPORT) on stderr
# and exits its status (DENY_<WORKSPACE>_STATUS); gh answers `issue list` with
# GH_OPEN.
RECORD = """
with open("calls", "a") as calls:
    calls.write(json.dumps(sys.argv[1:]) + "\\n")
"""
CARGO = f"""import json
{RECORD}
workspace = "TOOLS" if "--manifest-path" in sys.argv else "PRODUCT"
if sys.argv[1] == "metadata":
    members = json.loads(os.environ[f"{{workspace}}_MEMBERS"])
    print(json.dumps({{"packages": [{{"name": name}} for name in members]}}))
    sys.exit(0)
if "--config" in sys.argv:
    config = pathlib.Path(sys.argv[sys.argv.index("--config") + 1])
    pathlib.Path(f"config-{{workspace}}").write_bytes(config.read_bytes())
report = os.environ[f"DENY_{{workspace}}_REPORT"]
sys.stderr.buffer.write(pathlib.Path(report).read_bytes())
sys.exit(int(os.environ[f"DENY_{{workspace}}_STATUS"]))
"""
GH = f"""import json
{RECORD}
if sys.argv[1:3] == ["issue", "list"]:
    print(os.environ["GH_OPEN"])
if sys.argv[1:3] == ["issue", "view"]:
    print(os.environ["GH_COMMENTS"])
if sys.argv[1:3] == ["issue", "create"]:
    print("https://github.com/jaunder-org/jaunder/issues/77")
"""
DENY = ["deny", "--format", "json", "check", "advisories"]
TOOLS_DENY = ["deny", "--manifest-path", "tools/Cargo.toml", *DENY[1:]]


def search(advisory: str) -> list[str]:
    return [
        "issue",
        "list",
        "--repo",
        "jaunder-org/jaunder",
        "--state",
        "open",
        "--search",
        f'"{advisory}" in:title',
        "--json",
        "number,title",
    ]


def scan(
    checkout: Checkout,
    product: tuple[bytes, int] = (CLEAN, 0),
    tools: tuple[bytes, int] = (CLEAN, 0),
    open_issues: Sequence[dict[str, object]] = (),
    run_id: str = "42",
) -> tuple[int, bytes, list[list[str]]]:
    checkout.tool("cargo", CARGO)
    checkout.tool("gh", GH)
    (checkout.root / "product-report").write_bytes(product[0])
    (checkout.root / "tools-report").write_bytes(tools[0])
    result = checkout.dev(
        "advisory-scan",
        DENY_PRODUCT_REPORT=str(checkout.root / "product-report"),
        DENY_PRODUCT_STATUS=str(product[1]),
        DENY_TOOLS_REPORT=str(checkout.root / "tools-report"),
        DENY_TOOLS_STATUS=str(tools[1]),
        GH_OPEN=json.dumps(list(open_issues)),
        GITHUB_SERVER_URL="https://github.com",
        GITHUB_REPOSITORY="jaunder-org/jaunder",
        GITHUB_RUN_ID=run_id,
    )
    calls = (checkout.root / "calls").read_text().splitlines()
    return result.returncode, result.stderr, [json.loads(call) for call in calls]


RUN = "https://github.com/jaunder-org/jaunder/actions/runs/42"


def test_a_new_advisory_opens_one_labelled_issue(checkout: Checkout) -> None:
    code, _, calls = scan(checkout, product=(REPORT, 1))
    assert code == 1
    assert calls[:3] == [DENY, TOOLS_DENY, search("RUSTSEC-2026-0592")]
    (create,) = calls[3:]
    assert create[:9] == [
        "issue",
        "create",
        "--repo",
        "jaunder-org/jaunder",
        "--title",
        URL.title,
        "--label",
        "security,dependencies,needs-triage",
        "--body",
    ]
    body = create[9]
    assert "[RUSTSEC-2026-0592](https://rustsec.org/advisories/" in body
    assert "- `url` 2.5.8 in the product workspace\n" in body
    assert f"by {RUN}." in body


def test_a_tools_advisory_is_reported_like_a_product_one(
    checkout: Checkout,
) -> None:
    code, _, calls = scan(checkout, tools=(TOOLS_REPORT, 1))
    assert code == 1
    assert calls[:3] == [DENY, TOOLS_DENY, search("RUSTSEC-2026-0548")]
    (create,) = calls[3:]
    assert create[5].startswith("fix(deps): RUSTSEC-2026-0548 zip: ")
    assert "- `zip` 9.0.4 in the tools workspace\n" in create[9]


def test_an_advisory_in_both_workspaces_is_one_issue(checkout: Checkout) -> None:
    tools = at_version(REPORT, b"2.5.7")
    code, _, calls = scan(checkout, product=(REPORT, 1), tools=(tools, 1))
    assert code == 1
    assert calls[:3] == [DENY, TOOLS_DENY, search("RUSTSEC-2026-0592")]
    (create,) = calls[3:]
    assert (
        "- `url` 2.5.8 in the product workspace\n- `url` 2.5.7 in the tools workspace\n"
    ) in create[9]


def test_an_open_issue_for_the_advisory_gets_a_comment_instead(
    checkout: Checkout,
) -> None:
    """Only a title that carries the ID matches the fuzzy search; of two, the
    oldest is the scan's."""
    open_issues = [
        {"number": 9, "title": "RUSTSEC-2026-0593 something else"},
        {"number": 7, "title": "fix(deps): RUSTSEC-2026-0592 url: older"},
        {"number": 8, "title": "fix(deps): RUSTSEC-2026-0592 url: newer"},
    ]
    code, _, calls = scan(checkout, product=(REPORT, 1), open_issues=open_issues)
    assert code == 1
    assert calls[:3] == [DENY, TOOLS_DENY, search("RUSTSEC-2026-0592")]
    (comment,) = calls[3:]
    assert comment[:6] == [
        "issue",
        "comment",
        "7",
        "--repo",
        "jaunder-org/jaunder",
        "--body",
    ]
    assert comment[6].startswith("Still reported on ")
    assert comment[6].endswith(f" by {RUN}.")


def test_a_clean_scan_files_nothing(checkout: Checkout) -> None:
    assert scan(checkout)[::2] == (0, [DENY, TOOLS_DENY])


FETCH_FAILED = b'{"type":"log","fields":{"level":"ERROR","message":"fetch failed"}}\n'


@pytest.mark.parametrize(
    ("product", "tools"),
    [((FETCH_FAILED, 1), (CLEAN, 0)), ((CLEAN, 0), (FETCH_FAILED, 1))],
    ids=["product", "tools"],
)
def test_a_failure_in_either_workspace_is_red_and_shows_its_report(
    checkout: Checkout, product: tuple[bytes, int], tools: tuple[bytes, int]
) -> None:
    code, stderr, calls = scan(checkout, product=product, tools=tools)
    assert (code, calls) == (1, [DENY, TOOLS_DENY])
    assert FETCH_FAILED in stderr


def test_a_local_run_says_so(checkout: Checkout) -> None:
    """Outside Actions there is no run to link; an empty run ID counts as none,
    which also keeps a CI job's own ID out of this test."""
    body = scan(checkout, product=(REPORT, 1), run_id="")[2][-1][9]
    assert "Found on " in body
    assert " by a local run." in body


# The weekly scan reads the gate's scope from this stand-in for `deny.toml`.
GATE = '[advisories]\n# The gate\'s scope.\nunmaintained = "workspace"\nignore = []\n'
STANDING = "chore(deps): transitive unmaintained advisories"
WEEKLY_DENY = ["--format", "json", "check", "-W", "unmaintained", "advisories"]
METADATA = ["metadata", "--no-deps", "--format-version", "1"]
TOOLS_METADATA = ["metadata", "--manifest-path", "tools/Cargo.toml", *METADATA[1:]]
STANDING_SEARCH = [
    "issue",
    "list",
    "--repo",
    "jaunder-org/jaunder",
    "--state",
    "all",
    "--search",
    f'"{STANDING}" in:title',
    "--json",
    "number,title",
]


def recorded(ids: Sequence[str]) -> str:
    """A comment recording `ids` as the weekly scan writes its marker."""
    return f"Changed.\n\n<!-- unmaintained-advisories: {json.dumps(list(ids))} -->\n"


def weekly(
    checkout: Checkout,
    product: tuple[bytes, int] = (UNMAINTAINED, 0),
    tools: tuple[bytes, int] = (TOOLS_UNMAINTAINED, 0),
    standing: Sequence[dict[str, object]] = (),
    comments: Sequence[str] = (),
    deny: str = GATE,
) -> tuple[int, bytes, list[list[str]]]:
    checkout.tool("cargo", CARGO)
    checkout.tool("gh", GH)
    (checkout.root / "deny.toml").write_text(deny)
    (checkout.root / "product-report").write_bytes(product[0])
    (checkout.root / "tools-report").write_bytes(tools[0])
    result = checkout.dev(
        "unmaintained-scan",
        DENY_PRODUCT_REPORT=str(checkout.root / "product-report"),
        DENY_PRODUCT_STATUS=str(product[1]),
        DENY_TOOLS_REPORT=str(checkout.root / "tools-report"),
        DENY_TOOLS_STATUS=str(tools[1]),
        PRODUCT_MEMBERS=json.dumps(sorted(PRODUCT_MEMBERS)),
        TOOLS_MEMBERS=json.dumps(sorted(TOOLS_MEMBERS)),
        GH_OPEN=json.dumps(list(standing)),
        GH_COMMENTS=json.dumps({"comments": [{"body": body} for body in comments]}),
        GITHUB_SERVER_URL="https://github.com",
        GITHUB_REPOSITORY="jaunder-org/jaunder",
        GITHUB_RUN_ID="42",
    )
    log = checkout.root / "calls"
    calls = log.read_text().splitlines() if log.exists() else []
    return result.returncode, result.stderr, [json.loads(call) for call in calls]


def without_config(call: list[str]) -> list[str]:
    """`call` without its `--config <path>`, whose temporary path varies."""
    at = call.index("--config")
    return call[:at] + call[at + 2 :]


def test_the_weekly_scan_checks_both_workspaces_under_all_unmaintained(
    checkout: Checkout,
) -> None:
    """The scope is the gate's `deny.toml` with only its unmaintained line
    changed; a standing issue of any state is found, the oldest first."""
    standing = [
        {"number": 12, "title": STANDING},
        {"number": 5, "title": STANDING},
        {"number": 3, "title": f"{STANDING} (an older idea)"},
    ]
    code, _, calls = weekly(checkout, standing=standing, comments=[recorded(CURRENT)])
    assert code == 0
    assert [without_config(call) for call in calls[:2]] == [
        ["deny", *WEEKLY_DENY],
        ["deny", "--manifest-path", "tools/Cargo.toml", *WEEKLY_DENY],
    ]
    assert calls[2:] == [
        METADATA,
        TOOLS_METADATA,
        STANDING_SEARCH,
        ["issue", "view", "5", "--repo", "jaunder-org/jaunder", "--json", "comments"],
    ]
    scoped = GATE.replace('"workspace"', '"all"')
    for workspace in ["PRODUCT", "TOOLS"]:
        assert (checkout.root / f"config-{workspace}").read_text() == scoped


def test_an_unchanged_set_posts_nothing(checkout: Checkout) -> None:
    """Judgement replies carry no marker; the last marker is the set."""
    comments = [recorded(["RUSTSEC-2020-0001"]), recorded(CURRENT), "accept: fine"]
    standing = [{"number": 5, "title": STANDING}]
    code, _, calls = weekly(checkout, standing=standing, comments=comments)
    assert (code, calls[-1][:2]) == (0, ["issue", "view"])


def test_a_changed_set_reports_each_added_and_gone_advisory(
    checkout: Checkout,
) -> None:
    previous = ["RUSTSEC-2020-0001", *CURRENT[:2], CURRENT[3]]
    standing = [{"number": 5, "title": STANDING}]
    code, _, calls = weekly(checkout, standing=standing, comments=[recorded(previous)])
    assert code == 0
    comment = calls[-1]
    assert comment[:6] == [
        "issue",
        "comment",
        "5",
        "--repo",
        "jaunder-org/jaunder",
        "--body",
    ]
    body = comment[6]
    added, gone = body.split("Added:")[1].split("Gone:")
    assert "[RUSTSEC-2026-0543](https://rustsec.org/advisories/" in added
    assert (
        "- `chrono` 0.4.45 in the product workspace, through "
        "`atom_syndication` 0.13.0, `axum-embed` 0.1.0, `croner` 4.0.0, "
        "`rss` 2.1.1, `tokio-cron-scheduler` 0.15.1\n"
    ) in added
    assert "- `chrono` 0.4.45 in the tools workspace, through " in added
    assert "RUSTSEC-2026-0555" not in added
    assert "RUSTSEC-2020-0001" in gone
    assert "**accept**" in gone
    assert "**replace**" in gone
    assert f"by {RUN}." in body
    assert body.endswith(recorded(CURRENT).split("\n\n")[1])


def test_a_standing_issue_with_no_record_reports_all_added(
    checkout: Checkout,
) -> None:
    standing = [{"number": 5, "title": STANDING}]
    body = weekly(checkout, standing=standing, comments=["opened"])[2][-1][6]
    added = body.split("Added:")[1]
    for advisory in CURRENT:
        assert advisory in added
    assert "Gone:" not in body


def test_a_removal_alone_reports_it_gone(checkout: Checkout) -> None:
    previous = ["RUSTSEC-2020-0001", *CURRENT]
    standing = [{"number": 5, "title": STANDING}]
    body = weekly(checkout, standing=standing, comments=[recorded(previous)])[2][-1][6]
    assert "Added:" not in body
    assert "- RUSTSEC-2020-0001\n" in body.split("Gone:")[1]
    assert "**accept**" not in body


def test_without_a_standing_issue_one_is_opened_and_all_are_added(
    checkout: Checkout,
) -> None:
    code, _, calls = weekly(checkout)
    assert code == 0
    create, comment = calls[5:]
    assert create[:10] == [
        "issue",
        "create",
        "--repo",
        "jaunder-org/jaunder",
        "--title",
        STANDING,
        "--label",
        "security,dependencies",
        "--milestone",
        "Dependency security automation",
    ]
    assert create[10] == "--body"
    assert comment[:3] == ["issue", "comment", "77"]
    added = comment[6].split("Added:")[1]
    for advisory in CURRENT:
        assert advisory in added


@pytest.mark.parametrize(
    ("product", "tools"),
    [
        ((FETCH_FAILED, 1), (TOOLS_UNMAINTAINED, 0)),
        ((UNMAINTAINED, 0), (FETCH_FAILED, 1)),
    ],
    ids=["product", "tools"],
)
def test_a_failed_check_posts_nothing_and_is_red(
    checkout: Checkout, product: tuple[bytes, int], tools: tuple[bytes, int]
) -> None:
    """A failed report lacks findings; comparing it would record them gone."""
    code, stderr, calls = weekly(checkout, product=product, tools=tools)
    assert (code, len(calls)) == (1, 2)
    assert FETCH_FAILED in stderr


@pytest.mark.parametrize(
    "deny",
    ['[advisories]\nunmaintained = "all"\n', GATE + GATE],
    ids=["missing", "twice"],
)
def test_a_gate_scope_not_stated_once_is_red(checkout: Checkout, deny: str) -> None:
    code, stderr, calls = weekly(checkout, deny=deny)
    assert (code, calls) == (1, [])
    assert b'unmaintained = "workspace"' in stderr
