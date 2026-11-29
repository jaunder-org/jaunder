# Jaunder Emacs Protocol Client (`jaunder.el`)

The Emacs Protocol Client for Jaunder over AtomPub. This is the Infra-unit
skeleton (issue #73): shared plumbing and pure helpers that units C (#74,
authoring/publish) and D (#75, management/reconcile) extend.

## Nix package

The flake exposes this Protocol Client as `emacsPackages.${system}.jaunder` for
every system that `flake-utils.lib.eachDefaultSystem` supports. It is a
standalone Emacs package derivation, versioned by `jaunder.el`'s `Version:`
header, intended for an installed-package list rather than as a server
deployment package. For example, a Home Manager configuration can install it
with:

```nix
programs.emacs.extraPackages = epkgs: [
  inputs.jaunder.emacsPackages.${pkgs.system}.jaunder
];
```

The package contains the production `elisp/*.el` Protocol Client modules rooted
at `jaunder.el`; it excludes `elisp/test/`, `elisp/scripts/`, and project
documentation. Its transitive Emacs-package dependencies are Nixpkgs's packaged
`plz` and Jaunder's pinned `cmark`. Nixpkgs's `plz` supplies its immutable Nix
store reference to the `curl` executable, so no separate curl installation or
PATH setup is needed. The distinct `packages.jaunder` flake output remains the
deployable Jaunder server binary.

## Layout

- `jaunder.el` — the package entry point and dependency assembly.
- `jaunder-keyword-repair.el` — read-only keyword repair previews and explicitly
  selected, confirmed, conditional add-only remote tag repairs.
- `jaunder-inventory.el` — Collection and local Post identity inventory shared
  by reconciliation and Local Post Link mapping.
- `jaunder-reconcile-operation.el` — private operation-owned remote discovery,
  current local proof, write receipts and invalidation; scalar interfaces and
  narrow callbacks keep evidence out of report/merge sessions.
- `jaunder-post-link.el` — bidirectional Local Post Link mapping: exact local
  evidence joins the read-only Collection inventory; publish substitutes
  server-advertised alternate URLs only in the sent body, and pull restores
  relative destinations only from unambiguous current proof.
- `test/` — the ERT suite. Pure-helper tests live in `*-test.el`; server-backed
  live-integration tests live in `*-integration.el` (kept separate so the fast
  pure suite stays serverless).
- `test/jaunder-integration-helper.el` — the live-server harness
  (`jaunder-test--with-live-server`): the batch runner shares one real `jaunder`
  server, provisioned with a user + app password, across the suite. A standalone
  interactive ERT invocation falls back to a throwaway tempdir server for that
  test's dynamic extent (ADR-0035).
- `scripts/run-tests.el` — batch ERT runner for the pure suite (globs
  `-test.el`).
- `scripts/run-integration-tests.el` — batch ERT runner for the live suite
  (globs `-integration.el`).
- `scripts/format.el` — `jaunder-fmt-fix` / `jaunder-fmt-check` (built-in
  `emacs-lisp-mode` indentation; prettier cannot format Emacs Lisp).

## Running locally

From the repo root, inside the dev shell (`nix develop .#ci`):

```sh
# tests
emacs --batch -Q -l elisp/scripts/run-tests.el
# format check / fix
emacs --batch -Q -l elisp/scripts/format.el -f jaunder-fmt-check
emacs --batch -Q -l elisp/scripts/format.el -f jaunder-fmt-fix
```

The pure suite and format steps run automatically as the `ert` and `elisp-fmt`
steps in `dev check` and `dev validate` — both `dev static` leaves — and,
through the same leaves, in the `static-ert` and `static-elisp` Nix checks (so
`nix flake check` covers them too).

## Diagnostics

Set `jaunder-debug` to non-nil before an operation to retain bounded, safe
operation timing in `*Jaunder Debug*`. The buffer is never displayed
automatically and contains only the diagnostic field vocabulary; do not use it
to capture request data, paths, URLs, credentials, or Post content. Use
`M-x jaunder-debug-show` to inspect it, `M-x jaunder-debug-clear` to remove
retained events, and `M-x jaunder-debug-disable` to stop future capture without
erasing evidence. The buffer retains its 10,000 newest complete event lines and
one cumulative eviction marker, is read-only, and `q` buries it. Killing it
discards its retained evidence; the next enabled event recreates it.

Diagnostics are client-local, unsaved troubleshooting evidence. Share only after
reviewing it. They time client boundaries but do not remove the operation-scoped
Collection discovery and separate final refresh during pull.

`reconcile.batch` encloses the confirmed executor, including result recording
and report refresh. `reconcile.row` encloses the actual push, pull, delete,
keep-local, and keep-remote owners; direct calls are independent roots. Both use
allowlisted `action`/`decision` fields: action is known at start; decision is
initially `unknown` until native results exist. Row decisions project native
outcomes: success → `proceed`, blocked → `blocked`, no-op → `no-op`, partial →
`partial`, lost remote outcome → `remote-unknown`, and other outcomes →
`unknown`. Batch decisions summarize retained outcomes; cancellation after a
recorded row or refresh failure means a partial batch, not that the row failed.
Event `outcome` classifies native return/error/quit, distinct from the business
decision. Pending keyboard input remains owned by the executor until its result
checkpoint. Disabled diagnostics perform no field projection.

`conflict.local`, `conflict.remote`, and `conflict.merge` time the explicit
resolution commands, including native confirmation and eligibility guards.
`merge.stage` times remote staging and, separately, the actual snapshot/Ediff
setup block. `merge.finish`, `merge.cancel`, and `merge.discard` time
independent scratch callbacks, not a fictitious operation spanning the User's
editing time. These boundaries add no optional fields; scratch bytes, names,
paths, reviewed ETags, and raw conditions never enter diagnostics. Exiting Ediff
or cancelling still does not publish; only the existing explicit finish flow may
do so.

### Diagnostic boundary inventory

The table lists every registered label and every production owner. Shared labels
cover multiple real owners, not an invented operation spanning them. Selection
accessors and individual property reads have no separate timing. The pagination
iteration and Ediff setup block are the actual inline boundaries.

Proof references below name permanent ERT tests in `elisp/test/`.
Controlled-wire proofs establish client behavior, not production network
timings. Their companion condition/disabled tests check native error/quit data
and lazy diagnostic work.

| Proof | Test file                              | Actual-owner ERT test(s)                                                                                                                                                                                                                                                                                                                                                      |
| ----- | -------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| C1    | `jaunder-context-debug-test.el`        | `jaunder-context-debug-resolution-off-on-selection-and-errors`                                                                                                                                                                                                                                                                                                                |
| C2    | `jaunder-context-debug-test.el`        | `jaunder-context-debug-auth-off-on-opaque-secret-and-lookup-count`                                                                                                                                                                                                                                                                                                            |
| A1    | `jaunder-author-debug-test.el`         | `jaunder-author-debug-new-and-cancel-off-on-real-files`                                                                                                                                                                                                                                                                                                                       |
| A2    | `jaunder-author-debug-test.el`         | `jaunder-author-debug-complete-off-on-real-publish-and-buffer-exit`                                                                                                                                                                                                                                                                                                           |
| P1    | `jaunder-publish-debug-test.el`        | `jaunder-publish-debug-real-create-draft-update-and-delete-off-on`                                                                                                                                                                                                                                                                                                            |
| P2    | `jaunder-publish-debug-test.el`        | `jaunder-publish-debug-real-durable-recovery-off-on`                                                                                                                                                                                                                                                                                                                          |
| P3    | `jaunder-publish-debug-test.el`        | `jaunder-publish-debug-reviewed-update-standalone-off-on-conditions`                                                                                                                                                                                                                                                                                                          |
| P4    | `jaunder-publish-debug-test.el`        | `jaunder-publish-debug-create-retries-and-source-validation-standalone`, `jaunder-publish-debug-invalid-title-precedes-resolution-and-io`                                                                                                                                                                                                                                     |
| P5    | `jaunder-publish-debug-test.el`        | `jaunder-publish-debug-intent-write-back-rename-standalone-off-on`                                                                                                                                                                                                                                                                                                            |
| I1    | `jaunder-inventory-debug-test.el`      | `jaunder-inventory-debug-real-report-open-refresh-and-standalone-off-on`                                                                                                                                                                                                                                                                                                      |
| R1    | `jaunder-reconcile-debug-test.el`      | `jaunder-reconcile-debug-executor-order-cancellation-results-refresh`                                                                                                                                                                                                                                                                                                         |
| R2    | `jaunder-reconcile-debug-test.el`      | `jaunder-reconcile-debug-real-row-owners-standalone-noop-blocked`                                                                                                                                                                                                                                                                                                             |
| F1    | `jaunder-conflict-debug-test.el`       | `jaunder-conflict-debug-confirmation-command-owners`, `jaunder-conflict-debug-actual-command-batch-row-parentage`                                                                                                                                                                                                                                                             |
| F2    | `jaunder-conflict-debug-test.el`       | `jaunder-conflict-debug-ediff-stage-and-independent-callbacks`, `jaunder-conflict-debug-staging-setup-and-finish-failures`                                                                                                                                                                                                                                                    |
| F3    | `jaunder-conflict-debug-test.el`       | `jaunder-conflict-debug-cancel-discard-roots-preserve-private-scratch`                                                                                                                                                                                                                                                                                                        |
| U1    | `jaunder-pull-boundary-debug-test.el`  | `jaunder-pull-boundary-debug-real-stage-revalidate-preflight-install-nest`                                                                                                                                                                                                                                                                                                    |
| Q1    | `jaunder-acquisition-debug-test.el`    | `jaunder-acquisition-debug-service-retrieval-nests-transport-and-parse`                                                                                                                                                                                                                                                                                                       |
| Q2    | `jaunder-acquisition-debug-test.el`    | `jaunder-acquisition-debug-atom-boundaries-pair-as-standalone-roots`                                                                                                                                                                                                                                                                                                          |
| T1    | `jaunder-transform-debug-test.el`      | `jaunder-transform-debug-org-and-member-boundaries-pair-and-hide-content`, `jaunder-transform-debug-serialization-nests-under-member-parsing`                                                                                                                                                                                                                                 |
| T2    | `jaunder-transform-debug-test.el`      | `jaunder-transform-debug-post-link-boundaries-preserve-bytes-and-work`                                                                                                                                                                                                                                                                                                        |
| M1    | `jaunder-media-boundary-debug-test.el` | `jaunder-media-debug-pull-off-on-reuse-rejection-and-partial-effects`                                                                                                                                                                                                                                                                                                         |
| M2    | `jaunder-media-boundary-debug-test.el` | `jaunder-media-debug-publish-off-on-real-source-and-disabled-counters`                                                                                                                                                                                                                                                                                                        |
| M3    | `jaunder-matched-media-debug-test.el`  | `jaunder-matched-media-debug-consumers-preserve-reuse-fallback-and-topology`; `jaunder-matched-media-debug-path-owners-standalone-and-disabled-lazy`; `jaunder-matched-media-debug-stages-standalone-and-disabled-lazy`; `jaunder-matched-media-debug-new-owners-preserve-exact-native-signals`; `jaunder-matched-media-debug-ordinary-materialization-has-two-actual-stages` |

| Label                  | Actual owner(s)                                                                                                                                                                        | Proof      |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| `config.resolve`       | `jaunder--resolve-blog`                                                                                                                                                                | C1         |
| `auth.lookup`          | `jaunder--auth-secret`                                                                                                                                                                 | C2         |
| `author.new`           | `jaunder-new-post`                                                                                                                                                                     | A1         |
| `author.complete`      | `jaunder-new-post-complete`                                                                                                                                                            | A2         |
| `author.cancel`        | `jaunder-new-post-cancel`                                                                                                                                                              | A1         |
| `publish.post`         | `jaunder-publish`                                                                                                                                                                      | P1         |
| `publish.draft`        | `jaunder-save-draft`                                                                                                                                                                   | P1         |
| `publish.validate`     | early TITLE block in `jaunder-publish`; `jaunder--validate-publish`                                                                                                                    | P4         |
| `publish.create`       | `jaunder--create-with-retry`                                                                                                                                                           | P1, P4     |
| `publish.recover`      | `jaunder--create-intent` (durable preparation/matching)                                                                                                                                | P2, P5     |
| `publish.update`       | ordinary PUT block in `jaunder-publish`; `jaunder--send-reviewed-update`                                                                                                               | P1, P3     |
| `publish.checkpoint`   | `jaunder--write-back`; `jaunder--rename-to-slug`                                                                                                                                       | P1, P5     |
| `delete.post`          | `jaunder-delete-post`                                                                                                                                                                  | P1         |
| `report.open`          | `jaunder-reconcile`                                                                                                                                                                    | I1         |
| `report.refresh`       | `jaunder--reconcile-refresh-buffer`                                                                                                                                                    | I1         |
| `inventory.build`      | `jaunder--join-inventory`                                                                                                                                                              | I1         |
| `inventory.local`      | `jaunder--scan-root-locals`                                                                                                                                                            | I1         |
| `inventory.collection` | `jaunder--fetch-collection-members`                                                                                                                                                    | I1         |
| `inventory.page`       | complete loop iteration in `jaunder--fetch-collection-members`                                                                                                                         | I1         |
| `reconcile.batch`      | `jaunder--reconcile-execute-batch`, including record/refresh                                                                                                                           | R1         |
| `reconcile.row`        | `jaunder--reconcile-push-row`, `jaunder--reconcile-pull-row`, `jaunder--reconcile-delete-row`, `jaunder--reconcile-keep-local-row`, `jaunder--reconcile-keep-remote-row`               | R1, R2     |
| `conflict.local`       | `jaunder-reconcile-keep-local-selected`                                                                                                                                                | F1         |
| `conflict.remote`      | `jaunder-reconcile-keep-remote-selected`                                                                                                                                               | F1         |
| `conflict.merge`       | `jaunder-reconcile-merge-selected`                                                                                                                                                     | F2         |
| `merge.stage`          | `jaunder--reconcile-merge-stage`; snapshot/Ediff setup block in `jaunder-reconcile-merge-selected`                                                                                     | F2         |
| `merge.finish`         | `jaunder-reconcile-merge-finish`                                                                                                                                                       | F2         |
| `merge.cancel`         | `jaunder-reconcile-merge-cancel`                                                                                                                                                       | F2, F3     |
| `merge.discard`        | `jaunder-reconcile-merge-discard`                                                                                                                                                      | F2, F3     |
| `pull.stage`           | `jaunder--pull-stage-member`                                                                                                                                                           | U1         |
| `pull.revalidate`      | `jaunder--reconcile-pull-remote-revalidation`                                                                                                                                          | U1         |
| `pull.preflight`       | `jaunder--reconcile-pull-preflight`                                                                                                                                                    | U1         |
| `pull.install`         | `jaunder--reconcile-replace-pulled-file` (rename remains caller behavior)                                                                                                              | U1         |
| `transport.request`    | `jaunder--http-request`                                                                                                                                                                | Q1         |
| `service.read`         | `jaunder--fetch-service-document`                                                                                                                                                      | Q1         |
| `service.parse`        | `jaunder--parse-service-document`                                                                                                                                                      | Q1         |
| `atom.parse`           | `jaunder--harvest-response-fields`                                                                                                                                                     | Q2         |
| `atom.serialize`       | `jaunder--atom-entry->xml`                                                                                                                                                             | Q2         |
| `org.parse`            | `jaunder--org->atom`                                                                                                                                                                   | T1         |
| `org.serialize`        | `jaunder--render-pulled-member`                                                                                                                                                        | T1         |
| `member.identity`      | `jaunder--pull-response-identity`                                                                                                                                                      | T1         |
| `member.parse`         | `jaunder--parse-pulled-member`                                                                                                                                                         | T1         |
| `post-link.publish`    | `jaunder--localize-post-links`                                                                                                                                                         | T2         |
| `post-link.pull`       | `jaunder--reverse-pulled-post-links`                                                                                                                                                   | T2         |
| `post-link.evidence`   | `jaunder--pulled-post-link-replacements`                                                                                                                                               | T2         |
| `media.plan`           | `jaunder--localize-media`; `jaunder--pull-media-plan`                                                                                                                                  | M2, M1     |
| `media.materialize`    | `jaunder--pull-media-stage` (verified acquisition/reuse); `jaunder--pull-media-finalize-staged` (fallback installation)                                                                | M1, M3     |
| `media.apply`          | `jaunder--substitute-media`; `jaunder--pull-media-apply-plan`                                                                                                                          | M2, M1     |
| `media.upload`         | `jaunder--upload-media`                                                                                                                                                                | M2         |
| `media.download`       | `jaunder--pull-media-get`                                                                                                                                                              | M1         |
| `media.path`           | `jaunder--media-preflight`; `jaunder--pull-media-target-path`; `jaunder--pull-media-original-root`; `jaunder--pull-media-original-safe-regular-p`; `jaunder--pull-media-fallback-path` | M2, M1, M3 |
| `media.hash`           | `jaunder--pull-media-file-sha256`                                                                                                                                                      | M1         |
| `media.verify`         | `jaunder--pull-media-validate-response`; `jaunder--pull-media-require-existing-copy`                                                                                                   | M1         |

Media acquisition and fallback installation are separate actual stages, each
using `media.materialize`. The ordinary materialization helper composes them
without adding a duplicate span. Matched pull, keep-remote, and merge invoke
these same timed stages and original-path checks; stale originals can require
another installation stage using retained verified bytes, never an extra fetch.

### Diagnostic field producers

Common timestamp, correlation/span/parent IDs, elapsed time and terminal outcome
are generated by `jaunder-debug.el`, never copied from authored or HTTP data.
All owners not listed below supply no optional fields. The diagnostic core
rejects unknown keys and unsafe values, bounds numeric/string output, retains
only complete bounded events, and contains failures without replacing native
returns or conditions. Core contracts, including invalid-setup and bounded
cancellation-rewrite guards, live in `jaunder-debug-test.el`; mutation-owner
keyboard cancellation is exercised by `jaunder-deferred-quit-debug-test.el`.

| Actual producer                                                    | Optional safe projection                                                    | Producer proof                                                                                                                                                                                                                |
| ------------------------------------------------------------------ | --------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `jaunder--http-request`                                            | closed method enum; validated numeric terminal `http-status`                | Q1; `jaunder-acquisition-debug-status-producers-reject-source-text`; `jaunder-acquisition-debug-preserves-wire-and-representation-bytes`                                                                                      |
| `jaunder--harvest-response-fields`, `jaunder--atom-entry->xml`     | literal `format=atom`                                                       | Q2                                                                                                                                                                                                                            |
| `jaunder--org->atom`, `jaunder--render-pulled-member`              | literal `format=org`                                                        | T1                                                                                                                                                                                                                            |
| `jaunder--parse-pulled-member`                                     | closed terminal representation enum                                         | T1; `jaunder-transform-debug-member-format-producer-is-closed-and-byte-preserving`                                                                                                                                            |
| `jaunder--pulled-post-link-replacements`                           | lazy integer `members`/`count`, not IDs/hrefs                               | T2                                                                                                                                                                                                                            |
| `jaunder--pull-media-stage`; `jaunder--pull-media-finalize-staged` | lazy integer reference/fallback `count`, not Media paths/URLs/bytes         | M1, M3                                                                                                                                                                                                                        |
| batch and five row macro expansions                                | closed action enum; native/retained outcomes projected to literal decisions | R1, R2; `jaunder-reconcile-debug-row-result-field-producer-privacy-and-native-identity`; `jaunder-reconcile-debug-batch-retained-outcome-projection`; `jaunder-reconcile-debug-disabled-field-laziness-and-native-conditions` |

`jaunder-debug-edebug-test.el` additionally instruments actual macro call
syntax: keys remain literal, field forms remain lazy, and native
values/condition data retain identity. Deferred fields/projections keep their
own coverage counters across instrumented helper calls; they must not be treated
as data or attributed to a helper. Edebug/coverage instrumentation must not turn
field plists into function calls. Host pure/live and controlled-wire proofs are
distinct from the authoritative hermetic coverage producer/consumer verdict.

## Publication time and editing timezone

Each authored create or update captures the current named IANA device timezone
before constructing its Entry and sends `j:timezone`. Named capture checks the
local `TZDIR/tzdata.zi` Zone/Link inventory (or
`/usr/share/zoneinfo/tzdata.zi`), not arbitrary TZif files such as `posix/` or
administrator-local paths. Accepted aliases retain their exact spelling and win
regardless of the current offset. If the name or inventory is unavailable or
unsupported, capture tries the current device offset (Emacs seconds east of
UTC). Exact integer whole hours within ±12 inclusive use the supported fixed
`Etc/GMT` convention with reversed sign: UTC+1 becomes `Etc/GMT-1`, UTC-5
becomes `Etc/GMT+5`, and zero uses `Etc/GMT`. This requires local fixed-zone
conversion support and visibly warns that the offset is inferred, with unknown
regional timezone and DST history. Missing, fractional, out-of-range or
unavailable offsets explicitly use UTC with a distinct warning; no rounding or
old Post timezone reuse occurs. This is a local IANA inventory check, not a
cross-version equivalence guarantee with the server's bundled Jiff database;
server validation remains authoritative. Authored writes require the Service
Document's version-1 `timezone` feature.

`JAUNDER_DATE_TZ` is the latest saved editing zone, not an immutable creation
zone. DATE is its minute-resolution wall time; `JAUNDER_DATE_UTC` retains the
canonical publication instant, including nanoseconds. Newly written
`JAUNDER_DATE_UTC` and `JAUNDER_SYNCED_AT` use fixed-nine UTC `Z` text, for
example `2026-09-25T12:00:25.000000000Z`. Reconciliation also reads historical
whole-second `Z` and valid offset/fraction sync markers. Instants are validated
after UTC normalization, from `0001-01-01T00:00:00.000000000Z` through
`9999-12-30T22:00:00.999999999Z`, inclusive; pre-1970 remains supported. If
DATE's civil fields still match that instant in the recorded old zone,
publishing preserves the exact instant while moving the DATE/zone pair to the
editing device's zone. An edited DATE is interpreted in the latest zone: gaps
reject and folds choose the earlier occurrence. Legacy numeric old zones are
usable only for local baseline recovery, never as newly saved Post zones or raw
server DATE input.

Pull and server-ahead reconciliation adopt the server's saved zone and render
DATE there; reading never captures a new editing zone. Existing published or
scheduled Posts with a missing/invalid UTC marker or zone must be pulled or
reconciled before updating. New Posts and drafts need no publication baseline; a
targeted Member read can confirm first publication of an existing draft.

Preparation does not rewrite the local pair. Only a confirmed, validated write
receipt checkpoints it. Rejected, stale, or uncertain writes preserve local
metadata; local drift after a remote commit stops checkpointing and requires
reconciliation rather than an automatic retry. Durable create replay preserves
unsent authored DATE/zone edits while establishing the recovered server instant
as the comparison marker.

## Post audience metadata

An Org Post may declare its explicit audience with repeated file properties:

```org
#+PROPERTY: JAUNDER_AUDIENCE public
#+PROPERTY: JAUNDER_AUDIENCE subscribers
#+PROPERTY: JAUNDER_AUDIENCE named:42
```

Accepted values are `public`, `subscribers`, `private`, and `named:<id>`, where
`<id>` is a positive canonical decimal integer (no sign, zero, or leading
zeros). `public`, `subscribers`, and any number of distinct Named audiences
compose as a union. `private` is the empty target set and must appear alone.
Jaunder writes server-confirmed properties after a successful create, draft
save, conditional update, or pull, in canonical order: Public, Subscribers, then
Named IDs ascending. This includes a server-selected non-Public Default Audience
when the local create omitted `JAUNDER_AUDIENCE`.

Omitting every `JAUNDER_AUDIENCE` property is intentional compatibility
behavior, not Private: create uses the server's Default Audience and update
preserves the Post's current audience. Use an explicit `private` property when
that is the intended target set. Named audiences currently require their raw
numeric IDs; the Emacs client has no discovery or friendly-name picker.

Every publish or pull requires a valid Service Document for that operation.
Explicit audience properties require the `audience` feature on the exact Jaunder
extension namespace at version `1`. Missing or malformed service evidence stops
synchronization before Post mutation or local pull replacement. An advertising
server must return the complete audience in its Member Entry; a missing value is
an error, not an invitation to guess. A valid legacy server without audience
support may omit that value; in that case existing local audience headers remain
untouched (including on a selected server-ahead refresh). On server-only pull,
there are no local headers to retain.

An uncertain create retains its durable request intent. If an edit changed the
request before a recovered create response arrives, the client checkpoints the
server's identity and ETag but preserves the unsent local audience edit—even
when the author omitted an audience while changing only the body. It remains
local-ahead until an explicit conditional update succeeds; failures and ETag
conflicts never rewrite the local audience.

### One-time ETag rebaseline after upgrading

Audience now contributes to every strong AtomPub Member ETag. After upgrading a
server, previously synchronized Posts therefore show one expected ETag mismatch:

1. Run `M-x jaunder-reconcile`.
2. For an unchanged `server-ahead` Post, mark it and press `f` to fetch the
   remote representation. This installs explicit canonical audience properties
   and the new ETag.
3. For a true `conflict`, review both versions and explicitly choose `l` to keep
   the local authored Post, `r` to keep the remote Post, or `e` for a
   single-Post two-way Ediff merge. Consider a backup before discarding authored
   work. After any blocked or uncertain outcome, refresh and review again.

Do not resolve a conflict by deleting `JAUNDER_SYNCED`, guessing which side
wins, or blindly replacing the remote audience. Reconciliation requires an
explicit review when both local and remote state may have changed.

### AtomPub ETags behind an encoding proxy

The client asks for `Accept-Encoding: identity` on its AtomPub requests, and
Jaunder marks these responses `Cache-Control: no-transform`. A reverse proxy
must honor that directive or exclude `/atompub/*` from encoding. In particular,
Caddy's `encode zstd gzip` can append `-zstd` to a strong Post ETag; that coded
validator is not a valid `If-Match` for Jaunder's canonical Post. The client
does not remove suffixes from ETags or silently repair older `JAUNDER_SYNCED`
markers: a failed conditional write still requires explicit reconciliation
rather than guessing which side changed. See the
[operator encoding guidance](../docs/DESIGN.md#atompub-encoding-and-conditional-writes).

### Live integration tests

The `*-integration.el` runner boots one real `jaunder` server for the full
suite. Individual tests use a per-test server only when run independently from
an interactive ERT session. The suite needs a built binary, located via
`JAUNDER_TEST_BINARY` (falling back to `PATH`):

```sh
cargo build -p jaunder
JAUNDER_TEST_BINARY=target/debug/jaunder \
  emacs --batch -Q -l elisp/scripts/run-integration-tests.el
```

The authoritative gate is `dev validate-no-e2e`. It builds one hermetic
`elisp-coverage-producer` VM that runs the pure and live ERT populations once,
then realizes `$out/elisp-coverage/{lcov.info,summary.txt,status.json}`. The
host consumer reconciles its pre-test production module/form census against
LCOV: every ordinary point has exactly one LCOV record. It automatically counts
as ignored/exempt without a marker only a zero-stop form whose census contains
exactly its single synthetic opening-line point and which is `require`,
`provide`, `declare-function`, `defgroup`, or `cl-defstruct`; or `defvar`,
`defconst`, or `defcustom` with an absent, `nil`/`t`, number, string, character,
keyword, quote/function-quote, or literal vector initializer. Computed calls,
variable references, backquote/unquote, and all other evaluated or unknown
initializers remain measurable or need a trailing same-line
`;; cov:ignore: <reason>` marker with a non-empty trimmed reason. An ordinary
point or LCOV observation on a structural candidate is a guard violation.
Controlled ERT, instrumentation, or invalid-report statuses and coverage
findings fail the consumer; uncontrolled Nix or VM failures remain build
failures. Full `dev validate` inherits this verdict and does not rerun live ERT.

## Pulled media

When a Post is explicitly pulled, eligible same-instance Media links—including
canonical root-relative URLs copied from the web composer—are rewritten to
relative files under `local-media/<sha256>/` and their verified bytes are
retained there. Root-relative URLs resolve only against the configured Jaunder
origin; reconciliation and report refresh do not download Media. These **Local
Media Copies** are durable managed content, not a cache: include `local-media/`
in backups and do not expect automatic eviction or repair. The configured root
is trusted, author-owned local state; the client rejects symlinks during
creation and immediately before mutation, but cannot defend a malicious
replacement after its final check without dirfd APIs.

Markdown pull localization uses the pinned upstream `cmark-el` CommonMark
parser. It rewrites only AST-recognized link, image, and autolink destinations;
code, raw blocks, malformed link text, and other source remain unchanged. The
client maps parser block source positions back to exact source spans, so bytes
outside localized destinations are preserved. The dependency is fetched with its
upstream license notices because it is not packaged by Nixpkgs or MELPA.

The Post file is installed only after its media verifies. For a matched Org
Post, a uniquely proven existing relative Media destination with the verified
remote bytes is retained exactly as authored (including its file spelling);
remote labels and fragments still come from the server. The client checks that
original again immediately before server-ahead or keep-remote installation. A
changed, missing, unsafe, or ambiguous original falls back to a verified Local
Media Copy without modifying the original. Merge uses that policy only while
staging its remote snapshot; its editable result remains ordinary authored
content. If a pull fails, its Post remains server-only while already verified
Local Media Copies remain safe; rerun `jaunder-reconcile` to retry and reuse
those copies.

## Keyword normalization and missing-tag repair

### Normalization contract

Leading Org `CATEGORY`, `TAGS`, and `KEYWORDS` values are collected with Org's
actual parser. Repeated lines compose in source order; commas separate terms,
not spaces, and empty comma terms are dropped. The metadata/body boundary stays
unchanged; examples in the body are not metadata. Raw server Org `KEYWORDS` and
AtomPub categories share the normalization contract; local source retains its
original terms. Structured web tag validation remains strict.

An already-valid ASCII label after boundary trimming keeps spelling, casing and
hyphen sequences. Otherwise the original term must be ASCII: trim whitespace,
lowercase ASCII letters, replace punctuation/whitespace runs with one hyphen,
and remove edge hyphens. For example, `100 bullets` becomes `100-bullets`,
`James S. A. Corey` becomes `james-s-a-corey`, and `old man's war` becomes
`old-man-s-war`. Non-ASCII letters (including Kelvin sign), or terms without a
usable ASCII letter/digit, reject the complete write. Unicode whitespace around
an already-valid label may trim; around an invalid spaced term it rejects. There
is no Unicode expansion, transliteration, truncation or fallback label.
Canonical identity deduplication keeps the first label in input order, including
normalization collisions; no suffix is invented. The current cap is 256 distinct
tags. Invalid AtomPub categories return HTTP 400 and save no Post changes.

### Prepare and preview (read-only)

1. Back up the server with the supported
   [backup and restore procedure](../docs/application-assets.md#backup-and-restore).
   Separately back up the **complete configured local corpus**, including all
   Org files, metadata and durable `local-media/` content (see
   [Pulled media](#pulled-media)). A server backup is not a local corpus backup.
   Keep backups private and verify that they can be recovered.
2. Deploy the server ingress normalization fix and matching Emacs package before
   any production apply. Stop competing publishers and local edits while
   reviewing and executing. Use the intended configured root and current
   Protocol Client credentials; do not use direct database access.
3. In Emacs `*scratch*`, evaluate the following forms with `C-x C-e` (or
   evaluate each form with `M-:`). Replace the example path with your configured
   root. Preview performs GETs only, scans only direct-root Org files (not
   recursive subdirectories), and writes no files, buffers, Media or sync
   markers.

```elisp
(require 'jaunder)
(setq repair-report
      (jaunder-keyword-repair-preview "/path/to/configured/root/"))
;; Display only reduced, indexed review data; retain the opaque report above.
(setq repair-review
      (cl-loop for row in (plist-get
                          (jaunder-keyword-repair-report-data repair-report)
                          :rows)
               for index from 0
               collect (list :index index :id (plist-get row :id)
                             :status (plist-get row :status)
                             :reason (plist-get row :reason)
                             :existing-labels (plist-get row :existing-labels)
                             :additions (plist-get row :additions))))
(pp repair-review)
```

`jaunder-keyword-repair-preview` returns an **opaque report**, not a row list or
visual report UI. `jaunder-keyword-repair-report-data` returns detached
inspection data, including raw remote XML, paths and digests; do not casually
print or share that full data. Conditions' retained source data can contain
content or credentials: inspect deliberately and privately, never automatically
format it into logs. File, transport or XML-decoding errors abort preview with
contextual causes; no failed preview authorizes a write. A well-formed but
invalid Member instead produces a blocked row.

Review each proposed addition and its canonical collisions against the actual
remote Post. `eligible` means missing identities were found, **not approval**.
`unchanged` means none are missing. Blockers include invalid local terms,
modified visiting buffers, missing/ambiguous/duplicate local IDs, missing or
Deleted remote targets, duplicate remote IDs/slugs, foreign Members, invalid
strong ETags, unpreservable Member fields, drafts, and over-cap complete unions.
Repair requires unique local/remote identity, configured root/origin/User
binding, reviewed literal local byte digest, clean visiting buffers, and a
current strong reviewed ETag. It validates the entire canonical union, not just
new terms. Resolve blockers deliberately, then take and review a fresh preview.

### Separately approved canary and bounded batches

**Production mutation requires separate human approval. Spec or implementation
approval is not production approval.** Obtain approval for one explicitly
reviewed Post first. The apply function is not interactive: use Emacs Lisp, not
`M-x jaunder-keyword-repair-apply`. Replace the illustrative index below with
the one actually reviewed and approved; indices are zero-based in this exact
report.

```elisp
;; Only after separate approval of this specific canary row:
(setq repair-canary (jaunder-keyword-repair-apply repair-report '(0)))
;; Reduced result display; do not print retained source conditions.
(pp (list :cancelled (plist-get repair-canary :cancelled)
          :results (cl-loop for result in (plist-get repair-canary :results)
                            collect (list :id (plist-get result :id)
                                          :status (plist-get result :status)
                                          :reason (plist-get result :reason)
                                          :http-status
                                          (plist-get result :http-status)))))
```

Native `yes-or-no-p` confirmation remains mandatory. Do not suppress it or pass
edited inspection plists instead of the opaque report. Apply accepts an explicit
nonempty ordered list of distinct indices; it never automatically selects all
eligible rows. It rechecks configuration, local bytes/identity/buffers, current
unique remote identity, intended union and reviewed ETag before each conditional
`If-Match` PUT. Any changed proof blocks rather than adopting new intent.

The payload replaces only categories in the **current remote Member**,
preserving its title, body, format, summary, audience, publication time/state
and identity. Currently published and scheduled Posts retain the stored
slug/permalink, including collision suffixes; drafts are blocked because their
slug is mutable. Existing server labels are authoritative: repair adds missing
identities without deleting or relabelling them. Ordinary mutation
timestamps/versions, Post Revisions, and derived rendering/search state may
change.

After the canary, independently inspect fresh remote native fields, permalink,
existing labels and added identities. Compare local literal bytes and
synchronization markers with the backup: both must be untouched. Verify that a
fresh preview has no remaining additions for the canary. Stop on unexpected
results. Only then obtain approval for a bounded batch and review a **fresh**
report using the preview/reduced-display forms above. For example, after
reviewing and approving precisely rows 2 and 5 in that new report:

```elisp
(setq repair-batch (jaunder-keyword-repair-apply repair-report '(2 5)))
```

Never generate the selection by filtering `eligible` status: every selected row
needs explicit review and approval. Verify each bounded batch before expanding.

### Outcomes, interruption and reconciliation

Apply returns `(:results ORDERED-RESULTS :cancelled BOOLEAN)` and checkpoints
`jaunder-keyword-repair-last-application` after each terminal Post. Outcomes
are:

- `unchanged`: no missing identities; no PUT.
- `blocked`: eligibility/preflight/revalidation refused, or HTTP 412 rejected
  the conditional write.
- `repaired`: a trustworthy HTTP 2xx confirms mutation.
- `failed`: a definite other non-success HTTP response or a known pre-dispatch
  construction failure. Read/preflight failures are blocked.
- `unknown-remote-outcome`: no trustworthy response after possible PUT dispatch;
  the server **may have committed**. This is not failure or unchanged.

Declining confirmation returns `:cancelled t` with no results. Cancellation
stops before the next Post, preserving earlier outcomes; an interrupted possible
PUT is recorded as unknown. A later failure does not roll back earlier repairs.
There is no batch transaction or rollback. The last-application variable is
in-memory, not a persistent execution log or rollback record; a new apply resets
it. Before another apply or Emacs exit, privately retain operator-reviewed,
redacted transient results (including ordered Post identities, statuses, HTTP
statuses and cancellation), never raw XML or credential-bearing conditions.

**Never blindly retry a possible PUT.** After interruption or an unknown
outcome, use fresh GET-only previews and inspect actual remote state. Re-review
only remaining additions and obtain any needed approval; do not resend the stale
report. A committed uncertain write will already have the identities on the
server and require no further write.

Repair leaves files and synchronization markers untouched, so it does **not**
make ordinary reconciliation report `unchanged`. After a separate backup, use
[Reconciliation batches](#reconciliation-batches) to inspect both sides and make
an explicit reviewed choice/merge. Do not blindly fetch over original local
`KEYWORDS`, push an older local body over newer remote content, delete markers,
or reset timestamps to bypass reconciliation. A true conflict can use the
single-Post two-way Ediff workflow to retain original terms while reviewing the
newer remote authored content; exiting Ediff never publishes.

## Reconciliation batches

`M-x jaunder-reconcile` opens a persistent inventory report for the configured
root. Opening it or refreshing with `g` shows a fetching/classifying message
before synchronous work begins; it does not run in the background. A Jaunder
AtomPub Collection advertises each Post's strong Member ETag as a read-only
`j:etag` Entry element (`https://jaunder.org/ns/atompub`), with the
`member-etag` Service Document feature. The Emacs Protocol Client uses a valid
element to classify matched Posts without fetching each Member; older servers
and unusable metadata fall back to Member reads. A report is only a preview:
operations still perform their own remote and local safety checks. It never
chooses a direction or mutates either side on its own. Press `m` on a row to
toggle its mark. Alternatively, make an active contiguous region over report
rows; the region takes precedence over marks for bulk actions. Merge instead
uses the row at point, ignoring both marks and regions. The report keeps display
order, so every selected batch has a predictable order.

Use `g` to refresh the report from current local and remote state, `p` to push
selected local drafts or safely local-ahead Posts, `f` to fetch selected
server-only or safely server-ahead Posts, `l` to keep the local authored version
of a true conflict, `r` to keep its remote version, `e` to merge the conflict at
point through two-way Ediff, and `D` to delete selected remote Posts. Refresh
keeps marks for rows that remain, removes marks for rows that do not, restores
point when its row remains, and retains the ordered **Last batch** summary. Each
transfer command shows its selected count and asks once before its first
mutation. Delete has a distinct `SOFT-DELETE` confirmation that shows fresh
reviewed ETags. It creates Jaunder's retained deletion tombstone rather than
physically erasing the remote Post; a matched local file is removed only after
the server confirms deletion, while deleting a server-only Post has no
local-file effect.

Fetching selected Posts remains a foreground command. It shows the current Post
ID and batch position, Member and Local Media Copy staging, each completed page
of fresh Collection verification, final Member revalidation, local installation,
and final report refresh. Each Post reports success, blocked, or failed before
moving on. Connections have a 15-second limit; a read with fewer than one byte
per second for 60 seconds fails rather than waiting forever. An actively
transferring large Media file has no whole-request deadline. The report's **Last
batch** section retains per-Post failure details and the stage that failed. The
operator can cancel between Posts, refresh the inventory, and select only
unresolved rows to resume; never assume an interrupted Post was installed. A
confirmed push, pull, keep-local, keep-remote or delete owns fresh evidence for
one configured root, active origin and User. One selected Post uses the same
flow as several. Discovery is lazy: at most one complete Collection traversal is
shared across row checks and Local Post Link processing. Link-free push, delete
and immediately ineligible rows skip unused discovery. The opening preview and
final authoritative refresh are separate traversals; a create or delete can
change the final page count. With 100 Members on four pages, matched pull,
keep-remote, keep-local and link-bearing push use at most four operation page
GETs plus the final refresh, independently of selection length. Selected Member
checks and literal reviewed conditional validators remain unchanged. Request
counts do not predict production latency; network and Media work still matter.

Only remote discovery is shared. Local identity and uniqueness are read afresh,
including after Media finalization before matched replacement. Ordinary push
uses current authored source; conflict resolution retains reviewed source.
Writes invalidate or replace affected remote/link proof at the actual send and
response boundary, before fallible local completion. Later dependent rows use
valid returned evidence or targeted Member reads, never another full traversal
or a guessed ID/permalink. Failed or partial discovery is not valid empty proof
and is not retried per row. Nested commands own independent discovery;
same-origin/User writes invalidate affected ancestor proof even across roots.

Pagination is not an atomic snapshot, discovery is not mutation permission, and
a batch is not an HTTP/filesystem transaction. Sharing discovery accepts less
repeated detection of newly faulty global duplicate Collection Entries;
selected-Member validators and fresh local checks still guard mutations. Scope
ends before the independent final refresh. See
[operation-owned Collection evidence](../docs/adr/0218-emacs-operation-scoped-collection-evidence.md).

A selection does not bypass safety checks. Unchanged Posts are no-ops; a true
`conflict` is a uniquely matched Post whose local source and remote Member both
changed since synchronization. Ordinary `p` and `f` do not resolve it. `l` and
`r` run selected conflict rows in display order after one direction-specific
confirmation. For each row they recheck the reviewed local path, bytes, ID and
clean visiting buffer, plus the fresh remote Member identity and strong ETag.
`l` conditionally publishes with that reviewed `If-Match` without writing local
Post metadata before the PUT. `r` stages Member and Local Media Copies before
its final checks and atomic replacement. Other states, duplicate identities,
stale ETags, occupied paths, and changed local files are blocked rather than
being adopted as a new baseline. A failure in one row does not undo earlier
successes or stop later eligible Posts; cancellation takes effect only between
Posts.

For `e`, move point onto the conflict row; no selection is required. Marks and
an active region never redirect merge to another Post. Point outside a row
produces a user error, and an ineligible current row is blocked. Two-way Ediff
compares read-only snapshots of the actual local and staged remote Post;
**Ediff's merge output** is the independent editable Org scratch. Copy either
side's hunks through Ediff or edit its authored fields (title, body, summary,
tags, audiences, date and publication state) directly. There is no saved common
content ancestor. Identity, slug and sync markers in scratch are ignored and
restored from the reviewed local Post. Exiting Ediff **never** publishes. In the
scratch, `C-c C-c` explicitly confirms completion after fresh local and remote
checks; `C-c C-k` cancels but retains the scratch; `C-c C-d` discards it only
after confirmation. Killing the scratch buffer also asks before discarding it.
An initial staging or Ediff setup failure opens no finishable scratch. If Ediff
fails after creating its C result, that result remains available for inspection
or explicit discard but cannot be published; reopen a fresh reconciliation
report and merge session after fixing Ediff. Once a two-way result is open,
edits survive cancellation, blocked completion, an unknown remote outcome, or a
partial commit so they can be inspected later. Preparation and every explicit
finish acquire separate short-lived scopes; no evidence spans human editing or
is stored in the merge session. Each finish has a fresh write receipt and an
independent final refresh. A retry cannot silently adopt a newer remote ETag.
Preparation does not add a report refresh when no Post changed.

A rejected conditional PUT changes neither Post. Uploaded Media or verified
Local Media Copies may persist even if a later Post action blocks. If a PUT
response is lost, **remote outcome unknown** means the remote Post may have
committed; the local Post is not checkpointed and the request is not retried
automatically. Refresh and inspect both sides before another choice. A confirmed
remote commit followed by failed local installation, write-back or rename is
**partial success**: inspect the local path and remote Member, then reconcile;
do not assume either side rolled back. For `r`, an atomic replacement followed
by a failed rename leaves the ID-bearing updated Post at its old path.

A successful pull checkpoints the installed local representation, after Member,
Media and Collection verification. Its saved synchronization time and file
modification time share that checkpoint, so slow staging or disk writes do not
make the fetched Post appear `local-ahead`. The accepted Member ETag is
preserved; subsequent authored edits and remote changes still use the existing
reconciliation rules. This applies to server-only pull, server-ahead replacement
and keep-remote, including canonical-slug rename.

After an operation the report rebuilds its inventory and classification while
retaining an ordered **Last batch** summary. If that refresh fails, the old
report and terminal results remain visible; use `g` to refresh before deciding
anything else. Use the refreshed report to review local and remote effects and
retry only rows whose actionable failure has been resolved. Retried creates
reuse their recorded create intent until their server-confirmed Post ID is
written locally, so an interrupted create does not create a duplicate.
