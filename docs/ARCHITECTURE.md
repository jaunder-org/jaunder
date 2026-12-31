# Architecture

This document is the **materialized view** of the repository's architectural
decision log: the single authoritative statement of the architecture as it is
_now_, folded from the ADRs in [docs/adr/](adr/) (see
[the materialized-view ADR](adr/0127-architecture-view-materialized-from-adrs.md)).
The ADRs are the immutable events — each records why a decision was made, pinned
to its moment; this view records what is currently true, and every claim cites
the decision(s) that established it. Read this to learn the system; open a cited
ADR only when you need the _why_.

Two conventions keep it honest:

- **Citations.** A claim with no ADR citation is un-ADR'd reality — accurate,
  but awaiting a recorded decision or a correction.
- **Current vs. committed.** Sections describe built reality; decisions that are
  made but not yet realized appear under **Committed direction** subheadings,
  never mixed into the present tense.

This file is updated in the feature change that commits a new ADR draft; the
post-merge promoter later rewrites its draft citation to the accepted numbered
path. It is also periodically re-derived from the full log to catch drift.
Process — how to build, verify, and land work — lives in
[CONTRIBUTING.md](../CONTRIBUTING.md); the domain glossary lives in
[CONTEXT.md](../CONTEXT.md).

## Workspace

Jaunder is a full-stack Rust application: an [Axum] server with a
client-side-rendered [Leptos] frontend
([ADR-0002](adr/0002-frontend-framework.md),
[ADR-0040](adr/0040-web-rendering-leptos-csr.md)), deployed as a single binary
([ADR-0008](adr/0008-deployment-model.md)) over a pluggable SQLite/PostgreSQL
storage layer ([ADR-0001](adr/0001-storage-backends.md)), with an Emacs blogging
client and an AtomPub API as first-class publishing surfaces.

Shared code is split by compile target and target reachability, not convenience:
`common` is the dual-target domain crate, `host` is its strictly host-focused
sibling, and `client` is the browser-infrastructure peer. `host` never compiles
to wasm, so it uses host facilities without the `#[cfg]` gating `common` would
demand ([ADR-0058](adr/0058-host-crate-layering.md),
[common/host target-reachability closure](adr/0159-common-host-target-closure.md)).
`client` holds raw browser glue (`web_sys`/`js_sys`/`wasm_bindgen` and wasm-side
Leptos plumbing), plus two host-testable browser contracts; it contains no
application domain types. `web` and `csr` depend on `client`, never the reverse
([ADR-0069](adr/0069-client-crate-wasm-only-home.md)). Proc-macros live apart
from all three, in `macros`
([ADR-0062](adr/0062-macros-crate-proc-macro-home.md)).

There is no `application` crate. The host-only decision crate of
[ADR-0284](adr/0284-application-core-crate.md) was withdrawn when its only
module, `feed_publication`, was removed and left it empty
([empty application crate withdrawal](adr/0287-withdraw-the-empty-application-crate.md)).
There is no separate decision crate either; one would need its own ADR, made on
evidence across workflows
([server application shape](adr/0292-server-application-shape.md);
[Background jobs](#background-jobs)).

| Crate          | Target      | Responsibility                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| -------------- | ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `common`       | host + wasm | Dual-target domain types and operations reached by CSR or another dual-target consumer: validated newtypes including `UtcInstant` (Jiff's canonical seconds/nanoseconds pair), `ProfferedPassword`, `RenderedHtml`, `PostFormat`, ETag, Org normalization, croner, `BackupSchedule`, and the Syndication Feed grammar (`FeedFormat`, `FeedSurface`, `canonicalize`); its optional host-only `sanitize` capability establishes the `RenderedHtml` invariant without entering the CSR closure. |
| `storage`      | host        | Storage traits, record types, SQL migrations, and the SQLite/PostgreSQL backends ([ADR-0019](adr/0019-generic-storage-backend-via-dialect.md)).                                                                                                                                                                                                                                                                                                                                              |
| `server`       | host        | The `jaunder` binary: Axum router, CLI, background workers, integration tests.                                                                                                                                                                                                                                                                                                                                                                                                               |
| `web`          | host + wasm | Leptos components and `#[server]` functions — the UI and its server halves, split host/wasm at the file level ([ADR-0070](adr/0070-web-vertical-wasm-only-component-files.md)).                                                                                                                                                                                                                                                                                                              |
| `csr`          | wasm        | The client-side-rendering entry point: mounts `web` in the browser ([ADR-0041](adr/0041-public-projector-and-csr-client.md)).                                                                                                                                                                                                                                                                                                                                                                |
| `host`         | host        | Strictly-host-focused shared code: error carrier, capture dir, auth/token parsing, `Password`/`StoredPasswordHash` and hash operations, rendering/`RenderOutput`/media extraction/ETag construction, AtomPub wholesale, host-only Syndication Feed machinery, `SiteConfigKey`/`UserConfigKey`, invites, process telemetry, metrics, and SMTP relay configuration.                                                                                                                            |
| `image-strip`  | host        | Upload metadata removal: I/O-free per-format container walkers behind `strip` and its covered `Claim`, run by `host`'s preparation worker ([private preparation decision](adr/0223-native-image-upload-preparation.md)).                                                                                                                                                                                                                                                                     |
| `client`       | host + wasm | Browser infrastructure: `localStorage`, dialogs, DOM/file-upload glue, reactive revalidation, CSR performance marks, and bounded client telemetry ([ADR-0069](adr/0069-client-crate-wasm-only-home.md)).                                                                                                                                                                                                                                                                                     |
| `macros`       | build-time  | The workspace's proc-macro home: newtype, `text_enum`, sqlx-bridge and server-fn derives ([ADR-0062](adr/0062-macros-crate-proc-macro-home.md)).                                                                                                                                                                                                                                                                                                                                             |
| `test-support` | host        | A seed binary linking `storage` for out-of-process e2e seeding ([ADR-0046](adr/0046-test-support-seed-binary.md)).                                                                                                                                                                                                                                                                                                                                                                           |
| `ux-sandbox`   | host        | The foreground owner of disposable and named UX sandboxes ([ADR-0244](adr/0244-standalone-ux-sandbox-lifecycle.md)).                                                                                                                                                                                                                                                                                                                                                                         |

Every `client` module that touches the browser carries
`#[cfg(target_arch = "wasm32")]`, so a host build of the crate is an
all-but-empty rlib with no coverage-measured browser glue. Two
transport-independent contracts compile and are tested on the host:
`client::perf` owns its mark-name table, while `client::telemetry` owns the
one-flight reporter over injected console and transport seams. The reporter may
consume only the closed, data-free `common::client_telemetry` wire types; the
crate remains free of application-domain DTOs, newtypes, and enums. Irreducible
browser primitives run separately in headless Chromium through the Linux-only
`wasm-tests` Nix check, while user-flow coverage remains in Playwright e2e.
`wasm-tests` is behavioral pass/fail execution and does not add wasm lines to
the host coverage denominator
([ADR-0069](adr/0069-client-crate-wasm-only-home.md)).

One sibling tree is outside the root workspace as its own cargo workspace:
`tools/` (members `coverage`, `diagnostic-coverage-runtime`, `doctests`,
`host-tool`, `perf-producer`, `performance`, `repository-policy`,
`system-artifacts`, and `traced-run`). The host-side dev/CI commands live in its
concern packages rather than a separate driver workspace, and each executable
that runs inside a Nix derivation lives in the crate that owns its logic
([Python `dev` runner](adr/0251-dev-runner-replaces-just.md)). `performance` is
the pure versioned dataset-plan, manifest, fragment, statistics and
fragment-validation library that the sandbox producers write with; the Nix
performance producers run the separate `perf-producer` crate, which links the
library with typed product storage. The host side of the workflow is Python in
`dev`, which reads the producers' already-validated output
([performance host reads validated data](adr/0270-perf-data-python-reads-validated-data.md)).
The diagnostic coverage runtime is a target-only auxiliary member that is also
copied into the diagnostic Nix source closure; its manifest therefore keeps
direct package metadata so that the copied crate remains independently
parseable. Those boundaries are execution/ownership boundaries, not a claim that
every `tools/` crate is absent from every Nix derivation
([Cargo workspace execution boundaries](adr/0141-cargo-workspace-execution-boundaries.md)).
`elisp/` (the Emacs client,
[ADR-0031](adr/0031-elisp-separately-tested-subproject.md)) and `end2end/`
(Playwright) are covered in their sections.

**Coverage and doctests.** `dev coverage` and `dev doctests` require a clean
checkout and directly run their Nix producer followed by its hard status gate.
Coverage then calls the host-only `coverage-check policy --out <output>` leaf:
pinned LLVM line-table attribution, real-comment `cov:ignore` rules, fail-closed
`unreachable!("msg")` AST spans with the A1 guard, and source-span `crap:allow`
at the exclusive threshold 30. Output links stay under
`.xtask/gcroots/{coverage,doctests}` without host copies. Nix never invokes the
host tools; doctest fence reconciliation remains bidirectional and separate from
instrumented root-workspace SQLite/PostgreSQL coverage. `dev` owns validation
and CI composition through the clean-gated public workflows; the Rust gate
callers and CI catalog are retired. Fix-mode `dev check` and `dev prepush` use
the internal doctests workflow, the same producer and hard-gate population
without the public clean-tree admission (`prepush` has already refused a dirty
tree). Independent CI job results remain authoritative.

**Performance evidence.**
`dev perf [profile] [backends] [browsers] [workload] [posts] [authors] [revisions]`
is the native workflow in this source tree, with `medium`, `sqlite,postgres`,
omitted browsers, `all`, and unset counts as defaults. Nix selects pinned
producers from these parameters and one fresh nonce in every producer derivation
identity. `dev` alone builds them serially and retains each complete
`performance/` tree under `.xtask/performance/<nonce>/producers/<name>/`, then
checks that producer before the next one starts. A later build or status failure
leaves earlier evidence intact. Each VM has already validated its manifest (the
seeder) and fragment (`perf-producer`) in Rust, so `dev` does not validate them
again. It checks only what no single producer can: the producer's status, that
its fragment fills the backend/browser slot Nix selected, and that every
fragment describes the same dataset. It then atomically publishes each nonce
result and the stable upload copy
([performance host reads validated data](adr/0270-perf-data-python-reads-validated-data.md)).
Positive optional `u64` exploration counts use native `dev` parameters. The Nix
selector rejects a plan that does not have posts divisible by authors, revisions
at least posts, and (with any override) more than 50 owner-history rows per
author, so an invalid plan fails before any VM is built; accepted plans
distribute revisions deterministically. Any override makes a result
noncanonical, including a value equal to its profile default, and baseline
import rejects it. Canonicality follows normalized selectors; explicit
default-equivalent selections remain canonical. The default matrix is storage
plus Chromium browser work over SQLite and PostgreSQL; `medium` is the
release-mode canonical comparison profile, while `small` is smoke-only and
`large` is intentional stress. Raw samples, statistics, compatibility
identities, and CI provenance remain machine-readable. The `Performance`
workflow is manual, weekly, and performance-labeled-PR only; it runs one
canonical benchmark job at a time, uploads the complete evidence tree, and never
caches measurement output or changes the baseline. Comparison runs only after
successful production when a committed baseline exists; `if: always()` uploads
the entire invocation evidence tree even on failure.
`dev perf-compare <result-path>` prints absolute median/p95/spread and advisory
20-percent timing warnings; an unsupported schema, or a dataset plan or
compatibility-key set that differs from the baseline, is a refusal, not
advisory. `dev perf-import-baseline <positive-run-id>` is the only baseline
mutation and admits only a verified successful `main` schedule/manual artifact
with the exact repository/workflow/job/run-attempt, head, artifact and
provenance identities, canonical medium evidence, and compatibility with an
existing baseline; it relies on the assembling run for completeness rather than
rechecking it. PR/local/noncanonical evidence cannot seed it. Atomic publication
is per file; stable-copy failure leaves the complete nonce result and reports
failure.

**Performance workflow decision (issue #1894).** The
[performance workflow ownership decision](adr/0241-performance-workflow-ownership.md)
is accepted, as a narrow performance-specific clarification of ADR-0028;
ADR-0141 workspace ownership and auxiliary host tests remain unchanged. Its
`just perf*` front doors are now the `dev perf*` subcommands above
([Python `dev` runner](adr/0251-dev-runner-replaces-just.md)); the serial
producer sequence is unchanged. The host Rust performance command is retired:
`dev` owns host assembly, comparison and import in Python
([performance host reads validated data](adr/0270-perf-data-python-reads-validated-data.md)).

**Package-metadata ownership is deliberately partial.** The root
`[workspace.package]` owns the version, edition, and license inherited by its
eleven members (`client`, `common`, `csr`, `host`, `image-strip`, `macros`,
`server`, `storage`, `test-support`, `ux-sandbox`, and `web`). The product
workspace's Nix packages read that version from the root `Cargo.toml`, and the
Nix Emacs package reads its version from `elisp/jaunder.el`'s `Version:` header
([Emacs package output](adr/0191-emacs-protocol-client-flake-package-output.md)),
so none repeats a literal. `tools/performance` is also an implicit root member,
because `test-support` depends on it by path: it takes the root version in the
root lockfile and the tools version in the tools lockfile. The independent
`tools/` workspace owns the version, edition, and non-publish setting of its
members; `diagnostic-coverage-runtime` repeats those values directly for the
copied-crate constraint above. The tools workspace also owns the license its
members inherit; `diagnostic-coverage-runtime` and `performance` declare it
directly. Likewise, `test-support` keeps its release exception — direct
`publish = false` — rather than inheriting the root's publish policy. These
ownership points follow the two workspace roots; they are not one
repository-wide metadata workspace.

Jaunder-owned code is GNU GPL version 3 or (at the recipient's option) any later
version (`GPL-3.0-or-later`). The root README grants these terms; Cargo and
Jaunder's Nix package metadata agree. The GNU license text and third-party or
separately licensed data notices remain unchanged. Dependency policy retains
`GPL-3.0-only` and additionally allows `GPL-3.0-or-later`; it does not waive
source or advisory checks
([project licensing decision](adr/0230-project-license-or-later.md)). This
software license is unrelated to a User's publication Content License.

Across every one of those trees, a `mod.rs` states its module's surface and
holds nothing else: `mod`/`pub mod` declarations, `use`/`pub use` re-exports,
`//!` documentation, and attributes — never a `fn`, type, `impl`, `const`,
`macro_rules!`, or an inline test module
([mod.rs assembles the module surface](adr/0128-mod-rs-assembles-module-surface.md)).
Code lives in a sibling file the `mod.rs` declares and re-exports, by an
explicit list rather than a glob, so the file a reader opens first is a map
rather than a haystack. The rule is workspace-wide and deliberately **not**
machine-enforced: whether an item earns its own file is a cohesion judgement a
syntactic check would get wrong in both directions, so it is carried by review.
It generalises the per-vertical rule
[ADR-0070](adr/0070-web-vertical-wasm-only-component-files.md) established for
`web/`, which is unchanged.

[Axum]: https://github.com/tokio-rs/axum
[Leptos]: https://leptos.dev/

## Storage

Jaunder supports two pluggable database backends — SQLite (the zero-config
default) and PostgreSQL (for heavier deployments) — behind object-safe storage
traits; application code sees only the traits, never a concrete backend
([ADR-0001](adr/0001-storage-backends.md)). The backend is selected at runtime
by URL scheme: `DbConnectOptions` (`storage/src/db.rs`) parses `sqlite:` vs
`postgres://` and `open_database`/`open_existing_database` dispatch accordingly.
Each backend has its own migration tree under
`storage/migrations/{sqlite,postgres}`; the two trees carry identical numbered
filenames (currently `0001`–`0056`), and maintaining that parity — same
migrations, same behavior — is the accepted cost of the pluggable strategy
([ADR-0001](adr/0001-storage-backends.md)). Migration `0053` adds the required
Post and immutable-revision `timezone` snapshots on both backends, backfilling
existing rows to `UTC`; accepted zone spelling is retained. A zone-only Post
update is a revision-producing change whose revision contains the old zone.
Current-schema backups carry both fields; restore retains ADR-0174's
exact-schema compatibility and performs no implicit cross-version conversion.
The storage and backup contract is exercised for both backends
([publication timezone decision](adr/0243-post-publication-timezone.md)).

SQLx migrations can also enqueue offline Rust operations in
`pending_code_migrations`. On open, `storage/src/code_migrations/` drains these
rows in queue-ID order, one transaction per row containing both the operation
and its deletion; a failed or unknown operation prevents startup and leaves the
row for retry. The Media-reference repair now runs only when enqueued; the
subsequent `rebuild_rendered_posts` operation recomputes only changed current
Post HTML and Rendered Titles (including retained Deleted Posts), reconciles
changed current-Post Media references, and invalidates/enqueues affected public
Syndication Feeds without changing authored content, edit times, or historical
Post Revisions. A later migration may reuse an operation name. The
storage-directory `database.lock` spans SQLx plus the queue drain on command
paths for both backends; a CLI with pending work additionally refuses a live
same-directory server's `runtime.lock`, while an ordinary CLI open without
pending work remains allowed. Offline queue transactions alone may perform
unbounded rendering inside SQLite's write lock; request-time work still follows
ADR-0092's bounded occupancy rule
([Offline code migrations](adr/0226-offline-code-migration-queue.md)). The
implemented #1940 transition extends this exception to explicit
comparable-instant normalization and handler-owned enforcement DDL. Its SQL
migrations only enqueue work; existing ascending queue order lets earlier
rendering/outbox work complete before enforcement. One queue transaction reads
identities/raw cells, normalizes the entire selected population, verifies,
creates SQLite rejection triggers (PG finite-bound constraints), deletes the row
and commits. Failures block open; earlier SQL/queue commits remain. Rejected
COMMIT discards a still-transactional connection rather than returning it to the
pool; uncertain acknowledgment is reconciled from durable
cells/queue/enforcement. Pending work permits absent or identical complete
enforcement; partial/different sets fail. Completed work requires the exact full
set, including on restore
([Canonical comparable instants](adr/0245-canonical-comparable-instants.md)).
The `0047` enqueues `rebuild_rendered_posts` again for the new syntax rules;
`0048` re-enqueues it for Org footnotes, including databases that already
drained `0047`; `0049` only enqueues it again for catalog-wide token quality
even after both earlier requests completed, without resetting the separate
bounded refresh checkpoint
([catalog-wide code token quality and repeatable projection refresh](adr/0216-catalog-code-token-quality-and-refresh.md)).
`0050` re-enqueues the same operation for Org verse line boundaries and inline
formatting, including databases that completed all prior requests. On SQLite,
`0048` also initializes the short-write Post ID allocator shared by all Post
creations; PostgreSQL uses its existing Post sequence. Org creation reserves
identity in a separate short `WriteScope` before rendering, outside the
content-write transaction. Sandbox and performance seeding reserve up to 256 Org
IDs in one bounded short scope per batch, then render outside it; performance
revisions render with the existing Post ID. An unused reservation is allowed if
rendering or creation fails. On installations with unfinished version-1
progress, the offline rebuild drains first; the bounded startup pass then
checkpoints without duplicate events for already-updated HTML. A completed
version-1 checkpoint is not reopened by `0049`.

### Crate layout and the generic store pattern

The `storage` crate is organized by domain: trait-home modules (`users.rs`,
`sessions.rs`, `invites.rs`, `media.rs`, `subscriptions.rs`, `audiences.rs`,
`site_config.rs`, `user_config.rs`, `email.rs`, `password.rs`, `feed_cache.rs`)
hold one object-safe `XStorage` trait plus its record and input structs.
`posts/` is split by concern: its assembly-only `mod.rs` explicitly re-exports
the public post-storage surface, while `store.rs` owns `PostStorage`,
`PostStore`, and the generic implementation; focused leaves own the post
records, cursors, tags, media, visibility, lifecycle, errors, and syndication
reads. The crate also hosts orchestration that is persistence work rather than a
trait — `post_service.rs` (create, update, publish, unpublish, and soft-delete
operations shared by Web and AtomPub, including same-`WriteScope` public-feed
invalidation) and `media_manager.rs` (content-addressed upload, relocated from
`server` in #517). The trait bodies are implemented once by a generic
`XStore<DB>` bounded on public `Backend: sqlx::Database`
(`storage/src/backend.rs`, implemented for `Sqlite` and `Postgres`). `Backend`
carries the `db.system` span constant and adapts sealed `WriteTransaction`
capability to the concrete connection. Crate-private
`WriteScopeFactoryBackend: Backend`, implemented only for those two backends,
lets `StorageFactory` convert its pool into a backend-erased `WriteScope` on
request. Downstream code can run the factory-minted scope but cannot name that
trait or construct one from a pool, preserving ADR-0164's
downstream-construction invariant without changing ADR-0019's public marker
surface. Backend-specific SQL is isolated in per-trait `XDialect` impls under
`storage/src/{sqlite,postgres}/*.rs`. Traits with no divergence need no dialect
at all. Neither `Backend` nor `WriteScopeFactoryBackend` carries sqlx
bind/executor bounds — each store impl restates exactly the subset it uses
([ADR-0019](adr/0019-generic-storage-backend-via-dialect.md)). Span names are
backend-agnostic (`storage.posts.*`) with `db.system` distinguishing the
backend. Pure-SQL helpers shared by both dialects live in `storage/src/sql.rs`
and `storage/src/helpers.rs`. `job_queue/` holds the `JobQueue`, `RunnerQueue`
and `DeadLetterQueue` traits, their types and their SQL; `mail_jobs.rs` and
`feed_jobs.rs` hold the job types their producers enqueue.

Backup is the deliberate exception to the dedup: `storage/src/sqlite/backup.rs`
and `storage/src/postgres/backup.rs` are kept as separate implementations
because dump/restore is fundamentally backend-specific and a shared store would
be a thin shell over a near-total dialect
([ADR-0019](adr/0019-generic-storage-backend-via-dialect.md)).

### Dependency injection and composition roots

`storage::StorageFactory` (`storage/src/storage_factory.rs`) owns the
runtime-selected pool and mints any of the fifteen `Arc<dyn *Storage>` handles
or the sealed `WriteScope` on demand. Database opening returns this factory
rather than constructing storage handles. It stays at a composition root: the
`Commands::execute` dispatcher and its nested action dispatchers open non-serve
storage, request only the selected path's handles and scope, and inject them
into command handlers as explicit parameters. The serve root likewise mints
named focused handles once. A private `ServeStorage` value organizes this
breadth only among lifecycle composition helpers; routers, Leptos contexts,
metrics, and background workers receive exact handles and services, never that
value. Services (mailer, WebSub client, background workers, and the media
manager) are constructed in `server` and injected per-consumer as constructor
parameters. No heterogeneous dependency holder crosses from composition into a
runtime subsystem ([ADR-0016](adr/0016-dependency-injection-and-appstate.md)).
It also mints the job queue's three handles: `JobQueue` for producers,
`RunnerQueue` for the runner and `DeadLetterQueue` for operators and
maintenance. Only the mail handlers receive the mailer: request context carries
a `MailAvailability` value derived from it, which says whether mail can be sent.

The web layer takes dependencies per-trait via Leptos context and receives
`WriteScope` and `MediaContentLocks` as separate context values.
`server/src/context.rs` owns focused context providers; each route family
publishes only its declared storage handles and capabilities. Each ordinary
server fn fetches exactly what it uses—
`expect_context::<Arc<dyn UserStorage>>()`, `expect_context::<WriteScope>()`, or
`expect_context::<Arc<MediaContentLocks>>()`. The providers live in `server`,
not `storage`, because using Leptos context as the DI mechanism is an
application-wiring decision
([ADR-0016](adr/0016-dependency-injection-and-appstate.md)).

Media operations use one deeper seam. The router composition root constructs a
single `Arc<MediaManager>` from explicit media, Post, site-configuration, write
scope, content-lock, instance-identity, and ownership-resolver dependencies,
then injects that same manager independently into Axum extensions and Leptos
context. AtomPub and web upload/delete entry points supply only transport policy
and input. The proposed site-wide
[Media Upload Capability](adr/0176-media-upload-capability-is-site-wide.md) is
checked once by this shared manager before an upload starts, so both transports
reject disabled creation identically while retrieval, deletion, and
already-admitted transfers remain unaffected. For deletion, the manager loads
one bounded global reference snapshot, resolves ownership before acquiring the
content lock, and carries the same immutable evidence through guarded deletion,
file reclamation, and owner-reference reporting
([ADR-0016](adr/0016-dependency-injection-and-appstate.md),
[ADR-0154](adr/0154-media-reference-live-ownership.md)).

Nothing in the codebase now pins reactive-owner lifetime for this:
`server_boundary` (`web/src/error/server.rs:99`) is a thin error-projection
wrapper that awaits the body and maps `InternalError → WebError`. The
owner-pinning machinery was dismantled in two steps: `server_resource` went in
#515, then `owner_ancestry_strong` and the `owner_lifetime` tests in #594.
Dropping component SSR left only one server-fn invocation path —
`leptos_axum::handle_server_fns_with_context` on `POST /api/…`, which holds a
parentless root owner strong for the whole future by itself. The ADR-0016
#89/#124/#138 addenda that described that pinning are explicitly marked
superseded-and-historical inside the ADR
([ADR-0016](adr/0016-dependency-injection-and-appstate.md)).

The two cross-store account mutations are functions owned by `storage`, not an
injected operation holder. Registration performs a read-only invite precheck,
creates the user, then conditionally claims the invite with that user's ID; a
concurrent loser rolls its inserted user back. Password reset composes
reset-token claiming, password replacement, and whole-user session revocation.
Each receives the caller's mutable `WriteTransaction` plus only the exact
object-safe storage traits it uses. Invalid reset capabilities use their typed
client-validation mapping
([account mutations compose storage primitives](adr/0166-account-mutations-compose-storage-primitives.md)).

### Query and transaction discipline

- **Cursor pagination.** Timeline and collection listings paginate by keyset
  cursor, never offset: `PostCursor`/`CollectionCursor`
  (`storage/src/posts/cursors.rs`) round-trip through an opaque wire pair,
  giving fixed-cost queries that are stable under concurrent inserts
  ([ADR-0004](adr/0004-pagination-strategy.md)).
- **SQLite transactions.** SQLite dialect code avoids read-then-write deferred
  transactions (the shared→reserved lock upgrade that yields unretryable
  `SQLITE_BUSY` under WAL concurrency). Audited application mutations receive
  the transaction minted by `WriteScope`; its SQLite adapter opens
  `BEGIN IMMEDIATE`, while PostgreSQL reaches the required serialization with
  its operation-specific row locks, including `SELECT … FOR UPDATE`
  ([ADR-0021](adr/0021-sqlite-transaction-discipline.md)).
- **Bounded write-lock occupancy.** SQLite has one write lock and `busy_timeout`
  polls rather than queues, so churn — not hold length — is what starves a
  writer. Two further rules therefore hold on any path SQLite can execute: no
  per-row write loops (a fan-out issues **one** batched storage call), and no
  CPU-heavy or foreign-I/O work between a write transaction's first write and
  its commit. `feed_jobs::enqueue_regenerations` (`storage/src/feed_jobs.rs`) is
  the reference implementation: one `JobQueue::enqueue_many` call in its
  caller-owned transaction. Post mutation services call it inside the mutation's
  existing `WriteScope`; the feed worker calls it in `ENQUEUE_CHUNK`-bounded
  transactions of 256 paths (`server/src/feed/worker.rs`), so batch size is
  capped by construction
  ([ADR-0092](adr/0092-sqlite-bounded-write-lock-occupancy.md)). Exact Manage
  Posts mutations are the narrow product-driven exception: the confirmed logical
  selection is uncapped and remains one atomic transaction, while each set-based
  statement partitions bind inputs into fixed-size batches
  ([uncapped exact Post management mutations](adr/0213-uncapped-exact-post-management-mutations.md)).
  ADR-0022's Argon2-inside-the-claim-window remains another documented
  exception. The bounded Post projection refresh, run once and again after a
  restore, is a **startup-only** exception: after old-version writers are
  drained and before traffic or Feed workers, SQLite holds `BEGIN IMMEDIATE`
  while rendering and CAS-updating at most 100 Posts with their Media
  references, affected feed regeneration Jobs, and checkpoint in one
  transaction. Per-Post parse limits and commits between batches bound its lock
  hold; no request path or recurring worker inherits this exception
  ([host code-block highlighting and projection refresh](adr/0221-host-code-block-highlighting-and-projection-refresh.md)).
- **Slug-ordered tag locks.** A transaction that will touch several `tags` rows
  sorts them by slug before acquiring any lock, so every transaction takes the
  row locks in one global order and concurrent `set_post_tags` reconciles cannot
  deadlock on Postgres (`storage/src/posts/tags.rs`). The sort is `sort_by_key`,
  not `sort_unstable_by_key`, because a desired set may carry two labels sharing
  a slug and the first occurrence's casing must win. SQLite is unaffected
  (`BEGIN IMMEDIATE` locks database-wide); the rule is shared so the backends
  stay identical ([ADR-0125](adr/0125-slug-ordered-tag-lock-acquisition.md)).
- **Blocking in SQLite's busy handler is thread-scoped.** sqlx-sqlite runs each
  connection on its own OS thread, so a call parked in the busy handler blocks
  that thread, not the async runtime. Lock-contention tests therefore stay on
  the current-thread flavor `#[tokio::test]` defaults to
  (`storage/src/posts/store.rs`); moving sqlx to an in-runtime SQLite driver
  would turn those blocks into hangs
  ([ADR-0126](adr/0126-sqlx-sqlite-busy-handler-threading.md)).
- **Cost ordering.** When an operation is gated on a high-entropy secret (invite
  code, reset token), the secret is validated with a cheap lookup _before_
  expensive work (Argon2 hashing); enumerable identifiers (usernames) get the
  opposite, timing-equalized treatment
  ([ADR-0022](adr/0022-validate-before-expensive-work.md)).

### Backup and restore

`storage::export_backup`/`restore_backup`
(`storage/src/backup/orchestration.rs`) implement a portable dump: a
`manifest.json` plus one NDJSON file per table under `db/`, together with the
media tree, written either as a directory or as a gzipped tar archive built
in-process with the `tar` and `flate2` crates. The backed-up table set is
auto-derived from the live schema — every table minus the explicit
`TABLES_EXCLUDED_FROM_BACKUP` denylist (schema bookkeeping, regenerable caches,
the Post refresh checkpoint and ID allocator, and live passkey ceremonies;
`storage/src/backup/format.rs`) and SQLite-internal tables, sorted for a
reproducible manifest — so a migration that adds a table needs no backup code
change; server contract tests pin the exact set. The filesystem payload excludes
only root `media/.locks`, `media/tmp`, `themes/.locks`, and `themes/.staging`,
on export and restore; their empty directory entries and descendants are
omitted. Nested lookalikes, ordinary `.lock` files, and `media/cached`
(including an empty directory) remain durable backup content. Consequently the
complete `post_revisions` scalar rows, their immutable
`post_revision_tags`/`post_revision_audiences` children, and revision-qualified
`post_media` rows and durable `post_permalink_aliases` travel with every
whole-store backup, without revision- or alias-specific export paths. Pending
`pending_code_migrations` rows travel as data too: an exact-schema restore
preserves their retry obligation until the next database open, instead of
marking them complete on import. Typed restore validation covers the domain
fields ([ADR-0136](adr/0136-local-post-lifecycle.md),
[ADR-0064](adr/0064-backup-target-auto-derivation.md)).

**Compatibility is explicit and independent of package chronology.** The
manifest format version governs wire readability: current exports identify
format 3, readers retain formats 1 and 2, and legacy manifests with no
format-version member are format 1. Format 3 adds durable Historical Post
Permalink Aliases to the exact table inventory. The
[test-owned corpus](../server/tests/misc/backup_corpus/README.md) is
[ADR-0174](adr/0174-backup-format-and-schema-compatibility.md)'s independent
reader/writer enforcement mechanism: immutable historical inputs exercise public
restore, while a raw-wire oracle checks current exports without sharing
production encoding expectations.

Format compatibility is separate from live schema/migration compatibility. A
restore also requires an exact current database schema version, but no schema
transformation is implied and a migration change does not itself establish a
format change. Package version and the backend-specific schema checksum remain
provenance only, so older and newer packages restore silently when the format
and exact-schema authorities match. A backup written before migration 0057 still
holds `feed_events`, so it is restored with the release that wrote it and then
upgraded; the upgrade deletes the cached feed of every feed with unfinished or
dead-lettered `feed_events` work, so it renders again on its next read without a
ping, and drops that work unconverted. An unsupported format or schema mismatch
is a typed incompatibility that fails before database or media mutation,
distinct from malformed backup content and relational constraint failure.
Typed-domain invariant violations instead retain #725's restore-and-report
behavior: data and media restore, then the command reports current-domain
violations. The #1940 timestamp transition enforces a stricter
database-admission rule: selected PG export timestamps use UtcInstant's
canonical fixed-nine UTC output, preserving stored micros and NULLs. Restore
validates canonical selected cells before native PG binding and validates the
entire selected population before commit even with pending work and no triggers;
queue import never bypasses validation or consumes work. Exact-schema
compatibility, closed restore-cell roles and existing database/media/Theme
ownership remain. Both-direction same-schema restore retains the existing
ns/micros precision limitation, without a cross-schema legacy-backup framework
([Canonical comparable instants](adr/0245-canonical-comparable-instants.md)).

Restore is authoritative and order-independent: both backends clear every target
table in a first pass, then load all rows in a second, with FK enforcement
suspended for the load — Postgres FKs are `DEFERRABLE` (migration
`0024_defer_foreign_keys`) and restore issues `SET CONSTRAINTS ALL DEFERRED`;
SQLite imports under `PRAGMA foreign_keys = OFF` and runs `foreign_key_check`
before `COMMIT`. Clearing every table before loading any is what makes the
alphabetically-sorted manifest safe: `SET CONSTRAINTS ALL DEFERRED` defers FK
_checks_ but not `ON DELETE CASCADE` _actions_, so a per-table delete-then-load
could cascade away rows already loaded for an earlier table. SQLite cannot
cascade with FKs off, but keeps the split anyway so the two restore shapes stay
identical ([ADR-0115](adr/0115-clear-then-load-restore.md)). Restore refuses any
target that is not empty (every table except those Jaunder fills for itself
through migrations, identity bootstrap or system styling installation;
`storage::database_is_empty`, enforced by `ensure_restore_target_empty` in
`server/src/commands/backup.rs`) — there is no force-overwrite mode. Restore
also resets the target's Post projection refresh checkpoint, which backups omit,
so the next `serve` start refreshes restored Org and Markdown Posts. The
server's backup command holds `database.lock` through its snapshot. Restore
refuses a live same-directory server and holds that lock continuously from the
emptiness check through database, Theme, and Media placement and validation
([Offline code migrations](adr/0226-offline-code-migration-queue.md))
([ADR-0064](adr/0064-backup-target-auto-derivation.md)). Failure is
backend-uniform: a constraint-violating restore returns
`BackupError::ConstraintViolation` and leaves the target unmodified on both
backends
([ADR-0054](adr/0054-backup-test-homing-and-uniform-restore-failure.md)).
Cross-backend interop is value-level — dumps restore across backends with values
preserved to Postgres's microsecond timestamp resolution, but dump _bytes_ are
not canonicalized across backends
([ADR-0054](adr/0054-backup-test-homing-and-uniform-restore-failure.md)).

**One backup runner, three triggers.** Inside `jaunder serve`, every backup goes
through one `BackupRunner` (`server/src/backup.rs`) built at the serve
composition root: the cron-scheduled worker, the operator's **Back Up Now**
(`backup::back_up_now`, reaching the runner through the web-defined
`ManualBackupRunner` trait provided as request context), and a final backup in
the graceful-shutdown drain. A run-at-a-time guard spans export and retention
pruning; the manual trigger is refused while it is held, the scheduled and
shutdown triggers wait for it. Each run reads the saved destination, retention
and mode when it starts — only the cron expression and the scheduled worker's
enablement are fixed at startup — and waits for the next second when its
one-second-resolution name is already taken. The manual run executes on its own
task so a client disconnect cannot abandon it. An archive export stages its
contents and partial archive inside one work directory that pruning and the
last-success scan never count, and publishes the archive by atomic rename. The
shutdown backup runs whenever a destination is saved, after HTTP, uploads and
every worker have drained, with the storage lock still held and the SIGINT
forced-exit supervisor still live; its failure is reported and swallowed. The
NixOS unit's `TimeoutStopSec = 15min` and `jaunder shut-down`'s 900-second
default wait make room for it
([graceful shutdown takes a final backup](adr/0250-graceful-shutdown-takes-a-final-backup.md)).

**Scheduled workers.** Database maintenance, the feed worker, scheduled backups
and the saturation sampler share one loop (`server/src/scheduled_worker.rs`).
Each worker owns one task that waits for its next time or for stop, runs its job
and repeats, so runs of a worker never overlap. Times that pass during a run are
skipped. Stop admits no further run, shutdown waits for a run in progress, and a
panicking run is reported without its text and does not end the worker. Interval
workers keep a fixed grid on the monotonic clock. Backups follow a UTC schedule
against the wall clock, rechecked at least every 30 seconds: a time that passes
while waiting runs once, and a backward clock change never repeats one.
`BackupSchedule` (`common/src/backup.rs`) validates a schedule and finds its
next run with one parser, under which day of month and weekday must both match;
a schedule with no future run leaves the worker idle with a warning
([scheduled workers run one at a time](adr/0282-scheduled-worker-loop.md)). The
job runner's poll is one of these workers.

### Background jobs

A **Job** (`CONTEXT.md`) is durable work that outlives the request that asked
for it, stored in the application database
([durable job queue](adr/0286-durable-job-queue-in-the-application-database.md)).
Its kinds are password-reset requests and outbound password-reset,
email-verification and invitation mail, Syndication Feed regeneration and WebSub
publication ([Syndication feeds](#syndication-feeds)), and the reclaim of a
deleted Media Record's file.

**Application shape**
([server application shape](adr/0292-server-application-shape.md)). Deferred
work caused by a mutation is a Job kind wherever it needs durability and retry,
enqueued in that mutation's transaction. Periodic work stays on the scheduled
workers ([ADR-0282](adr/0282-scheduled-worker-loop.md)), and offline code
migrations on their own queue
([Offline code migrations](adr/0226-offline-code-migration-queue.md)). How
request-driven transactional work separates its decisions is under
[Committed direction](#committed-direction). A handler may keep its decisions
inline where they interleave with a held resource, a write scope and HTTP, as
the feed handlers do. Modules connect only through durable state such as Job
rows, never through in-memory events or a bus. Crux has no server role.

**Queue.** `storage/src/job_queue/` owns the `job_queue` table, the types
producers name, and one trait per caller: producers enqueue through `JobQueue`,
the runner claims and settles through `RunnerQueue`, and operators and
maintenance redrive and prune Retriable Jobs through `DeadLetterQueue`. A Job is
stored as JSON under its kind and payload version, with an optional key and
expiry. A row is pending, claimed or `dead`; a finished Job and a Dead Job are
deleted. Until [#2325](https://github.com/jaunder-org/jaunder/issues/2325)
renames them, the `dead` status, the `DeadLetter*` names and the code comments'
"dead letter" all mean a Retriable Job, not a Dead Job
([dead and retriable Jobs](adr/0295-dead-and-retriable-jobs.md)). Every write
takes the caller's `WriteTransaction`, so a producer enqueues in the transaction
of its own mutation
([ADR-0164](adr/0164-structural-write-scopes-and-mutation-outcomes.md)). A claim
is fenced by the row's claim count, which only rises: once replaced, it can
neither complete, retry nor dead-letter the Job. Delivery is at-least-once. A
kind or payload version that this build does not handle is neither claimed nor
expired.

**Keys.** A kind has at most one pending and one retriable Job per key, enforced
by partial unique indexes, and runs at most one Job per key at a time. A newer
enqueue replaces the pending Job and keeps its wait; a retry gives way to a
newer pending Job; a later burial replaces the key's Retriable Job. A Dead Job
is deleted rather than buried, so it takes no retriable place and leaves the
key's older Retriable Job alone. No lock and no index guard the running Job: a
Job is claimed only from pending, and a pending Job is neither claimed nor
buried while its key has a claimed one. On PostgreSQL an enqueue that meets the
pending row a claim is taking waits for that claim to commit, so a claim that
sees the newer Job also sees the running one; only a lapsed lease lets two
attempts overlap, and the fence stops the older settling. A burial updates its
row in place after deleting the key's Retriable Job, which no other burial of
the key can be writing. A retry or redrive inserts its pending row
`ON CONFLICT`, waiting for and giving way to a newer Job of the key. Claims,
redrives and prunes pass over held rows, and enqueues and redrives take pending
places in (kind, key) byte order, so the queue does not deadlock itself. A claim
deletes its expired Retriable Jobs after its burials and its deletions of
superseded Jobs, just before it claims, and a dying settlement deletes only its
own fenced row, so neither waits once it holds a Retriable Job.

**Runner.** `JobRunner` (`server/src/job_queue/runner.rs`) polls at a fixed
interval. It reads whether there is work before it opens a write scope, so an
idle runner never takes SQLite's write lock. A claim holds for a five-minute
lease and counts the attempt, so a Job that kills the process exhausts its
budget. Each claimed Job runs in its own task. Each kind has four slots of its
own
([each Job kind has its own runner slots](adr/0296-job-kinds-have-their-own-runner-slots.md)),
so a backlog of one kind, such as feed Jobs waiting on the publisher gate, does
not hold up another. A Job holds its kind's slot for its whole attempt. A poll
selects only the kinds with a free slot; its one claim sweeps them, then takes
up to each kind's free slots in a statement of its own, the longest due first
within the kind. A kind's longest-due claimable Job is therefore claimed at the
first poll at which its kind has a free slot. The ceiling is four Jobs of every
kind at once, with up to that many settlement writes competing for SQLite's
writer. Every kind shares one deadline and one lease, and has its own backoff
schedule, which also sets its attempt budget. Handlers are constructor-injected
and registered at the serve composition root; only the runner holds them
([ADR-0016](adr/0016-dependency-injection-and-appstate.md)).

**Handler contract** (`server/src/job_queue/handler.rs`). A handler names its
kind's backoff schedule (`SCHEDULE`) and has one method, `perform`. It does the
work with no transaction of the runner's open, under a deadline shorter than the
lease; it may open short write scopes of its own. The runner then completes the
Job in a transaction of its own, so a crash between a handler's write and that
completion runs the Job again. A panic fails the attempt; the runner reports it
without its text.

**Failure.** A `Failure` is a closed `FailureClass` and an optional
`JobDiagnostic`. The class alone decides whether the Job is retried, and it is
all that metrics and traces carry. The diagnostic is free text of at most 1,024
characters, cut with "…", such as an SMTP reply with its code or a database or
decode error. It may quote a payload or name a recipient, so it is stored on the
row, with a retry or a Retriable Job, and shown to operators. It never reaches a
span or a metric and is logged only when its Job dies; its `Debug` is redacted.
`internal` is the class of a failure inside the server itself. A retryable
failure waits out its kind's next backoff, or the delay the failure requests in
its place, such as a hub's `Retry-After`.

**Retriable and dead.** A failed Job is kept only while something can still come
of it ([dead and retriable Jobs](adr/0295-dead-and-retriable-jobs.md)).

- A **Dead Job** has no future value: its expiry has passed, or its handler
  marked the failure unfulfillable (`Failure::unfulfillable`), which is terminal
  whatever its class. It is deleted and logged as `job.dead` (Signals, below).
  Settlement deletes its fenced row: an unfulfillable failure, or any failure
  settled at or after the Job's expiry, which then dies as `expired`. Each claim
  deletes, as `expired`, the pending, lapsed and retriable Jobs of the kinds and
  versions it selects whose expiry has passed, and returns them; `has_work`
  tests the same conditions. Feed and media Jobs have no expiry, so only an
  unfulfillable failure kills them, and nothing marks theirs.
- A **Retriable Job** failed for good otherwise: a terminal failure, a spent
  attempt budget, an undecodable payload, or a next attempt that would come
  after its expiry. It is kept, with its class and diagnostic, for seven days,
  and can be listed and redriven ([Current CLI surface](#current-cli-surface)),
  and the feed kinds' also from the WebSub page, until its expiry passes and a
  claim kills it. Redrive refuses an expired Job and one whose key has newer
  work.

Rejected mail and expired Jobs therefore cannot be redriven. An expired
Retriable Job stays listed until the next claim, or, while `serve` is down or
for kinds and versions the running build does not select, until prune.

**Admission.** A producer may reject before it enqueues, without a write, on any
fact the requester is entitled to learn: its shape, its rate, its own
credentials. The runner takes no part. A check whose outcome the requester may
not learn, such as whether an account exists, changes neither the response nor
its timing, so it runs in the Job: for password reset, the
`mail.password_reset_request` Job's handler looks the account up
([Password-reset request boundary](#password-reset-request-boundary)). Each
kind's producer owns its checks, and there is no shared interface
([server application shape](adr/0292-server-application-shape.md)).

**Kinds.** The job types and their keys and expiries are in
`storage/src/mail_jobs.rs` and `storage/src/media_jobs.rs`; the handlers are in
`server/src/job_queue/mail/` and `server/src/job_queue/media.rs`.

| Kind                          | Enqueued by                                 | Key        | Expiry           |
| ----------------------------- | ------------------------------------------- | ---------- | ---------------- |
| `mail.password_reset_request` | the reset request                           | identifier | 1 hour           |
| `mail.password_reset`         | the reset request's Job, per User           | User       | 1 hour           |
| `mail.email_verification`     | the request                                 | User       | 24 hours         |
| `mail.invitation`             | the transaction that creates the Invitation | none       | the Invitation's |
| `media.reclaim`               | the transaction that deletes a Media Record | media path | none             |

**Mail.** Verification and Invitation requests still fail at once without a base
URL or a configured mailer, and change nothing. A verification request also
expires the User's unused links for other addresses, in the transaction that
enqueues its mail, since that mail may wait. A temporary failure is retried
after 30 seconds, 2, 10 and 30 minutes, and 2 and 6 hours, so the last of seven
attempts is about nine hours after the first; a Job that would expire sooner
stops then. Either way it is kept as a Retriable Job until its expiry, when a
claim kills it; every mail kind expires. The handlers read current state when
they perform: reset mail goes to the address verified then, and an Invitation
that nobody could register with is dropped quietly. A token is minted, and its
hash stored in a short write scope, just before sending. So no transaction spans
SMTP, a raw token is never stored
([ADR-0133](adr/0133-hash-bearer-tokens-before-persistence.md)), and its
lifetime starts when the mail is sent. Each retry adds a token; a new
verification token expires only the User's tokens for other addresses. An
Invitation's code is in its payload as it is in `invites`, so a Retriable Job
keeps it and the recipient until the Invitation expires; `InvitationMail` names
the code as its secret, so `job.dead` blanks it. The courier
(`server/src/job_queue/mail/courier.rs`) classifies a `MailError` as transient
unless mail is not configured or the server answered with a 5xx reply other than
530, 534, 535 or 538, which an operator can put right. Such a reply is
`rejected` and marked unfulfillable, so the mail dies at once rather than
waiting to be redriven. The courier redacts the message's token or Invitation
code from the stored reply, as `[token]` or `[code]`. Sends are counted per
attempt, a reset as requested after each successful send, and an Invitation as
created when its transaction commits. A message can be sent more than once,
since its Job can run again. The lettre fork bounds the wait for the reply to
`QUIT`
([lettre fork for the QUIT timeout](adr/0289-lettre-fork-for-the-quit-timeout.md)),
but the transport's other post-connect reads stay unbounded until
lettre/lettre#1157, which makes this more likely. A Retriable Job's diagnostic,
such as an SMTP reply, can name a recipient, and so can a dead mail's `job.dead`
event.

Every address Jaunder accepts is one it can send to: `Email` is validated by
lettre's `Address`, in the browser as on the server, and the SMTP sender's
conversion to a lettre `Mailbox` cannot fail
([Email validated by lettre](adr/0288-email-validated-by-lettre-address.md)).
`common` takes lettre with no features, for its address parser only; `server`
alone enables the transport.

**Media reclaim.** A delete that removes a Media Record enqueues `media.reclaim`
in its own transaction, so the file is removed even if the process stops before
the runner's next poll; until then the file stays servable. The payload names
the file, not a User: each attempt decides over every User's Media Records and
references, re-resolving their ownership evidence before it takes the media
locks ([Content model](#content-model)). An attempt completes when it unlinks
the file, finds it already gone, or keeps it because a Media Record or a live
reference names it. Evidence that a failed probe or the resolution's timeout
left incomplete is retried as `transient` instead of keeping the file, so a
network blip only delays the reclaim. An unlink failure is retried as
`internal`, with a diagnostic that names the file and the I/O error. Since such
a failure usually needs an operator to fix permissions or disk, reclaim's own
schedule retries after 30 seconds, 2, 10 and 30 minutes, and 2 and 6 hours,
seven attempts over about nine hours; once they are spent it is a Retriable Job
that an operator can redrive within the seven days. A file whose Retriable Job
is pruned unredriven stays on disk, and nothing sweeps the media directory.

**Signals.** `job.attempt.ended` carries a kind, attempt, outcome and failure
class; a dead settlement's outcome is `dead`, or `indeterminate` when its commit
was not acknowledged. A Job that cannot be returned to the queue is reported as
a swallowed error instead, and runs again when its claim lapses. Payloads, keys
and diagnostics never reach spans or metrics
([decision-path observability](adr/0147-decision-path-observability.md)).

After the write that killed a Job, from settlement or from a claim's sweep, the
runner logs one `job.dead` event with `kind`, `attempts`, `failure` (the class
that killed it, `expired` for every death by expiry), `diagnostic`, `payload`
and `committed`. Each `Job` type names its secrets (`Job::SECRETS`, which has no
default); every exact occurrence is replaced by `[secret]` in the payload and
the diagnostic, old diagnostics included. A payload that does not decode is
logged with neither payload nor diagnostic, since serde's error may quote it.
`committed` is false when the commit was not acknowledged, so the death may not
have landed; a write that rolled back logs nothing, and its Job runs again. A
password-reset request that leads to no mail logs
`password_reset.request.unmatched` (see
[Password-reset request boundary](#password-reset-request-boundary)). These two
events are the job queue's exception to the telemetry PII rule
([dead and retriable Jobs](adr/0295-dead-and-retriable-jobs.md)); the Collector
keeps their fields in logs only
([Shared Collector privacy policy](#shared-collector-privacy-policy)). Redaction
finds only exact copies, so a remote reply that echoed a secret altered would be
logged.

**Shutdown.** After HTTP drains, every worker stops admitting runs, so a Job
enqueued from then on waits for the next start, unless a poll already admitted
claims it. Uploads and the saturation sampler drain, and the workers are joined:
the job runner's poll before its Jobs in flight, since an admitted poll may
still start some. The final backup comes last.

### Idempotent post creation

Post creation accepts an optional client-supplied
[`IdempotencyKey`](adr/0063-domain-value-newtype-convention.md), so a retried
AtomPub POST does not create a duplicate post — the mechanism decided in issue
[#79](https://github.com/jaunder-org/jaunder/issues/79) as a follow-on to
ADR-0047. At the AtomPub boundary, a missing header, a value rejected by
`HeaderValue::to_str` (including non-ASCII UTF-8 bytes and invalid UTF-8), or
text that is blank after trimming means no key rather than a `400`. A readable,
non-blank value is parsed once into an owned `IdempotencyKey`; typed borrowed
keys carry it through post creation and the owned type is bound for persistence.

The existing `idempotency_keys` table stores the key as `TEXT NOT NULL` and
enforces `UNIQUE(user_id, key)`. Storage serializes each `(user_id, key)` pair
inside the create transaction (`SQLite`'s writer lock; a `PostgreSQL` advisory
lock plus row lock). A durable mapping returns its selected `PostId` as the
replay decision without attempting new Post or feed-job writes; the AtomPub
handler fetches that fixed Post rather than looking the mapping up again after
rollback. Fresh creation returns `201`; while its original Post remains active,
same-User key reuse returns that original Post as `200`, even when the new
payload differs. After the original Post is soft-deleted, reuse returns
`409 Conflict` and the key remains consumed. Another User may use the same key
independently.

A successful keyed create permanently consumes its `(User, Idempotency-Key)`
pair as durable Post-create correlation
([durable AtomPub create intent](adr/0199-durable-atompub-create-intent.md)).
The mapping has no semantic expiry, follows the retained Post identity
lifecycle, and is not a maintenance-cleanup domain. This supersedes only
ADR-0167's one-hour Post-create mapping rule; that decision's other
transient-data policies stand.

### AtomPub Post validators through proxies

AtomPub Post create, Member GET, and successful update return Jaunder's
canonical strong content ETag. Conditional PUT and DELETE compare `If-Match`
with that validator exactly; stale writes still return `412`. Every `/atompub/*`
response carries `Cache-Control: no-transform` without discarding other cache
restrictions, so a compliant intermediary cannot encode the representation and
change the strong ETag into a value that Jaunder would reject on the next write.
Operator Caddy configurations also exclude `/atompub/*` from `encode` while
retaining compression for other content. The Emacs Protocol Client requests
identity encoding as a separate safeguard and never strips proxy suffixes or
relaxes conditional matching. Public Syndication Feeds have an independent
representation and compression policy
([AtomPub conditional ETag delivery](adr/0210-atompub-conditional-etag-delivery.md)).

### Testing (summary)

Storage tests are homed by what they prove: backend-common tests run on both
backends via `#[apply(backends)]` and live in the generic home module beside the
`XStore<DB>` they exercise; a single-backend test is presumed a Postgres
coverage gap unless it has a decisive backend-exclusive reason
([ADR-0053](adr/0053-storage-test-homing-and-dual-backend.md)). Backup is tested
as a cross-backend contract at the CLI/server-test level (`server/tests/misc/`),
not in the storage crate
([ADR-0054](adr/0054-backup-test-homing-and-uniform-restore-failure.md)).
Details in the testing section.

### Committed direction

- **Tiered storage isolation.** A shared ingestion layer (raw fetched content,
  feed metadata, actor caches) feeding per-user private content copies — every
  user-layer table carrying `user_id`, queries never crossing user boundaries —
  is the decided architecture for multi-user feed following
  ([ADR-0006](adr/0006-storage-isolation.md)). **Neither tier exists.** Jaunder
  today is a publisher, not a reader: `feed_cache` stores jaunder's _own_
  rendered feed bodies keyed by feed path (`storage/src/feed_cache.rs`, no
  `user_id`), and `subscriptions` records who follows a local author's channel
  (`storage/migrations/sqlite/0019_create_subscriptions.sql`) — outbound WebSub
  delivery, not inbound ingestion. There is no table of fetched external items
  and no fan-out path.

- **Structural write scopes and mutation outcomes.** A factory-minted, sealed,
  backend-erased `WriteScope` is injected separately beside the exact storage
  traits. `StorageFactory` uses crate-private `WriteScopeFactoryBackend` to mint
  it on request; downstream code cannot construct a scope from a pool
  ([structural write scopes and mutation outcomes](adr/0164-structural-write-scopes-and-mutation-outcomes.md)).
  Its explicit `run` boundary supplies a sealed mutable `WriteTransaction`
  capability, never storage lookup or arbitrary SQL. The closed audited
  application surface has exactly 96 declarations: Audience (5), Dead Letter
  Queue (2), Email Verification (3), Feed Cache (2), Invite (2), Job Queue (1),
  Media (2), Password Reset (2), Passkey (11), Post (11), Publisher (5), Runner
  Queue (3), Session (5), Site Config (11), Subscription (2), User Config (2),
  Theme (22), and User (5). Theme Copy and editor Save include audited source
  validation (`validate_system_copy_source`), coherent saved-source and
  serialized selection reads (`copy_snapshot`, `selection_for_update`), and
  atomic automatic-name, quota and draft creation (`create_theme_automatic`) in
  the caller's scope. Cross-store account mutations compose these
  capability-taking primitives as storage-owned functions
  ([account mutations compose storage primitives](adr/0166-account-mutations-compose-storage-primitives.md)).
  Each declaration takes `&mut WriteTransaction`; there are no pool-backed,
  auto-committing, standalone, or compatibility mutation paths. The structural
  gate derives the observed declarations, compares them with the closed
  96-method list, rejects unknown, missing, and duplicate declarations, and
  rejects production transaction starts that bypass the
  `WriteScope`/`WriteTransaction` composition. It excludes administrative
  lifecycle work, dialect code, and internal helpers. `run` holds a pooled
  connection and issues the transaction's `BEGIN`, `COMMIT` and `ROLLBACK`
  itself, so the transaction has ended when it returns: a callback failure, a
  callback panic (which is then resumed) and a rejected `COMMIT` are rolled back
  first, and a scope dropped mid-transaction, or while its `BEGIN` waits for the
  write lock, closes its connection rather than returning it to the pool. So
  nothing the callback's caller holds is released while the transaction is open.
  A failed rollback is reported, recorded as `rollback_unconfirmed`, leaves the
  callback's error unchanged, and closes the connection. A failed commit
  acknowledgement is commit-indeterminate. Typed `MutationOutcome<T>` preserves
  that algebra through server responses and client revalidation, while the
  owning scope span records the bounded outcome. SQLite scopes retain
  `BEGIN IMMEDIATE`; PostgreSQL operations retain their required row locks; and
  the post-tag plus media-reconciliation paths retain their ordering,
  rollback-on-drop, and injected-error behaviour. A separately injected,
  cross-process `MediaContentLocks` capability serializes media placement and
  reclamation with Post create/update for each content hash, in stable order for
  multi-reference Posts. Writers acquire it before their short database
  identity-lock scopes and retain it through filesystem cleanup, so no database
  transaction spans filesystem I/O and no Post reference can race file removal.
  The job `Handler` contract (`server/src/job_queue/handler.rs`) receives no
  transaction: a handler only performs its job and returns
  `Result<(), Failure>`, and any write it makes goes through a write scope of
  its own and audited methods. The runner then settles the Job in a transaction
  of its own.

- **Pure decisions for request-driven transactional work.** Each such workflow
  separates its decisions from its effects: the decisions are pure functions in
  the module that owns the workflow, called inside `WriteScope::run` and
  unit-tested with no database, network or async runtime
  ([server application shape](adr/0292-server-application-shape.md)). Post
  update is in this form (`storage/src/posts/update_decision.rs`, #1420;
  [Content model](#content-model)), though not yet completely: its stale-title
  decision is still made outside the lock (#2277). Nothing structural enforces
  the form; only review keeps a decision from reaching storage.

## Content model

A post stores its **source**: a `PostBody` in an author-chosen `PostFormat`
(`Markdown` | `Org` | `Html`, `common/src/render.rs:35`), from which a
module-qualified `host::render` free function derives the stored
`rendered_html`. A titled Post also stores a sanitized, inline-only Rendered
Title derived atomically from its authored `PostTitle` and format. The authored
Post Title is one logical source line: the shared value boundary rejects every
line separator, including those at its edges, while ordinary surrounding
whitespace is trimmed and internal non-line-breaking whitespace is preserved.
Web and AtomPub writes and server-side Org header ingestion enforce the same
rule; invalid explicit or heading-derived titles reject the whole write rather
than becoming untitled. The Emacs Protocol Client rejects locally before network
or Media work. This does not forbid visual wrapping or source markup that
produces a rendered `<br>`
([single-line authored Post Titles](adr/0214-single-line-authored-post-titles.md)).
A dedicated narrow `ammonia` policy retains only its safe inline tags without
attributes and removes active or embedded content; it does not synthesize image
alternatives or block-wrapper spacing. A source with no surviving visible text
retains an empty persisted fragment and presents no web, RSS, or JSON Feed title
rather than leaking authored markup. When a Post has no visible title but has a
permalink, shared web article rendering shows a `#` link named `Permalink` in
the title position. It is a navigation affordance, not a source or persisted
title; Posts without a permalink omit it. Host ammonia validates persisted bytes
before typed database reads; invalid restored bytes remain diagnostic source
data but fail those reads before any unescaped sink. Server-authored DTO bytes
are trusted by CSR exactly like `RenderedHtml`, so browser clients do not ship a
title parser. Current Posts and full Post Revisions retain these rendered bytes
so title and body share parser-version and historical-snapshot semantics.
Migration 0039 adds nullable columns only; with no production instances it does
not repair legacy rows.
([persisted Rendered Title decision](adr/0204-persist-inline-rendered-post-titles.md)).
The source and rendered forms feed deliberately separate serialization surfaces
— Syndication Feeds consume presentation projections, while the AtomPub
Collection preserves native source — detailed in the Protocols section
([ADR-0015](adr/0015-atompub-serialization-surfaces.md)). Org prose export uses
a focused `v0.10` `orgize` fork for Emacs-compatible `---`, `--`, and `...`
typography and native verse inline parsing/layout export. Verse paragraphs keep
physical line breaks, blank lines, relative indentation, and inline markup;
recursive inline parsing preserves comma escapes and inert shortcode-looking
text, including with Org-fc enabled. Verse and quote closing names match
case-insensitively; unrelated blocks retain their previous matching semantics.
Quotes retain semantic blockquotes with ordinary paragraph boundaries. Jaunder
traverses the original Orgize document directly; there is no host-owned verse
syntax-tree adapter. Literal code/verbatim, link destinations, native source,
and document-owned footnote identity remain intact. Exported HTML still crosses
the existing host sanitization boundary
([Org export fork](adr/0228-orgize-v010-special-string-export-fork.md)).

**Content rights follow the User's current publication-wide setting.** Every
User has one closed Content License: All Rights Reserved by default, CC0, or one
of the six Creative Commons 4.0 licenses identified by its official SPDX
identifier and canonical URL. The setting applies retroactively to every Post;
there is no per-Post override or snapshot. A public Post's Copyright Declaration
combines its immutable creation year with the author's current Display Name (or
Username fallback) and current Content License
([user-wide current Content Rights decision](adr/0206-user-wide-current-content-rights.md)).

`storage/src/posts/models.rs::PostRecord` carries both body forms, both title
forms, `Slug`, summary, tags, and
`created_at`/`updated_at`/`published_at`/`deleted_at`.

`PostRecord.summary` is optional authored Post content. The separate, disposable
fallback projection is host-owned:
`host::render::summarize_rendered_html(&RenderedHtml) -> Option<PostSummary>`
strips rendered elements with `ammonia::Builder::empty()`, decodes its
serialized entities, normalizes Unicode whitespace, and applies the lexical
sentence/word/scalar boundary rule. It is derived only from already-sanitized
`RenderedHtml`, never stored, and keeps HTML handling out of wasm and storage.
For titleless unpublished rows, web selects the authored summary first or
otherwise invokes that host projection, then normalizes the effective text's
Unicode whitespace before applying the approved compact 100-scalar label
projection; textless rendering falls back to the `Slug` through a distinct label
variant rather than presenting identity as a `PostSummary`. Permalink
description/Open Graph metadata carries the same effective projection separately
from `RenderedPost.summary`, so timeline rows, public summary paragraphs, and
AtomPub retain authored-summary semantics. `fallback_label` remains disposable
presentation metadata; persisting either derived value would impose freshness
obligations across writes and direct backup restore.

**A body has at least one non-blank line, and normalization is format-aware**
([ADR-0105](adr/0105-post-body-non-blank-invariant.md)). `PostBody::from_str` is
the one door — the `StrNewtype` derive routes serde and sqlx through it, and
there is no `from_trusted` bypass, so a blank row would fail to decode
(`common/src/post_body.rs:70-82`). The constructor stores **verbatim**; a
separate format-aware seam,
`canonicalize_body(&PostBody, &PostFormat) -> Result<PostBody, InvalidPostBody>`
(`common/src/render.rs:857`), does the normalizing: `Html` is exempt (verbatim
passthrough), `Markdown` and `Org` drop leading all-whitespace lines,
`trim_end()`, then re-append one newline. Interior blank lines and leading
horizontal whitespace are never touched — both are significant to CommonMark.

Every write path converges on **one canonical stored body**. For Org, every
create and update parses the complete leading, case-insensitive Org/Jaunder
metadata block through its first non-keyword top-level element and merges
recognized metadata with structured input. After the whole write is accepted,
every recognized header is removed, including valid mutable metadata displaced
by structured input. Structured presence resolves per field, with lifecycle as
one indivisible merge unit; transport defaults do not manufacture presence.
Structured values win, headers fill only absence, and omission retains the
surface's update/default semantics for that field. Unknown Org directives remain
body content. Parsing, precedence, audience authorization, lifecycle and
bookkeeping validation, and stripping are one atomic decision: malformed,
conflicting, foreign-audience, stale, or metadata-only input saves nothing.
Recognized mutable metadata covers title, tags, summary, lifecycle/date-zone
data, and audience targets; identity and sync bookkeeping is checked against
derived/current values, never trusted as input. The full policy is
[server-side Org metadata block canonicalization](adr/0155-server-side-org-metadata-block.md),
which evolves [ADR-0024](adr/0024-server-side-org-canonicalization.md). Clients
synthesize presentation headers on output.

The deep normalization interface is `common::org::normalize_org`: it owns the
Org element boundary, typed metadata parsing, field/lifecycle precedence, date
conversion, and canonical stripping, and returns effective metadata plus
non-authoritative bookkeeping. Web and AtomPub adapters map their wire presence
into that interface. Storage-owned `perform_post_creation_with_media_ownership`,
`perform_post_update_with_media_ownership`, `publish_post`, `unpublish_post`,
and `soft_delete_post` then persist the canonical transition and its earned feed
regeneration Jobs in one `WriteScope`; module-qualified free functions in
`common::etag` construct ETags, and final slug/format/time are checked inside
the write transaction before commit or revision creation. For Post update, that
check and every other in-transaction decision (ownership, no-op, slug freeze,
publish transition, tag/audience/media changes) is the pure
`storage/src/posts/update_decision.rs`, called by one backend-generic shell over
the state it reads under the Post's write lock; the plan names kept columns so
their stored bytes are never rewritten (#1420). The rules that need no rows or
locks — the slug freeze, the publication outcome and its `PublicationIntent`
vocabulary, and the Post content validator — live in `common::post_update` and
`common::etag`, which build for wasm, so the web editor calls the same
definitions rather than re-implementing them (#2315).

**Every Post-editing ingress converges on one content validator, checked under
the write lock**
([web editor saves are conditional on the content etag](adr/0293-web-editor-content-etag.md)).
`PostRecord::content_etag` derives `PostContentEtag` from a record and its
audience targets, including the exact publication instant. AtomPub supplies it
as `If-Match`, Org as `JAUNDER_SYNCED`, and the web editor as the `content_etag`
loaded by `get_preview` with the Post and audience selection it seeds the form
from. `PostBookkeepingExpectation::expect_content_etag` merges a second source
with an Org marker and refuses a disagreement. An omitted validator is an
unconditional write. The update reads the post-write record and audiences under
the same lock and returns their etag, which the editor adopts only on a
confirmed commit and AtomPub `PUT` answers with, so no client is handed a
validator from a read after commit.

**`RenderedHtml` contains no author-controlled active markup, through a
common-owned host-only sanitization boundary and a closed typed provider-embed
assembly door** ([ADR-0079](adr/0079-rendered-html-sanitization.md),
[bounded Post Shortcode embeds](adr/0202-bounded-post-shortcode-embeds.md)).
`common::render::sanitize` scrubs every author-controlled parser fragment; the
optional `sanitize` feature keeps `ammonia` out of CSR/wasm builds. The only
active markup exception is a `TrustedProviderEmbed` built by a closed,
provider-specific validator and assembled with sanitized fragments in document
order. Host-owned Markdown and Org recognition accepts only eligible top-level
Post Shortcode paragraphs and dispatches validated YouTube/Vimeo values; HTML
Post source, raw author iframes, malformed forms, and unknown providers remain
sanitized or literal. Fixed provider players are external presentation
resources, not Media references. The stored native source and AtomPub Member
stay unchanged, while the canonical rendered HTML serves web and Syndication
Feed surfaces. Host rendering additionally recognizes bounded, explicitly
labeled Org source blocks and Markdown fences using only host-side
`tree-sitter-highlight` with a broad, statically linked pinned grammar/query
catalog. Emacs Lisp and Haskell are among its regression languages. Tree-sitter
query captures map to fifteen closed semantic `j-syn-*` span classes inside
code, including distinct calls, added/removed diff lines, headings and quoted
code markup. A checked-in 42-grammar corpus guards named token ranges and alias
rendering through Org and Markdown. An unterminated leading Haskell pragma falls
back to intact plain code rather than coloring every line as a keyword; Emacs
Lisp recognizes unquoted call heads without coloring quoted data as calls. The
decoded exporter text, native source and AtomPub Member remain unchanged.
`common::render::sanitize` admits only those fixed span classes alongside its
existing `language-*` code classes; CSS scopes token colors to Post-body
`pre code`, since the attribute filter cannot inspect ancestry. The 64 KiB
block, 16-attempt and 128 KiB per-Post limits bound parsing. Unexpected
highlighter failures propagate as typed render errors
([host code-block highlighting and projection refresh](adr/0221-host-code-block-highlighting-and-projection-refresh.md);
[catalog-wide code token quality and repeatable projection refresh](adr/0216-catalog-code-token-quality-and-refresh.md)).

`RenderedHtml`'s field is crate-private: ordinary application crates have no
direct raw constructor, conversion, blanket `Deserialize`, or trusted-string
constructor. Common-private SQLx decode and field-specific seed/revision DTO
deserialization reconstruct the field directly from Jaunder-owned
representations, without re-sanitizing or changing stored/rendered bytes.
Existing positive and compile-fail doctests prove readable use and reject tuple
construction, raw String conversion, and blanket deserialization.
Publishing-path tests prove malicious author input is scrubbed in both returned
and persisted HTML on SQLite and PostgreSQL. Exact fixtures are available
through `common::test_support` under `cfg(test)` or `test-support`; production
feature confinement depends on declarations and review, not a dedicated compiler
or feature-graph gate
([RenderedHtml proof policy](adr/0231-rendered-html-proof-without-standalone-compiler-gate.md)).
The type guards accidental misuse, not trusted input provenance: public DTO
deserialization and SQLx decoding reconstruct bytes without sanitizing them.
SQLx decoding's **wrong-column blessing risk is real and accepted**: a reviewer
must ensure every `RenderedHtml` decode is from the rendered-HTML column; no
spelling marker enforces that judgement
([ADR-0123](adr/0123-rendered-html-storage-decode.md)). `RenderedHtml` stays
common because dual-target consumers reach it; ammonia stays host-only.

The sanitizer also admits a bounded non-executable media surface:
`audio[src,controls]`, `video[src,controls,poster,width,height]`,
`source[src,type]`, and `track[src,kind,srclang,label,default]`, plus ammonia's
generic `lang` and `title`. Autoplay, loop, muted, preload, `srcset`, event
handlers, and unsafe URL schemes remain excluded. This preserves the
no-executable-markup invariant while allowing playable media, alternate
encodings, posters, and accessible WebVTT tracks
([bounded media-element allowlist](adr/0179-rendered-html-media-elements.md)).

**A Post's media references are derived from that sanitized HTML, never
supplied** ([ADR-0090](adr/0090-media-references-extracted-at-render.md)).
`RenderOutput` lives in `host`: its private HTML and `Vec<MediaReference>`
fields and module-qualified `host::render` free function make a value whose
reference set disagrees with its HTML unrepresentable; `into_html` consumes the
pair. Each reference retains its canonical stored-media identity plus its
complete local, absolute HTTP(S), or scheme-relative URL form while rendering
and extraction remain configuration-free
([the live media-reference ownership decision](adr/0154-media-reference-live-ownership.md)).
Relative references are intrinsically local. Immediately before deletion,
absolute references are probed with bounded ordinary reqwest HEAD requests;
scheme-relative forms first inherit the current canonical `site.base_url`
scheme. Reqwest owns DNS, configured proxies, redirects, TLS, and pooling; the
trusted-author model deliberately leaves no Jaunder address policy, DNS
resolution, socket pinning, or redirect implementation. Every response
identifies its persistent database instance through `X-Jaunder-Instance`; a
matching identity is owned, a completed response with a different or absent
identity is foreign, and request failure or an ambiguous header is unknown and
fails closed.

Persisted `post_media` rows use an exact subject key: `Current(post_id)` or
`Revision(post_id, revision_id)`. A meaningful Post mutation copies its exact
current rows to the newly captured immutable Revision subject before replacing
the current subject; the schemas enforce that a Revision subject names that
Post's Revision. The ownership evidence, locked conditional delete, reclaim
predicate, and owner reporting all carry that full subject key, so a current-row
proof cannot authorize removal across an unseen historical snapshot. The
ordinary guard protects references from active Posts, Deleted Posts, and
Revisions; owner reporting deduplicates their Post IDs. A web force delete may
override the caller's own-reference refusal, but still refuses a delete that
would leave referenced bytes with no media-row accounting; it deliberately may
break archival reconstruction ([ADR-0136](adr/0136-local-post-lifecycle.md),
[the live media-reference ownership decision](adr/0154-media-reference-live-ownership.md)).

`CreatePostInput`/`UpdatePostInput` carry the render output in place of bare
HTML, and the rows land in the Post's own transaction. Publication uses the same
atomic revision/mutation discipline; rendering remains the sole reference
constructor.

**Media Records make retained bytes per-user rather than reference-owned.** A
Post content write (including draft/scheduled) resolves only
`RenderOutput`-derived `MediaReference` forms before storage locks into the
capability-only `ProvenLocalMediaRefs`; relative references are local, while
absolute and scheme-relative references require live-instance proof. Post
service carries that capability—not caller-supplied references,
`PersistedMediaReference`, or `PostId` evidence—through
`perform_post_creation_with_media_ownership`/
`perform_post_update_with_media_ownership` into both `PostStorage` transactions.
Each exact proven-local `MediaRef` materializes one persistent Media Record by
idempotently copying the canonical matching source row—earliest `created_at`,
then lowest `user_id`—and its `source`, `content_type`, `size_bytes`,
`source_url`, and `created_at` in the same Post transaction. A missing source,
foreign reference, or unknown proof leaves the write successful but does not
materialize; publication-only writes and pre-existing Posts are excluded. The
record survives reference/Post deletion until explicit owner deletion, so a
qualifying cross-user record does not pin or transfer control of its source
owner's record. Foreign/unknown/legacy cross-user rows without a record remain
nondisclosing global safety. Post writes, delete, and reclaim take the same
ordered media locks. Reclaim runs as a `media.reclaim` Job after the delete
commits ([Background jobs](#background-jobs)), re-resolving the file's ownership
evidence first; it holds its storage-owned `ReclaimGuard` transaction/media-lock
lease while the manager, not storage, unlinks the file (SQLite's immediate
transaction has the same lifetime). If delete/reclaim removes the last source
before the writer acquires its lock, delete wins: the write succeeds with a
broken link and no record; otherwise a matching source under that lock
materializes before unlock. After a conditional delete refuses, classification
and its unique ascending owner current/Deleted Post/Revision IDs come from that
same locked decision. The
[per-user Media Record policy](adr/0183-per-user-media-records-from-local-post-references.md)
retains ADR-0136's owner history guard: web force may knowingly delete the
owner's final record past it, but never overrides global safety.

**Image uploads are prepared privately before stored identity is assigned.** The
explicitly injected MediaManager preparer is mandatory for Web and AtomPub. Its
composition-root `StorageFactory::media_manager` call mints the three storage
ports and WriteScope while requiring explicit content locks, serving identity,
ownership resolver and preparer. All eight dependencies enter one private
initialization seam and remain individual manager fields; no factory or parts
bundle is retained. Test-only explicit parts preserve fault-injected ports and
scopes through the existing test-support boundary. Byte detection governs
covered image MIME, and hashing/size/quota, public placement and registration
use only the stripped result. In-tree container walkers, one per covered format
(JPEG, PNG, GIF, WebP, HEIF), live in the I/O-free `image-strip` crate and copy
only kept image and rendering parts byte for byte. They rebuild EXIF as
Orientation and display-size tags only, and keep JPEG gain maps (regenerated MPF
index, ISO 21496-1 blocks and gain-map-only XMP), which browsers use to size and
HDR-render the image. They rewrite HEIF Exif/XMP items in place. Any structure
they cannot account for rejects as an invalid image. Unrecognised bytes reject
only under a covered supplied or filename type; SVG, AVIF and other uncovered
input pass through unparsed. This is not image re-encoding or a forensic cleanup
policy, and the accepted simplifications are listed in the
[private preparation decision](adr/0223-native-image-upload-preparation.md).

A same-executable worker owns two immediate shared slots (503 when busy), one
30-second processing deadline and a 128 KiB status bound. Its owner retains
private spools/permits through kill-and-wait/reap and cleanup. Tracked
finalization outlives caller cancellation through placement, short registration
scopes and handback, retaining committed/indeterminate objects. Root shutdown
drains these owners before releasing the runtime lock. Existing immutable Media
is not rewritten; the [replacement procedure](media-replacement.md) separates
supported current-reference updates and deletion refusals from historical-byte
retirement.

**Media is content-addressed, and the layout is spelled once.**
`common::media::path` (storage-owned in `common/src/media/storage.rs`) is the
single definition of `<source>/<p1>/<p2>/<sha256>/<filename>`, and
`common::media::url` (the same owner) is that path under the `/media/` prefix,
returning `RootRelativeUrl` infallibly
([ADR-0080](adr/0080-media-path-naming-correspondence.md)). The filename segment
is percent-encoded with `NON_ALPHANUMERIC` minus the RFC 3986 unreserved marks
`-._~` (`MEDIA_SEGMENT_ENCODE_SET`, filename-owned in
`common/src/media/filename.rs`), so ordinary names stay byte-identical and only
`?`, `#`, space and friends encode — the class of bug where a URL validates
cleanly but addresses a different file. **The encoded form is canonical**
([ADR-0084](adr/0084-media-filename-encoded-canonical.md)): a `Filename` _is_
the encoded segment, so the database column, the on-disk name and the URL
segment are the same bytes and nothing encodes at a call site;
`Filename::from_str` enforces `s == encode(decode(s))` plus the safe-leaf oracle
run on the _decoded_ form (both filename-owned in
`common/src/media/filename.rs`), and `Filename::decoded()` is the single
explicit opt-out, for display. Byte equality is what lets
[ADR-0090](adr/0090-media-references-extracted-at-render.md)'s comparison
against names extracted from rendered HTML avoid a transform at a comparison
point, and it is what makes
[ADR-0024](adr/0024-server-side-org-canonicalization.md)'s publish-time link
substitution content-derived.

**The public content-addressed media route is strict at extraction.** One
validated address owns `MediaSource`, `ContentHash`, both redundant hash
prefixes, and a canonical `Filename` parsed from Axum's decoded route segment
through the extractor-private/common-owned decoded-segment door. A malformed
component or prefix mismatch is an Axum 400 before the handler; only a
syntactically valid but absent resource is 404. This supersedes #504 only for
`/media/{source}/{p1}/{p2}/{hash}/{filename}`; projector and Syndication Feed
soft routes retain `SoftPath`. HTTP serve-outcome counts belong to the front
proxy, so the application emits upload-domain outcomes and bytes but no partial
`jaunder.media.served` counter
(`docs/adr/0140-strict-media-address-extraction.md`).

**Slugs never fail and preserve Unicode**
([ADR-0025](adr/0025-unicode-slug-generation.md)). The charset is per extended
grapheme cluster — kept iff the base scalar is alphanumeric, carrying its
combining marks (`base_is_alphanumeric`, `common/src/slug.rs:72`, shared by
`slugify_title` and `Slug::from_str`). `Slug::from_str` is the single chokepoint
— NFC normalization, Unicode lowercasing, the `MAX_SLUG_CHARS` (80-scalar) cap;
an unusable title falls back to a synthesized slug. The slug is frozen while the
Post's current `published_at` is non-null; pulling it back to draft makes the
slug editable on a later update, and scheduling or publishing freezes it again
(`common::post_update::slug_is_frozen`, applied by
`storage/src/posts/update_decision.rs::decide_post_update` and by the editor's
slug control,
[scheduled publishing](adr/0027-scheduled-publishing-time-gated-visibility.md),
[current-state slug freeze](adr/0130-current-publication-state-slug-freeze.md)).

**Active Post slugs are unique per User.** Both schemas enforce
`(user_id, slug)` only while `deleted_at IS NULL`; a Deleted Post releases the
active slug, and another User has an independent namespace. Creation keeps an
existing owner stable and allocates the first available numeric suffix beginning
at `-1`, with the database constraint arbitrating concurrent attempts. Legacy
duplicate groups are repaired once: the newest Post keeps the base slug to match
the existing Emacs filename layout, while older Posts receive deterministic,
unoccupied suffixes. Before remediation changes a slug, storage records a
Historical Post Permalink Alias from the old User-qualified date-and-slug path
to the Post ID. Each repaired Post follows the ordinary lifecycle-mutation
contract: one complete prior-state Revision and a strictly advanced
`updated_at`, with derived feed/cache state invalidated. Slug is part of the
canonical AtomPub strong-ETag input, so changing the canonical slug invalidates
the prior Member validator. A current canonical route always wins; a canonical
miss may redirect an anonymously visible alias to the Post's current permalink
without making the alias an AtomPub or Emacs identity
([active Post slug uniqueness and historical aliases](adr/0208-active-post-slug-uniqueness.md)).

**Visibility starts with active/not-deleted eligibility, then applies two
orthogonal predicates on the same reads.** _Time_: an active Post is draft
(`published_at` NULL), scheduled (future), or live (past); every public read
gates `published_at <= now` with `now` an explicit parameter. The feed worker's
steady-state and feed-relative restart passes admit only non-deleted Posts with
a Public audience whose publication time became due, using their current author
and Tags. The posts storage contract carries publish as an explicit
`PublicationIntent { Draft, Publish, PublishAt(at) }` to each dialect's
SQL-binding boundary, so scheduling, backdating, and pullback to draft
round-trip ([ADR-0027](adr/0027-scheduled-publishing-time-gated-visibility.md)).
_Audience_: posts target audiences
(`AudienceTarget::{Public, Private, Subscribers, Named}`) stored as
`post_audiences` rows; a viewer is a `ViewerIdentity` (channel identity or
anonymous, `common/src/visibility.rs`) and sees a post iff they are the author
or any targeted audience admits them — OR semantics, failing closed (`Private`
is zero rows). Subscriptions route through the admission seam
(`SubscriptionPolicy`, wired to the auto-approving `OpenSubscriptionPolicy`);
their persisted identity is `SubscriberIdentity { channel_id, subscriber_ref }`.
The reference is opaque inside its channel namespace, non-blank in Rust, and
zero-length-rejected by both schemas. Typed reads validate before projecting
display text; migration aborts rather than inventing or deleting an invalid
identity (`docs/adr/0151-subscriber-reference-invariant.md`,
[ADR-0020](adr/0020-content-visibility-and-subscription-model.md)). Defaulting
is a hierarchy of closed `DefaultAudience::{Public, Subscribers, Private}`
values. The operator-owned **Site Default Audience** is the instance fallback;
an optional author-owned **User Default Audience** overrides it; the **Effective
Default Audience** is the resolved value used by web and AtomPub creation when
no audience is explicit. Neither stored default admits a per-author `Named`
target, whose independent lifecycle could silently invalidate or change a
default, and neither mutates existing Posts. The resolved value widens to
`AudienceTarget` only at per-Post boundaries
([hierarchical Default Audience](adr/0212-hierarchical-default-audience.md)). A
web or AtomPub update that states no audience, structurally or in an Org header,
preserves the Post's current targets. Storage resolves that omission under the
Post's mutation lock, so it cannot undo a concurrent narrowing.

**Local Post lifecycle.** A Post row is durable canonical identity and latest
state. Storage treats every meaningful top-level content, tag, audience, media,
publication, unpublication, and soft-delete mutation as one atomic operation: it
locks and canonically compares the complete desired state, then captures exactly
one immutable full prior-state **Post Revision** and its tag, audience, and
media children before applying the change. Scalar snapshots contain authored
source and format, rendered body HTML, authored and rendered title, slug,
summary, immutable creation time, prior modification time, and
publication/deletion timestamps; child values are copied rather than linked to
mutable tag or audience lookup rows. A semantic no-op writes neither a Revision
nor an updated timestamp. Creation is revision-free because it has no prior
state ([ADR-0136](adr/0136-local-post-lifecycle.md)). The original version-1
bounded, checkpointed highlighting refresh remains a distinct
**presentation-only** transition over current active Org and Markdown
projections: changed HTML, derived Media references and affected public-feed
events commit together after a CAS on current source/format/rendered bytes and
active status. Migration `0049` leaves its checkpoint untouched; its queued
offline rebuild covers every current Post instead of restarting the bounded
pass. Byte-equal rows enqueue no duplicate events. Both paths preserve
timestamps, AtomPub Member content ETags, native source and every historical
Post Revision; Deleted and HTML-format Posts are skipped by the bounded pass but
may have changed current derivatives rebuilt by the offline operation. Any
unfinished version-1 pass resumes before the new server accepts traffic, and
old-version writers must be drained first
([host code-block highlighting and projection refresh](adr/0221-host-code-block-highlighting-and-projection-refresh.md);
[catalog-wide code token quality and repeatable projection refresh](adr/0216-catalog-code-token-quality-and-refresh.md)).
Media referenced by an owner's retained current Post or revision participates in
the ordinary reference guard, including Deleted Posts; web force is the explicit
override and may knowingly delete the final Media Record, breaking retained
history. This does not make foreign/unknown/legacy global safety overridable,
and qualifying cross-user references use independent records rather than pinning
the owner's record. A Media Record survives removal of its references and Post
deletion until explicit owner deletion
([per-user Media Record policy](adr/0183-per-user-media-records-from-local-post-references.md)).

Revision records have no product mutators: only top-level Post mutation and
whole-store backup/restore write them. Authenticated owners can list global
history and a Post's history, including a Deleted Post, and inspect an exact
complete snapshot; unauthenticated callers are rejected at the authentication
boundary and non-owner requests are masked as absent. Both lists use
newest-first immutable Revision-ID keyset pagination with bounded overfetch and
opaque cursors. History is not a revert mechanism.

Soft deletion stamps and retains the Post, all revisions, and child
relationships indefinitely while excluding the current Post from active web
reads, Syndication Feeds, and AtomPub Collections. Active permalink and
syndicated-item identity can be reused by a later Post, with accepted
feed-reader conflation; restore is not promised. There is no product purge. A
future purge must decide the combined Post, Revision, media, and child erasure
policy ([ADR-0136](adr/0136-local-post-lifecycle.md)). ADR-0009 continues to
govern consumed content rather than these local rows.

Cross-cutting values are validated newtypes whose `FromStr` is the single
chokepoint: `Username`, `Slug`, and `Tag` live in `common`; `Password` lives in
host`. Tagging is keyed on the `Tag` slug (`PostTag`, `post_tag_diff`in`storage/src/posts/tags.rs`).

**Post-shaped wire types are named for the content weight they carry**, not for
the transaction that produced them
([ADR-0097](adr/0097-post-dto-content-weight-axis.md)). Three tiers: metadata
only (`UnpublishedPost`, `web/src/posts/api.rs:103`), plus the rendered form
(`RenderedPost`, `common/src/seed.rs:39`), plus the authored source
(`AuthoredPost`, `:108`, which _nests_ a `RenderedPost` and adds `PostBody` +
`PostFormat`). `SavedPost` (`web/src/posts/api.rs`) remains the shared
identity/publication core. Update, publish, and unpublish return it directly;
create returns `ClassifiedSavedPost`, which nests that core and adds only the
server request-clock publication classification needed by the creation result
([classified save response](adr/0186-classified-saved-post-for-creation.md)).
This amends ADR-0097's former one-type-for-four-mutations statement while
retaining its content-oriented naming and shared-core-plus-extension rule.
`AuthoredPostSnapshot` applies the same extension rule to reads: it nests
`AuthoredPost` and adds the server fetch instant used by the editor and
permalink to classify lifecycle state without consulting a browser clock.
Merging two types is viable only _within_ a tier — a cross-tier union ships the
heavier payload to consumers of the lighter one — and structural overlap alone
does not justify it; the discriminator is whether the code converts between
them.

**Web Post timelines paginate by order-bound keyset cursor, not offset**
([ADR-0004](adr/0004-pagination-strategy.md),
[web Post timeline ordering](adr/0190-web-post-timeline-ordering.md)). Their
opaque `PostCursor` (`storage/src/posts/cursors.rs`) carries publication time
plus stable Post ID and the selected Newest/Oldest direction; the query uses the
same pair descending for Newest and ascending for Oldest. A listing returns
`next_cursor` exactly when another page exists (`web/src/posts/api.rs:117,425`).
`CollectionCursor` (`updated_at` + `post_id`) remains separate for the
editor-facing AtomPub Collection. `PageSize` (`common/src/pagination.rs:29`) is
clamped 1..=50 with a default of 50. The offset type `PageOffset` (`:62`) exists
only for the media listing, where the reader may skip.

### Committed direction

Nothing below is built. **There is no ingestion tier**: all 25 migrations
(`storage/migrations/{sqlite,postgres}/`) are publishing-side, and no table
holds fetched remote content.

- **Unified content model for ingested content**
  ([ADR-0005](adr/0005-unified-content-model.md)): a consumed protocol item is
  to be stored twice at write time — the raw payload unaltered as the source of
  truth, plus a normalized processed form (core fields + a protocol-specific
  extension blob) that the API and UI read, so logic changes can be applied
  retrospectively by re-processing the raw payloads.
- **High-fidelity retention for inbound changes**
  ([ADR-0009](adr/0009-edit-delete-policy.md)): a received update stores the
  revised item as a new immutable revision alongside all prior versions, and an
  inbound delete may hide content from active views but never purges it. None of
  this exists. ADR-0009 speaks only of consumed content — "for followed
  sources", "when an update is received" — so the local `post_revisions`
  snapshot above implements nothing it decided, despite the resemblance.
- **Sanitization of foreign HTML** on arrival
  ([ADR-0079](adr/0079-rendered-html-sanitization.md)):
  `common::render::sanitize` establishes the invariant on the host; no inbound
  producer exists yet.
- **Visibility Layers B/C**
  ([ADR-0020](adr/0020-content-visibility-and-subscription-model.md)):
  federation/email delivery channels and authenticated browsing for non-local
  visitors; only Layer A (`local` channel) is built.
- **Domain-value newtype convention**
  ([ADR-0063](adr/0063-domain-value-newtype-convention.md)): a criterion for
  when a value earns a newtype plus a generated standard trailer
  (`StrNewtype`/`IdNewtype` in `macros/`, shipped #413); adoption is still
  rolling out (#17, #14).

## Protocols (AtomPub, feeds, WebSub)

Every protocol leg that exists today is **outbound**: public syndication feeds,
an authenticated AtomPub (RFC 5023) editing interface, and publisher-side WebSub
pings. Nothing is ingested. The feed and the AtomPub Collection are two
deliberately separate serializers, told apart by endpoint and never by
user-agent sniffing ([ADR-0015](adr/0015-atompub-serialization-surfaces.md)).

Every URL that crosses a protocol boundary carries a **role** in its type —
`FeedUrl`, `HubUrl`, `CanonicalUrl`, `ServiceDocUrl`, `HomepageUrl`,
`PermalinkUrl`, … , each a `TaggedUrl<Role>` alias
([ADR-0112](adr/0112-role-tagged-site-urls.md)). This is what stops two adjacent
same-typed URLs being transposed: `send_publish(guard, hub, feed)`,
`render_rsd_document(service, homepage)`, and the `FeedMetadata`
`canonical_url`/`self_url`/`hub_url` fields were all live hazards before the
roles existed.

### Syndication feeds

Public read-only feeds serve arbitrary feed readers, so every item carries the
post's `rendered_html` — Atom `type="html"` and the RSS/JSON Feed equivalents
([ADR-0015](adr/0015-atompub-serialization-surfaces.md)). Each item also carries
its Copyright Declaration independently of authored and rendered Post content:
Atom uses native rights and license fields, RSS uses namespaced item fields, and
JSON Feed uses a `_jaunder` item extension. AtomPub remains unchanged. A User
Content License or Display Name mutation atomically enqueues the regeneration of
every affected Site, Site Tag, User, and User Tag feed; enqueue failure fails
the same mutation, and the existing publisher generation gate regenerates those
representations before duplicate-safe, at-least-once WebSub publication
([user-wide current Content Rights decision](adr/0206-user-wide-current-content-rights.md)).
Titled Atom entries use the persisted Rendered Title as an HTML text construct;
RSS and JSON Feed use an `ammonia`-stripped, `html-escape`-decoded plain-text
projection so secondary Markdown, Org, or HTML syntax never leaks into their
plain-text title fields. AtomPub, slugs, and document metadata continue to use
the authored title
([persisted Rendered Title decision](adr/0204-persist-inline-rendered-post-titles.md)).
Atom `<summary>` and JSON Feed `summary` carry the authored summary when
present, otherwise the host-owned rendered-body fallback; RSS descriptions and
complete rendered bodies remain unchanged. The CSR-reached `common::feed`
grammar is exactly `FeedFormat`, `FeedSurface`, and `canonicalize`; the
remaining Syndication Feed types and qualified rendering operations live in
`host`. `server/src/feed/handlers.rs` serves the cached bytes.
`regenerate::regenerate_current` (`server/src/feed/regenerate.rs`) rebuilds them
for both a cache miss on read and a regeneration Job, rendering again when the
publisher changed during the render. Scheduled posts reach feeds through
`FeedWorker::go_live_pass` (`server/src/feed/worker.rs`): both the steady-state
`(last_tick, now]` pass and feed-relative restart catch-up enqueue the
regeneration of feeds for only non-deleted Public Posts after their publication
time becomes due
([ADR-0027](adr/0027-scheduled-publishing-time-gated-visibility.md)).

**Accepted membership.** Cached membership applies anonymous/Public eligibility
before ranking, then selects the union of the first `feeds.min_items` Posts and
all Posts at or newer than the inclusive `feeds.min_days` cutoff, ordered by
`published_at DESC, post_id DESC`. Defaults are 20 Posts and 30 fixed 24-hour
UTC days. The window is exact when regenerated, not continuously as time passes.
A successful setting mutation is to durably invalidate all cached feeds before
returning; checked overlarge ages mean all history, while corrupt stored values
are errors
([Syndication Feed hybrid-window decision](adr/0139-syndication-feed-hybrid-window.md)).
[Setting activation, arithmetic, and corrupted values](https://github.com/jaunder-org/jaunder/issues/1053)
remain implementation debt.

**Accepted validation.** Each cached representation carries a strong,
deterministic ETag derived from every ordered serializer input, its serializer
revision, and the selected persisted whole-second representation-modification
time. The cache stores the semantic-input fingerprint alongside the body, ETag,
representation-modification time, and `generated_at`. Its generation-fenced
atomic write preserves the stored body, ETag, and representation-modification
time when the fingerprint matches, while advancing `generated_at`; a changed
fingerprint installs the new representation identity. `Last-Modified` is the
persisted representation-modification time. `If-None-Match` uses RFC 9110 weak
comparison, lists, and wildcard, and takes precedence over `If-Modified-Since`;
matching GET/HEAD returns 304 without a body or `Content-Type`, and nonmatching
GET returns a body while nonmatching HEAD returns GET-equivalent headers without
one. Current validators and cache metadata accompany 304.
`Cache-Control: public, max-age=300` is a downstream revalidation policy, not a
regeneration promise
([Syndication Feed HTTP-validation decision](adr/0138-syndication-feed-http-validation.md)).

The Atom feed document is built by upstream `atom_syndication` through the
host-owned Syndication Feed renderer; RSS goes through the `rss` crate the same
way ([ADR-0089](adr/0089-upstream-atom-document-io.md)). The renderer's public
time seams use domain or Jiff types. `atom_syndication` and `rss` may still
bring Chrono transitively through their upstream models; their Chrono-backed
values convert at the protocol adapter and do not define a first-party time seam
([Jiff time model](adr/0182-jiff-time-model.md)).

The authenticated Collection (`server/src/atompub/router.rs:16-33`:
`/atompub/service`, the per-user post collection and member routes, the media
collection and its `{sha}/{filename}` members) serves editing clients — MarsEdit
and the Emacs front-end — authenticating with HTTP Basic app passwords validated
through the ordinary session-token path
([ADR-0014](adr/0014-atompub-authentication.md); details in the auth section).
The same router serves the RSD autodiscovery document at `/~{username}/rsd.xml`
(`server/src/atompub/rsd.rs`), which is how MarsEdit finds the service document.
Unlike the syndication feed, the Collection serializes each post in its native
source form, so a `GET` round-trips losslessly through `PUT`
([ADR-0015](adr/0015-atompub-serialization-surfaces.md)).

Format travels in the standard `atom:content` `type` attribute as a media type
([ADR-0023](adr/0023-atompub-jaunder-wire-extensions.md)): Org is `text/org`,
Markdown is `text/markdown`, Html is the `html` token. Reading is lenient — a
bare `text`, an unrecognized type, or an absent one falls back to the account
`default_post_format`, and `xhtml`/`text/html` defensively map to Html. The
whole policy is the `format_wire` seam: two private pure functions in the
host-owned AtomPub mapping, `format_to_wire` and `wire_to_format`. Only the
namespace and `j:slug` definitions they consume move with the rest of AtomPub;
the behavior remains one-line reversible.

For `text/org` entries, AtomPub create and update use that same full-block
metadata interpretation and canonical metadata-free body as every other Org
ingress; Atom elements remain structured input, not a competing canonical
representation. In particular, explicit Atom metadata wins over a header and the
header can supply only its absence. The authoritative invariant is
[server-side Org metadata block canonicalization](adr/0155-server-side-org-metadata-block.md).

Jaunder wire extensions ride the namespace `https://jaunder.org/ns/atompub`.
Every Entry carries the read-only `j:slug` — drafts and scheduled included,
incoming values ignored — and the Service Document advertises the version-1
format, slug, audience, `timezone`, and `member-etag` capabilities
([ADR-0023](adr/0023-atompub-jaunder-wire-extensions.md)). `j:timezone` carries
the Post's latest editing zone; the independent Atom `<published>` value remains
its absolute instant. Explicit transport timezone wins over a recognized named
`JAUNDER_DATE_TZ` in raw Org; absent transport, valid named header input may
supply it. Omitted timezone means UTC on create and preservation on update,
while an explicitly empty or invalid value rejects
([publication timezone decision](adr/0243-post-publication-timezone.md)).
Browser and Emacs authored capture prefer supported named zones. Without one,
only the current device's exact whole-hour UTC offset within ±12 inclusive may
select a supported POSIX-sign-reversed `Etc/GMT` name (zero: `Etc/GMT`), with a
visible inferred-fixed-offset warning disclaiming regional/DST identity.
Missing, fractional, out-of-range or unsupported offset capture uses explicit
UTC and a distinct warning, never rounding. This is client capture only, not
server inference or a change to the absolute publication instant. The Service
Document binds the `atom` prefix to the Atom namespace for its
workspace/collection titles and categories, so its existing markup is
namespace-valid. Authenticated Collection Entries additionally carry read-only
`j:etag`, the exact strong validator of their Member resource computed from Post
content and its complete audience set, rather than the Collection page's
validator. The service document advertises `member-etag`; extension-aware
consumers can classify Posts without one Member request per match and fall back
to Member reads for absent or invalid metadata
([Collection Member ETags](adr/0209-atompub-collection-member-etags.md)).

Repeated text-valued `j:audience` elements carry the complete target set as
canonical `public`, `subscribers`, `private`, or `named:<id>` tokens. Public,
Subscribers, and Named targets compose by union and remain represented even when
Public dominates effective visibility; Private represents the empty set and
stands alone. Incoming Atom audience is structured presence and wins as one
complete set over Org-header audience; when neither supplies one, the omission
rules in the [Content model](#content-model) apply. Responses order Public, then
Subscribers, then Named IDs ascending, and the same projection enters the strong
Member ETag. Only the Jaunder namespace, supported version `1`, and `audience`
feature token together advertise support, and an explicit-audience client
refuses mutation without them
([AtomPub Post audience round-trip](adr/0207-atompub-post-audience-round-trip.md)).

`CollectionDecl::accept` models Service Document discovery ranges with the
closed `CollectionAccept` type, separately from concrete uploaded-media
`common::media::ContentType` values. The Posts Collection advertises exactly
`application/atom+xml;type=entry`; when the proposed site-wide
[Media Upload Capability](adr/0176-media-upload-capability-is-site-wide.md) is
enabled, the Media Collection advertises exactly `*/*`, and when disabled the
Service Document omits that collection. The wildcard therefore exists only at
the AtomPub discovery boundary and can never enter media request parsing or
storage. Direct collection requests still reach the manager's authoritative
capability check.

Atom document I/O remains upstream's, not ours
([ADR-0089](adr/0089-upstream-atom-document-io.md)): parsing is
`Entry::from_str` at the host call site and serialization is `Entry::write_to` /
`Feed::write_to`. The
[proposed temporary Atom namespace-fork decision](adr/0172-temporary-atom-namespace-fork.md)
qualifies ADR-0089's registry-only state without rewriting the accepted ADR.
`jaunder-org/atom` supplies the complete breaking `atom_syndication` 0.13.0
model at exact revision `921118c311d2117956d86e25052918e7c549ef00` until
upstream releases the same complete namespace-aware public API and behavior. It
provides Entry, Feed, and Source parity; represents element and attribute
identity as namespace URI plus local name with source prefixes only as
preferred-prefix serialization metadata; preserves namespace-qualified
attributes, ordered mixed content and duplicate children, default namespaces,
and nested rebinding; and rejects unbound prefixes. Thus upstream still owns
Atom serialization, including Jaunder's `app:control/app:draft` and `j:slug`
extensions, without turning an element-scoped `xmlns:` declaration into an
ordinary attribute.

The user reviewed and accepted that revision, closed fork PR #1, and will open
the upstream pull request from its branch. Jaunder pins the exact commit
directly through Cargo `[patch.crates-io]`; it does not depend on a fork
pull-request merge. The same source is a `flake = false` input and is vendored
by the atom-only crane `overrideVendorGitCheckout` for hermetic Nix builds. The
existing `jaunder-org` cargo-deny source allowance remains shared with the live
lettre fork and is neither removed nor duplicated. Upstream submission, landing,
and release remain user-owned and outside this cycle. Only after upstream
releases that same complete namespace-aware API and behavior does Jaunder remove
the atom-only Cargo patch, flake input, and crane vendoring machinery together
and archive the fork. This is not a revival of the **superseded**
[ADR-0043](adr/0043-quick-xml-fork-patch.md) two-crate advisory bridge: `rss`
remains a registry dependency, `quick-xml` remains a direct host dependency for
non-Atom Service Document, RSD, and shared XML helpers, and lettre's separately
pinned revision is governed on its own
([lettre fork for the QUIT timeout](adr/0289-lettre-fork-for-the-quit-timeout.md)).
`CONTEXT.md` remains unchanged because no domain vocabulary changes.

Applicable Collections declare open-set `app:categories` terms with `fixed="no"`
in the Service Document. Jaunder does not advertise `app:categories href` or
serve an out-of-line Categories Document
([ADR-0157](adr/0157-inline-only-atompub-category-discovery.md)).

**Accepted publisher target.** Publisher-side WebSub is to cover every Site,
User, Site Tag, and User Tag Syndication Feed URL in RSS, Atom, and JSON. One
optional site-wide hub is advertised in each representation; a **WebSub Publish
Ping** names that exact URL as its topic and carries no content. The trigger is
a protocol-independent change to at least one concrete public feed
representation. A Post mutation and the regeneration of its affected feeds
commit together as a transactional outbox; the regenerated cache is committed
before duplicate-safe, at-least-once remote publication. Hub configuration
changes use a coherent snapshot and durable generation, atomically invalidating
every cached feed on an actual normalized change. A kernel-backed publisher gate
serializes the final cache-commit/publish region with configuration mutation,
without holding a database transaction across rendering or HTTP
([publisher-side WebSub decision](adr/0137-publisher-side-websub.md),
[publisher generation gate](adr/0173-publisher-generation-gate.md)).

**Producers.** Web and AtomPub mutations converge on storage-owned create,
update, publish, unpublish, and soft-delete services. Those services classify
the locked old and new anonymous/Public projection, derive the union of affected
Site, User, Site Tag, and User Tag paths in every format, and enqueue their
`feed.regenerate` Jobs in the Post mutation's `WriteScope` transaction through
`feed_jobs::enqueue_regenerations`. Profile and licence changes, the bounded
Post projection refresh and the rendered-post code migration enqueue
regenerations the same way, each in its own transaction. The feed worker
enqueues only what no write announces: its startup catch-up and its go-live
pass, in chunks of 256 paths. The two kinds, `feed.regenerate` and
`feed.publish`, are in `storage/src/feed_jobs.rs`; each is keyed by its feed
path and never expires ([Background jobs](#background-jobs)).

**Regeneration** (`server/src/job_queue/feed/regeneration.rs`). The handler
reads a publisher snapshot and renders the feed with neither the gate nor a
transaction held. It then takes the gate and, in one short write scope of its
own, commits the cache fenced by the snapshot's generation and, when the
snapshot has a hub, enqueues the feed's `feed.publish` in the same transaction.
A hubless regeneration completes without enqueuing anything. A stale generation
releases the gate and renders again within the same attempt, through
`regenerate::regenerate_current`, the loop the read path's cache-miss render
uses too.

**Publication** (`server/src/job_queue/feed/publication.rs`). The handler reads
the snapshot and the cached feed; a missing cache entry enqueues a regeneration
instead. It then takes the gate and checks the generation; a stale one also
enqueues a regeneration instead. With no hub now, it completes and counts
`no_hub`; with no base URL, it fails as `missing_base_url` and is retried, since
an operator can set one. Otherwise it pings the composed public feed URL while
holding the gate. A refusal for good, such as 410, dead-letters the Job at once
with a diagnostic naming the hub's status. A transport failure, timeout, 408,
429 or 5xx is retried; a hub's `Retry-After`, capped at 24 hours by the client,
replaces the next wait.

**The gate is enforced by the guard's API.** Every ping takes the guard:
`WebSubClient::send_publish` (`server/src/websub/contract.rs`) has a
`&PublisherFinalizationGuard` parameter, so no ping in the server compiles
without the gate held, and a compile-fail doctest there shows a call without the
guard does not compile. The fenced cache commit in the caller's transaction is
the guard's own method, `PublisherFinalizationGuard::commit_cache_in`, its only
route in the server API. Each handler takes the gate after its reads and before
any transaction of its own, and holds it through the commit or the ping it
guards ([publisher generation gate](adr/0173-publisher-generation-gate.md)). The
guarantee covers the server API, not storage: `storage::PublisherStorage`, which
performs the fenced commit, stays public. `HttpWebSubClient` runs in production;
noop and file-capture implementations back tests.

**Retries and keys.** Regeneration has seven attempts over about six and a half
hours, and publication ten over about three days. A newer enqueue for a feed
replaces its pending Job in place, keeping that Job's wait and resetting its
attempts. So while a feed's Job backs off, a new change waits out the backoff,
up to 2 hours for regeneration and up to 24 hours for publication, and a feed
that keeps changing while it keeps failing never becomes a dead letter. A crash
after a handler's write and before its completion runs the Job again, which can
repeat a ping
([publisher-side WebSub decision](adr/0137-publisher-side-websub.md)).

**Recovery.** The WebSub page (`/admin/websub`) lists the two feed kinds' dead
letters newest first, with each one's kind and the feed path it is keyed by,
which is public. Its redrive accepts only feed-kind ids, checked in the redrive
statement itself, so a mail Job's id refuses the whole selection.
`jaunder job-queue dead-letters` covers the same dead letters from the command
line, without the feed path. Feed dead letters are kept and pruned as every job
dead letter is, under the
[bounded transient-data retention decision](adr/0167-bounded-transient-data-retention.md),
which does not apply to `feed_cache`.

### Committed direction — inbound federation

[ADR-0010](adr/0010-protocol-integration.md) commits Jaunder to becoming a
unified reader across ActivityPub, AT Protocol, and web feeds: push-first
delivery (ActivityPub inbox, WebSub subscriptions, AT Jetstream), adaptive
polling as the fallback, everything normalized into the unified content model
([ADR-0005](adr/0005-unified-content-model.md)).

**None of it is built.** There is no ActivityPub inbox, no Jetstream consumer,
no polling scheduler, and no fetcher; all 25 migrations per backend
(`storage/migrations/{sqlite,postgres}/`) are publishing-side, with no table for
fetched content. Inbound RSS/Atom ingestion is the first slice (issue #282),
with WebSub subscription (#921), ActivityPub (#287), and adaptive polling (#920)
sequenced behind it. Read every sentence in this subsection as intent, not as
description.

## Authentication

Jaunder authenticates over three transports that all resolve to one credential
system: **session cookies** for the web frontend and **Bearer tokens** for API
clients ([ADR-0007](adr/0007-auth-mechanisms.md)), plus **HTTP Basic** carrying
app-specific passwords for AtomPub clients such as MarsEdit
([ADR-0014](adr/0014-atompub-authentication.md)). All three paths converge on
the `auth::User` axum extractor (`web/src/auth/server.rs`), which resolves
identity through the `SessionStorage` trait
([ADR-0007](adr/0007-auth-mechanisms.md)). Header parsing itself lives in the
target-agnostic `host::auth::resolve_credential` (`host/src/auth.rs`), pushed
below `web` as part of the thin-web-shell rollout
([#334](https://github.com/jaunder-org/jaunder/issues/334)).

Any `Authorization` header is authoritative explicit intent and is resolved
before the ambient `session=` cookie. Supported Bearer and Basic credentials
select their authenticated identity; malformed values, unsupported schemes,
failed token lookups, and Basic username mismatches reject without cookie
fallback. Only an absent header permits cookie authentication. After successful
Bearer or Basic authentication, a simultaneous session cookie is expired on the
response across Leptos and raw Axum routes. Optional-auth reads distinguish
absence from failure: absent or stale cookie-only credentials may remain
anonymous, while explicit-credential failures propagate
([explicit Authorization replaces ambient session state](adr/0132-explicit-authorization-replaces-session-cookie.md)).

Leptos server functions obtain the same identity via `require_auth()`
(`web/src/auth/server.rs`), which pulls request `Parts` from context and runs
the `auth::User` extractor; failures map to unauthorized/internal errors through
`auth::Rejection` ([ADR-0007](adr/0007-auth-mechanisms.md)). The operator-only
variant `require_operator()` layers the `is_operator` check on top and denies a
signed-in non-operator as `Forbidden`, not `Unauthorized`.

### Registration and invitations

Registration policy separates whether registration requires an invitation from
who may issue one. The four values and exact configuration spellings are
`Closed` / `closed` (registration and issuance disabled), `OperatorInvites` /
`operator_invites` (valid invitation required; operator issuance),
`MemberInvites` / `member_invites` (valid invitation required; any authenticated
user issuance), and `Open` / `open` (registration without consuming a supplied
invitation; issuance disabled). Absent or invalid configuration remains
`Closed`. The former `InviteOnly` / `invite_only` value is removed rather than
retained as an ambiguous compatibility spelling
([registration policy separates invitation authority](adr/0177-registration-policy-separates-invitation-authority.md)).

Invitation creation and listing enforce the policy at their web server
boundaries; the local `jaunder user-invite` command acts with operator authority
and issues only under an invitation policy. The `/invites` route and
authenticated navigation only project web authority. Under `MemberInvites`,
ordinary users may send a prospective user the existing invitation-link email
but cannot read the global invitation metadata ledger. Operators may list
invitations under either invitation policy, and the ledger never returns raw
invitation codes. `Closed` also blocks an otherwise valid outstanding
invitation, while `Open` leaves any supplied invitation unused. A web Invitation
and the [Job](#background-jobs) that mails its link are created in one
transaction.

`viewer_identity()` (`web/src/viewer.rs`) applies the optional-auth half of the
same rule for visibility-filtered reads: it returns a local viewer on successful
authentication, anonymous for absent or stale cookie-only credentials, and an
error for every failure attributable to a Bearer or Basic credential.

**Session establishment for the web client is cookie-only**
([ADR-0107](adr/0107-web-session-establishment-is-cookie-only.md)): a
`#[server]` fn on the auth path sets the `HttpOnly` `session` cookie and returns
**no session-token material** in its body. Concretely `register` returns `()`
(`web/src/registration/api.rs:59`) and `login` returns the complete advisory
`SessionUser` identity: the authenticated record's canonical `username` and
`is_operator`, not a credential (`web/src/auth/api.rs:54`). The one deliberate
exception is `create_app_password` (`web/src/sessions/api.rs:62`), which returns
the raw token because showing it once at creation is the whole point of an app
password — that endpoint establishes no browser session. **No web endpoint hands
the browser a bearer token** — though endpoints will still _accept_ one, as
logout does. No machine gate enforces the rule: it is held by
`assert_body_carries_no_token` (`server/tests/web/web_auth.rs:50`), which checks
the success body against the token recovered from `Set-Cookie`, called for
register (`:281`) and login (`:530`, `:564`)
([ADR-0107](adr/0107-web-session-establishment-is-cookie-only.md)). Two limits
worth knowing: it covers those two endpoints only, so a new auth `#[server]` fn
inherits no protection, and it is a substring check, so a re-encoded token would
pass.

### Credentials and sessions

#### Passkeys

A **Passkey** is an additive, discoverable WebAuthn browser credential. Every
account retains its password and may own multiple required-label Passkeys;
password registration, login, and reset remain independent paths. Enrollment and
deletion live on the Passkeys page, accept only the ambient cookie Session,
reject explicit Authorization without fallback, and require current-password
verification. Registration requires user verification, requests no attestation,
and admits synced and device-bound authenticators. Password reset keeps
Passkeys. Deleting one preserves the password-confirmed current browser Session
while atomically revoking every other Session for that User
([Passkeys are additive cookie-Session credentials](adr/0194-passkeys-are-additive-cookie-session-credentials.md)).

The login page keeps password login and adds an explicit account-discovering
Passkey action. Each User has a random stable WebAuthn user handle unrelated to
Username and UserId; the returned handle plus globally unique credential ID
selects the account without first soliciting a Username. Conditional UI,
username-first WebAuthn, and passkey enrollment during signup are absent. A
successful UV-required assertion updates the durable credential and creates the
same ordinary cookie-only Session as password login. Passkeys never authenticate
Bearer, Basic, or AtomPub traffic.

`host::passkey` is the sole relying-party adapter over the safe `Webauthn`
wrapper from the exact-revision 0.5.5 `jaunder-org/webauthn-rs` fork,
`feature/passkey-policy-apis` at `6d0acc73fbf4436b1ed853fa5c8a219dac304a8e`. The
fork adds opt-in resident-required/no-attestation registration, explicit
discoverable authentication with mediation omitted, and verified counter-anomaly
results; upstream defaults and cryptographic checks remain unchanged.
Application code does not call the unstable expert core. Remove the Cargo patch
and paired `deny.toml` rationale when an audited upstream release supplies
equivalent supported policy doors.

WebAuthn trust derives only from `site.base_url`: its exact origin, including
scheme and port, is the expected origin and its hostname is the RP ID. Request
headers cannot select either. Passkeys fail closed, with a clear unavailable
state, when the setting is absent or is not HTTPS, except for
browser-trustworthy `http` localhost-domain development. IP literals are not
valid RP IDs. While any Passkey exists, every configuration mutation must
preserve the canonical RP hostname: unsetting or changing it is rejected across
individual, aggregate, web, and CLI doors. The hostname guard deliberately
permits scheme and port changes. Multi-origin, wildcard-parent, related-origin,
and credential-migration behavior do not exist.

Registration and authentication ceremony state is database-backed,
purpose-bound, five-minute transient data excluded from backup and restore. It
binds the exact origin and RP ID current at start, which must still match
configuration at finish. The browser receives only a random opaque state handle
whose stored form is hashed; atomic claim permits one finish, and expiry is
authoritative independently of cleanup. Finish verifies ceremony type,
challenge, origin, RP ID hash, credential/account binding, signature, presence,
and required verification. Typed ceremony payloads carry protocol-required
material, but it never enters logs, metrics labels, public errors, Session
bodies, or the advisory local-storage marker.

Durable credentials and user handles are backup data under one SQLite/PostgreSQL
storage contract; ceremonies are not. Authentication persists mutable backup
properties and last use. A valid zero or non-monotonic counter remains usable
because synced authenticators make it a risk signal, but never lowers the stored
nonzero high-water mark; bounded PII-free telemetry records the anomaly.

- A session token is 32 cryptographically random bytes, base64url-encoded, and
  is minted already-digested by `host::token::generate_hashed`
  (`host/src/token.rs:64`, called at `storage/src/sessions.rs:160`): the raw
  token and its SHA-256 digest are returned together and only the digest is
  persisted, so the raw value is never stored. On the lookup side
  `host::token::hash` (`:53`) is the **sole** `RawToken → TokenHash` conversion
  (`storage/src/sessions.rs:219`, `password.rs:126`, `email.rs:162`). The
  neighbouring `host::token::generate` (`:28`) mints invite codes, not session
  tokens (`host/src/invite.rs:59` is its only caller). The two are distinct
  newtypes, `common::token::{RawToken, TokenHash}`
  ([#458](https://github.com/jaunder-org/jaunder/issues/458)), and `RawToken`
  carries `#[str_newtype(no_sqlx, no_ord)]` (`common/src/token.rs`) so
  `.bind(raw_token)` does not compile — that opt-out, not a lint, is what keeps
  a raw token out of a query. `RawToken`'s `Debug` is hand-written to redact the
  body ([ADR-0011](adr/0011-unified-observability.md)). The directional
  guarantee and the rejected stronger type-state design are recorded by
  [hash bearer-equivalent tokens before persistence](adr/0133-hash-bearer-tokens-before-persistence.md).
- An **App Password** is a labelled Session with durable `Machine` kind;
  password login, registration and Passkey sign-in create `Browser` Sessions.
  Existing rows carry `Unknown` kind, never inferred from labels or transport.
  The additive kind column preserves token interchangeability across transports
  ([ADR-0014](adr/0014-atompub-authentication.md)); it selects lifecycle policy,
  not authorization. Machine and Unknown Sessions remain non-expiring. Browser
  Sessions expire when `last_used_at <= now - 2_592_000 seconds`. Authentication
  samples one fresh UTC operation time after acquiring the required lock (never
  at request entry), and serializes eligibility, conditional activity writes and
  revocation within the caller's write scope: SQLite holds `BEGIN IMMEDIATE`;
  PostgreSQL locks the Session row, including throttled reads. At least 60
  seconds must have elapsed before activity is persisted. A throttled request
  neither writes activity nor renews its cookie. Authentication succeeds only
  after the enclosing commit is acknowledged. `label` is a mandatory validated
  newtype, `common::session_label::SessionLabel` — browser logins auto-generate
  a User-Agent/host label, app passwords carry a user-supplied name. Revocation
  is deleting the session in the Sessions UI
  ([ADR-0014](adr/0014-atompub-authentication.md)).

The
[Browser Session lifecycle decision](adr/0229-persistent-browser-session-lifecycle.md)
qualifies the Session exclusion in
[bounded transient-data retention](adr/0167-bounded-transient-data-retention.md).
Machine and Unknown Sessions and App Passwords remain outside cleanup. Expired
typed Browser Sessions are drained in the existing startup/daily transient pass,
with one explicit UTC cutoff and at most 500 rows per statement, releasing locks
between batches without a global transaction. A separately reported, PII- and
secret-free Session-domain failure leaves completed batches intact; other
domains continue and the next pass retries. Semantic expiry remains
authoritative independently of deletion. Other expiring credentials remain
retained for 24 hours after expiry, while a consumed credential is
cleanup-eligible immediately.

- A token for user X reaches only `/atompub/X/*`. The enforcer is
  `server::atompub::require_user_match` (`server/src/atompub/guards.rs:13`),
  which returns 403 on mismatch and guards every per-user route — directly at
  `posts.rs:135,313` and `media.rs:85,152,181`, and through `owned_post`
  (`posts.rs:227`) at `:253,282,435`. It applies whichever credential was used
  ([ADR-0014](adr/0014-atompub-authentication.md)). Separately, on the Basic
  path `verify_basic_username` (`web/src/auth/server.rs:202`) ties the supplied
  username to the resolved session's user; cookie and Bearer requests pass
  `expected: None` and skip that check, which is why the route guard rather than
  the credential check is what does the scoping. `/atompub/service`
  (`server/src/atompub/router.rs:17`) is authenticated but sits outside the
  per-user tree, and RSD is deliberately unauthenticated (`atompub/rsd.rs:22`).
  Basic sends the token on every request, so the TLS-terminating reverse proxy
  is load-bearing for AtomPub ([ADR-0014](adr/0014-atompub-authentication.md)).

Cookie management is layered:
`web::auth::server::{set_session_cookie, clear_session_cookie}` are Leptos
adapters over `host::auth`'s pure cookie header builders, which preserve
`session=<token>; HttpOnly; SameSite=Lax; Path=/` (plus `; Secure` when the
deployment's `CookieSettings` say HTTPS); clearing sets `Max-Age=0`. `HttpOnly`
keeps page JavaScript away from the credential — the protection ADR-0107 exists
to stop the response body from undoing — and `SameSite=Lax` is the XSRF
mitigation ADR-0007 lists among its decision drivers
([ADR-0007](adr/0007-auth-mechanisms.md),
[ADR-0107](adr/0107-web-session-establishment-is-cookie-only.md)).

New Browser Sessions receive persistent cookies only after acknowledged creation
commit. Successful cookie-authenticated use renews the same token only when its
activity write commits with acknowledgement. `Expires` is the integer
Unix-second floor of committed `last_used_at + 2_592_000 seconds`; `Max-Age`
rounds the remaining duration down again at emission and is never positive
at/past that cutoff. An unacknowledged commit emits no cookie. Legacy Unknown
cookies retain their session-cookie behavior; Machine credentials and explicit
Authorization never renew ambient state. Handler-owned establishment or clearing
takes precedence over a request's ambient renewal, preserving logout and
retirement. The operation-time cutoff is not a commit-wall-clock lease: time
sampled after lock acquisition determines eligibility, while acknowledgement
determines whether its result may authenticate or emit a cookie.

Explicit-auth cookie retirement uses a request-scoped `SessionCookieRetirement`
marker set by `auth::User` only after Bearer/Basic token and username checks
succeed. Outer router middleware appends the expiry header, preserving any
`Set-Cookie` values already emitted by the handler
([explicit Authorization replaces ambient session state](adr/0132-explicit-authorization-replaces-session-cookie.md)).

### Password hashing

Passwords are hashed and verified with **Argon2id** at the crate-default
parameters (m=19456, t=2) by module-qualified `host::password` free functions
([ADR-0018](adr/0018-constant-time-authentication.md)). Test builds may enable
the `cheap-kdf` feature, which swaps in `Params::MIN_M_COST` with t=1 so the
suite is not dominated by KDF time; verification derives cost from the stored
PHC hash, so it needs no branch. The feature fails closed twice, at different
times:

- **Compile time** —
  `#[cfg(all(feature = "cheap-kdf", not(debug_assertions)))] compile_error!`
  (`host/src/lib.rs`). The guard keys on `debug_assertions`, so an _optimized_
  build carrying the feature fails to build rather than producing a weak-hashing
  artifact; ordinary test builds are unaffected.
- **Startup** — `server/src/main.rs` reads `host::CHEAP_KDF_ENABLED` and, if
  set, prints a `FATAL:` line and exits before CLI parsing. This catches the
  debug-build-in-production case the compile-time guard lets through.

The dependency isolation and both complementary guards are the
[test-only cheap KDF fail-closed policy](adr/0131-test-only-cheap-kdf-fails-closed.md).

### Timing discipline: the entropy dividing line

Two deliberate, opposite orderings govern when the expensive Argon2 work runs,
split by the **entropy of the value being validated**:

- **Enumerable identifier (username): equalize timing.**
  `UserStorage::authenticate` (`storage/src/users.rs:304`) performs an Argon2
  verification against a fixed dummy hash (`dummy_password_hash()`,
  `storage/src/helpers.rs:424` — computed once via `OnceLock` through the real
  module-qualified `host::password` hash free function so it carries production
  parameters, with a hardcoded valid-hash fallback so initialization is
  infallible) before returning `InvalidCredentials`
  (`storage/src/users.rs:350`), closing the username-enumeration timing oracle.
  **Durable invariant: the absent-user path MUST keep this equalizing
  verification** — do not remove it as a "fast path" and preserve it through any
  refactor. The backend dedup is already done: `authenticate` is a single
  generic `UserStore<DB: Backend>` impl (`storage/src/users.rs:212`), so SQLite
  and Postgres cannot drift apart here
  ([ADR-0018](adr/0018-constant-time-authentication.md),
  [ADR-0114](adr/0114-absent-user-timing-equalization.md)). Verify cost is
  derived from the hash string's encoded params, so the dummy hash only
  equalizes if its parameters match a real hash's — asserted by
  `dummy_password_hash_matches_real_hash_parameters`
  (`storage/src/helpers.rs:848`). The fallback constant must likewise be a
  well-formed hash, since a fast `Err` would reintroduce the oracle; it carries
  _production_ parameters, so under a `cheap-kdf` build its parity is not exact
  and no parity test asserts it — an accepted limitation of hard-coding, and why
  the fallback is a last resort
  ([ADR-0114](adr/0114-absent-user-timing-equalization.md)).
- **High-entropy secret (invite code, reset token): cheap-reject first.**
  Storage-owned account mutations compose the rows' primitive traits inside the
  caller-owned `WriteScope`: `account_mutations::register_with_invite` prechecks
  and conditionally claims through `InviteStorage`, with
  `UserStorage::create_user` between those operations; and
  `account_mutations::confirm_password_reset` claims through
  `PasswordResetStorage::use_password_reset`, then calls
  `UserStorage::set_password` and `SessionStorage::revoke_all_for_user`.
  Registration validates the invite with a cheap lookup before hashing, creates
  the user, and then conditionally claims the invite so a concurrent PostgreSQL
  loser rolls back its inserted user. Password reset atomically claims the reset
  token before hashing the new password — it originally hashed first, which
  ADR-0022 recorded as a violation and
  [#60](https://github.com/jaunder-org/jaunder/issues/60) fixed. A ~256-bit
  secret admits no useful timing oracle, and hashing first would turn
  bogus-secret requests into a CPU-exhaustion amplifier while destroying invite
  issuance as a throttle
  ([ADR-0022](adr/0022-validate-before-expensive-work.md)).

The
[bounded transient-data retention decision](adr/0167-bounded-transient-data-retention.md)
governs retention after a credential enters its terminal state; it does not
alter the cheap-reject and atomic-claim security properties above.

Do not apply the equalizing-dummy-hash rule to high-entropy-secret paths, or
cheap-reject to enumerable identifiers — each ADR carries the scope boundary to
the other ([ADR-0018](adr/0018-constant-time-authentication.md),
[ADR-0022](adr/0022-validate-before-expensive-work.md)).

### Username boundary

Usernames are a validated domain newtype, `common::username::Username` (an
exemplar of the [ADR-0063](adr/0063-domain-value-newtype-convention.md)
convention): `FromStr` lowercases the input and rejects anything not matching
`[a-z0-9_-]+` (`common/src/username.rs`), and the serde bridge routes wire
(de)serialization through the same validation, so interior code only ever sees
canonical lowercase usernames. The parser is the **only** place this happens:
server-side entry points do not pre-lowercase. The redundant `.to_lowercase()`
calls that once preceded `Username::from_str` fell out of the typed-wire-arg
work — login under [#414](https://github.com/jaunder-org/jaunder/issues/414),
registration and forgot-password under
[#407](https://github.com/jaunder-org/jaunder/issues/407);
[#67](https://github.com/jaunder-org/jaunder/issues/67) had identified the
redundancy and was later closed as already resolved. What remains is a
client-side convenience — the login and registration forms lowercase live input
for display, not for validation.

The canonical value is stored, compared, serialized, displayed, and used in
URLs. Direct equality is therefore case-insensitive in effect:
`verify_basic_username` compares two already-canonical `Username` values, so an
app-password client may vary ASCII case without changing identity. Unicode and
case-preserving username identities are deliberately excluded
([lowercase-canonical usernames](adr/0134-lowercase-canonical-usernames.md)).

### Password-reset request boundary

The direct-entry `/forgot-password` form has one `Username or email` control.
Its typed password-reset identifier classifies input containing `@` as Email and
all other input as Username. Username parsing retains its lowercase canonical
boundary; Email parsing lowercases only the DNS domain and preserves the local
part, so the form never lowercases raw input.

Every structurally valid request receives the same neutral confirmation, whether
or not it matches an eligible account. The request reads no account: it enqueues
one `mail.password_reset_request` [Job](#background-jobs) carrying the
identifier, in a write scope of its own, and answers once it commits. So a
request answered is never lost to a crash. A failed write answers with an
internal error, and an unacknowledged commit answers as a success; neither
depends on an account. Every admitted request therefore takes the write lock and
stores the identifier as submitted, including one that names nobody, until its
Job finishes or dies, and in any backup taken meanwhile. A request Job that
fails for good is kept as a Retriable Job only until its hour is up; then a
claim deletes it and logs it, identifier included, as `job.dead`
([dead and retriable Jobs](adr/0295-dead-and-retriable-jobs.md)). The Job is
keyed by the identifier, so repeated requests collapse while one is pending.

Before that write, the request takes a token from the process's one
`PasswordResetAdmission` limit (`web/src/password_reset/server.rs`, on the
shared `host::rate_limit::TokenBucket`): a burst of 30, then one more every two
seconds. With none left it answers 503 "Too many password-reset requests right
now. Try again in a few minutes." and writes nothing. The limit counts requests,
not whom they name, so a refusal says nothing about an account. It is reported
with the client error class, so a flood logs at DEBUG, and the
`jaunder.errors{kind=unavailable}` metric counts it. It bounds what a flood of
distinct identifiers adds to the shared job queue. It also means a flood, from
one source or many, can deny password reset to everyone until the limit refills;
other work is unaffected. The limit is per process, and its constants are not
configuration. Per-client banning belongs to the operator's fail2ban (#2304),
which reads the signal below from Caddy's access log
([ADR-0290](adr/0290-caddy-structured-log-files.md)).

**Signal contract.** Every request that reaches the endpoint, whether admitted,
refused or failed, carries the response header
`Jaunder-Signal: password-reset-request`. It is constant, so it tells the client
nothing. A request whose arguments fail to decode never reaches the endpoint,
carries no signal, and writes nothing.

The request's handler (`server/src/job_queue/mail/reset_request.rs`) looks the
identifier up and enqueues one `mail.password_reset` Job per selected User, all
of them or none, in a short write scope of its own. It reads no base URL, mints
no token and sends no mail. When no User is selected it writes nothing, the Job
completes, and it logs `password_reset.request.unmatched` with the `identifier`
as submitted and a `reason`: `no_account`, or `no_verified_address` when the
identifier names Users but none with a verified address. Only this event lets an
operator see who was asked for. Until
[#2301](https://github.com/jaunder-org/jaunder/issues/2301)'s admission limit,
how many such events are logged depends on unauthenticated input, and a password
typed into the identifier field is logged as submitted. A failed lookup or
enqueue, or a commit it cannot confirm, is retried on the mail schedule within
the request's hour. Running again while a User's mail is pending replaces it;
once that mail has been sent, a rerun sends another.

A Username selects its matching User if that User's address is verified. An
Email selects every User with that exact canonical Email whose address is
verified. Their Jobs are independent, so a token or mail failure for one
duplicate Email match does not stop the others. The existing reset-confirmation
boundary is unchanged: the emailed absolute link supplies a token, and
confirmation atomically claims that token, replaces the password, and revokes
the User's sessions.

## Web frontend

The web UI is Leptos ([ADR-0002](adr/0002-frontend-framework.md)), rendered
**client-side only** ([ADR-0040](adr/0040-web-rendering-leptos-csr.md)): no SSR,
no hydration, a UI-free server — no reactive page render in the request path,
which structurally eliminates the concurrent-SSR disposal class; server
rendering a reactive component to string is the prohibited trap door back. The
`web` crate does not enable `leptos/ssr`; the feature reaches the build only
because `leptos_axum` requires it (`web/Cargo.toml:53-64`), and shedding that
stack is tracked, not done.

Mounted CSR journey ownership lives in
[`docs/flows/README.md`](flows/README.md): it owns the only route graph. The
reviewed Playwright evidence map stays in
[`docs/coverage/csr-e2e-matrix.md`](coverage/csr-e2e-matrix.md), and the
`repository-docs flow-docs` check verifies the typed route, endpoint, and matrix
references between those two documents without duplicating either artifact here.

### Rendering model: projector + CSR client

The mechanism is "SSR the data, not the components"
([ADR-0041](adr/0041-public-projector-and-csr-client.md)). One non-reactive
**`PublicProjector`** (`server/src/projector/`) is the public-projection
orchestration seam. Its constructor declares exactly its `PostStorage`,
`UserStorage`, `ThemeStorage`, and `Shell` dependencies rather than accepting an
`AppState` or service bundle
([ADR-0016](adr/0016-dependency-injection-and-appstate.md)). Its closed
`PublicProjection` operation represents permalink, site timeline, profile,
site-tag, user-tag, and contextual Syndication Feed discovery projection; the
implementation is a leaf module, leaving `projector/mod.rs` as declaration and
explicit-re-export assembly
([ADR-0128](adr/0128-mod-rs-assembles-module-surface.md)).

Handlers retain soft route decoding and select an operation only after a valid
decode, so malformed public paths return the SPA shell instead of an
extractor-generated `400`. Each operation fetches as
`ViewerIdentity::Anonymous`, constructs its `PageSeed`, and resolves its
effective theme owner and route. Thus neither authentication, cookies, nor
viewer state affect projected bytes or cache identity. The projector's typed
outcome distinguishes a cacheable `PublicPresentation<PageSeed>`, a semantic
shell miss, and a boundary failure; its one response path renders and
cache-negotiates the document, including ETags and conditional requests, maps a
shell miss to the no-store SPA shell, and emits a boundary failure once before
returning the sanitized, non-cacheable `500`.

Failure policy remains route-specific within those operations: an absent
permalink is a shell miss, while its fetch/theme failures and all site-timeline
fetch/theme failures are boundaries. Profile and site-tag listing failures are
swallowed to the shell; an unknown valid profile is an empty cacheable
presentation with site fallback ownership, while user lookup and theme failures
remain boundaries. User-tag malformed paths, unknown users, and listing-stage
failures, including that fetch's user lookup, are swallowed to the shell; its
later theme-owner lookup and theme resolution remain boundaries. Successful
permalinks and user routes use author ownership, with the existing site
fallback; site timeline and site-tag use site ownership.

The server also accepts an inbound-only WordPress-compatible alias,
`GET /YYYY/MM/DD/slug`. Because date and slug identify a Post only within its
User, it searches anonymous-visible active Posts across all Users and redirects
only an exactly-one match with a same-origin `302` to that Post's canonical
`/~username/YYYY/MM/DD/slug`; the original query string is preserved unchanged
and the response is `Cache-Control: no-store`. A malformed, absent, or ambiguous
alias is the same no-store public SPA shell miss as an absent permalink. Jaunder
emits only canonical permalinks. The
[WordPress-compatible permalink alias decision](adr/0189-wordpress-compatible-permalink-alias.md),
recorded at `docs/adr/0189-wordpress-compatible-permalink-alias.md`, keeps
compatibility resolution at the HTTP boundary rather than adding a second
permalink identity.

The document is assembled from `web::app::render_head` / `render_shell`, which
compose pure per-vertical render functions rather than a central render module.
It embeds a `PageSeed` JSON blob (`id="jaunder-seed"`) that the CSR client reads
on boot, drops the projector-painted `#app` container, and mounts over; client
navigation continues through the `#[server]` data API. Reactive components
render their anonymous DOM through the same pure functions the projector uses,
so the CSR mount causes no reflow: flash-free by coincidence, not markup twins.

All public and authenticated web Post timelines share one URL-addressed ordering
contract ([web Post timeline ordering](adr/0190-web-post-timeline-ordering.md)):
Newest is canonical with no parameter, while `order=oldest` selects the reverse
publication-time/Post-ID order. Public projector operations resolve that order
from the URL and embed matching seed state, so a direct Oldest load is
projector-painted in Oldest order and remains coincident through CSR mount. The
choice is never viewer state; complete URLs distinguish cacheable
representations. A shared sort-direction icon button toggles the order, with an
accessible name and tooltip that expose both the active direction and action.

Public presentation carries one server-resolved `Theme` with its page seed in
`PublicPresentation<PageSeed>`. Aggregate routes use the typed site setting; an
author timeline, author tag, or permalink uses that author's optional typed
override and otherwise inherits the site setting. The projector serializes and
paints this same envelope before CSS paint, and public navigation replaces the
mounted theme with the destination envelope's value. It never reads viewer,
session, or browser state: identical route content and effective theme produce
the same representation bytes and cache identity, while a different effective
theme changes that representation.

### Custom public themes

The custom-theme architecture is governed by the accepted
[`css-package-public-themes` ADR](adr/0184-css-package-public-themes.md).

#### Bundled Theme Packages and protected application styling

The
[unified styling assets decision](adr/0235-unified-theme-and-application-assets.md)
is implemented through the same package validation, compilation, revision, and
presentation pipeline for system-managed bundled Studio, Terminal, and Reader.
Existing named selections follow the installed release. Bundled packages are
selectable but not editable/deletable through custom catalogs or charged to
custom-theme quotas. Protected application CSS is a system-only, non-selectable
role: it controls structure, private surfaces, and trusted controls, while
sharing theme content's installation, digest serving, eligibility, and
retention. Custom packages remain scoped and cannot acquire that authority. Home
loads only protected application styling, never the selected public Theme
Package.

#### Current custom-theme lifecycle

Theme authors keep the portable package source (`theme.json`, canonical
`style.css`, and optional declared `assets/`) at a repository root; README,
workflow, optional preprocessor sources, and committed `preview.png` remain
outside the package. The database-independent `jaunder theme` commands check
that source through the same bounded compiler as Studio, emit a deterministic
ZIP, and render a fixed Style Contract fixture through an externally supplied
browser. Its CLI-owned preview server is a loopback-only, command-lifetime
transport with no supported external address; host integration tests cover its
routes and the pinned repository workflow covers the public browser command
without a test-only Playwright address. Jaunder owns no preprocessor or browser
distribution. That workflow is the canonical thumbnail and release-package
authority; discovery remains ordinary repository links rather than a registry
([theme repository authoring contract](adr/0197-theme-repository-authoring-contract.md)).

Public markup exposes a versioned semantic Style Contract shared by built-in and
custom themes; accessible source order and exact concept hooks are stable while
incidental wrappers are not. Fifteen scoped `j-syn-*` token hooks and matching
`--j-syn-*` CSS variables add code colors to Style Contract v1 without changing
old Theme Packages; the five additive hooks distinguish calls, added/removed
diff lines, headings and quotes. Home uses its own Jaunder styling
([host code-block highlighting and projection refresh](adr/0221-host-code-block-highlighting-and-projection-refresh.md);
[catalog-wide code token quality and repeatable projection refresh](adr/0216-catalog-code-token-quality-and-refresh.md)).
Custom CSS is scoped inside an unthemeable paint-containment/low-stacking
boundary. The root then places the dedicated `#j-trusted-post-actions` sibling
after that theme surface and before the warning-only `#j-trusted-chrome`
sibling; minimal Portal transport mounts authenticated Post controls into the
former, outside the Style Contract.

One compact Actions button appears over a protected, in-flow slot in the header
of the Post it controls. The viewer-independent slot reserves the button
footprint; Jaunder-owned inline-important declarations protect its own principal
box, size, and unique anchor association from direct Theme Package rules. CSS
Anchor Positioning tethers the trusted button to that slot and its trusted menu
to the button without JavaScript geometry tracking. A theme that removes or
clips the Post/header ancestor indirectly removes the visual anchor; switching
that public presentation to Studio is the supported recovery path. This
authenticated mutation surface requires Chromium 125+, Firefox 147+ (including
ESR 153+), or Safari/iOS 26+; anonymous reading remains independent of CSS
anchor support
([draft decision](adr/0188-trusted-post-actions-use-css-anchors.md)).

The operator and each author own separate custom-theme catalogs. An effective
public selection is either a built-in `Theme` or an owner-valid custom Theme ID;
the site/author precedence above remains unchanged. Every draft-derived read is
owner-authorized, anonymous-denying, and `private, no-store`, and never mutates
selection; Studio surfaces never load custom CSS. Removing a selected site theme
resets the site selection to Studio, while removing a selected author theme
restores site inheritance. Missing or corrupt values follow those fallbacks, but
database read failures remain errors.

Theme/revision counts and retained bytes are admitted atomically against
per-owner and site-wide quotas, with detached content charged until collection.
Per-principal rate limits and one in-flight package operation per owner bound
repeated parsing and publication.

Published presentation can bind the Style Contract's decorative `logo` and
`header` roles to package images or exact owner Media. A versioned header-pool
hash over typed canonical route and persisted revision/pool/shuffle state lets
routes vary while identical route state remains byte-identical. Binding and
guarded deletion share the exact Media-key lock, making these presentation
references race-free and distinct from Post Media references derived from
`RenderedHtml`.

Markup is built with **maud's `html!`**
([ADR-0093](adr/0093-web-render-html-macro.md)), and the trusted-HTML invariant
is carried by one crate-local newtype, `web::html::Markup` (`web/src/html.rs`),
which shadows `maud::Markup` inside `web`. The single raw door is
`Markup::from_rendered_html`, which takes a `&RenderedHtml`
(`web/src/html.rs:59`) so the sanitization invariant is what opens it. The
`html-sink` and `raw-html-door` gates read inside macro bodies; compiler privacy
prevents a hand-built `String` from becoming `RenderedHtml` before that raw
door.

Browser authentication bootstrap stays flash-free
([ADR-0044](adr/0044-authenticated-owner-flash-free-enhancement.md)): an
advisory localStorage auth marker, read by the inline blocking
`web::app::PREPAINT_SCRIPT`, sets authenticated document state before first
paint. The same constant is emitted by the projector and embedded verbatim in
`csr/index.html`, with a host test guarding drift. On public pages, owner
affordances remain additive decoration in CSS-reserved slots on the untouched
projected DOM.

The public root is **Local**, a viewer-independent timeline of public Posts
originating on the instance. A structurally valid auth marker redirects `/`
before paint to **Home** at `/app`, preserving only recognized oldest-first
ordering; `/app` confirms the real session before fetching the current User's
own published Posts
([authenticated-root redirect decision](adr/0193-authenticated-root-redirects-home.md)).
Anonymous `/` projection remains byte-identical and cacheable. A stale marker is
bounded by the shared private-route gate: Home remains unmounted until Session
reconciliation confirms a User or replaces the route with Login. A live session
missing its marker may paint public Local once; background reconciliation
restores the marker and replaces the route with Home. Direct Login,
registration, and authenticated brand navigation target `/app`, while Login
reached through a private-route gate returns confirmed password or Passkey
authentication to the validated private path, query, and fragment. These are
same-document transitions and do not rely on the pre-paint script rerunning. The
proposed decision supersedes only ADR-0044 Decision 5's stay-on-`/` default and
deferred redirect preference; ADR-0044's cacheability, advisory-marker,
pre-paint, additive-decoration, and server-confirmation boundaries remain in
force.

`web/src/app/route_policy.rs` owns the SPA route catalog and declares every
route `Public` or `Private` beside its router path and component. The router,
private-route Session gate, safe `PrivateDestination` parser, and flow-document
route inventory all consume that declaration source; there is no second runtime
route registry. Pending reconciliation withholds private components, failures
present Retry, confirmed absence replace-navigates to Login with an encoded
private return destination, and confirmed Users enter the destination page,
where existing authorization boundaries still decide access. Return validation
admits only declared private root-relative routes, preventing public, unknown,
server-owned, protocol-relative, absolute, and recursive Login destinations.

### Crates, features, and the build

`web` is one crate compiling two ways by cargo feature — `csr` (the wasm client)
and `server` (the server-side data-API build; renamed from `ssr`)
([ADR-0041](adr/0041-public-projector-and-csr-client.md)) — declared at
`web/Cargo.toml:50-64`. The `csr` crate is the wasm entry point and owns its own
`mount()`/`main()` (`csr/src/lib.rs:34,54`); there is no `web::mount_csr`.

Cargo features select capabilities; target `cfg`s select platform code. Features
unify within one resolved Cargo graph, so a downstream or dev dependency may
activate a capability for every copy of that crate in that build. The production
boundary is therefore the resolved target graph, not one manifest viewed alone.

| Capability                                     | Enabled by                                                                                           | Build where it belongs        | Purpose                                                                                 | Enforcement                                                                                             |
| ---------------------------------------------- | ---------------------------------------------------------------------------------------------------- | ----------------------------- | --------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `web/csr` → `client/csr`                       | `csr`                                                                                                | wasm                          | Browser UI and Leptos client plumbing.                                                  | CSR build, wasm clippy/tests, size gate.                                                                |
| `web/server`                                   | `server`                                                                                             | host                          | Server-function bodies and their Axum/storage dependencies; this is not SSR.            | Host clippy/tests and server-function gates.                                                            |
| `common/sanitize`                              | `host`                                                                                               | host production               | Adds `ammonia`; establishes the `RenderedHtml` invariant.                               | CSR resolved graph plus wasm build/budget; existing doctests and publishing-path sanitization tests.    |
| `common/sqlx`                                  | `storage`                                                                                            | host production               | Adds common-owned `SQLx` bridges required by trait ownership.                           | `common-host-target-closure` rejects it in CSR.                                                         |
| `host/sqlx`, `storage/sqlx`                    | Their default features                                                                               | host production               | Enable derive-generated bridge impls; their `SQLx` dependencies are already host-owned. | Host clippy and dual-backend tests.                                                                     |
| `common/{test-support,test-utils}`             | Downstream dev-dependencies                                                                          | tests only                    | Expose shared fixtures and cross-crate test hooks.                                      | Consumer test builds; production feature declarations and review, without a dedicated confinement gate. |
| `host/{test-support,test-utils,cheap-kdf}`     | `storage`, `web`, and `server` dev-dependencies                                                      | tests only                    | Forward common fixtures and enable host test hooks or cheap password hashing.           | Host and consumer test builds; optimized-build `cheap-kdf` compile guard.                               |
| `storage/{test-support,test-utils,seed-posts}` | Integration-test dev-dependencies; the `test-support` binary enables only `seed-posts` in production | host tests or the seed binary | Provide the dual-backend harness, mocks/hooks, and the lightweight post-seeding recipe. | `test-local`, backend-pattern gate, and seed-binary smoke tests.                                        |

`test-support` is overloaded only lexically: the workspace **crate** is the
out-of-process seed/capture executable, while each crate's `test-support`
**feature** exposes that crate's in-process fixtures to downstream tests.
`cfg(test)` exposes fixtures to a crate's own tests; the feature is needed
across a crate boundary. `common-host-target-closure` and the host/wasm compile
lanes check their documented production boundaries; test gates exercise the
explicitly enabled test surfaces. These checks do not certify the absence of
`common/test-support` from every production dependency graph.

`dev build-csr [debug|release]` owns host compilation and profile selection; the
host producer, production Nix bundle, diagnostic coverage bundle, and coverage
baseline share `scripts/build-csr-assets.sh` for wasm-bindgen, `wasm-opt -Oz`,
and pinned Vite output. Nix derivations select and produce their own compiled
WASM, system-artifact inventory, and diagnostic snapshots; host tools never run
in a derivation. Vite's native HTML build hook resolves the emitted WASM asset
from its output bundle and the application stylesheet digest from the
independent system-artifact inventory. The ordinary native manifest is
build-only and supplies output membership to actual consumers without a parallel
role schema or custom graph/hash machinery. Content-sensitive names support
cache invalidation but are not a cryptographic integrity promise
([proposed Vite asset-output decision](adr/0236-csr-vite-content-addressed-assets.md)).

The server embeds the rendered SPA shell and falls back to it for anything the
projector and static routes do not claim, keeping ADR-0003/ADR-0008's single
binary intact. `render_head` carries no `<link rel="preload">`, a measured
decision under a pre-registered abort rule rather than an oversight
([ADR-0121](adr/0121-no-wasm-preload.md)). The shell's classic script fetches
WASM before module entry, exactly once; it also retains auth prepaint and the
stylesheet marker. The native HTML hook and independently generated stylesheet
URL connect Vite output to these runtime contracts; the build manifest itself is
not served.

The WASM artifact carries a hard budget
([ADR-0106](adr/0106-wasm-raw-size-budget.md)): `dev validate` resolves the Vite
manifest's `csr_bg.wasm` source mapping to its emitted `.wasm` file and fails
when its **raw** byte count exceeds `WASM_RAW_CEILING_BYTES` (5,000,000 bytes:
decimal 5 MB, not 5 MiB, in `tools/dev/dev/wasm_audit.py`). Raw, not compressed,
because the artifact is a compiler input rather than a download. The #1750
amendment accepts additional feature headroom while preserving the historical
4,009,656-byte achieved baseline for drift reporting. The historical weaker
optimisation-level sizes now fit, so this size ceiling does not guarantee
detection of an optimisation downgrade; production still uses `wasm-opt -Oz`.
Unit tests enforce the inclusive limit and failure one byte above it. The higher
ceiling is not evidence of measured or benign startup/download impact.

### Module layout — the per-vertical file split

Each vertical splits host and wasm code at the **file** level inside the single
`web` crate ([ADR-0070](adr/0070-web-vertical-wasm-only-component-files.md),
which supersedes ADR-0056 and is a deliberate partial **return** to ADR-0055's
module-level gating — ADR-0055's own status is unchanged, having been superseded
by ADR-0056 before either):

- `mod.rs` — module wiring and re-exports only, no items of its own (now a
  workspace-wide rule rather than a per-vertical one — see
  [Workspace](#workspace));
- `api.rs` — the vertical's request wire types and **every** `#[server]` fn,
  dual-compiled; presentation DTOs that carry their assembly logic may live in a
  sibling model leaf instead;
- `server.rs` — `#[cfg(feature = "server")]` host-only helpers;
- `component.rs` — the `#[component]` UI, declared
  `#[cfg(target_arch = "wasm32")]`;
- wasm-gated browser-glue leaves beside it where a vertical binds a browser
  primitive outside its UI (`auth/marker_storage.rs`,
  `client_outdated/client.rs`);
- plus ungated, host-tested, coverage-measured state/model/logic files
  (`compose_state.rs`, `input_state.rs`, `model.rs`, `state.rs`, `render.rs`,
  …).

`web/src/pages/` is gone. Of the 34 directories under `web/src/`, all have
`mod.rs`, 31 carry a `component.rs`, 19 carry an `api.rs`, and 10 (`audiences`,
`auth`, `backup`, `error`, `password_reset`, `posts`, `site`, `subscriptions`,
`timeline`, `websub`) need a `server.rs`. The three without a `component.rs` —
`error`, `reactive`, `taglist` — are a wire-type home, a primitive, and a
pure-markup helper: none has UI, so the absence is structural, not lag. Two
mechanisms enforce the layout. The `target-arch-placement` source contract
(`tools/repository-policy/src/source_contracts/target_arch_placement_check.rs`,
policing `web/src`, `client/src` and `csr/src`) admits a `target_arch` gate in
exactly two shapes: an inner `#![cfg(…)]` in a `lib.rs` — the whole-crate gate
`client` and `csr` use — or an outer attribute on a `mod` **or `use`** item in a
`mod.rs` or `lib.rs`. Anywhere else, including a `component.rs` file header,
fails. The second mechanism is `#[macros::server]`, which hard-errors on any
`#[server]` fn outside `web/src/<vertical>/api.rs`
(`macros/src/server_fn.rs:22,69`). ADR-0070 carries forward the two rules the
earlier module-level split established: pure logic keeps a host-tested,
coverage-measured home, and no fake-value host stubs, ever.

### Server-fn surface, DI, and errors

Every `#[server]` fn is written `#[macros::server]`, and the macro derives what
the source already states: the wire `endpoint` `/<vertical>/<fn ident>` and the
ADR-0011 span name, both from the file path and identifier, and it **refuses**
an author-supplied `endpoint` or `name` (`macros/src/server_fn.rs:87-131,176`).
That refusal is the guard, not a gate: with the hand-written literal gone there
is no drift left for a static check to find
([ADR-0120](adr/0120-no-endpoint-drift-check.md)). The wire URL is therefore
`/api/<vertical>/<op>` ([ADR-0082](adr/0082-server-fn-wire-namespace.md)),
served by one axum route, `/api/{*fn_name}` (`server/src/lib.rs`). Because the
URL _is_ the ident, the naming rule is a wire rule: the vertical's own noun is
dropped (`audiences::create`, not `create_audience`) and the ident is verb-led.
`/api/*` is the CSR client's private protocol; the public stable API is AtomPub.

That private protocol is guarded by a **build handshake**
([proposed stale web client build handshake](adr/0298-stale-web-client-build-handshake.md)).
The macro also names `client = crate::client_outdated::BuildClient`: on wasm it
wraps the framework's browser client to send `x-jaunder-build`, the hashed WASM
URL the tab booted from (`window.__jaunderWasmUrl`); on the host it is the
framework's default type. The `/api` route receives the build it serves as a
constructor argument (`jaunder::SERVED_BUILD`, the Vite-hashed URL that
`server/build.rs` also renders into the shell). A request whose header names
another build gets HTTP 412 and `WebError::ClientOutdated` before any input is
decoded or body runs; a missing header, or a server built without a CSR bundle,
passes through. On a 412 the client raises a process-wide signal that the
shell's `ClientOutdatedBanner` shows outside the route `<Outlet/>`, so unsaved
editor text stays on screen. The header name, the 412 status and the
`client_outdated` wire name are permanent.

Server fns get their dependencies via per-trait Leptos context, never a bundle —
`expect_context::<Arc<dyn FooStorage>>()`
([ADR-0016](adr/0016-dependency-injection-and-appstate.md)), e.g.
`web/src/audiences/api.rs:66`. The macro also wraps each body in
`crate::error::server_boundary` (`macros/src/server_fn.rs:304`); there is no
hand-written `boundary!` call. Server integration/router tests call
`server/tests/helpers/registrar.rs::ensure_server_fns_registered()`, which
initializes the sole explicit list of
`server_fn::axum::register_explicit::<web::…>()` calls
([ADR-0066](adr/0066-server-fn-test-registrar-guard.md), amended #848). The
host-side `server-fn-registrar` gate parses both the `web` server-fn inventory
and that list, so an omitted registration fails before it can silently 404.
ADR-0016's SSR-era owner-pinning addenda have been retired: the sole server-fn
invocation path, `leptos_axum`'s `/api` handler, holds the owner strong for the
whole call, so no `ScopedFuture` wrapper and no sanctioned `Resource`
constructor exist — components call `Resource::new` directly (13 files across
`web/src`), and no clippy `disallowed-methods` entry bans it — `clippy.toml` has
no `disallowed-methods` entry at all; it only _relaxes_ `unwrap`/`expect` for
tests, which the workspace otherwise denies (`Cargo.toml:141`).

**Revision History is an owner-only web surface.** The `posts` vertical exposes
authenticated `list_history`, `get_post_history`, and
`get_revision_history_detail` server functions for `/history`,
`/posts/{post_id}/history`, and `/posts/{post_id}/history/{revision_id}`
respectively. Storage binds the owner in every global, per-Post, and
exact-detail query; unauthenticated callers are rejected at the authentication
boundary, while absent Posts, foreign Posts, and mismatched Revision/Post pairs
share the same masked result rather than relying on public visibility checks.
The sidebar History entry and each active Post's History action lead to the
cursor-paginated global/per-Post lists; the per-Post screen shows current state
alongside immutable snapshots, and the detail renders its stored rendered HTML
only through the existing trusted sink. Deleted Posts remain reachable only
through these owner checks ([ADR-0136](adr/0136-local-post-lifecycle.md)).

`web/` is a **thin shell**
([ADR-0059](adr/0059-thin-web-shell-error-layering.md)): it keeps only the
leptos UI, the `#[server]` surface, and the wire types. Errors flow through the
one-way T1→T2→T3 pipeline — typed domain errors (`storage`/`common`) → the
operator carrier `host::error::InternalError` (`host/src/error.rs:94`) → the
wire type `WebError` (`web/src/error/wire.rs:12`), via the lossy projection
`project` in `web/src/error/server.rs:68`. T2→T3 is a security boundary made
structural: the operator payload is absent from the type that crosses the wire,
so the masked public boundary
([ADR-0017](adr/0017-error-handling-and-the-public-boundary.md)) cannot leak by
discipline failure.

Wire args are **domain newtypes, validated client-side against the same
newtype's `FromStr`** ([ADR-0065](adr/0065-client-side-domain-validation.md)) —
never a re-implemented rule. The chokepoint is the pure `forms::field_error<T>`
(`web/src/forms/field.rs:11`) driving a parent-owned `Field<T>`
(`web/src/forms/field.rs:25`). `Field` privately owns its writable input signal
and derives a read-only validation memo from that current value plus its
required/optional policy. Consumers receive value snapshots, a value setter, the
read-only error handle, parsing, validity, touch, and reset operations; only the
standard form renderer can reach the value signal needed for DOM reactivity. A
programmatic write therefore cannot desynchronize rendered error, submit
validity, and parsing.

Standard labelled fields render through `<ValidatedInput<T>>` /
`<ValidatedTextarea<T>>`; bespoke layouts use the shared bare-input and
touched-error primitives so only chrome and placement stay caller-owned. The
chrome the labelled shells wrap themselves in, `Labelled`
(`web/src/forms/component.rs:56`), is deliberately **not** generic over `T`: it
takes the validity as two erased signals (`error`, `touched`) rather than a
`Field<T>` ([ADR-0117](adr/0117-labelled-takes-erased-signals.md)), because a
generic component _with children_ needs its close tag to match the opening
generics token-for-token at every call site. ADR-0117 records as an open
question whether that burden alone still justifies the shape. The visible
message is gated on a `touched` flag; submit is gated disable-until-valid.
Typing the arg moves validation into arg-**decode**, so a malformed request from
a non-browser client fails before the fn body — the defense-in-depth path, not
the user path. Framework `Args`, `MissingArg`, and input-side `Deserialization`
failures carry an internal structured classification to the `/api`
server-function response normalizer, which returns HTTP 400 and strips that
classification before the public boundary. The public `WebError::ServerFunction`
payload and message stay unchanged
([ADR-0065](adr/0065-client-side-domain-validation.md)).

The same normalizer gives client-kind function-body errors a 4xx, so the HTTP
trace layer does not log them at ERROR: `Validation` 400, `Unauthorized` 401,
`Forbidden` 403, `NotFound` 404, `Conflict` 409. `Unavailable` is 503; storage,
internal, external, and output-serialization failures remain HTTP 500.
`Unauthorized` carries no `WWW-Authenticate` challenge. For form posts the
normalizer also removes the framework-added redirect from a mapped error;
successful and unmapped (500) form posts keep it
([ADR-0017](adr/0017-error-handling-and-the-public-boundary.md)).

[Cohesive request aggregates](adr/0129-request-aggregate-server-function-inputs.md)
are the server-fn boundary rule: multiple caller-supplied values forming one
cohesive operation cross as one typed request aggregate. Wasm forms give
`forms::server_action_submit` one constructor for the generated action input;
the adapter derives disabled state and dispatch from that constructor and owns
pending-state and native-submit/default-prevention wiring. The constructor
assembles parsed fields before `ServerAction` dispatch. Aggregates exclude
ambient request context and injected dependencies; native `<form>` submission
retains submit and Enter-key behavior without `ActionForm`'s string harvest and
redundant client-side decode.

The current population is `LoginRequest`, `RegistrationRequest`,
`CreateInviteRequest`, `ConfirmPasswordResetRequest`, `RenameAudienceRequest`,
`AudienceMembershipRequest`, `DeleteMediaRequest`, and `TimelinePageRequest`.
Audience add/remove share `AudienceMembershipRequest` because their fields and
member identity coincide; ordinary and forced media deletion share
`DeleteMediaRequest`, differing only in its `force` value. Every web Post
timeline shares `TimelinePageRequest` because order, its order-bound
continuation cursor, and page size describe one pagination operation; route
targets such as User and tag remain separate direct parameters.

This is a semantic boundary rule, not an arity rule. The remaining `ActionForm`s
each carry one domain value: audience create/delete, email and password-reset
requests, post publish/delete, and subscription subscribe/unsubscribe. Other
multi-argument server fns keep direct parameters for independent settings
(`backup::update_settings`, `profile::update`, `site::update_identity`),
independent lookup/filter/pagination dimensions (`media::list_mine`,
`posts::get`, `posts::list_drafts`, and `tags::list`), or a separate target plus
an already-aggregate payload (`posts::update` and the targeted
`timeline::list_*` functions). `posts::create` already takes `PostInputs`, and
`media::upload` takes `MultipartData`. No static check guesses cohesion.

The same migration extends `proffered-secret` without weakening its directional
boundary: an inbound-secret field is admitted only on a `*Request` type named by
a server-function parameter, while a wasm-only vertical `component.rs` may name
one only as `Field<Proffered*>`, its validated input renderer, or an explicit
`parse::<Proffered*>()` for dispatch staging. Returns, response DTOs, helpers,
and every other occurrence remain rejected by the gate.

### Reactive idioms

Revalidation goes through one primitive, `web::reactive::Invalidator`
(`web/src/reactive/invalidator.rs:11`,
[ADR-0060](adr/0060-web-invalidator-revalidation-idiom.md)): committed mutations
`notify()`, resources `track()`; `action::<A>()` is success-gated;
cross-component scopes are per-vertical `invalidator_scope!` newtypes
(`web/src/reactive/scope.rs:28`). Keyed lists whose rows mutate in place or hold
nested state render from a `reactive_stores::Store` (`#[store(key: …)]`) fed by
`client::reactive::patched` (`client/src/reactive.rs:52`, driven by the
vertical's `Invalidator::track`) plus a keyed `<For>` mounted unconditionally;
flat lists stay plain `map`/`collect`
([ADR-0061](adr/0061-web-keyed-list-reactive-store.md)). `audiences` is the sole
adopter so far (`web/src/audiences/component.rs`). A domain newtype used as a
**leaf** field of such a store row is declared as itself and given the derive's
per-field escape hatch, `#[patch(|this, new| *this = new)]`
(`web/src/audiences/model.rs`,
[ADR-0078](adr/0078-reactive-store-domain-newtype-fields.md)) — which keeps
`common` free of a `reactive_stores` dependency. The attribute is for leaves
only; a field wrapping a nested `Store` needs granular descent instead.

A reactive widget splits into a host-compiled state module and a wasm-only view,
and the render decision is a **fold, not a closure**
([ADR-0083](adr/0083-reactive-paint-fold.md)): the state exposes
`paint(context) -> WebResult<Paint>` and the component body is a `Memo` plus a
bare `match`, one arm per variant. Failure travels on `Result`'s error axis;
per-caller variation travels as a data enum
(`NoIdentity { Blank, Redirect(_) }`), never a `ViewFn` prop; chrome that must
survive a transition is emitted from its own memo-gated sibling region rather
than repeated inside each arm. The first instance is
`web/src/timeline/state.rs:62,88,226`. Everything except `Effect::new` and
`spawn_local` lands host-side, so transitions and the decision are
coverage-measured.

A form control's `disabled` state and the payload it dispatches must come from
**one authoritative parse source**
([ADR-0113](adr/0113-submit-gate-owns-its-parse.md)): the dispatch closure
receives an already-validated submitted value and has no error arm to swallow.
`posts::compose_state::submit_gate` (`web/src/posts/compose_state.rs:156`) is
the realization — a plain function, not a component — and it owns the single
`if let Some(body) = body.parsed()` arm so form authors never write one.
Additional `Field<T>` gates may read `is_valid()` while payload assembly reads
`parsed()`: both derive from the same private current input, and optional blank
input is deliberately valid absence. Separately written validity caches,
proxies, and validation expressions remain prohibited.

Within a live SPA session there are **no full document loads**
([ADR-0076](adr/0076-no-full-load-spa-navigation.md)): navigation is
`leptos_router` (`use_navigate()` / `<a>`). The shared `no-full-reload`
`dev static` check runs an ast-grep rule from root `ast-grep/`, discovered by
root `sgconfig.yml`, over Rust in exactly `web/src` and `client/src`. It rejects
only the result of a `.location()` method call chained to `replace`, `assign`,
`reload`, or `set_href`. It has no allowlist; its rule exempts exactly one file,
`web/src/client_outdated/component.rs`, whose author-clicked Reload is the one
in-app document load, for a tab whose build the server rejects
([proposed stale web client build handshake](adr/0298-stale-web-client-build-handshake.md)).
Its location-bearing diagnostic directs callers to `leptos_router`'s
`use_navigate()` and [#592](https://github.com/jaunder-org/jaunder/issues/592).
The companion `ast-grep-tests` definition runs the committed native fixtures.
The host `dev` workflow and Nix `static-code` derivation invoke both named
`dev static` checks, rather than maintaining a host-only source scanner
([proposed devtool ast-grep enforcement](adr/0161-devtool-owns-ast-grep-enforcement.md)).
The SPA user namespace is `~`-prefixed: the permalink route's leading segment is
a custom `TildeUsername` route match (`web/src/route_segments.rs:13`, wired at
`web/src/app/component.rs:151`) that matches only a `~`-leading segment,
mirroring the server's literal-`~` projector routes. The tightening is
deliberately partial — the other username-first routes stay plain param
segments. The inbound-only WordPress-compatible bare alias is server-owned: it
redirects a cold or external HTTP request before CSR boot, but the CSR neither
mounts nor navigates it. Thus it revisits without changing
[ADR-0076](adr/0076-no-full-load-spa-navigation.md)'s no-full-document-load
rule; canonical links and live SPA navigation remain `~`-only.

The style companion is `docs/web-style-guide.md`.

## Observability

Observability is OpenTelemetry end to end: one trace correlates the e2e runner,
browser, and backend; metrics ride the same exporter; a scoped diagnostics
stream gives e2e failures a low-noise "look here first" artifact. Operational
how-to lives in [observability.md](observability.md).

### Traces

The backend emits spans via `tracing` + `tracing-opentelemetry`; shared
host-process OTLP provider setup and slow-span detection live in
`host::telemetry` ([ADR-0011](adr/0011-unified-observability.md),
[ADR-0058](adr/0058-host-crate-layering.md)). The server, production CLI
commands, and `test-support` all hold the same `host::telemetry` guard for
process-wide OTLP setup and shutdown. `server::observability` owns server-scoped
HTTP tracing and e2e diagnostics. `host::telemetry::init_tracing` installs the
OTLP tracer, meter and logger only when `JAUNDER_OTEL_EXPORTER_OTLP_ENDPOINT`
(fallback `OTEL_EXPORTER_OTLP_ENDPOINT`) is set; without an endpoint no OTLP
signal exports, while local logs and diagnostic span context remain available.
Ordinary logging uses stdout only without configured OTLP; with an endpoint, the
native SDK logger uses the shared resource and process-owned exporter runtime.
Exporter-setup failure is non-fatal and does not restore ordinary stdout.
`with_http_observability` (`server/src/observability/http.rs`) layers the
per-request tracing span onto the router, together with a `tower-http`
`x-request-id` that it mints when absent and propagates onto the response.
Inbound W3C `traceparent` headers are extracted onto the per-request span, so
backend spans parent into the caller's trace. Trusted-proxy resolution may add
only a closed outcome such as socket, forwarded, malformed, conflict,
over-limit, or transport-unavailable; neither the Transport Peer, Effective
Client IP, nor raw forwarding-header content is exported
([trusted proxy client-IP derivation](adr/0205-trusted-proxy-client-ip.md)).
Span fields and metric attributes are exported, so they MUST NOT carry user PII
or secrets — stable identifiers (`user_id`, `error.kind`) only. Branch
determinants follow the same rule: record bounded decisions and stable internal
IDs, never passwords, tokens, raw emails, invite codes, request bodies,
arbitrary source text, or whole-struct dumps. The
[isolated E2E browser-diagnostic payload decision](adr/0168-isolated-e2e-browser-diagnostic-payloads.md)
is a deliberately narrow proposed exception: the disposable Playwright harness
may export raw diagnostic payloads containing synthetic application values, but
production browser code installs no console/page-error listener and production
telemetry remains PII- and secret-free. The exception excludes real-user
deployments and infrastructure credentials; browser diagnostics observe failures
without failing tests.

Two production log events are an accepted exception to the PII rule
([dead and retriable Jobs](adr/0295-dead-and-retriable-jobs.md), amending
ADR-0011 and ADR-0147 for them alone). `job.dead` carries a dead Job's payload
and diagnostic, which can hold an email address or a remote reply, with the
secrets its `Job` type names blanked; `password_reset.request.unmatched` carries
a reset identifier as submitted ([Background jobs](#background-jobs)). They are
log events, not span fields, and the Collector keeps their fields only in logs.

The
[bounded transient-data retention decision](adr/0167-bounded-transient-data-retention.md)
adds PII- and secret-free structured OpenTelemetry signals at transient-data
state transitions: expiry, consumption, completion, exhaustion, and cleanup. A
Job's death, by expiry or otherwise, is the exception above: its `job.dead`
event carries the Job's content. The operator, rather than Jaunder, owns
long-term telemetry retention.

### Local logging and Collector-owned OTLP retention

The
[Collector-owned retention decision](adr/0222-independent-log-and-trace-filtering.md)
for #1742 governs the implemented host telemetry policy. Local output retains
`JAUNDER_LOG_FILTER` / `RUST_LOG` precedence and ordinary/verbose defaults,
exposed through a local-only `TelemetryConfig::local_log_filter()` accessor.

The OTLP layer admits generated application spans/events without severity,
target or context filtering and requires no per-span admission marker or
application retention knob. `Sampler::AlwaysOn` records Jaunder spans even if an
incoming W3C sampled hint is clear, while preserving the trace and parent IDs.
Collector preservation is independent of local verbosity; unfiltered admission
is not guaranteed transport delivery or recovery of data the caller discarded.
Increased span/event/log volume requires Collector-side capacity and retention
decisions; local verbosity does not limit native logs.

The demonstrated stock composition retains a fixed, non-configurable
SDK-scope-only dynamic trace-layer gate. It isolates SDK self-observation only,
not application retention. Public context activation preserves suppression when
SDK work enters admitted application spans. An owned exporter-only runtime uses
two workers/two blocking workers and the process-global subscriber with ordinary
trace/metric/log SDK builders. Scoped worker-dispatch propagation and universal
containment are not promised. The telemetry guard shuts down the metric
provider, then the trace provider, then the logger provider, then that runtime.
Logger shutdown uses the pinned SDK's five-second default; runtime shutdown has
its own fixed five-second best-effort budget, not a whole-process deadline.
Residual blocking work can outlive runtime shutdown; joining its owner does not
prove all work stopped. Repeated same-span entries exited out of order have the
external-context/suppression limitation documented in the decision; no arbitrary
entry-instance restoration is promised.

Installed tracer/subscriber capability enables HTTP extraction/adoption without
per-span bookkeeping or starting SDK context to decide admission. HTTP request
IDs remain request/response headers, distinct from OTLP trace/span/parent
identities. Independent ErrorLayer initial/late field storage, local
diagnostics/panic capture, privacy, endpoint and metrics contracts remain. Local
fallback diagnostics stay outside native/failing export paths. Native OTLP logs
likewise do not consume local verbosity policy; the stock bridge and shared
Collector policy below preserve no-mirroring routing.

### Server-fn span names are macro-derived

Every `#[server]` fn in `web/src` is written as `#[macros::server]`, which emits
the `#[tracing::instrument]` attribute itself with the name
`web.<vertical>.<ident>` computed from the file path and identifier
(`macros/src/server_fn.rs`) — so no server-fn span name is written in source and
none can drift ([ADR-0011](adr/0011-unified-observability.md), amended
2026-07-30). Hand-written `instrument` names still exist outside that set —
`require_auth` carries one (`web/src/auth/server.rs`) — because they are not
server fns. The macro rejects `level`, `err`, `ret`, and any unmodeled key. It
accepts `fields(…)` only as empty declarations such as
`registration.policy = tracing::field::Empty`; server-function bodies may later
record bounded determinant values into those declared fields.

The macro always hides original parameters with generated `skip_all`, then
records each named, non-skipped parameter only through
`common::trace_field::TraceField::trace_value`. The associated projection type
makes the exact `Debug` representation reviewable; compiler trait resolution is
the default-deny admission check. Implementations retain ADR-0011's four
grounds—intrinsically bounded, operator configuration, already public in a
permalink, or `Username`—and add no generic string, `Debug`, or `Display`
fallback. Authors still write `skip(…)` / `skip_all` as explicit opt-outs.
`server-fn-tracing` now checks source grammar, skip names, pattern-bound
parameters, and declaration-only fields, but classifies no type names
([sink-specific telemetry interfaces](adr/0156-sink-specific-telemetry-interfaces.md)).

Wire parse errors likewise own their sink projections: `user_message` selects
feedback for the submitter and `telemetry_code` supplies a bounded
classification. Intentionally retained third-party detail crosses only through
`common::UserFacingMessage`, whose `Debug` is redacted and which implements
neither `Display` nor `TraceField`. Each `UserFacingMessage::from_external` call
requires an immediately preceding, reasoned `server-fn-wire-arg-error:allow`
marker; the static gate derives the census and rejects stale, shared, unmarked,
or orphan doors. Decode telemetry remains fixed and source-free: public
`invalid request arguments`, `stage = "decode"`, and no submitted value or
detailed user message.

The earlier arrangement — the gate writing the `name = "…"` literal into
`web/src`, and a `server_fn` field on the boundary log event — was retired with
that addendum. Nothing under `web/src` is rewritten by `dev check` for span
naming any more.

### Decision-path fields

A span name identifies the operation; fields describe the bounded facts and
branch determinants for that operation. Determinants live on the narrowest span
that owns the decision. Parent request/server-function spans carry request-wide
decisions; child spans remain appropriate for called work that is worth timing,
is reused by multiple parents, or has determinants/failures of its own.

Determinant fields are declared per instrumentation site, not globally. A span
declares the fields it may later record, usually with `tracing::field::Empty`,
then records each value when the code reaches the decision. Branch-specific
child span names are avoided: e.g. `web.registration.register` carries
`registration.policy`, `registration.invite_present`, and
`registration.outcome`, while invite-backed registration has the separate child
operation span `storage.account_mutations.register_with_invite`.

`host::error::InternalError` captures a `tracing_error::SpanTrace` at
construction time, while the active span stack still exists. Boundary failures
emit that snapshot as `error.span_trace` beside `error.kind`, `error.class`,
`error.public`, `error.source`, and `error.context`; native swallowed-error
reporting emits the same active span context. Client-swallowed telemetry remains
bounded-client-data-only because the server intake no longer has the browser's
span stack. SpanTrace is operator-only and never crosses the
`InternalError -> WebError` projection. The current retention decision is
collector-side tail sampling: Jaunder emits determinant fields and SpanTrace,
but does not buffer and dump branch logs in-process for successful non-slow
spans
([docs/adr/0147-decision-path-observability.md](adr/0147-decision-path-observability.md)).

### E2e traces

E2E tracing is layered ([ADR-0011](adr/0011-unified-observability.md)): an
automatic `e2e.test` span per test plus opt-in `e2e.flow.*` semantic-phase spans
(`end2end/tests/perf.ts`). Trace context flows via `JAUNDER_E2E_TRACEPARENT`
(`nix/checks.nix` → `end2end/tests/otel.ts`), so browser-side and backend spans
share one trace.

**Capture and attribution are two separate things**
([ADR-0096](adr/0096-e2e-trace-capture-vs-attribution.md)). Client-side perf
capture — `addInitScript`, `exposeBinding`, and the request / navigation /
resource / long-task listeners — attaches once per browser _context_ through
`attachTraceCapture` (`end2end/tests/capture-trace.ts`), called from both the
auto fixture and the `tracedContext` fixture, so every page is instrumented by
one code path. The per-test `traceparent` is applied later, and switches a
phase-tagged sink from `pretest` to `test`, so nothing a fixture does before the
test body lands in `e2e.test`'s arrays.

`e2e.test` keeps its original span id, range, and attributes. Fixture-lifecycle
time is measured by an envelope nested around it in
`end2end/tests/performance.ts`; `fixtures.ts` remains the sole ordered
composition and test-export surface:

```
e2e.test.lifecycle
├── e2e.context_mint
├── e2e.test            (unchanged span id, range, and attributes)
│   └── … server request spans
├── e2e.page            (one per extra tracedContext page)
└── e2e.teardown
```

An `e2e.warmup` child existed under the envelope until the per-test warmup was
removed ([ADR-0099](adr/0099-e2e-does-not-pre-warm.md)); the `pretest` phase it
occupied is now normally empty, and the flow-coverage orphan bucket
([ADR-0081](adr/0081-empirical-server-fn-flow-coverage.md)) with it. A residual
is unmeasurable by construction: Playwright tears fixtures down in reverse
order, so the span build and the OTLP POST run before `context.close()`.

In the E2E VMs an otel-collector writes `otel-traces.jsonl` into the capture dir
([ADR-0057](adr/0057-e2e-capture-dir-contract.md), #332). Each VM also copies
out `playwright-report-<lane>.json` (Playwright's `results.json`) and the
service and system journals alongside the capture tarball, per
[ADR-0037](adr/0037-e2e-failure-diagnostics-capture.md): artifacts are copied
before the Playwright exit is asserted. The e2e verdicts and
`dev trace-analysis` read these artifacts offline through one Python trace core,
`tools/dev/dev/traces.py`: the OTLP span parser, the gzip capture reader and the
boot decomposition outcome
([tool-language verdicts](adr/0261-tool-language-by-maintainability.md); see the
tooling section).

For host-side gates that reconcile Playwright execution with trace evidence, the
lifted Playwright JSON report defines the executed project population. The
consumer requires an exact project-set match with the trace-derived evidence, so
a project-wide capture blackout cannot disappear from the denominator and an
unexpected project cannot inflate it. Artifacts are still copied before a
Playwright failure is propagated. Per-lane trace validation follows a successful
VM result; each backend/browser reconciliation runs after all producers even
when a producer failed, consuming every recoverable artifact while the
producer's primary failure remains visible
([Playwright report population authority](adr/0165-playwright-report-defines-trace-gate-population.md)).

### Measurement frames are not mixed

The browser measurements arrive in two clocks, and a decomposition is computed
entirely within one of them
([ADR-0100](adr/0100-measurement-frames-are-not-mixed.md)). The **document
frame** — `performance.mark` and `PerformanceResourceTiming`, relative to that
document's `timeOrigin` — is what `capture-trace.ts`'s `harvestDocument` returns
and the only frame boot analysis decomposes: `bootTotalMs` is `timeOrigin` to
`jaunder.boot.mount_done`; its exclusive parts are `timeOrigin → init_start`,
`init_start → boot.entry`, and the Rust boot phases, which sum to it by
construction. Direct WebAssembly API and enclosing wasm-initialization
durations, their successful path, and wasm resource timing are overlapping
diagnostics, never added to that decomposition. The **Node frame** —
`Date.now()` stamps taken in the Playwright driver — carries `committedMs`,
`mountedMs`, and `commitToMountMs`. `commitToMountMs` is still reported as the
bridge to suite wall-clock but is never decomposed; the difference
`commitToMountMs - bootTotalMs` is reported separately as **frame skew** and
charged to the harness (`frame_skew_ms` in `tools/dev/dev/boot_phases.py`). The
two frames differ by cross-process, plausibly engine-asymmetric lag, so mixing
them would charge harness IPC to the app's boot phases.

### Logs

Ordinary process logs use stdout formatting without configured OTLP and native
SDK records with it. Local stdout alone consumes
`TelemetryConfig::local_log_filter()`; native logs, OTLP spans/events and
independent WARN+ diagnostic capture do not consume local verbosity. The process
guard owns logger shutdown alongside tracer/meter shutdown, before releasing the
private exporter runtime. Logger setup/export/shutdown failures use bounded,
redacted, non-recursive local diagnostics, never ordinary stdout mirroring.

The supported NixOS stack receives all three signals through its existing OTLP
receiver and batch processor, forwarding logs to VictoriaLogs without Jaunder
journal collection or JSON transformation. This changes the log topology of the
[single-host stack](adr/0196-single-host-nixos-deployment-stack.md), as recorded
in the numberless decision below. The Collector retains DynamicUser; its only
supplementary group is Caddy's, for Caddy's log files, and no host-journal
privilege is needed
([Caddy structured log files](adr/0290-caddy-structured-log-files.md)). The E2E
Collector has a separate `file/logs` exporter writing `otel-logs.jsonl`; its
existing `file` trace exporter and trace consumers remain unchanged. These are
implemented source contracts, not certification of actual ingestion,
persistence, browser presentation or delivery.

#### Shared Collector privacy policy

The [native OTLP decision](adr/0224-native-otlp-process-logs.md) records the
qualified human amendment JAU-1743-COLLECTOR-AMENDMENT-001, acknowledged by Lead
against contract SHA256
`c5ee2ad723645acbff1cda627e3154282f95e468ff04991ae8a28cec879580f6` and the
latest decision card. It selects stock appender 0.32.0/ordinary SDK batching and
deletion of application privacy/admission visitors, Debug parsing, classifiers
and the proposed SpanProcessor decorator. These are implemented source contracts
with focused subscriber/failure and both-backend Victoria proofs, not final
browser-matrix/coverage/CI certification, production activation or merge
approval.

The canonical `nix/otel-processors.yaml` fragment supplies
`transform/jaunder_privacy` before batch and every durable exporter of Jaunder's
own logs and traces; Caddy's separate `logs/caddy` pipeline is not a Jaunder
source and carries no privacy processor
([Caddy structured log files](adr/0290-caddy-structured-log-files.md)).
Production imports it; local/VM launchers load it as the second config.
Closed-checker/module/launcher/source-closure inputs agree on explicit privacy →
batch arrays; production metrics remain batch-only. Producer-qualified retention
uses ordinary `instrumentation_scope.name`, or facade `log.target` only within
scope `log`, not a global safe-field-name union. It removes unknown fields, raw
secondary stack/header/request/body copies and clears status descriptions while
retaining status codes. Existing application message/typed-error constructors
remain trusted, not universally sanitized. At exactly `html5ever::tokenizer`,
`html5ever::tree_builder`, `html5ever::serialize`, every log/trace-event
occurrence at every severity retains context but receives fixed body/event-name
text and only producer/location/level metadata; the Collector drops no events.
The `log` → `tracing` bridge discards html5ever `log` records below WARN,
`char_ref` included, before they reach any sink
([decision](adr/0257-html5ever-parser-stepping-dropped-at-log-bridge.md)). Safe
parser state/EOF/future-warning meaning is an approved loss. Preserve operation
names/determinants, browser boot/test evidence, resources, IDs and stock
integer/string carriers, including overflow strings. Current links have empty
attributes; no hypothetical universal link sanitizer is introduced.

This explicitly amends ADR-0011's pre-Collector privacy interpretation: raw
application SDK, transport and trusted Collector input are accepted processing
locations, not permission for raw durable output or persisted Collector failure
or debug diagnostics. Invalid policy fails startup without raw fallback;
`error_mode: propagate` can reject/retry batches and does not redact diagnostic
text. Actual synthetic wire/configuration, secondary-copy and persisted-error
proof supports the selected cases, not universal sanitization or delivery.

VictoriaLogs stores the native producer as `scope.name`, message as `_msg`, and
correlation as `trace_id`/`span_id`. Neither `jaunder.target` nor direct-log
`jaunder.request.uri` is exported. Operators follow correct trace/span IDs to
the linked request trace's safe path, not timestamps; roots legitimately lack
request context. Exact explicit/contextual/root correlation and
sampled/unsampled correlation remain. Private per-kind
diagnostics/coalescing/256-byte promises retire, but nonfatal,
credential/endpoint/payload-safe and nonrecursive failure behavior does not. The
demonstrated minimum retains the owning weak-dispatch/public event-context
adapter, suppression-preserving Activation, SDK-scope-only trace-layer gate and
process-owned transport runtime. No application retention filter or synthetic
IDs are introduced. Repeated same-ID entries retain the pinned latest-exit
limitation; arbitrary entry-instance restoration is not promised.

Local stdout/CLI/capture remain separate; process-owned bounded shutdown and
one-shot draining remain required. Collector policy cannot fix SDK stderr,
producer feedback or queue pressure and promises no volume recovery. The
[operator guide](observability.md#shared-collector-privacy-policy) describes
actual stored query fields and the confidence limits.

**SQLx query-log diagnostics.** The operator approved retaining literal SQL
despite its sensitive-text exposure (decision:
`docs/adr/0233-sqlx-query-log-diagnostics.md`). The stock native log bridge
remains unchanged; the shared Collector implements this narrow
log-retention/body rule before batching and durable export. For exactly producer
`sqlx::query`, resolved by the existing scope/facade convention, it retains
string `summary`/`db.statement`, stock integer/overflow-string
`rows_affected`/`rows_returned`, debug-duration strings
`elapsed`/`slow_threshold` when emitted, and floating-point `elapsed_secs`,
without parsing durations or casting counters. An absent or empty-string body
uses the nonempty emitted statement, otherwise nonempty summary; an existing
nonempty body, including the original slow-query diagnostic, remains unchanged
with SQL in attributes. SQL bytes are retained as emitted, not sanitized,
truncated or reconstructed, and may expose private literals, identifiers or
secrets. This is a log-only exposure exception, not additional bind capture,
fabricated query identity, placeholder/suppression, filtering/exporter changes,
or expanded trace-event/span retention. All other privacy and correlation rules
remain unchanged. Both-backend real-stack regression coverage exercises native
SQLx normal/slow short/long queries through the canonical Collector into
VictoriaLogs, alongside producer/carrier/body edge cases and unchanged trace
retention.

**Job-queue log events.** For exactly producer `jaunder::job_queue::runner`, the
Collector's log statements keep `kind`, `attempt`, `attempts`, `outcome`,
`failure`, `diagnostic`, `payload` and `committed`, the fields of
`job.attempt.ended` and `job.dead`; for exactly
`jaunder::job_queue::mail::reset_request`, they keep `identifier` and `reason`,
the fields of `password_reset.request.unmatched`. Both also keep location and
`db.system`, and are excluded from the `jaunder::` location-only rule. Span
events of these producers are cut down like every other `jaunder::` producer's,
so these fields never reach traces
([dead and retriable Jobs](adr/0295-dead-and-retriable-jobs.md), amending the
[native OTLP decision](adr/0224-native-otlp-process-logs.md)). The fields are
not sanitized here: secrets are blanked at emission, and addresses, identifiers
and remote replies reach VictoriaLogs by decision.

#### Stock native logs and local diagnostic formatting

Stock appender 0.32.0 owns native message/severity/field conversion without
experimental metadata/span copying. There is no application field visitor,
Debug/Option parser, target admission or request-path enrichment.

The [native OTLP process logs proposal](adr/0224-native-otlp-process-logs.md)
records implemented routing of ordinary application logs through the same
configured Collector as traces and metrics; the Collector owns routing to
VictoriaLogs. Without OTLP they remain on stdout in the configured format.
`JAUNDER_LOG_FILTER`, then `RUST_LOG`, then ordinary/verbose defaults including
storage INFO govern local output only. Native logs offer every application
severity without application-level severity, target or context filtering; the
Collector owns preservation and potentially increased volume. The one exception
is html5ever parser stepping: the log bridge discards html5ever `log` records
below WARN
([decision](adr/0257-html5ever-parser-stepping-dropped-at-log-bridge.md)).
[#1742](https://github.com/jaunder-org/jaunder/issues/1742) owns the unfiltered
span/event foundation, AlwaysOn recording despite clear upstream sampled hints,
local-only filter accessor and retained field/diagnostic context. Local
disablement must not disable OTLP output, metrics or independent WARN+/panic
capture. Explicit messages become human-readable record bodies; severity and
producer-qualified structured fields remain separate after Collector processing.
Both-backend Victoria fixtures verify `_msg`, INFO severity strings `"INFO"`/
`"9"` and string status `"401"`. The store's strings are not native OTLP type
claims. Exact log span ID → stored request span linkage supplies URI/method/
remote-parent context; SQLite additionally verifies persistence. Raw span stacks
and `error.span_trace` are excluded at the shared Collector. Correlation follows
the event's resolved parent, including explicit parent/root semantics; absent
context does not acquire fabricated IDs. Six pinned remote-detail diagnostics at
target `opentelemetry-otlp`,
`Tonic{Logs,Traces,Metrics}Client.{ExportFailed,PartialSuccess}`, use
`SafeSdkFormat` at both host fmt variants and the independent server WARN+ JSON
writer. Actual level/target/name, closed 17-code tonic names or signed scalar
rejection counts remain visible; untrusted message/details use fixed text and
selected span copies are absent. Other records delegate unchanged. This is not a
universal SDK sanitizer, global SDK hide or per-kind/coalescing/size policy.
Opaque setup and nonrecursive shutdown fallbacks remain; source-input taps are
test-only, not production or output-privacy exemptions. Setup/shutdown,
parent-assignment and field-format fallback diagnostics likewise remain local;
unfiltered severity does not relax privacy or failure-path isolation. CLI result
output and server-scoped E2E diagnostic capture remain independent. Native log
providers are process-owned. The delivered #1742 foundation, native logger and
stack/harness routing are implemented; combined runtime proof remains distinct
from this architecture projection. The numberless decision remains proposed
through feature shipping.

Native batching resolves an owned SDK `BatchConfig` snapshot at init and passes
the complete value to `with_batch_config`. The pinned processor builder
constructs a discarded environment-derived default before that replacement; this
constructor-only third-party read cannot change effective policy. No application
callback, worker, reconnect or teardown resolves effective policy again. This is
not a literal zero-third-party-environment-read guarantee. Shutdown is best
effort: acknowledgment does not certify delivery or containment of residual
blocking export work.

### Metrics

The OTLP `MeterProvider` is installed by `host::telemetry` next to the tracer,
behind the same endpoint gate ([ADR-0011](adr/0011-unified-observability.md)).
Emits go through the `host::metrics` facade, which lives in `host`
**unconditionally** — no `metrics` Cargo feature — because `host` is native-only
and therefore keeps `opentelemetry` out of the wasm closure by crate structure
([ADR-0058](adr/0058-host-crate-layering.md)). Helper arguments are bounded
enums, or a `&'static str` drawn from a closed set the call site cannot widen —
`atompub_request`'s `op` comes from a matched-route-plus-method lookup
(`server/src/atompub/router.rs:61`), not from an enum. Either way no call site
can attach caller-supplied text as a label. `init_tracing` returns a
`#[must_use]` `TelemetryGuard` whose `Drop` flushes both current providers on
ordinary exit paths, so one-shot CLI commands export buffered traces and
metrics; one binding at the `run()` dispatch boundary covers every command.
Export failures are logged, never propagated
([ADR-0011](adr/0011-unified-observability.md)).

Serve-only saturation gauges are registered in `host::metrics` as asynchronous
OpenTelemetry gauges backed by a narrow `SaturationSnapshot`. `jaunder serve`
starts the sampler only when the shared OTLP endpoint gate is configured, and
`PreparedServer` owns both the observable guard and the sampler handle for the
serve lifetime. Every 30 seconds, including an immediate first collection, the
sampler reads feed queue depth, backup last-success time, database pool
saturation, and database-declared media upload bytes into the snapshot.

`jaunder.media.storage_bytes` remains the database-declared upload total for
accounting and quota semantics. The distinct `jaunder.media.filesystem_bytes`
saturation gauge is a physical-drift diagnostic: its periodic collector walks
the complete `<storage_path>/media` tree and sums the logical length of every
regular directory entry. This includes cached, temporary, orphaned, and
future-descendant files; independently hard-linked entries each count their own
length. It does not report allocated blocks, deduplicated physical storage, or
filesystem quota usage.

OpenTelemetry callbacks only synchronously read the snapshot and never query
storage. The filesystem walk runs through Tokio blocking work outside every HTTP
request path; the sampler awaits it before another collection begins, so no two
walks overlap. A missing or unreadable path, traversal or metadata error,
symlink, or non-regular non-directory entry fails the whole filesystem sample:
the collector reports the bounded `server.metrics.media_filesystem_bytes`
diagnostic, clears that snapshot field, and emits no datapoint rather than zero
or a partial value. Storage opening returns the database pool observer beside
`StorageFactory`; the serve composition root passes the observer and exact
storage dependencies directly to the metrics subsystem. Metrics therefore add no
reason to assemble or retain heterogeneous application state.

### Errors at the boundary

The carrier owns its boundary observability:
`InternalError::emit_boundary_failure` (`host/src/error.rs`) logs six discrete
tracing fields — `error.kind`, `error.class`, `error.public`, `error.source`
(the preserved typed chain, rendered once), `error.context`, and
`error.span_trace` (the active span stack captured at error construction) — at
the level derived from the error class, and emits the `jaunder.errors` metric.
The metric is an error-event counter whose bounded attributes include kind/class
plus `error.disposition = boundary | swallowed` and
`telemetry.origin = server | client`; it is not a unique-root-cause count and it
does not carry `error.span_trace`. `server_boundary` (`web/src/error/server.rs`)
calls it with `boundary/server`, then performs only the outward wire projection
and returns the masked public error. Which fn failed is not a field: the event
is raised inside the enclosing `web.<vertical>.<ident>` span. The stdout
formatters render that span context
([ADR-0011](adr/0011-unified-observability.md),
[ADR-0017](adr/0017-error-handling-and-the-public-boundary.md)). The native OTLP
log sink uses available trace/span correlation rather than raw-stack rendering
and excludes `error.span_trace`
([native OTLP process logs proposal](adr/0224-native-otlp-process-logs.md)).

An unexpected native failure that deliberately preserves the primary result goes
through one `host::error` reporting interface, which couples the fixed warning,
active span trace, and `swallowed/server` metric so a caller cannot forget
either side. Diagnostic self-failure uses only its console/stderr fallback;
routing it through the same reporter would recurse.

The authenticated raw client-telemetry intake accepts one versioned, closed-enum
JSON event of at most 1,024 bytes from the Rust WASM client. A dedicated guard
accepts only the browser `session=` cookie, not Bearer or Basic/app-password
credentials. A per-user token bucket admits a burst of five and refills one per
minute; a one-entry-per-bucket round-robin ring prunes full buckets idle for 15
minutes in bounded 64-entry passes. The dedicated guard does not emit the
general `session_validation` metric. An accepted event becomes the fixed warning
plus a `swallowed/client` metric; a 429 leaves only generic HTTP request
observability and status.

The client logs locally first and permits one credentialed keepalive request in
flight; concurrent events are dropped, never queued or persisted. Delivery is
best-effort and carries no arbitrary source text or user value. This is a
bounded diagnostics transport, not a browser OTel SDK or direct OTLP exporter.
All client data remains untrusted operational evidence.

### Scoped server diagnostics (e2e capture)

`JAUNDER_CAPTURE_DIR` controls app-driven capture
([ADR-0049](adr/0049-app-driven-scoped-server-diagnostics.md),
[ADR-0057](adr/0057-e2e-capture-dir-contract.md)). At the relevant executable or
command root, its raw value is resolved once into an optional, valid-only
`CaptureDirectory`: absent or trim-blank input disables server capture, while a
configured non-Unicode or uncreatable directory is an error that aborts `serve`
or the `test-support` capture command. Construction prepares the directory once;
the constructed value is thereafter usable. `reset-mail` and `capture-path`
require that value and fail loudly when capture is disabled.

Each stream receives only its pure, infallibly projected leaf path; downstream
code neither reads `JAUNDER_CAPTURE_DIR` nor performs capture-directory lookup
or preparation. The filenames are defined once in `host::capture` (`mail.jsonl`,
`websub.jsonl`, `diag.log`). The diag stream is a WARN+-filtered JSON `tracing`
layer plus a panic hook appending `kind: "panic"` JSONL records through its own
`O_APPEND` handle (bypassing `tracing` to avoid deadlock). The shared
`test_support::panic_gate` verifier
([ADR-0032](adr/0032-e2e-zero-panic-gate.md)) receives the diagnostic leaf path,
scans raw bytes from the union of that stream and a required server log, and
de-duplicates by panic location with the scoped record winning. Each E2E server
instance writes those three files under its own `instance-<i>/` subdirectory
(`host::capture::instance_directory`), while the shared collector writes
`otel-traces.jsonl` and `otel-logs.jsonl` at the capture root
([per-worker E2E server instances](adr/0269-per-worker-e2e-server-instances.md)).
Per lane the E2E harness tars the whole directory out as `capture-<lane>.tar.gz`
into the [ADR-0037](adr/0037-e2e-failure-diagnostics-capture.md) artifact set.

### Committed direction

- Saturation gauges via async observable callbacks — deferred in
  [ADR-0011](adr/0011-unified-observability.md).
- A configurable diag level and an analyzer over the diag JSONL — left open in
  [ADR-0049](adr/0049-app-driven-scoped-server-diagnostics.md).
- Decomposing `commitToMountMs` at all requires first measuring frame skew per
  engine and subtracting it. Nothing does today; adding one is a decision to
  revisit ([ADR-0100](adr/0100-measurement-frames-are-not-mixed.md)).

## Deployment

Jaunder deploys as a **single self-contained server binary behind an external
reverse proxy** ([ADR-0008](adr/0008-deployment-model.md)). It never terminates
TLS itself — HTTPS is the reverse proxy's job (nginx, Caddy, …), so Jaunder
binds plain HTTP (`--bind`, default `127.0.0.1:3000`, `server/src/cli.rs:267`)
and production exposure is a proxy-configuration concern, not an application
feature. `--bind unix:/absolute/path` serves on a Unix domain socket instead:
the path must be absolute and fit `sun_path`. After taking the storage lock,
startup replaces a stale socket, one that refuses a non-blocking connect, and
refuses a live socket or a non-socket path. Graceful shutdown removes the bound
socket only while the path still names it. Jaunder never changes the socket's
mode or owner; the service manager's umask, group and directory decide who may
connect
([Unix-socket listener and Transport Peer trust](adr/0294-unix-socket-listener-and-transport-peer-trust.md)).

The direct socket endpoint is retained as the Transport Peer. `jaunder serve`
trusts no forwarding header by default; operators may declare trusted proxy
addresses or CIDRs through its CLI/environment process contract. Only then does
Jaunder derive an IP-only Effective Client IP by walking RFC `Forwarded` or
`X-Forwarded-For` from the Transport Peer toward the first untrusted hop. Both
header families must agree when supplied together, and malformed, conflicting,
over-limit, all-trusted, or unrooted evidence falls back to the Transport Peer
without rejecting the request. Neither identity is authentication or
authorization evidence, and raw addresses are not telemetry
([trusted proxy client-IP derivation](adr/0205-trusted-proxy-client-ip.md)). The
Transport Peer is either a TCP address or a Unix socket peer. A Unix peer has no
IP, so it is trusted only through the literal `unix` trusted-proxy member, and
without a usable forwarded chain it yields no Effective Client IP. Jaunder walks
its canonical, agreed chain itself for both kinds, leaving only CIDR parsing and
membership to `axum-client-addr`
([Unix-socket listener and Transport Peer trust](adr/0294-unix-socket-listener-and-transport-peer-trust.md)).
The minimal NixOS module exposes a per-instance `trustedProxies`, an empty-by-
default string list serialized to `JAUNDER_TRUSTED_PROXIES`. The owned stack
reaches each instance over a Unix socket only Caddy can open, so it sets exactly
`unix` (trust socket peers), and removes inbound `Forwarded`, leaving Caddy to
produce the trusted-proxy-aware `X-Forwarded-For` chain
([multiple isolated instances per NixOS host](adr/0297-multi-instance-nixos-deployment.md)).
CDN ranges remain Caddy configuration rather than Jaunder defaults.

**What is inside the executable.** Two `rust-embed` trees, so **no external file
is needed to serve the client** ([ADR-0003](adr/0003-asset-management.md)).
Debug builds embed too (`rust-embed/debug-embed`), retiring the debug disk reads
ADR-0003 cites as a mitigation. `server/build.rs` stages into `$OUT_DIR`, so any
asset change recompiles the crate anyway. Run-time reads would use an absolute
path that the compile cache cannot key on, so a cached lib could read another
checkout's `target/` (#2048). Request handling still touches disk for user data
— media blobs are opened per request from the storage path
(`server/src/media.rs`) — and the process writes its sole runtime identity to
`<storage>/runtime.json` and may read a PostgreSQL password file; see "Outside
the binary" below.

Startup ownership is an OS-backed exclusive `runtime.lock` keyed only by the
storage directory. `serve` acquires it before transient cleanup and retains it
through shutdown, so two processes cannot clean the same `media/tmp`. Before
cleanup it writes the canonical `<storage>/runtime.json` identity; that initial
reservation is fatal on failure. If the file identifies a live process through
its JSON `pid` plus process start time, startup refuses before cleanup. The
pre-bind reservation uses port zero; discovery consumers treat it as not ready
and reread until the bound nonzero port is published. A Unix-socket serve
instead reserves with a null `socket` and publishes its path once bound;
`jaunder shut-down` treats either bound form as ready. Address updates are
best-effort but preserve the live reservation on failure. Graceful shutdown
first stops background admission and drains every admitted job and active
measurement, then removes the canonical identity before releasing the lock;
forced process exit removes the identity and lets the OS release the lock. The
e2e and Elisp harnesses read that canonical file for this port handshake. This
retains ADR-0035's discovery contract while the
[bounded transient-data retention decision](adr/0167-bounded-transient-data-retention.md)
qualifies its JSON-as-mutex behavior and removes ADR-0144's runtime-path
override. Jobs in flight are among the work it drains.

Local shutdown control reuses that ownership identity rather than opening an
administration route. `jaunder shut-down` resolves the selected storage
directory's ready, live `runtime.json` identity to an exact OS process handle,
validates both PID and process start time, sends SIGTERM through that handle,
and waits for the captured instance to exit and relinquish the identity. Absent
external escalation, that completion follows the ordinary graceful drain; the
command cannot infer an external forced-exit cause. Missing, malformed, stale,
mismatched, and not-yet-bound (port-zero or null-socket) identities are refused
without mutation. Repeated SIGTERM is non-escalating so concurrent automation
joins the same drain; a further SIGINT retains interactive forced exit. Because
graceful shutdown takes a final backup, the wait defaults to 900 seconds
([graceful shutdown takes a final backup](adr/0250-graceful-shutdown-takes-a-final-backup.md),
amending ADR-0181's 30-second default). The bounded wait never escalates on
timeout. No administration secret or network control channel exists
([identity-verified local shutdown](adr/0181-identity-verified-local-shutdown.md)).

- `SystemArtifactInventory` (`host/src/system_theme.rs`) carries canonical
  compiled bundled Theme Packages and protected application CSS. Startup
  (`server/src/system_artifacts.rs`, `storage/src/system_themes.rs`) installs
  and verifies their bytes and atomically advances system references before
  serving. Stored metadata owns runtime digest URLs; missing or corrupt admitted
  content fails closed rather than falling back to embedded stylesheets.
- `Site` (`server/src/site.rs`, `#[folder = "$OUT_DIR/site"]`) carries Vite-
  emitted CSR runtime assets, their precompressed `.br`/`.gz` siblings, and
  `public/` assets flattened to the site root (`public/favicon.ico` →
  `favicon.ico`). The build-only native Vite manifest supplies entry and WASM
  output paths to staging, audit and projector consumers; it is excluded from
  the embedded/served site. `server/build.rs` stages assets at compile time from
  `JAUNDER_CSR_BUNDLE_DIR` (Nix) or `target/site` (host build). `rust-embed` and
  `site::serve_site` retain identity/gzip/Brotli negotiation, logical MIME,
  `Vary`, cache policy and representation-specific ETags/304 behavior.
  ADR-0175's former producer schema and graph/hash rules are no longer the
  producer contract; the proposed Vite decision records this reconciliation and
  remains in draft status
  ([proposed Vite asset-output decision](adr/0236-csr-vite-content-addressed-assets.md)).

[ADR-0003](adr/0003-asset-management.md) establishes single-binary asset
provisioning. System and custom styling share persistent content eligibility;
custom Theme Packages remain scoped rather than arbitrary global stylesheets.

`rust-embed` embeds files and looks them up but serves no HTTP, so
`site::serve_site` is a hand-written handler: it picks Brotli, gzip, or identity
bytes against the embedded variants and derives `Content-Type` from the logical
runtime asset. Every manifest-backed `/pkg/` response, including `304`, carries
`Cache-Control: public, max-age=31536000, immutable`; it also retains
`Vary: Accept-Encoding` and a per-representation ETag. Stable non-manifest site
assets, currently the favicon and generated index document, require `no-cache`
revalidation on both `200` and `304`; an unmatched SPA shell is `no-store`. Only
the data directory and the database live outside the binary, so **"single
binary" holds without qualification.** This was not always true: until #237
(closed 2026-07-17) the WASM bundle was served from an on-disk site root by
`ServeDir`. The WASM bundle's size is gated separately on raw bytes
([ADR-0106](adr/0106-wasm-raw-size-budget.md)). Rendering architecture —
leptos-CSR client plus the server-side public projector — is owned by the web
section ([ADR-0040](adr/0040-web-rendering-leptos-csr.md),
[ADR-0041](adr/0041-public-projector-and-csr-client.md)).

### Shared styling asset lifecycle

System and custom styling assets use the same digest-addressed immutable
responses and collector. Superseded bytes remain eligible while referenced and
through the one-year asset lifetime plus five-minute public-HTML freshness
window after detachment. Backup/restore preserves retained bytes and
eligibility; rollback atomically reinstalls the older release's system
references without removing newer retained content. All document consumers,
including the DB-independent thumbnail transport, use generated digest
references. The unused `StaticAssets` embed and aggregate `jaunder-themes.css`
are removed; canonical application source remains `server/assets/jaunder.css`.
Legacy `/style/jaunder.css` and `/style/jaunder-themes.css` return 404 without
aliases or SPA fallback. Previously cached legacy responses cannot be evicted by
this change; legacy documents may be unstyled until refreshed. This amends
ADR-0003's serving mechanism while preserving single-binary provisioning and the
independent CSR and Media contracts. The bounded inventory, cache policies,
upgrade/restore instructions, and upgrade-test limits are in
[application assets](application-assets.md).

### Current CLI surface

The `jaunder` binary is also the operations tool (`server/src/cli.rs:233-382`):
`serve` runs the server; `init` prepares the storage directory and database;
`create-pg-db` bootstraps a PostgreSQL database; `user-create`, `user-invite`,
and `app-password-create` manage accounts; `smtp-test` verifies mail
configuration; `backup` (directory or archive mode) and `restore` round-trip the
data, with the backup target auto-derived from the storage configuration
([ADR-0064](adr/0064-backup-target-auto-derivation.md),
[ADR-0054](adr/0054-backup-test-homing-and-uniform-restore-failure.md)); and
`site-config set/get/list/unset` reads and writes site settings. The operator
Site Settings card resolves one `SiteIdentity` aggregate: required Local title,
optional Site Tagline, and canonical base URL. It client-validates the shared
newtypes before one `update_identity` dispatch; blank tagline and base URL clear
their optional values. The composition-root-injected `SiteIdentityPublisher`
performs that aggregate mutation through its bounded write scope, atomically
advancing the publisher generation and invalidating affected feed caches. A
confirmed or commit-indeterminate result revalidates the base-URL warning, while
rollback-confirmed failure leaves that projection alone. Local's projector and
CSR consume the same resolved identity for its title, optional tagline, and
metadata; the existing public-theme `masthead` and `site-title` concepts remain
the complete Style Contract surface.

`job-queue dead-letters list` and `redrive` inspect the Retriable Jobs of every
kind, feed regeneration and publication included, and enqueue exact ones again,
under new ids; a Dead Job is not listed, since it has no row;
`list --kind feed.regenerate` or `--kind feed.publish` narrows it to one kind.
The list prints no payload or key, though a failure's diagnostic may quote
either. A redriven job runs as it was first requested, even if a newer one has
since finished.

**Transient-data cleanup.** The
[bounded transient-data retention decision](adr/0167-bounded-transient-data-retention.md)
requires database-backed transient data to have authoritative semantic expiry at
`cutoff <= now`, with physical removal once at startup and daily thereafter.
Each run receives one explicit `now` and drains eligible backlogs through
repeated fixed-size statements that release locks between batches. A database
cleanup failure is reported, does not stop later domains in the same run, and
retries during the next scheduled run. Before uploads are accepted, startup
clears `media/tmp`; failure to clear it is fatal. The policy excludes durable
Posts, revisions, tombstones, and referenced media; non-expiring sessions and
App Passwords; `feed_cache`; and external captures, and deliberately creates no
generic retention framework. Retriable Jobs of the durable job queue (its `dead`
rows), feed jobs' included, are kept for seven days after they terminate and are
then deleted in one statement, under the `job_queue` retention domain. A Dead
Job is not retained: it is deleted when it dies, and only its `job.dead` log
event remains, kept as long as the Collector keeps logs
([dead and retriable Jobs](adr/0295-dead-and-retriable-jobs.md)). Pending and
claimed jobs are work, not retained data.

`site-config` is not a free-form door. Its `key` argument is host-owned
`SiteConfigKey`, so clap rejects an unknown key at parse time, and each key
carries the validator that `set` runs before any row is written
([ADR-0102](adr/0102-config-key-closed-registry.md); the registry macro is
`host/src/config_key.rs:58,139`). `list` is the deliberate exception: it dumps
every stored row, flagging keys outside the registry as `UNKNOWN KEY` and
recognised keys holding unparseable values as `INVALID`, so legacy rows stay
visible.

`media.uploads_enabled` is the proposed site-wide
[Media Upload Capability](adr/0176-media-upload-capability-is-site-wide.md). Its
absent default is enabled; malformed physical data reads as disabled, and
storage failures propagate. Operators change the same closed-registry value
through either `site-config` or an independently saved Media Uploads card on
`/admin/site`; neither byte limits nor quotas carry capability semantics.

`posts.default_audience` stores the Site Default Audience and declares the
closed `DefaultAudience` type directly in the same registry. `SiteConfigStorage`
exposes that type at its getter/setter boundary; an absent or unparseable stored
row defensively reads as `Private`, while database errors propagate. Each User
may separately store an optional User Default Audience; absence inherits the
current site value rather than copying it, while a malformed user value rejects
resolution rather than inheriting a potentially broader site value. Post
creation resolves the User value over the Site value at the boundary, while
explicit input wins and existing Posts remain unchanged
([hierarchical Default Audience](adr/0212-hierarchical-default-audience.md)).
The stored tokens and parser come from the closed-enum convention rather than a
config-specific matcher
([ADR-0091](adr/0091-text-enum-closed-string-enum-convention.md)).

`ThemeStorage` owns typed site and author theme selections. A selection is
either one of the closed built-ins or a stable custom Theme ID; public
resolution reads the site selection first, then lets an author selection
override it. Missing, unpublished, deleted, or malformed persisted selections
fall back to Studio or the resolved site presentation as appropriate, while
storage failures propagate.

Deployment is configured by clap flags with matching `JAUNDER_*` environment
fallbacks and documented defaults
([process configuration](adr/0144-process-configuration-cli-contract.md), as
qualified by the
[bounded transient-data retention decision](adr/0167-bounded-transient-data-retention.md)).
The process-shape variables are `JAUNDER_BIND` (TCP listen address or
`unix:/absolute/path`, `:267`), `JAUNDER_DB` (database URL, default
`sqlite:./data/jaunder.db`, `:41`), `JAUNDER_STORAGE_PATH` (the data directory,
default `./data`, `:33`), `JAUNDER_ENV` (`dev` | `prod`, `:271`), and
`JAUNDER_VERBOSE` (`:25`). PostgreSQL takes its secret by either
`JAUNDER_DB_PASSWORD` or `JAUNDER_DB_PASSWORD_FILE`; the file source wins over
the variable, and either wins over an embedded URL password. `create-pg-db`
reads neither variable: it takes the application role's password from the
required `--app-role-password-file` and, when the bootstrap role needs one, the
bootstrap password from `--bootstrap-password-file`, which overrides any other
source. A file that is unreadable or blank after trimming trailing whitespace
fails the command before it connects
([`create-pg-db` password files](adr/0280-create-pg-db-password-files.md)). All
runtime environment inputs — including the observability variables covered under
[Observability](#observability) — are resolved once at an executable, command,
or test-harness composition root into narrow typed configuration, then injected
into the subsystems that own them. Library modules neither reread ambient
configuration nor receive a general environment reader or process-config bundle
([peripheral process configuration](adr/0158-peripheral-process-configuration.md)).
`prod` is load-bearing in two places: it sets the `secure_cookies` flag passed
to `create_router` (`server/src/commands.rs:546`, `server/src/lib.rs:32`), and
it disables the dev-only auto-initialization of a missing database on `serve`
(`server/src/commands.rs:501-512`).

**What the flake ships.** `flake.nix` exports `packages.jaunder` (the deployable
server binary), the narrow `nixosModules.jaunder` module, the single-host
`nixosModules.jaunder-stack` module, and, for each explicitly declared output
system (`x86_64-linux`, `aarch64-linux`, `aarch64-darwin`),
`emacsPackages.${system}.jaunder` (a standalone Emacs Protocol Client package
for installed-package lists such as Home Manager's
`programs.emacs.extraPackages`). The Protocol Client package contains the
production `elisp/*.el` modules rooted at `jaunder.el`, excluding `elisp/test/`,
`elisp/scripts/`, and documentation; it carries Nixpkgs's packaged `plz` and the
pinned `cmark` Emacs package transitively. Nixpkgs's `plz` provides its
immutable Nix-store curl executable reference, so the Protocol Client adds no
separate curl PATH propagation
([Emacs Protocol Client flake package output](adr/0191-emacs-protocol-client-flake-package-output.md)).
The system boundary reflects the pinned nixpkgs: Intel Darwin is not advertised.
Portable server, CSR, and development-tool packages are exposed on those
systems; output availability is not a production-target commitment. Production
targets `x86_64-linux`; ARM Linux is not a delivery requirement. Apple Silicon
macOS is a development-environment target checked periodically from committed
changes, not a per-WIP production package, worker or merge prerequisite.
Development shells retain Nix-pinned browsers and fonts on Linux; Darwin
explicitly provisions browsers matching the pinned Playwright version into a
writable versioned cache, without downloads on shell entry. NixOS VM checks, ELF
patching, diagnostic coverage producers, canonical screenshot updates, and theme
thumbnails remain Linux-only. Actual Safari investigation is separate from
Playwright WebKit and from mobile-device proof
([supported Nix platform and browser boundaries](adr/0234-supported-nix-platform-and-browser-boundaries.md)).
`packages.jaunder` remains the deployable server-binary output; the binary
embeds the CSR bundle, and no separate site-tree output exists. Size analysis
uses the CSR outputs directly: `dev wasm-audit report` builds `.#csrBundle`, and
`--breakdown` builds the unstripped `.#csrWasm` (`nix/packages.nix`,
[declarative NixOS deployment and package outputs](adr/0142-declarative-nixos-deployment-package-outputs.md)).
The `services.jaunder` module (`nix/nixos.nix`) declares instances as
`services.jaunder.instances.<host>`, keyed by public host name, each with its
own `enable` and the ADR-0142 operator options `package`, `bind`, `db` and
`prod`, the empty-by-default `trustedProxies` string list from the
[trusted proxy client-IP derivation](adr/0205-trusted-proxy-client-ip.md), and
`name` and `socketGroup`
([multiple isolated instances per NixOS host](adr/0297-multi-instance-nixos-deployment.md)).
`name` defaults to `jaunder-` plus the lowercased host with dots as hyphens; its
type admits only system user names of at most 31 characters, and enabled
instances must not share one. For each enabled instance the module creates a
`<name>` user/group (home `/var/lib/<name>`) and `<name>.service`, running from
`StateDirectory=<name>` (mode `0700`) with `WorkingDirectory=%S/<name>` and
`UMask=0007`. It passes `bind` and `db` through unconditionally,
`JAUNDER_ENV=prod` only when `prod` is set, and `JAUNDER_TRUSTED_PROXIES` only
when `trustedProxies` is nonempty (comma-joined), runs
`jaunder init --db "$JAUNDER_DB" --skip-if-exists` in `preStart`, and starts
`jaunder serve`. `bind` defaults to `unix:/run/jaunder/<name>/jaunder.sock`; for
that default bind a tmpfiles rule creates the directory as
`<name>:<socketGroup>` with mode `2750`, so the socket inherits `socketGroup`
(default: the instance's own group) with mode `0770`. A TCP or custom `unix:`
bind gets no managed directory. The old single-instance options fail evaluation
through `mkRemovedOptionModule`. There is no option for PostgreSQL password
injection; operators supply `JAUNDER_DB_PASSWORD[_FILE]` through the instance's
unit when needed. There is no site symlink; the module comment names #237 as the
reason. Two `nixosConfigurations` test VMs (interactive, PostgreSQL) exist for
development only.

`nixosModules.jaunder-stack` imports the minimal module and exposes
`services.jaunder.stack` as a complete single-host composition
([single-host NixOS deployment stack](adr/0196-single-host-nixos-deployment-stack.md))
for any number of instances
([multiple isolated instances per NixOS host](adr/0297-multi-instance-nixos-deployment.md)).
Each enabled `services.jaunder.stack.instances.<host>` enables the minimal
instance of the same key in production mode with its default socket bind
(asserted), `socketGroup` set to Caddy's group, and
`OTEL_RESOURCE_ATTRIBUTES=service.instance.id=<name>`, and gives its host a
Caddy vhost proxying to `unix//run/jaunder/<name>/jaunder.sock`. The shared
services run while at least one stack instance is enabled, with Caddy alone on
public ports 80 and 443 for automatic HTTPS. Application and optional
observability host names are DNS hostnames of at most 253 ASCII characters:
dot-separated, nonempty labels of at most 63 ASCII letters, digits, or hyphens,
each beginning and ending with a letter or digit; application hosts are distinct
after lowercasing. Instances listen only on their sockets and the OpenTelemetry
Collector remains on loopback; Jaunder exports native OTLP metrics, logs and
traces, and the collector routes them into persistent single-node
VictoriaMetrics, VictoriaLogs, and VictoriaTraces stores shared by every
instance. Jaunder application log ingress to the Collector remains OTLP-only,
without Jaunder journal collection or JSON parsing
([native OTLP process logs proposal](adr/0224-native-otlp-process-logs.md)).
Caddy is a separate source. Each enabled managed vhost has exactly one JSON
access logger, its NixOS `logFormat`, writing `access-<host>.log` under
`services.caddy.logDir`; the global logger writes `caddy.log` there at
`level ERROR`. The files are mode `0640`, which a tmpfiles rule also applies to
files that already exist. The Collector's `file_log/caddy` receiver tails
exactly those files, parses each JSON line (timestamp from `ts`, severity from
`level`, `msg` as the body, resource `service.name = caddy`) and sends them on a
separate `logs/caddy` pipeline to a dedicated VictoriaLogs OTLP exporter.
VictoriaLogs stores nested Caddy fields as dotted fields such as `request.uri`.
The Jaunder privacy policy does not apply to this non-Jaunder source. Caddy's
native redaction for Cookie, Set-Cookie, Authorization and Proxy-Authorization
remains its only redaction. A `file_storage` extension persists file offsets and
the exporter's retried sending queue, so Collector restarts and store outages
delay records until the queue is full. Missing a Caddy roll while the Collector
is down loses that file's unread tail. Replay is possible; exactly-once delivery
is not promised. Caddy CLI output from before its logger is configured stays in
the default journal and is not stored. Local diagnostics use the log files and
`journalctl -u caddy.service`
([Caddy structured log files](adr/0290-caddy-structured-log-files.md)). Each
store and its built-in web UI remains loopback-only. The stack sets
`trustedProxies = [ "unix" ]` for its immediate Caddy Transport Peer on each
socket; each application route removes caller-supplied `Forwarded` while Caddy
owns the trusted `X-Forwarded-For` chain. CDN ranges and vendor-header
normalization stay in Caddy configuration rather than becoming Jaunder defaults.

The services use native `/metrics`, `/logs`, and `/traces` HTTP path prefixes;
Collector exporters use the corresponding prefixed ingestion endpoints directly
over loopback. An optional distinct
`services.jaunder.stack.observability.hostName` adds a second Caddy HTTPS host
for those prefixes. It must differ from every application host after
lowercasing: same-host Caddy definitions collide and could authenticate or
replace an application route. Its Basic Auth requires exactly one complete
source: the compatible inline `username`/`passwordHash` pair or an absolute
runtime filename string `credentialsFile` with both inline fields empty
([runtime observability credentials](adr/0232-runtime-observability-credentials.md)).
Inline usernames match `[A-Za-z0-9._-]+`; complete `$2a$`/`$2b$` bcrypt and
`$argon2id$` hashes select their algorithm, while plaintext/unrecognized hashes
fail evaluation. The literal inline hash enters generated Caddy configuration
and the Nix store. File contents are never read/copied at evaluation/build; only
runtime references enter those artifacts. File-only `credentialsFileAlgorithm`
selects `bcrypt` (default) or `argon2id` without changing inline inference.

File mode requires the configured systemd package >=260, with pinned 261.2 as
the lifecycle proof target; older packages are clearly rejected for file mode,
not inline. One named `LoadCredential` provides a private read-only copy to a
literal hostname-wide auth import. The ordinary NixOS Caddy run/reload commands
consume systemd's credential environment/mount and perform native adaptation and
provisioning; no custom content validator or executable wrapper is added.
Operators supply trusted native `username hashed-password` account entries and
use `caddy hash-password` through stdin for the selected algorithm. Native
syntax/import failures reject activation; empty fragments can successfully
activate deny-all, and malformed hash internals are not necessarily provisioning
errors. The stack never substitutes unauthenticated proxy routes on failure.

`RefreshOnReload=credentials` preserves normal unprivileged shared-Caddy reload;
reload and restart can both refresh/rotate credentials, while source replacement
alone leaves active authentication unchanged. Failed reload retains the prior
parsed authenticated configuration in the healthy main process, not a guarantee
that the credential mount rolled back. A successful empty-file reload instead
replaces prior accounts with deny-all. Operators repair the source and retry;
service-operation success alone does not prove credential usability. The manager
can read a root-only source without granting Caddy direct source access. Root,
Caddy and protected runtime autosave/admin configuration remain inside the trust
boundary; unrelated local/store readers are the exposure being reduced. Caddy
authenticates every external request before proxying; ingestion never traverses
Caddy or Basic Auth. Operator provisioning/rotation procedures live in
[the deployment runbook](DESIGN.md#optional-https-observability-host-and-basic-auth).

The closed per-instance stack database choice defaults to SQLite at
`/var/lib/<name>/data/jaunder.db`. PostgreSQL mode additively enables the host's
ordinary shared PostgreSQL instance, ensures a `<name>` database owned by a
matching `<name>` login role with initialization and migration privileges, and
connects as the `<name>` system user through the peer-authenticated
`/run/postgresql` Unix socket. It creates no separate cluster, chooses no
PostgreSQL package, and assigns no PostgreSQL listener, authentication, or
global policy. On the pinned NixOS module, `enableTCPIP = false` still retains a
localhost TCP listener; the stack adds no non-loopback listener, host HBA rule,
firewall opening, or other network exposure. Other modules retain ownership of
unrelated databases, roles, listeners, authentication, and global PostgreSQL
policy. Native service options retain tuning and retention ownership. Grafana,
unauthenticated observability exposure, per-user observability accounts,
whole-host telemetry, external databases, Victoria-data backup, and
VictoriaTraces cross-version compatibility remain outside the stack contract.
VictoriaTraces supports fresh deployment and same-version restart, not
compatible on-disk upgrades or stable third-party query APIs.

**Upgrade test.** One NixOS VM test per backend asks whether a site an earlier
Jaunder wrote still works after an in-place upgrade
([upgrade test decision](adr/0265-upgrade-test.md)). The earlier build's own
`jaunder`, `test-support` and e2e package create the production-baseline records
and verify them, as the service user and with only earlier binaries touching the
database. `switch-to-configuration test` then moves the node to a specialisation
that differs only in its module instance's `package`. The lane's single server
instance, `jaunder-0`, inherits that package from the module's unit, so it is
the service that stops gracefully, and the current `preStart` migrates the
database in place, because restore requires an exact schema match
([ADR-0174](adr/0174-backup-format-and-schema-compatibility.md)). The current
e2e package verifies the same records from the author's saved browser session
and mints and revokes an App Password. There are no goldens and no second
assertion suite; the ordinary `production-baseline-flow` spec keeps create and
verify in agreement within one build.

`upgrade.yml` upgrades from the previous tag on a `v*` push, from the head
commit of its newest successful `main` run on a weekly cron, and from an
explicit `from` on manual dispatch. `dev upgrade-test --from <rev> <backend>`
runs one backend locally and `dev upgrade-dispatch` starts the workflow. The
flake exports `upgradeLib.mkUpgradeCheck`; `dev` loads the earlier flake with
`builtins.getFlake` from the checkout's own Git objects, so the main flake gains
no input and ordinary CI never builds an earlier revision
([ADR-0142](adr/0142-declarative-nixos-deployment-package-outputs.md)). The
baseline state and the demo manifest are a cross-version contract: readers
accept every version written since the latest tag. The test replaced
`tools/qualification` and its `production-baseline-*` workflows
([superseded qualification workflow ownership](adr/0239-qualification-workflow-ownership.md),
[ADR-0028](adr/0028-devtool-vs-xtask-boundary.md),
[ADR-0141](adr/0141-cargo-workspace-execution-boundaries.md),
[ADR-0225](adr/0225-nix-cached-host-tooling.md)). It does not cover breakage
inside the NixOS module itself, a browser retained across the upgrade, or the
earlier build's stylesheet URLs.

## Emacs Protocol Client

The Emacs Protocol Client is the reference authoring client: it publishes
org-mode buffers over AtomPub plus the jaunder wire extensions
([ADR-0023](adr/0023-atompub-jaunder-wire-extensions.md); the Protocols section
owns the wire format). It lives in the top-level `elisp/` directory as a single
`jaunder` package and is directly consumable through the per-default-system
`emacsPackages.${system}.jaunder` flake output; this is separate from the
deployable `packages.jaunder` server binary
([Emacs Protocol Client flake package output](adr/0191-emacs-protocol-client-flake-package-output.md)).
It is a first-class but separately-tested subproject
([ADR-0031](adr/0031-elisp-separately-tested-subproject.md)) with a self-booting
live-server integration harness, `jaunder-test--with-live-server`
([ADR-0035](adr/0035-elisp-live-integration-harness.md)) — the testing section
owns both. The floor is `Package-Requires: ((emacs "29.1"))`
([ADR-0042](adr/0042-emacs-org-atom-mapping-struct-seam.md)). The
[Elisp stateless coverage gate](adr/0162-elisp-stateless-coverage-gate.md)
censuses every production Protocol Client module and top-level source form
before testing, then reconciles every executable Edebug point with exactly one
LCOV record. A zero-stop form with exactly its single synthetic opening-line
point is structural only for `require`, `provide`, `declare-function`,
`defgroup`, and `cl-defstruct`; or `defvar`, `defconst`, and `defcustom` with an
absent, `nil`/`t`, number, string, character, keyword, quote/function-quote, or
literal vector initializer. Computed calls, variable references,
backquote/unquote, and all other evaluated or unknown initializers remain
measurable or require a marker; an ordinary point or LCOV observation on a
structural candidate fails the guard. Test files, helpers, runners,
vendored/generated sources, and byte-compiled files remain outside the census
and denominator.

`elisp/jaunder.el` is the umbrella entry point — it holds the package headers
and nothing but `require` forms for the feature modules (`elisp/jaunder.el:30`):
the format-neutral entry IR (`jaunder-entry.el`, the
`cl-defstruct jaunder-entry`), blog config and request context
(`jaunder-config.el`), soft authoring warnings (`jaunder-warn.el`), bounded
client diagnostics (`jaunder-debug.el`), timezone handling
(`jaunder-datetime.el`), the wire encoder/response harvester
(`jaunder-atom.el`), the org document interface (`jaunder-org.el`), HTTP
(`jaunder-transport.el`), the service-document capability probe
(`jaunder-service.el`), Collection/local identity inventory
(`jaunder-inventory.el`), Local Post Link mapping (`jaunder-post-link.el`),
media (`jaunder-media.el`), and the user commands (`jaunder-publish.el`).

### Reviewed add-only keyword repair

`jaunder-keyword-repair.el` separates GET-only preview from explicitly selected
application. Org's actual leading metadata parser scans direct-root Post files;
local source terms stay original. An opaque report binds configured root,
origin/User, unique Post identity, literal local byte digest, current strong
Member ETag and reviewed additions. Detached inspection data includes raw remote
XML and is private. Infrastructure/file/XML-decoding failures abort preview with
retained contextual causes; invalid or unpreservable Members produce blocked
rows rather than guessed replacements.

Apply accepts explicit ordered zero-based report indices and requires native
confirmation. Each Post revalidates current local bytes, identity and clean
visiting buffers, configuration, unique remote identity, reviewed ETag and the
complete capped canonical union. A conditional `If-Match` replacement changes
only current remote categories: existing server labels stay authoritative and
missing normalized local identities are added without relabelling or deletion.
Remote title, body, format, summary, audience, publication time/state and
identity remain intact. Only currently published/scheduled Posts qualify,
preserving stored slug/permalink under
[ADR-0130](adr/0130-current-publication-state-slug-freeze.md); drafts block.
Ordinary mutation timestamps/versions, Post Revisions and derived
rendering/search state may change. Local files, buffers, Media and sync markers
are never written.

Ordered outcomes distinguish unchanged, blocked (including HTTP 412), confirmed
2xx repaired, definite failure, and unknown remote outcome after possible PUT
without a trustworthy response. No uncertain write retries automatically.
Cancellation checkpoints completed outcomes and stops before the next Post;
there is no batch transaction or rollback. Last-application evidence is
volatile, not a persistent log. Recovery requires fresh preview and review, not
reuse of stale intent. Repair does not establish an unchanged reconciliation
baseline; later reconciliation retains the explicit reviewed choices of
[ADR-0200](adr/0200-revalidated-matched-post-pull.md) and
[ADR-0211](adr/0211-emacs-reconciliation-conflict-resolution.md).
[The maintained runbook](../elisp/README.md#keyword-normalization-and-missing-tag-repair)
owns backup, deployment, separate production approval, canary and recovery
steps.

### Local client diagnostics

`jaunder-debug.el` owns off-by-default, timestamped operation diagnostics for
the Emacs Protocol Client. Its lazy operation and field macros bypass clocks,
field producers, encoding, buffer creation and ID state while disabled. Enabled
commands and lower-level owners form correlated parent/child spans; callbacks
that run after authoring or merge setup are independent operations, not one
continuously open span. Native values, conditions and mutation checkpoints
retain their ownership, including deferred keyboard cancellation.

The core accepts only closed labels and keys, closed enum and boolean values,
and bounded numeric fields. It never accepts arguments, URLs, paths, account
names, credentials, authored content, hashes, response bytes or free-form errors
as diagnostic text. Events are bounded ASCII lines retained only in the
read-only `*Jaunder Debug*` buffer: at most 10,000 events and one cumulative
eviction marker. Explicit show, clear and disable controls own its lifecycle;
frontend exit and disabling retain existing evidence, and logging never displays
the buffer automatically. Sink or warning failures are ancillary and cannot
replace the operation's native outcome. Deferred field expressions retain their
own executable Edebug coverage points under
[ADR-0162](adr/0162-elisp-stateless-coverage-gate.md).
[The client guide](../elisp/README.md) owns the complete boundary/proof
inventory and capture/sharing procedure.

### Transport and auth

`jaunder--http-request` (`elisp/jaunder-transport.el:94`) is built on `plz`,
which drives the `curl` binary. `url.el` itself is not used for requests; only
`url-parse` is pulled in, to extract the host for the auth-source lookup
(`transport.el:54`) and to validate a configured base URL
(`config.el:25,118-120`). 4xx/5xx return as a `(:status :headers :body)` plist,
unsignalled; a transport-level `plz-error` carrying a response is converted to
the same plist, and one carrying none re-signals
([ADR-0038](adr/0038-emacs-http-transport-plz-not-url-el.md)). Because `plz`
writes headers into a curl `--config` file without escaping,
`jaunder--curl-header-value` (`elisp/jaunder-transport.el:84`) backslash-escapes
`\` and `"` — without it a strong `ETag` echoed back as `If-Match` is truncated
to nothing and the precondition never reaches the server.

Authentication is the server's app-password Basic scheme
([ADR-0014](adr/0014-atompub-authentication.md); the auth section owns details).
`jaunder--auth-secret` (`elisp/jaunder-transport.el:72`) resolves the app
password through Emacs `auth-source`, keyed on the active blog's URL **host**
(port excluded) and username, requests at most one match, and errors when no
entry matches
([Emacs auth-source App Password storage](adr/0143-emacs-auth-source-app-password-storage.md)).
`jaunder--basic-auth-header` UTF-8-encodes `user:password` before base64 per
RFC 7617.

### Org → Atom mapping

`jaunder--org->atom` (`elisp/jaunder-org.el:125`) takes no arguments: it maps
the current org buffer, non-mutatingly, to a `jaunder-entry` struct. A separate
`jaunder--atom-entry->xml` (`elisp/jaunder-atom.el:34`) renders the wire
`<entry>` by building a `dom` node and calling built-in `dom-print` — the struct
seam keeps the mapping pure-data-testable, catches field-name typos at
byte-compile time, and confines all wire knowledge (namespaces, media types,
element order, the `app:control`/`app:draft` marker) to that one serializer
([ADR-0042](adr/0042-emacs-org-atom-mapping-struct-seam.md)). Per-entry content
carries the `text/org` media type and the server canonicalizes
([ADR-0023](adr/0023-atompub-jaunder-wire-extensions.md); the Protocols section
owns it).

`jaunder--harvest-response-fields` (`elisp/jaunder-atom.el`) is the one response
reader — a namespace-aware metadata harvest, not a full Entry parse — returning
content, structured metadata, edit links, and every direct Atom
`rel="alternate"` `href` without enforcing Member cardinality. Media URLs come
from the harvested `<content src>`, while Collection inventory records one
validated alternate outcome per Member. Neither URL is reconstructed
client-side, so the server stays authoritative about URL layout
([ADR-0045](adr/0045-emacs-media-content-src.md)).

The response reader harvests the complete repeated `j:audience` set. The Org
mapper carries repeated local `JAUNDER_AUDIENCE` properties into the Entry IR.
After a successful create, draft save, or conditional update, publish writes the
returned complete audience into the local Org header in canonical order;
server-only pull and selected server-ahead refresh synthesize the same ordered
properties from the Member. Reconciliation treats audience as mutable Post
state. A changed durable-create replay checkpoints the remote identity and
validator but leaves unsent local audience edits (including omission)
local-ahead until a conditional update; an unchanged replay can reflect the
returned set
([AtomPub Post audience round-trip](adr/0207-atompub-post-audience-round-trip.md),
[durable AtomPub create intent](adr/0199-durable-atompub-create-intent.md),
[Emacs publish orchestration](adr/0047-emacs-publish-orchestration.md)).

A body-level relative Org `file` link whose filesystem path ends in `.org` is a
**Local Post Link candidate** and is claimed before media. It becomes a **Local
Post Link** only after its suffix, path, local identity, and Member identity
validate; an invalid candidate warns and aborts before server mutation rather
than becoming generic media. The exact target must be a regular file inside the
same configured root whose Post ID, slug metadata, and `<slug>.org` filename
agree with one Collection Member. Publish requires exactly one direct-child Atom
`rel="alternate"` link carrying an absolute HTTP(S) URL on the active origin
without user information, query, or fragment; duplicate links are invalid. It
substitutes the exact harvested `href` only in the sent body, without changing
authored body/link bytes, and never searches for a target, normalizes the URL,
or constructs a permalink
([Local Post Link round-trip](adr/0201-emacs-local-post-link-round-trip.md)).

The remaining media candidates are body-only Org `file:` and `attachment:`
links. `file:` targets resolve against the live authoring buffer's
`default-directory`; `attachment:` targets resolve through org-attach. Header
properties, fuzzy links, HTTP(S) links, and other non-local link types are not
candidates. After resolution, content type is selected case-insensitively from
the deterministic map `jpg`/`jpeg` → `image/jpeg`, `png` → `image/png`, `gif` →
`image/gif`, `webp` → `image/webp`, `svg` → `image/svg+xml`, `mp3` →
`audio/mpeg`, `ogg`/`oga` → `audio/ogg`, `flac` → `audio/flac`, `wav` →
`audio/wav`, `mp4` → `video/mp4`, `webm` → `video/webm`, and `pdf` →
`application/pdf`; unknown and extensionless names use
`application/octet-stream`.

The client also probes the AtomPub service document for the
`<j:extension features="…">` capability list that
[ADR-0023](adr/0023-atompub-jaunder-wire-extensions.md) defines. The optional
`format-media-type` warning caches a successful feature probe per base URL and
emits one suppressible warning per session per blog when the feature is absent
(`elisp/jaunder-service.el`). Separately, **each publish or pull** requires
fresh valid Service Document evidence, including an AtomPub Service root and
workspace. It binds the exact Jaunder-namespace, version-1 `audience`
advertisement to that operation; unavailable or malformed evidence stops before
Post mutation or local pull replacement. An explicit local audience requires
that advertisement before Local Post Link or Media work because an older Atom
processor may ignore the foreign element and publish with unintended visibility.
An advertising server must return the complete audience; omission is invalid
before synchronization is checkpointed. A valid legacy document without the
feature permits an omitted response audience and leaves local headers unchanged,
including on a selected server-ahead refresh
([AtomPub Post audience round-trip](adr/0207-atompub-post-audience-round-trip.md),
[Emacs publish orchestration](adr/0047-emacs-publish-orchestration.md)).

### Publish orchestration

The `jaunder-blogs` defcustom (`elisp/jaunder-config.el:32`) is the sole blog
configuration: it maps directories to `(:base-url :username [:format])` plists,
resolved by longest-prefix match on the buffer's directory
(`jaunder--blog-entry-for`, shared by publish and `jaunder-new-post`) and
validated loudly by `jaunder--resolve-blog` — absolute base URL with a non-empty
host, non-empty username, unmatched directory errors, trailing slashes stripped
([ADR-0047](adr/0047-emacs-publish-orchestration.md)). Alongside it sit three
`jaunder-warn-*` toggles for the soft authoring-hygiene warnings (zone mismatch,
untracked media, missing `format-media-type`), none of which ever block a
publish. Commands bind the private `jaunder--active-blog` special through
`jaunder--call-with-blog`; the transport reads it only through
`jaunder--active-base-url` / `jaunder--active-username`, which error when no
blog is active ([ADR-0047](adr/0047-emacs-publish-orchestration.md)).

The primary user-facing commands are `jaunder-new-post`, `jaunder-publish`, and
`jaunder-save-draft` (publish forced to `app:draft`). New-Post input also
exposes `jaunder-new-post-complete` and `jaunder-new-post-cancel` through its
buffer-local lifecycle keys.

`jaunder-new-post` resolves its target before creating a local Post, then
collects title, repeated Tag labels, and publication state before writing the
Org metadata block. The fresh template records the machine's timezone before
editing begins, so a failed first publish does not mutate the author's input and
the initial `#+DATE:` retains a stable interpretation across machines. Tag
completion reads the Posts Collection's inline categories from the authenticated
AtomPub Service Document; discovery failures remain visible but degrade to
free-text entry so local authoring stays available. A prefix argument preserves
prompt-free minimal-template creation: it uses the longest matching blog,
rejects a nonempty configuration with no matching root, and falls back to
`default-directory` only when the client has no configured blogs
(`elisp/jaunder-publish.el`, `elisp/jaunder-service.el`). Both creation paths
enable a buffer-local transient input mode: `C-c C-c` publishes and closes the
buffer only after success, while `C-c C-k` makes no transport request, deletes
the local draft even after an ordinary save, and closes the buffer. Existing
Posts, pulled Posts, and unrelated Org buffers never enable that mode
implicitly.

Publish performs all network mutation before any destructive local change
(`elisp/jaunder-publish.el:339`): map → validate (non-empty body; a `scheduled`
Post needs a future `#+DATE:`) → preflight and localize Local Post Links from
one read-only Collection inventory → ensure the buffer has a recorded machine
zone → media localization → Entry send → write-back → rename to `<slug>.org`.
Local Post Link localization changes only the sent body and aborts before
mutation when referenced local or Collection evidence is incomplete. Media
localization first collects candidates, then aggregates every missing,
unreadable, or non-regular resolved path into one preflight error before warning
or uploading; it next emits the untracked-media warning, uploads each equal
resolved path once, and applies right-to-left positional substitution using the
response `<content src>`. The Entry send is a `POST` create, or a `PUT` when
`JAUNDER_ID` is present, carrying `If-Match` only when the buffer also records a
`JAUNDER_SYNCED` ETag. Write-back persists `JAUNDER_ID` first, from the
`Location` header, before `JAUNDER_SLUG`, `JAUNDER_SYNCED`, `JAUNDER_SYNCED_AT`,
the resolved publish time, and the rename — so any failure, including a `412`
stale-ETag, is recoverable by a plain re-publish
([ADR-0047](adr/0047-emacs-publish-orchestration.md)). Media substitution
applies to the sent body only; the authoring buffer is never modified.

Creates go through `jaunder--create-with-retry`
(`elisp/jaunder-publish.el:312`), which retries a response-less signalled
`plz-error` or a returned 5xx response. `jaunder--http-request` converts a
response-bearing `plz-error` into the ordinary response plist, so a signalled
`plz-error` at this boundary is transport failure; non-transport failures such
as a missing `auth-source` entry propagate immediately
([Emacs auth-source App Password storage](adr/0143-emacs-auth-source-app-password-storage.md)).
Transport retry uses up to three attempts with one- then two-second backoff
under the durable create intent's `Idempotency-Key`, so the server dedups the
replay.

Before the first create request, publish durably records the key,
request-content digest, and attempt time in the local Post; every later
invocation reuses that create intent until the returned Post ID is safely
written, then removes it
([durable AtomPub create intent](adr/0199-durable-atompub-create-intent.md)). If
local content changes after an indeterminate create, replay recovers identity
but writes an explicit local-ahead marker. Reconciliation consumes that marker
independently of filesystem timestamp tolerance; only a later successful
conditional update clears it rather than marking the changed content
synchronized.

### Pull, reconcile, and durable local media

`jaunder--atom->org` (`elisp/jaunder-pull.el`) maps one authenticated AtomPub
Member response to deterministic Org-file bytes: fixed metadata-header order,
native source body, numeric Post ID, canonical slug, strong ETag sync marker,
and one captured wall-clock/zone pair. `jaunder--pull-member` validates the
inventory identity against the response, blocks an occupied root-level
`<slug>.org` before network work, and installs through a same-directory
temporary file without overwrite. Inventory exhausts Collection pagination and
joins root-level Org files to Members by Post ID; when a Collection Entry
provides one valid `j:etag`, matched-Post preview classification uses that
Member validator without an extra HTTP request, otherwise it falls back to a
Member GET. Initial and refreshed reports show synchronous progress before
fetching; `jaunder-reconcile` reports divergence without resolving it
automatically and lets the User explicitly choose a confirmed batch action.
Remote deletion remains an explicit, ETag-guarded operation.

For Org source, pull considers only body-level HTTP(S) link destinations and
reverses one to `./<slug>.org` only when its destination string exactly equals,
without normalization, one Member's harvested canonical `href` and an existing
local file in the same root has that Member's exact Post ID, slug metadata, and
filename. Only the destination span changes; descriptions, surrounding bytes,
non-link text, code, and metadata remain unchanged. Otherwise the canonical URL
stays unchanged. This localization never searches for or pulls a missing target
and remains inside the same staged-install and matched-Post revalidation
boundaries as the rest of pull.

#### Explicit batch Post transfer

`jaunder-reconcile` is an inventory and selection surface, never an automatic
synchronizer. Its persistent report supports arbitrary marks or a contiguous
active-region selection and explicit, confirmed batch push, pull, and
remote-delete commands. Operations run deterministically and sequentially;
unsafe rows are retained as blocked results rather than becoming an overwrite.
The buffer refreshes from a new inventory after completion or cancellation while
retaining the ordered terminal results from the last batch, so completed work
and independent failures remain visible and safe to retry.

Confirmed push, pull, keep-local, keep-remote and delete share one deep
`jaunder-reconcile-operation.el` owning root/active-origin/User-scoped
discovery, evidence lifetime and invalidation. Its state stays private behind
scalar interfaces and narrow callbacks, not a session or dependency holder. One
selected Post is the same flow with batch size one. Acquire at most one complete
Collection traversal when discovery is needed; deletes, link-free pushes and
immediate ineligibility do not acquire unused evidence. Local identity and
uniqueness remain freshly checked, alongside action-specific Member, strong
ETag, digest, buffer, destination and Media safeguards. Matched pull and
keep-remote perform their last local scan after Media finalization immediately
before replacement. Both directions of Local Post Link processing participate
without per-row Collection walks, retaining current local target proof and their
existing abort/preserve policies.

Known remote create/update/delete invalidates or updates the affected identity's
discovery/link evidence before later consumers, including when local completion
fails. Unknown outcomes invalidate assumptions; authoritative responses or fresh
targeted Member reads restore usable proof without guessed IDs/URLs or unsafe
write retries. Failed or partial discovery is retained rather than retried per
row or treated as valid empty/stale evidence. Operation scope ends before the
separate final report refresh; independent failures, cancellation and refresh
failure preserve ordered terminal recovery results. Interactive merge owns
separate short-lived preparation and every explicit completion scope, not
freshness across human editing. Each finish has an independent write receipt;
the merge session stores no operation evidence. Preparation adds no no-mutation
refresh. Nested same-origin/User writes invalidate affected ancestor proof even
across roots, without sharing the child's discovery. Per-send ownership prevents
older delivered responses from overriding newer nested effects; checkpoint save
and rename retain exact owned filesystem lineage rather than adopting unrelated
replacements or changed User context. Reuse accepts less repeated detection of
newly faulty global duplicate Collection Entries, never permission to overwrite
changed selected Posts or local bytes
([operation-scoped Collection evidence](adr/0218-emacs-operation-scoped-collection-evidence.md)).

A selected matched `server-ahead` Post may be pulled only after revalidating its
report-snapshotted local path/SHA-256 and remote strong ETag
([revalidated matched-Post pull](adr/0200-revalidated-matched-post-pull.md)).
After staging the complete Member and Media, installation refuses a modified
visited buffer or occupied canonical destination, atomically replaces the
current file, and then atomically renames it when the canonical slug changed. A
clean visited buffer refreshes to the installed bytes and filename without
becoming modified. A crash between replacement and rename leaves one ID-bearing
updated file that a later inventory recognizes and can finish.

Remote delete is separately confirmed with freshly reviewed strong ETags. It
uses Jaunder's retained soft deletion: a confirmed matched deletion removes its
local file only after the server's `204`, while a server-only deletion has no
local-file effect. Completed batch mutations are never rolled back; cancellation
is honored only between Posts, and rerunning the refreshed report retries only
the work that remains.

#### Explicit conflict resolution

A uniquely matched `conflict` admits explicit, confirmed keep-local and
keep-remote ordered batches, or one-Post two-way Ediff merge
([revalidated conflict choices](adr/0211-emacs-reconciliation-conflict-resolution.md)).
Each path checks the reviewed local path, bytes and identity, a clean visiting
buffer, and the fresh Member identity and strong ETag; no later ETag is silently
adopted. Keep-local prepares authored content without a local Post metadata
write, then sends a conditional PUT with the reviewed `If-Match`. Keep-remote
stages the Member and Media and reuses the matched-pull final checks and atomic
replacement/rename. Two-way Ediff compares read-only local and staged remote
snapshots; its C merge output is the separate editable scratch result, so Ediff
copy actions and direct edits land on that result. Client-owned identity, slug
and synchronization metadata come from the reviewed local Post. Exiting Ediff
cannot publish: explicit completion rechecks both sides and sends conditionally
before installing the merge locally. Initial staging failure creates no scratch;
cancellation or a blocked/unknown/partial finish retains existing edited scratch
until explicitly discarded.

A rejected PUT preserves both Posts, whereas a lost response reports an
**unknown remote outcome** without retrying or checkpointing the local Post. A
confirmed remote commit followed by failed local installation, write-back or
rename is **partial success**, never a claim of two-sided preservation. Verified
Local Media Copies and uploaded Media may persist despite a blocked Post action.
The report refreshes after operations and retains ordered terminal results even
if a fresh-inventory refresh fails; no committed Post is automatically rolled
back.

#### Local Media Copies

Pulled Org, Markdown, and HTML source localizes only format-aware link
destinations that name canonical public media on the active Jaunder origin and
contain no user information or query. Media GETs are anonymous and do not follow
redirects. The authenticated Member response and every media response must carry
exactly one canonical `X-Jaunder-Instance` UUID, and all values must match.
Computed bytes, the strong `"sha256-<hash>"` response ETag, and the canonical
URL hash must agree. External links and non-link URL text remain unchanged
([Local Media Copies](adr/0160-emacs-pulled-media-local-copies.md)). Markdown
localization delegates CommonMark meaning to the pinned upstream `cmark-el` AST.
Because the parser exposes block positions but not inline destination spans,
`jaunder-pull-media.el` retains a bounded lexical source adapter: it scans only
AST-authorized ranges and accepts only exact destinations present in the AST.
The adapter locates bytes but cannot authorize link semantics; it does not
implement block classification such as fences, containers, raw HTML blocks, or
paragraph interruption. Its source-syntax and reference-map compatibility seam
is pinned to the packaged cmark-el revision
([Local Media Copies](adr/0160-emacs-pulled-media-local-copies.md)).

Verified bytes become durable **Local Media Copies** at
`local-media/<sha256>/<decoded-filename>` under the configured root; native link
targets use the canonical percent-encoded filename exactly once to resolve that
leaf. The root is trusted, author-owned local state. Path creation and immediate
mutations reject symlinks and non-directory components, staging is exclusive,
and copies are never overwritten. A malicious replacement after Emacs's final
check remains out of scope because Emacs Lisp has no dirfd-anchored mutation.
Existing copies are hash-verified before reuse. A server-only pull stages and
verifies all distinct media, installs Local Media Copies, rewrites native links
to relative local targets, and atomically installs the Post last. Failure leaves
the Post server-only, so rerunning reconciliation retries it. An explicitly
selected matched `server-ahead` pull uses the same Media trust chain before its
separate report-snapshot revalidation and replacement path above. Verified
copies installed before an ordinary failure or crash remain safe to reuse. There
is no rollback, cache eviction, arbitrary external download, or multi-file
transaction promise.

Matched Org server-ahead pull, keep-remote, and merge staging additionally reuse
an original relative body-level Media file destination when exactly one distinct
eligible authored destination has bytes equal to the verified remote Media.
Distinctness uses exact authored destination spelling excluding fragments, so
aliases with different spellings are ambiguous even when resolving to one file.
Repeated occurrences of one spelling are allowed; filename equality is not
required. Candidates come only from the matched local Post, resolve inside its
configured root without symlink components, and must remain valid from the final
Post location. Local Post Link candidates, attachment links, absolute paths,
queries, and Org search targets are excluded. Remote verification still runs;
only the file destination is restored, preserving its authored spelling while
remote descriptions, fragments, and other edits remain authoritative. Original
files are revalidated at server-ahead and keep-remote installation. Ineligible
or stale originals use verified Local Media Copies before Post installation,
while successful reuse creates no redundant copy. Merge verifies reuse during
initial remote staging; links thereafter are ordinary authored merge content
under existing publish checks, without automatic completed-result rewrites.
Unexpected I/O errors remain failures. Server-only pull and Markdown/HTML keep
their ordinary localization policy
([verified original Media reuse](adr/0219-emacs-verified-original-media-reuse.md)).

## Domain types and invariants

The rules in this section are cross-cutting: they govern `common`, `host`,
`storage`, `web`, and the CLI alike, so they have no single subsystem home. Ten
accepted ADRs decide them. Filed under whichever subsystem happened to use them
first, several went undocumented for months; they are collected here.

### What earns a newtype, and the trailer it gets

A domain value earns a newtype when at least one of three axes applies
([ADR-0063](adr/0063-domain-value-newtype-convention.md) §1): an **invariant** a
bare primitive cannot express, a **transposition hazard** (another value of the
same primitive type is a plausible mis-pass), or a **trust boundary** (a
semantic guarantee that must not be forged). Consistency alone is not sufficient
justification for introducing one — but §5 makes _adopting_ an existing newtype
mandatory on every field, argument, return, and DTO that carries its value;
flattening it back to a primitive takes express owner approval. A genuinely
polymorphic value is an enum, not a string newtype.

The trailer is generated, never hand-written. Three derives live in the `macros`
crate — `StrNewtype` (`macros/src/str_newtype.rs`), `IdNewtype`
(`macros/src/id_newtype.rs`), `NumNewtype` (`macros/src/num_newtype.rs`). For a
string newtype the derive emits the serde bridge, `Display`,
`AsRef`/`Borrow`/`Deref<str>`, `PartialEq<str>`, owned conversions, and
`PartialOrd`/`Ord`; only the validating `FromStr` stays hand-written, because
the rule is the one per-type part. `Deref<Target = str>` is the single
sanctioned use of deref polymorphism in the repo — it retires the `.as_str()`
tax that made the pre-derive newtypes too thin to propagate. Attribute options
select the profiles (`macros/src/str_newtype.rs:464-479`): `secret` tightens the
surface to a redacting `Debug` plus `AsRef<str>` (`host::Password`), while
`secret, serde` re-opens only the validating serde bridge for the dual-target
inbound `common::ProfferedPassword`; `secret, sqlx` re-adds storability, and
`no_sqlx, no_ord` gives the bearer-token `RawToken` the full ergonomic trailer
minus storability and ordering (`common/src/token.rs:109`). Numeric IDs take the
fixed `IdNewtype` trailer (eight of them, `common/src/ids.rs:15-44`); bounded
numeric values take the parameterized `NumNewtype` one, whose bound is
declarative and re-run by `FromStr`, serde, and the column (`PageSize`,
`PageOffset`, `RowLimit` — `common/src/pagination.rs:29,62,81`), with an opt-in
`clamp` flag (`macros/src/num_newtype.rs:430`) for a public bound that should
coerce rather than reject.

String-backed domain values use one validating generated trailer. The
invariant-first question remains “is there a string this type should refuse?”,
not “does the constructor reject?” — the latter is a property of code already
written, and reading it as evidence about the value mislabelled `PostTitle`,
`PostBody`, and later `SubscriberRef`. A type for which no input is invalid can
use `FromStr::Err = Infallible`; it does not need a separate macro mode.
`#[str_newtype(infallible)]` was removed after its sole production adopter,
`SubscriberRef`, gained its non-blank invariant
(`docs/adr/0151-subscriber-reference-invariant.md`,
[ADR-0101](adr/0101-infallible-kind-is-invariant-first.md)).

ADR-0101 also replaces trusted doors with typed proof wherever a caller can
supply one. `PostSummary` applies that shape directly in its derived-summary
constructors: `from_title` accepts a `PostTitle`, and `from_body_line` accepts a
`PostBody`; each source already proves non-blankness, so these constructors only
coerce the length half of the summary invariant. They share one internal
boundary-aware truncation helper. Separately,
`truncate_at_first_sentence_or_word_boundary` is target-independent support for
the rendered-body projection: it takes the first lexical `.`, `!`, or `?`, keeps
immediately following closing punctuation, then falls back to a
Unicode-whitespace boundary or a Unicode-scalar cap.
`host::render::summarize_rendered_html` applies that helper only after its
host-side rendered-HTML extraction, leaving ammonia and HTML handling outside
the wasm and storage closures.

### Identity and label are two types, not one

A domain value that carries a canonical identity _and_ a preserved presentation
variant at different cardinalities is two composable newtypes, paired only where
both travel ([ADR-0068](adr/0068-tag-identity-label-split.md), which amends
ADR-0063's one-type-per-value shape). Tags are the applied case: `Tag`
(`common/src/tag.rs:19`) is the lowercased canonical slug — one interned row,
the browse key, the dedup key, the SQL key — while `TagLabel`
(`common/src/tag.rs:61`) is the case-preserving label, one per _tagging_.
`TagLabel::slug` (`common/src/tag.rs:86`) is infallible by construction, because
`TagLabel`'s `FromStr` validates through `Tag`'s rule: one validity source
(`TagValidationError`, `common/src/tag.rs:105`), no re-implemented validator.
Equality and dedup on labels go by slug, never by raw casing. The pattern
generalizes; tags are its only adopter so far.

Free-form raw Org `KEYWORDS` and AtomPub category terms enter through
`TagLabel::normalize_keyword` (`common/src/tag.rs`). Valid ASCII labels after
boundary trimming keep casing and hyphen sequences, including labels surrounded
by Unicode whitespace such as NBSP. Non-ASCII letters, including the Kelvin sign
whose Unicode lowercase is ASCII, reject at this new ingress boundary; stored
`Tag`/`TagLabel::FromStr` validation and existing data remain unchanged.
Otherwise the original term must be ASCII before trimming:
punctuation/ASCII-whitespace runs become one hyphen, ASCII letters are
lowercased, and hyphen edges are removed. The result must satisfy the existing
label grammar. Thus NBSP around an otherwise-invalid spaced term rejects rather
than disappearing during trim. Non-ASCII or unusable terms reject the complete
write (AtomPub `400`) before Post mutation. There is no transliteration,
truncation, fallback label, or silent category filtering. Repeated leading Org
keyword lines compose in source order, with each comma-separated term normalized
independently and empty comma terms dropped; metadata boundaries and
structured-field precedence remain unchanged. Canonical deduplication preserves
the first resulting label and enforces the existing 256-distinct-tag cap.
Structured web tag validation remains strict.

### Closed string enums

A closed string-backed enum is declared with one attribute, `#[text_enum(…)]`
([ADR-0091](adr/0091-text-enum-closed-string-enum-convention.md),
`macros/src/text_enum.rs`). It injects `strum`'s
`AsRefStr`/`Display`/`EnumString`/`IntoStaticStr` and the
`parse_err_ty`/`parse_err_fn` pair, and generates the named parse error, its
parse fn, `Serialize`/`Deserialize`, and — with the opt-in `sqlx` flag
(`sqlx_bridge` in `macros/src/text_enum.rs`) — the storage bridge. It is an
attribute rather than a derive because a derive cannot add attributes to its
item, and it must be the item's first attribute, since an attribute macro sees
only what is written below it. Enums across the workspace adopt it; those with
`sqlx` include `PostFormat` (`common/src/render.rs:26`), `TargetKind` and
`DefaultAudience` (`common/src/visibility.rs:43,180`), `MediaSource`
(`common/src/media/storage.rs`), `SmtpTlsMode`
(`common/src/smtp_tls_mode.rs:18`), and the host-owned `UserConfigKey` and
`SiteConfigKey` (`host/src/config_key.rs:206,91`).

The attribute owns the _convention_; `strum` owns the _engine_ — token mapping,
`Display`, `FromStr`, `VariantArray`, `EnumMessage`
([ADR-0075](adr/0075-adopt-strum-retire-str-enum.md)). ADR-0075 established that
by retiring the bespoke `StrEnum` derive, which had duplicated ~300 lines of a
crate already in the tree on the false premise that `strum` could not produce a
named, host-registrable parse error. `StrEnum` is deleted: `macros/src/` carries
no `str_enum.rs`. The named `Invalid<Name>` unit error it produced is preserved,
now generated without `thiserror` so an adopting crate needs no dependency
beyond `strum` — its unit-struct shape is load-bearing for `host`'s
`validation_from!`.

The generated serde serves the token only to human-readable formats (JSON,
`serde_qs`). Binary formats get the enum's structure — serde's unit variant,
indexed in declaration order — through `#[derive]` on a hidden mirror enum, so
the bytes are a plain derive's and match what `facet`-generated foreign types
expect across the Crux bridge
([binary-serde-structure decision](adr/drafts/binary-serde-encodes-structure.md)).
A string newtype keeps one string form, because its structure already is a
string. The rule reaches values a serializer meets directly or through derived
containers; inside `flatten`, `untagged` or internally tagged containers serde
reports human-readable, so the text form applies there.

### How a typed value crosses a boundary

Values are parsed at the **outermost** boundary — `#[server]` argument and
return types, CLI argument types, storage record fields and trait signatures —
and held inward (ADR-0063 §4).

**The database.** Every derive-based newtype is a first-class column type: the
derives emit a transparent, feature-gated `sqlx::Type`/`Encode`/`Decode` bridge
delegating to the inner value, plus an opt-in Postgres `PgHasArrayType`
([ADR-0071](adr/0071-sqlx-string-newtype-bridge.md)). `query_as` therefore
decodes straight into the newtype, so `query_as::<_, (PostId, TagId, …)>` makes
a swapped destructuring a compile error where two adjacent bare `i64`s made it
invisible. `Decode` re-validates for a string newtype and re-runs the bound for
a `NumNewtype`; it is an infallible wrap for an `IdNewtype`, which has no value
invariant. `Encode` is a storability capability, not a conversion — which is why
`secret` drops the bridge by default and `no_sqlx` exists. Feature isolation
keeps `sqlx` out of the wasm build, guarded by a `compile_error!` in `common`.

At the storage write boundary, the sealed explicit `StorageBind` registry admits
approved domain and persistence-role values by exact Rust type, independently of
each backend's SQLx representation capabilities. References, `Option`, vectors,
and slices preserve only an approved leaf; this retains PostgreSQL's existing
`PgHasArrayType` slice-array capability without adding a SQLite abstraction.
Native `Query`, `QueryAs`, and `QueryScalar` use `bind_storage`; native
`QueryBuilder` and `Separated` use `push_storage_bind`. Those extension traits
are the only normal value-admission APIs and directly delegate to SQLx, keeping
the native execution/fetch surface. The registry does not infer SQL-column
meaning: exact helper and storage-trait signatures retain wrong-role safety
([typed storage bind admission](adr/0169-typed-storage-bind-admission.md)).

`sqlx-newtype-bind` is the residual defense-in-depth detector. It parses every
Rust source file under `storage/src`, including test-support code, and fails
closed if its root or input cannot be read or parsed. It rejects raw bind,
builder-bind, prebuilt-argument, native-argument, and SQLx query-macro syntax;
the sole raw admissions are the typed seam's five exact direct delegations. It
follows source-visible aliases and treats uncertain receiver syntax
conservatively, but does not claim rustc type resolution, call-graph analysis,
arbitrary proc-macro expansion, or SQL-column inference; SQLx query macros are
forbidden under the root for that reason. The separate decode gate structurally
enumerates readable targets and accepts only declaration-backed bridge types,
approved foreign types, or composites whose leaves it polices; it has no
primitive or site-exception path. Intentional persisted values therefore use
explicit role-specific types, and custom row policy decodes a fully policed
intermediate row before conversion
([decision record](adr/0163-sqlx-decode-approval-is-type-only.md)). Since
ADR-0091 there is exactly one bridge implementation,
`macros/src/sqlx_bridge.rs:67`, driven by a `BridgeSpec`; the three newtype
derives, `#[derive(SqlxBridge)]`, and `#[text_enum(sqlx)]` all call it.

Because `Decode` re-validates, a row written under an older grammar or corrupted
can fail it — and on a bulk read **one bad row must not stop the scan**
([ADR-0122](adr/0122-one-bad-row-must-not-stop-the-scan.md)). Scans and lists
decode per row and skip the failures (`list_media` fetches raw rows rather than
`query_as` for exactly this reason, `storage/src/media.rs:275-325`;
`feed_urls_needing_catchup` at `storage/src/posts/syndication.rs`), so a single
unusable row costs only itself instead of 500-ing a media list or wedging the
feed worker's `last_tick` forever. Two guardrails bound it: direct single-row
lookups (`get_media`, `find_by_hash`) stay strict, and a row whose own id will
not decode fails the batch. No scan diverts a row to a destructive path. On the
job queue, a payload that will not decode makes its Job a dead letter rather
than stopping the queue, and a feed dead letter whose key is not a feed path is
listed without one. Dual-backend tests assert the skip behaviour per site.

**Time.** `common::time::UtcInstant` is the domain type for absolute UTC
instants at web and storage boundaries. It stores Jiff's canonical
`seconds: i64, nanos: i32` pair, and `value()` rebuilds the `jiff::Timestamp`;
`value()` and conversion out to Jiff remain deliberate escape hatches. The
approved #1940 architecture below is recorded before source implementation:
checked construction/TryFrom closes inbound conversion, parsing, serde, both
SQLx decoders, civil conversion and clock sampling. Display, human-readable
serde and SQLite output share Jiff's precision-nine UTC `Z` formatter; `:60`
still normalizes to `:59`. Ordinary checked arithmetic rejects
library/application overflow; named cutoff saturation uses application MIN.
`now() -> Self` visibly panics for an out-of-domain clock rather than
fabricating a timestamp. That broad parsing belongs only to `UtcInstant`, not to
fixed outer grammars: `PermalinkDate` remains civil `YYYY-MM-DD`, HTML
datetime-local remains minute with optional seconds, and Org remains structured
`DATE`/weekday/time/TZ. `PermalinkDate` holds Jiff's civil `Date` as its
year/month/day parts, and public Syndication Feed time seams use domain or Jiff
types. In binary serde formats both types encode their structure — `UtcInstant`
as `{ seconds, nanos }`, `PermalinkDate` as `{ year, month, day }` — while
human-readable formats keep the text forms above
([binary-serde-structure decision](adr/drafts/binary-serde-encodes-structure.md)).
`Date` retains its native `-009999-01-01` through `9999-12-31` range. The
approved UtcInstant range, checked after UTC offset normalization, is
`0001-01-01T00:00:00.000000000Z` through `9999-12-30T22:00:00.999999999Z`,
inclusive: pre-1970 remains supported, year zero/BCE does not. Legacy
offset/civil/Julian decode keeps its established interpretation within that
range; an identity-first storage-local compatibility reader preserves
table/column/row diagnostics during offline normalization. IANA TZDB is always
bundled. The draft publish-at `datetime-local` seam retains browser-normalizing,
non-strict conversion for gaps. The Scheduled Post editor and full new-Post
control use strict conversion: nonexistent gap times are rejected, while
ambiguous folds choose the earlier instant. The new-Post control's separate Date
and Time Apply boundary is recorded by the
[strict new-Post local publication time decision](adr/0187-strict-new-post-local-publication-time.md).
Other strict local-time seams, including Org, retain the same earlier-fold and
gap-rejection policy. These retain the domain boundary established by
[ADR-0072](adr/0072-timestamps-cross-boundary-as-utcinstant.md) and the
storage-wide `UtcInstant` seam established by
[ADR-0153](adr/0153-storage-owned-instants.md).

Storage records and traits, private rows/cursors/inputs/dialects,
`BackupManifest`, and storage fixtures carry `UtcInstant`; existing
role-specific wrappers over it remain intact. The approved
[canonical comparable-instant decision](adr/0245-canonical-comparable-instants.md)
supersedes only ADR-0153/0182's conflicting physical-byte/schema, unchecked
inbound conversion, native instant range and arithmetic restrictions. The
explicit comparison/Revision/lifecycle population in that decision uses lossless
fixed-nine SQLite text and calendar/type/NULL/range rejection; descriptive
timestamps, queue metadata, private SQLx history and numeric theme retention are
excluded. Typed writers replace selected incompatible default omissions; raw
required omissions reject. Encoding, writers, normalization, enforcement and
portable restore/export form one coherent release. PostgreSQL remains native
microseconds with finite application bounds and infinity rejection, not
nanosecond parity. Exact instants, IDs, semantic edit times, mutation versions,
nulls and publication timezone/fold remain unchanged. Org owned-UTC emission
stays in jaunder-datetime, with historical valid sync markers readable and local
DATE/zone semantics intact. Public-read APIs likewise take an explicit
`UtcInstant` `now`, preserving ADR-0027's visibility behavior. Direct
first-party Chrono and chrono-tz dependencies and uses are removed. Chrono may
remain transitively through unavoidable third-party implementation dependencies
([Jiff time model](adr/0182-jiff-time-model.md)). The instants of `job_queue`
join only the portable backup population: its PostgreSQL cells export, and its
restored cells are admitted, in canonical form, but the closed normalization and
trigger population does not include the table. That population's enforcement is
24 SQLite triggers and 12 PostgreSQL constraints.

**URLs.** The `url` crate is the sanctioned absolute-URL parser and normalizer,
and it is a direct dependency of `common` (`common/Cargo.toml:24`) — which means
it is compiled for wasm and reachable in the client binary, a cost accepted in
exchange for one correct normalization chokepoint no boundary can bypass
([ADR-0073](adr/0073-url-crate-for-absolute-url-normalization.md)). Hand-rolled
normalization and repurposing `urlencoding` as a parser are ruled out. The
chokepoint is `TaggedUrl<T>`'s `FromStr` (`common/src/tagged_url.rs:106-110`),
which parses through `url::Url`.

Because a URL role costs only a marker struct and a type alias, URLs are an
express exception to ADR-0063 §1's cost model: "consistency alone is not
sufficient justification" must not be cited to argue a role out of existence
([ADR-0112](adr/0112-role-tagged-site-urls.md)). A host-less root-relative
reference is a distinct grammar, not a `TaggedUrl` — it is `RootRelativeUrl`
(`common/src/root_relative_url.rs`), decided under #560 rather than by an ADR.

### Absence is named where it can occur

Where a row can genuinely be absent, the code names it; everywhere else it is
left alone ([ADR-0108](adr/0108-absence-is-named-at-its-source.md)).
`MissingRow { what }` (`storage/src/error.rs:28`) is a standalone error naming
an absent required row, and `RequireRow::require_row`
(`storage/src/error.rs:53,62`) is its one-line partner on an `Option`. It still
pages — a required row that is absent is a real invariant violation — but the
operator learns _which_ row instead of reading `"storage operation failed"` with
`"no rows returned"` buried in the source chain
(`From<MissingRow> for InternalError` routes through `InternalError::server`,
`storage/src/error.rs:34-43`). `fetch_one` stays correct and is not discouraged
where the row is structurally guaranteed — a bare aggregate, `SELECT EXISTS(…)`,
`INSERT … RETURNING` with no `ON CONFLICT` — and the blanket
`From<sqlx::Error> for InternalError` stays, so a `RowNotFound` arriving there
marks a caller defect. This is deliberately **not enforced**: a mechanical ban
on `fetch_one` was built and removed, because it cannot read SQL and so forced
~17 correct calls into `fetch_optional` plus a panic path. Whether a row can be
absent is a per-query judgement.

### The error model

Expected failures are typed, not collapsed into an opaque carrier: discrete
`thiserror` variants in `storage`/`common` enums — `UserAuthError`
(`storage/src/users.rs:60`), `PerformCreationError`
(`storage/src/post_service.rs:292`), `UpdatePostError`
(`storage/src/posts/errors.rs`), `MailError` (`common/src/mailer.rs:45`), and
some two dozen more — so matching on `NotFound` versus `Unauthorized` versus
`SlugConflict` remains possible
([ADR-0017](adr/0017-error-handling-and-the-public-boundary.md) §1).

At the point of failure a cause is never flattened to a `String` (§3). A single
concrete source travels via `#[from]`/`#[source]`; a variant that legitimately
wraps unrelated error types carries `#[source] Box<dyn Error + Send + Sync>`,
which stays `downcast_ref`-able so the boundary can still classify a
`sqlx::Error` by SQLSTATE or pool timeout; and where there is genuinely no
underlying error object, the offending _value_ is carried as context rather than
a source being invented.

Preservation also governs continued-after-error paths. Expected validation or
domain rejection may become ordinary control flow; an unexpected infrastructure,
I/O, browser, subprocess, invariant, or decode failure must propagate with its
typed source. If an intentional degradation or preservation of the primary
result requires continuing, the site reports the failure before continuing and
explains why continuation is correct. This is a semantic judgement rather than a
ban on `.ok()`, `unwrap_or`, `let _`, `Err(_)`, or `map_err`, each of which also
expresses legitimate expected control flow
([ADR-0017](adr/0017-error-handling-and-the-public-boundary.md)).

Short-lived host-tool and in-derivation tool processes do not install the
application OTel provider: a population/correctness failure fails the command,
while a legitimate ancillary or cleanup failure preserves the primary result and
writes its typed source with static context to stderr.

Internal detail reaches a client only through the masking boundary (§2). The
leaky public constructors `WebError::storage`/`WebError::server` are removed —
`WebError` (`web/src/error/wire.rs:12`) exposes no constructor that serializes a
raw source chain. The operator carrier is `InternalError`
(`host/src/error.rs:94`), which holds `kind`, `class`, `context`, the exact
public message, and the preserved `anyhow` source; the public message it masks
storage and server failures with is fixed (`"storage operation failed"` /
`"server operation failed"`, `host/src/error.rs:161-179`). These are the T1 and
T2 layers of the one-way error pipeline the Web frontend section describes; that
section covers the T2→T3 projection and why the boundary cannot leak by
discipline failure, and is not repeated here.

## Testing

`CONTRIBUTING.md` remains the how-to; this section records the architecture of
the test suites. The gates that run them are the next section.

### The dual-backend harness

The harness — the `Backend` enum, `TestEnv`, per-test DB provisioning, and the
rstest templates — lives inside `storage` as the `test_support` module, gated
`#[cfg(any(test, feature = "test-support"))]` (`storage/src/lib.rs:47-51`)
([ADR-0033](adr/0033-shared-db-test-harness-crate.md)). Its
`storage/src/test_support/mod.rs` facade declares the nine cohesive leaves
(`backend`, `feeds`, `invites`, `job_queue`, `media`, `post_service`,
`postgres`, `posts`, and `users`) and re-exports their public harness surface
([ADR-0128](adr/0128-mod-rs-assembles-module-surface.md)). `storage`'s own tests
reach it through `cfg(test)`; external test crates enable the `test-support`
feature. `TestEnv` privately owns the `StorageFactory`, exposes focused
factory-backed accessors, and keeps the backend-specific `TestBase` public only
for lifecycle and backend-level assertions. This gives every test exact
dependencies without assembling application state while retaining backend
provisioning and storage's own tests in one crate instance.

`Backend::setup()` is an awaitable typed builder whose bare form establishes the
shared HTTP-test site baseline: Open registration and the canonical
`https://example.com/` base URL. Typed overrides cover registration, optional
base URL, aggregate backup configuration, and aggregate media limits; all
selected rows commit through one confirmed write scope after migration and
before `TestEnv` is returned. `.pristine()` is the explicit, mutually exclusive
request for no site-config rows, while `base_url(None)` omits only that default
row. Production's absent or invalid registration policy remains Closed; the Open
policy belongs only to the test fixture
([typed test site-config baseline](adr/0170-typed-test-site-config-baseline.md)).

The four templates live with their backend provisioning in
`storage/src/test_support/backend.rs`: `backends` and `backends_matrix` (both
dual; the second is the `#[values]`-based variant), plus `sqlite_only` and
`postgres_only` (`backend.rs:560-590`). The backend axis of `backends_matrix` is
`#[values]`-based because a `#[case]`-based axis cannot coexist with a test's
own named `#[case]` rows; it composes as rows × backends, and the attribute
order is `#[apply(backends_matrix)]`, then the `#[case::name(..)]` rows, then
`#[tokio::test]` ([ADR-0124](adr/0124-rstest-reuse-cross-module-templates.md)).
Each template is `#[export]`ed, so it expands to a name-mangled `macro_rules!`
that a plain `use storage::test_support::backends;` brings into scope and
`#[apply(backends)]` then resolves **by bare name** — no
`#[apply(path::to::template)]` and no `pub use` re-export (ADR-0124;
`storage/src/test_support/backend.rs:572-590`). That is why the templates stay
in `storage::test_support` rather than moving to a consumer.

A storage test is homed by what it proves
([ADR-0053](adr/0053-storage-test-homing-and-dual-backend.md)): a backend-common
contract is written `#[apply(backends)]` and lives in the generic home module
beside the store it exercises, because a dual-backend test inside a dialect file
(`storage/src/sqlite/media.rs`) is self-contradictory. A single-backend test is
_presumed_ a Postgres coverage gap and converted, unless its subject is
backend-exclusive syntax or introspection — Postgres `CREATE ROLE`, SQLite
`PRAGMA`/`sqlite_master`. "Error path", "lazy/closed pool", and "the seed SQL is
written in one dialect" are explicitly not decisive reasons.

The `test-backend-pattern` guard
(`tools/repository-policy/src/source_contracts/test_pattern_check.rs`) enforces
this over **both** `storage/src/` and `server/tests/`: every `#[tokio::test]`
must carry a backend template or one of two exemption markers,
`// guard:no-backend` or `// guard:low-level-db`, each with a reason
(`test_pattern_check.rs:83`). The second also exempts a low-level test from the
dialect-homing rule. It also checks placement — a dual template inside a dialect
directory, or a mismatched single template, is an error — and requires a
`// reason:` on a single-backend keep. Plain synchronous `#[test]` units are
never flagged.

The same reasoning governs test doubles
([ADR-0103](adr/0103-prefer-real-harness-over-mirroring-fake.md)): when a fake
would have to reproduce backend behaviour to be useful, use the real harness
instead. `InMemorySiteConfig` was deleted for that reason and its tests became
dual-backend. `MockSiteConfigStorage` stays, because its call sites assert
_non-interaction_ — a bare `::new()` panics if anything calls it, an assertion a
real store cannot express.

Test-only fault-injection hooks are gated on
`#[cfg(any(test, feature = "test-utils"))]`, not bare `#[cfg(test)]`, so
cross-crate integration tests can drive them dual-backend
([ADR-0026](adr/0026-test-fault-injection-hooks-feature.md); the live hook is
`hash_password`'s at `storage/src/helpers.rs:392`). Note that `test-utils` and
`test-support` are two different features: `test-utils` carries the mocks and
the injection hooks, `test-support` carries the harness.

### Server integration tests

The server integration tests are one binary, not six
([ADR-0067](adr/0067-server-integration-tests-one-binary.md)): `autotests` is
off and a single `[[test]]` target points at `server/tests/main.rs`, which
declares `mod helpers;` once and one module per subsystem (`atompub`, `feed`,
`misc`, `projector`, `storage`, `web`). `helpers` therefore compiles once, and
six crate-level `#![expect(clippy::unwrap_used, clippy::expect_used)]` collapse
into the one at `server/tests/main.rs:9`. The accepted cost is lost build
isolation — a compile error in any subsystem fails the whole target.

Backup is a cross-backend _contract_ (a portable dump), so its tests are homed
here rather than in `storage`
([ADR-0054](adr/0054-backup-test-homing-and-uniform-restore-failure.md)):
`server/tests/misc/commands.rs` holds the per-backend round-trips and negatives,
`server/tests/misc/backup_interop.rs` the cross-backend hops and the four-hop
`postgres→sqlite→postgres→sqlite` cycle — seeded from Postgres on purpose, so
every timestamp is pinned at microsecond precision from the first store and both
same-backend dump pairs are byte-comparable. A constraint-violating restore
fails uniformly on both backends: `BackupError::ConstraintViolation` with the
target unmodified (`storage/src/backup/error.rs`; Postgres maps its SQLSTATE
class at `storage/src/postgres/backup.rs:28`).

### The e2e suite

Each browser E2E lane is a NixOS-test VM running Playwright against a real
served instance. One JSON catalog, `end2end/e2e-lanes.json`, defines the
retained topology consumed by Nix and runtime artifact verifiers. Pinned `jq`
projects CI matrices at runtime; Actions `fromJSON` consumes that data rather
than maintaining a second lane list in workflow YAML. Per backend, Chromium has
three isolated lanes (`--shard=1/3` to `--shard=3/3`) and Firefox five
(`--shard=1/5` to `--shard=5/5`), each selecting the browser's one `<browser>`
project. The project has no dependency, so plain sharding runs every test
exactly once per pair. Shards are sized by one per-browser duration weight
string (`shardWeights`, exported as Playwright's `PWTEST_SHARD_WEIGHTS`) rather
than by test count; its part count is the browser's shard count. The weights are
integer percentages. Playwright gives each shard a contiguous slice of the
ordered test-group list in proportion to its weight, so the weights are derived
by replaying that assignment over per-test durations from CI lane reports, plus
each lane's fixed VM boot and seed cost, and choosing the integers that minimise
the slowest predicted lane. Chromium takes three shards and Firefox five because
that predicts the same slowest lane as five shards for both browsers, with fewer
Chromium runner-minutes. Unsplit catalog lanes are disabled; unsplit Firefox
workers=2 and workers=4 remain package-only measurement controls
([distributed CI lane topology](adr/0203-distribute-ci-validation-and-firefox-e2e-lanes.md),
[split Chromium E2E lanes](adr/0253-split-chromium-e2e-lanes.md),
[weighted shards](adr/0262-serial-theme-e2e-lane-and-weighted-shards.md); their
serial lanes for visual, global-state and Theme projects are retired by the
[per-worker E2E server instances decision](adr/0269-per-worker-e2e-server-instances.md)).
Each lane's one- or two-hex-digit `traceSeed` expands to a distinct trace id.

CI runs sixteen lane-qualified producers with `fail-fast: false`, all under the
shared 1500 s Playwright cap. Every lane runs its browser's independent
unsharded preflight census, then emits its own report, lane and duration
manifests, phase sidecar, trace capture, journals, and Playwright archive. A
`!cancelled()` host reconciliation job per backend/browser pair downloads its
producer artifacts (three for Chromium, five for Firefox), proves the exact
census/report/manifest union, and independently validates retries, timed-out
attempts, panic phases, and boot traces. Duration pressure is a reported signal,
not a verdict. A `timedOut` attempt fails at any retry. Any other attempt at 80%
or more of its effective timeout passes. Its lane producer writes a
`Duration pressure` warning annotation per lane and step-summary lines, and
`dev pr-watch` (hence `dev pr-land`) reads those annotations back into `warning`
events in its handoff
([duration pressure is a signal](adr/0272-e2e-duration-pressure-is-a-signal.md)).
Missing, duplicated, misidentified, malformed, or failed evidence fails
reconciliation; failed producers are still awaited and their recoverable
evidence remains an aggregate input. The stable result-only `e2e gate` requires
every producer, the `Merge-queue verdict` job that projects the catalog, and all
four reconciliations; for a documentation-only change it requires that job and
the E2E jobs skipped
([documentation-only CI scope](adr/0266-ci-documentation-only-scope.md)). Local
`dev validate` inherits the non-E2E Elisp verdict, then calls the same
synchronous `dev e2e` workflow; it does not rerun live ERT
([distributed e2e](adr/0034-ci-e2e-matrix-distribution.md)).

#### `dev` E2E workflow (#1890, #1965)

`dev e2e` is the default full local workflow. `dev` exposes the full workflow,
one parameterized producer, artifact-only backend/browser reconciliation and
explicit `e2e-regenerate-coverage` snapshot regeneration. Ordinary workflows
verify without regenerating. `scripts/e2e-workflow` uses `xargs -P` for bounded
admission and normalizes child failures so all enabled producers are attempted.
Every pair's reconciliation runs after producers settle, even when evidence is
absent or producers failed. The aggregate remains failed if any producer or
reconciliation failed. CI owns its standard matrix, `needs`, `!cancelled()`,
artifact transport and aggregate job; reconciliation still executes after
missing/failed artifact downloads.

Nix retains the existing lane installables and required capture-retention,
writer-quiescence and archive hash/size checks. The producer helper retains GC
roots, parks the invocation's `nix build --json` output and lifts diagnostics
before returning the real producer failure. Every producer only verifies its own
lane. Server-function coverage belongs to the SQLite/Chromium reconciliation: it
reconciles that pair's lifted artifacts first, then extracts each lane's capture
on its own and unions the coverage
([split Chromium E2E lanes](adr/0253-split-chromium-e2e-lanes.md)). Failed kept
outputs remain diagnostic only, and a failed phase fails reconciliation.
Artifact verifiers read runtime lane/catalog expectations; the embedded Rust
catalog, Rust lane scheduler and E2E result/report envelopes are deleted.
Reusable ownership, retry-duration, boot-trace and coverage verdicts stay in
place. Static inventory checking remains independent and regeneration explicit.
No new receipt/schema or hidden-omission guarantee is introduced: authority is
bounded by the existing producer-observed archive and tested population checks.
Focused workflow/failure proofs do not establish a full VM/browser matrix pass.
See the
[Just E2E workflow ownership decision](adr/0238-just-e2e-workflow-ownership.md),
whose workflow `dev` now owns
([Python `dev` runner](adr/0251-dev-runner-replaces-just.md)).

`end2end/playwright.config.ts` is the one config, loaded verbatim by both the VM
and the host loop ([ADR-0051](adr/0051-single-playwright-config.md)). Each gated
browser has exactly one project, `<browser>`, defined in
`end2end/e2eProjects.ts`, running every test, `@visual` included, under the
run's retry policy. It has no dependency, because Playwright's `--shard` runs
dependency projects in full in every shard. Lanes, host E2E and wasm coverage
all select `<browser>`; the upgrade test selects its own `chromium-upgrade`
project. Chromium and Firefox each own one Linux baseline per state under the
owning spec's adjacent `*.spec.ts-snapshots/` directory; the project's
`snapshotPathTemplate` names them `<name>-<browser>-visual-<platform>.png`. The
filename carries browser identity but not backend, so SQLite and PostgreSQL
compare the same expected image. WebKit runs no visual test and has no baseline.

Every Playwright worker owns its own Jaunder server instance and database
([per-worker E2E server instances](adr/0269-per-worker-e2e-server-instances.md)).
The harness starts one instance per worker, each with its own port, database,
storage root and capture subdirectory, and describes them in
`JAUNDER_E2E_INSTANCES`: a JSON array of
`{ baseUrl, db, storagePath, captureDir }` entries. `end2end/tests/instance.ts`,
imported first by `fixtures.ts` and `helpers.ts`, is the only module that reads
instance variables at load. A worker selects the entry at its parallel index,
sets `BASE_URL`, and overwrites `JAUNDER_DB`, `JAUNDER_STORAGE_PATH` and
`JAUNDER_CAPTURE_DIR`, so the `test-support` children it spawns reach its
instance. The runner process (spec loading, `--list`, census, reporters) binds
nothing, and its `BASE_URL` throws when used, so nothing the runner forks
inherits an instance's environment. `playwright.config.ts` fails at load when
the map's length differs from `workers`; single-server callers pass a one-entry
map with one worker. The performance check runs one generated instance. The
wasm-coverage checks have no collector, capture or gates, so they keep the
module's own `jaunder.service` and share one single-server instance map. The
upgrade check runs on its lane's single instance, `jaunder-0`. In lane VMs
`nix/checks.nix` (`e2eInstances`) generates `jaunder-<i>` units on port `3000+i`
that inherit the module's evaluated `jaunder` service config and environment,
overriding only the per-instance values; the module's own unit is masked.
PostgreSQL lanes create database `jaunder_<i>` per instance with
`jaunder create-pg-db`. The OTel collector stays shared, because traces
correlate by trace id. Every lane runs two workers on two vCPUs; every Firefox
lane has a 4 GiB guest with a 2 GiB disk, and every Chromium lane a 3 GiB guest.
Every lane records its guest memory headroom in `lane-memory-<lane>.txt`, and
sizing changes are judged from that file (#2092).

Because a worker runs one test at a time, no two tests share a server
concurrently, and the suite follows one state rule instead of quarantine: a test
establishes the global state it depends on and asserts nothing about global
state it did not set. Nobody cleans up, and there is no reset, restore or
snapshot infrastructure. `@visual` tests follow the same rule: each seeds its
own fixed-name user and calls `setSeededSiteAppearance`
(`end2end/tests/visual.ts`) before rendering, so visual needs no fresh database
and no ordering. A retry that lands on the instance where its earlier attempt
seeded the user signs in to it (`signInAsVisualUser`) instead of seeding it and
its Posts again.

Exact comparison is a controlled rendering seam: Nix supplies one DejaVu-only
fontconfig universe to both host and VM browser processes, while
`end2end/tests/visual.css` applies screenshot-only font/animation/caret
stabilization. Comparisons allow zero differing pixels. The public timeline's
timestamp is the sole dynamic mask.

Normal host/VM differences are invocation flags set by the host driver —
`--reporter=html,line`, `PLAYWRIGHT_HTML_OPEN=never`, and a default of
`JAUNDER_E2E_WORKERS=1` (the host serves a debug CSR build; the VM keeps the
config default of 2). The host loop is `dev e2e-local`
(`tools/dev/dev/e2e_local.py`, Python inside `dev` since #2066), which owns the
build, one `jaunder serve` per worker on its own ephemeral port and SQLite
database, seeding each, Playwright, stop/reap, and per-instance diagnostics
verification. Every child runs in its own process group (`dev/supervision.py`).
A stop sends TERM to the group, waits ten seconds, then KILLs the group and the
descendants a `psutil` snapshot found, so Playwright's detached browsers are
included. A first INT/TERM/HUP stops the running consumer and runs teardown in
full. A further signal, or any signal during a server stop, escalates that stop.
The run exits 128+n. Readiness matches `runtime.json`'s pid against the child,
which `dev` holds unreaped until teardown. Each step is printed in the summary
on stdout and recorded as a span. A positional filter applies to the browser's
one project, with no prerequisite ordering. The driver drains Playwright's
output while it runs, so a large report cannot block it on a full pipe. Its
`--update-visual-snapshots` mode builds release CSR once, then gives Chromium
and Firefox separate complete server/database/capture lifecycles. Each
instance's stderr is streamed unchanged to the live terminal and a file in its
capture subdirectory; stopping the child closes the pipe so the driver can drain
that journal-equivalent input before invoking the shared zero-panic verifier for
that instance.

Ordinary host E2E selects `.#sandboxArtifacts`: a source-consistent immutable
set with debug-profile server and seed executables and the selected debug CSR
embedded in Jaunder. `--update-visual-snapshots` selects
`.#sandboxArtifactsReleaseCsr`, embedding the existing release CSR while keeping
the host and seed executables debug-profile; there is no separate release-CSR
flag. E2E admits tracked dirty and intent-to-add inputs through the existing
package `sourceAdmits` predicate and refuses relevant omitted untracked inputs
before building. A set `JAUNDER_CSR_BUNDLE_DIR` is refused before artifact
selection, server startup or seeding, with unset guidance; e2e does not silently
ignore it or fall back to Cargo/site output. This refusal is specific to the e2e
immutable artifact contract; the variable remains a build-time input for Nix
packages and an explicit input for `test-local` and manual Cargo/Vite workflows.

Each e2e invocation creates a unique output link under
`.xtask/gcroots/e2e-local-*` and retains it through browser lifecycles and
server/collector teardown. Nix owns immutable artifact identity, store
concurrency and reuse. E2E selects no mutable checkout application outputs and
takes no `.xtask/host-artifacts.lock`; handled foreground SIGINT/SIGTERM still
stops consumers before capture finalization and root release. The Nix daemon and
shared store workers are not owned child processes.

#### Standalone UX sandbox owner

`dev sandbox [NAME]` is the single public front door for interactive UX
sandboxes. It builds the focused root-workspace `ux-sandbox` binary and forwards
exact argv. One Tokio runtime directly owns async processkit children/groups;
the helper has COTS-only dependencies, with no host-tool, host or test-support
Rust dependency and no shared-runtime crate. The former host-driver sandbox CLI,
dispatch and result/report path are retired. `dev e2e-local`'s Python process
supervision is not a shared sandbox runtime.

The helper builds current debug host artifacts, starts on an ephemeral loopback
port, prints the discovered URL, and owns foreground signal handling. Omitted
names use disposable storage; named workspaces persist database, configuration,
Media, and profile metadata under `.xtask/sandboxes/NAME`. A stable
parent-directory workspace lock is exclusive for recovery/create/reset and
server-generation transitions, then shared by a ready server or one-shot
operational command for its full active lifetime; a separate server lease
rejects a second sandbox server. The server retains its distinct storage-local
runtime lock. Reset publishes a fully seeded sibling through a recoverable
two-rename protocol; resume runs migrations but never reapplies profile
fixtures. Passing arguments after `--` runs an allowlisted Jaunder operational
command against an existing named workspace without exposing lifecycle or
storage selectors. Atomically published ready/stopping lease metadata pins the
executable generation: a live command must match the server's content
fingerprint, while mismatch or an unmanaged runtime-lock holder rejects before
the command opens and potentially migrates the database.

The public `dev sandbox` front door now executes
`nix run --no-update-lock-file --no-write-lock-file .#ux-sandbox -- <args>` from
the active checkout, retaining positional literal argv. The private
`nix/ux-sandbox.nix` package uses existing Cargo closure/filter/placeholder and
Crane mechanisms to compile only the dev-profile helper and its required local
package closure. It retains workspace manifests/configuration, root lockfile and
pinned toolchain, not unrelated application/CSR implementation, public assets or
documentation. Root Cargo metadata also requires the retained SQLx SQLite path
patch and parent license notices; these are source inputs, not compiled helper
SQLx dependencies. Its helper-specific dependency artifact is separate from
product Cargo artifacts; patch inputs, shared manifests, lock/toolchain inputs
and required helper dependencies can still invalidate it.

Tracked-dirty and intent-to-add helper inputs participate in Git-flake capture.
New untracked helper inputs are omitted without automatic refusal by bootstrap;
users must add or intent-to-add them. No staging or pre-bootstrap admission
mechanism is introduced. The old Cargo route already supported warm reuse; no
warm-speed or cache-hit guarantee follows from switching to Nix. The existing
`validate-test-checks` CI job requests the ordinary helper build after unchanged
Cachix setup. Eligibility/request wiring is not evidence of actual CI
completion, upload or later substitution.

Application preparation is a separate unchanged admission step. Before selecting
application artifacts, the helper checks relevant untracked checkout inputs
against the selected Nix source and refuses omitted inputs. It then invokes Nix
interruptibly for `.#sandboxArtifacts`, a single immutable set containing
debug-profile Jaunder and test-support executables, with the debug CSR embedded
in Jaunder. A fresh `.xtask/sandbox-artifacts-*` output link is retained through
preparation and the full server or command consumer lifetime. Nix owns store
build concurrency; sandbox no longer publishes mutable checkout application
artifacts or takes `.xtask/host-artifacts.lock` for preparation. The separate
named-workspace, server-lease and application runtime locks remain unchanged.

Jaunder embeds the selected CSR at build time; there is no runtime CSR path. The
existing `server/build.rs` build staging remains in use. Profile seeding stays
an out-of-process `test-support seed-sandbox-profile` operation under ADR-0046;
its stdout is captured and withheld from operational command output while stderr
and exact child status are retained. The helper owns its narrow runtime-info
identity/address parser and HTTP readiness probe rather than sharing
`dev e2e-local`'s. Once ready, it prints the URL and, for a nonempty profile
(including a named resume's recorded profile), the seeded `user` and `operator`
development credentials. Empty profiles do not print credential hints.

First SIGINT/SIGTERM initiates graceful drain; ProcessKit owns the ten-second
automatic group-stop escalation. A subsequent SIGINT may force earlier; repeated
SIGTERM does not escalate. Application code waits for the direct child
concurrently with group stop and preserves the initiating status (130/143), or
the child's status if no signal initiated shutdown. If a successful force report
still lists members after direct-child reap, the application makes one bounded
follow-up ProcessKit stop/report with a five-second grace and escalation
disabled, consuming further signals without restarting that operation. Cleanup
requires both direct-child reap and an explicit empty-group report. An
unconfirmed stop/wait logs diagnostics and retains process/group and application
guards rather than polling/retrying or releasing storage. This is not a
universal OS guarantee or a claim that ProcessKit is defective based on an
instantaneous PID state. The Nix daemon and shared build workers are not owned
children. The separate `jaunder shut-down` wait/no-escalation contract remains
ADR-0181, with the 900-second default wait from
[graceful shutdown takes a final backup](adr/0250-graceful-shutdown-takes-a-final-backup.md).

The design is recorded in the accepted
[standalone UX sandbox lifecycle decision](adr/0244-standalone-ux-sandbox-lifecycle.md);
its `just sandbox` front door is now `dev sandbox`
([Python `dev` runner](adr/0251-dev-runner-replaces-just.md)). It is a narrow
ADR-0028 placement exception and partially supersedes
[host UX sandbox lifecycle](adr/0180-host-ux-sandbox-lifecycle.md) only for the
sandbox owner and literal signal-escalation clause. The immutable Nix artifact
selection further replaces mutable application artifact publication only in
sandbox and `e2e-local`; `test-local`, its checkout-local artifact lock, and
manual `dev build-csr`/`target/site` keep their own paths. The separate helper
bootstrap now uses its Nix package, without changing application selection,
persistence, profiles, reset/recovery, admission or application lock contracts.
ADR-0058's host-floor boundary is unchanged.

Removing the sandbox-specific host-driver protocol and synchronous runtime
bridges reduces ownership indirection and cross-package coupling. The focused
package, manifest, separately filtered Nix helper bootstrap, application
artifact composition and duplicate readiness adapter are retained costs.
Lifecycle and storage responsibility stays in the helper; independent e2e
orchestration stays in `dev e2e-local`. Neither responsibility is eliminated.
This is a structural simplification, not a performance-improvement or cache-hit
claim.

Specs are parallel-safe by construction. Per-test identity fixtures in
`end2end/tests/provisioning.ts`, composed only by `end2end/tests/fixtures.ts`
([ADR-0039](adr/0039-e2e-parallelism-via-per-test-identity-fixtures.md)), give
each test its own account: `user` provisions a uniquely-named account out of
band, `mailbox` is a recipient-scoped cursor-tracked mail waiter, and
`verifiedUser` adds the verification flow. Global site state is isolated by the
per-worker instances and the state rule above, which replace ADR-0039's serial
quarantine. The catalog and census require every test, visual included, exactly
once per backend/browser pair
([distributed CI lane topology](adr/0203-distribute-ci-validation-and-firefox-e2e-lanes.md)).

The config also carries a `webkit` project, but the gate never runs it: the
retained catalog enumerates Chromium and Firefox only. It is for host-local
investigation and excludes `admin-site`, `invite`, `production-baseline-flow`
and the visual tests. Each browser's visual coverage runs exactly once per
backend, in whichever shard Playwright assigns it. Visual coverage adds no
backend-specific baseline. Timeout budgets are stated for Chromium and scaled
per browser ([ADR-0012](adr/0012-environment-aware-timeouts.md)) —
`slowBrowserTimeoutMs` for an individual wait and the ambient whole-test budget,
`slowBrowserFirstNavigationTimeoutMs` for the coldest navigation. The `chromium`
project keeps the unscaled Chromium budget; every other project, `firefox` among
them, takes the slow-browser scale.

Two rules bound what a spec may do to the page. First, authentication is
provisioned by seeding, never by driving the UI
([ADR-0098](adr/0098-e2e-seeded-auth.md)): `test-support seed-user` /
`create-session` mint the account and session, the cookie comes from
`host::auth::session_cookie_header` and the marker from
`common::session_user::encode_marker` — neither artifact is re-spelled in
TypeScript — and the helpers (`signInAsNewUser`, `signInAs`) do not navigate.
Second, each page performs exactly one document load, its entry
([ADR-0111](adr/0111-e2e-one-boot-per-page.md)): the `registeredPage` fixture
takes the entry path from the test and throws on a second call, all later
movement is in-app, and `end2end/tests/bootBudget.ts` enforces the per-`Page`
budget — raising at the next budget-aware call where it can, and sweeping the
rest at teardown (`takeBudgetFailures`).

The suite does not pre-warm ([ADR-0099](adr/0099-e2e-does-not-pre-warm.md)).
There is no warmup navigation, no `JAUNDER_E2E_WARMUP*` setting and no
`e2e.warmup` span, so every test's first navigation is a genuine cold load. A
once-per-worker warmup is not a shortcut around this: Playwright mints a fresh
context per test and the HTTP cache is not shared across `browser.newContext()`.

The suite is a zero-panic gate ([ADR-0032](adr/0032-e2e-zero-panic-gate.md)).
Both e2e surfaces invoke `test-support verify-no-panics`, whose Rust
implementation owns the default-empty allowlist, raw-byte union scan,
location-based de-duplication, and scoped-record preference. The gate covers
every server instance
([per-worker E2E server instances](adr/0269-per-worker-e2e-server-instances.md)):
each VM testScript passes each `jaunder-<i>` unit's materialized journal
(`jaunder-journal-instance-<i>-<lane>.log`) with that instance's capture
subdirectory, and the host loop passes each instance's drained stderr capture.
Any failing instance fails the lane. Both preserve Playwright's status and
verify afterward, so a test failure cannot mask a server panic. A VM panic fails
the _derivation_ and can never be cached green, while the copied journal remains
an artifact on every run, fresh or cached.

Diagnostics are captured before the check is allowed to fail
([ADR-0037](adr/0037-e2e-failure-diagnostics-capture.md)):
`trace: "retain-on-failure"` and `screenshot: "only-on-failure"`
(`end2end/playwright.config.ts:62-63`), and the shared `e2eRunAndCapture` helper
(`nix/checks.nix:116-185`) runs Playwright capturing its exit, streams the
`list` reporter's output (one line per finished attempt, kept even when a
timeout kills Playwright) into `build.log`, copies every artifact out of the VM
unconditionally, and only then asserts the exit. On a failed build
`scripts/e2e-workflow` lifts the lane's diagnostics from the failed check's
output path, which `--keep-failed` leaves in the store, into
`.xtask/diagnostics/<check>/`, and warns when that lifts nothing; the build's
own status stands either way.

Out-of-process state manipulation — seeding, fixture users, mail reset — goes
through the dedicated `test-support` workspace binary, which links the real
crates and drives the genuine storage code paths, never a production CLI or HTTP
surface and never hand-written per-backend SQL
([ADR-0046](adr/0046-test-support-seed-binary.md)). The shipped binary links
`storage` with only the lightweight `seed-posts` feature; the heavy harness is a
dev-dependency for its own smoke tests (`test-support/Cargo.toml:16,32`).
Capture streams write well-known filenames (`mail.jsonl`, `websub.jsonl`,
`diag.log`) under one `JAUNDER_CAPTURE_DIR`, lifted per lane as a tarball
([ADR-0057](adr/0057-e2e-capture-dir-contract.md) — see observability). Each
server instance's `JAUNDER_CAPTURE_DIR` is its own `capture/instance-<i>/`
subdirectory, named once by `host::capture::instance_directory`; the shared
collector's files stay at the capture root, and server-stream readers read every
instance directory. VM seeding runs `test-support seed-e2e` once per instance as
the `jaunder` service user, so the service account owns each instance's
publisher gate, and verifies that instance's seed spans before seeding the next.

Retries are env-driven and default to 0; the CI/`validate` run sets
`JAUNDER_E2E_RETRIES=1`, so a test that fails then passes is reported `flaky`
rather than failing the check, with the JSON report still recording it
(`end2end/playwright.config.ts:11-17`; decided in #621, not in an ADR).

### Elisp testing

`elisp/` is a first-class, separately-tested subproject
([ADR-0031](adr/0031-elisp-separately-tested-subproject.md)): three elisp steps
— `ert`, `elisp-fmt` and `byte-compile` — run in both `check` (Fix) and
`validate` (Check). Formatting, byte-compilation and ERT use shared `dev static`
checks. Standalone pure `ert` runs in `static-ert`; `elisp-fmt` and
`byte-compile` run in the separate `static-elisp` leaf
([ADR-0052](adr/0052-devtool-unifies-static-checks.md), now `dev static`); one
`emacsForCi` toolchain (`nix/packages.nix:372-404`) serves both.

The [Elisp stateless coverage gate](adr/0162-elisp-stateless-coverage-gate.md)
runs the pure and live ERT observations in one hermetic NixOS producer and, for
every controlled outcome, realizes
`$out/elisp-coverage/{lcov.info,summary.txt,status.json}`. Its host consumer
reconciles the pre-test module/form census with current source and LCOV: each
ordinary Edebug point occurs exactly once. It automatically counts as
ignored/exempt, without a marker, only a zero-stop form with exactly its single
synthetic opening-line point that is `require`, `provide`, `declare-function`,
`defgroup`, or `cl-defstruct`; or `defvar`, `defconst`, or `defcustom` with an
absent, `nil`/`t`, number, string, character, keyword, quote/function-quote, or
literal vector initializer. Computed calls, variable references,
backquote/unquote, and all other evaluated or unknown initializers remain
measurable or require a trailing same-line `;; cov:ignore: <reason>` with a
trimmed non-empty reason. An ordinary point or LCOV observation on a structural
candidate fails the guard; malformed markers and markers on covered,
non-executable, or structural lines fail. Controlled producer statuses and
coverage findings fail the consumer; uncontrolled Nix or VM infrastructure
failures remain build failures. The check runs once in `dev validate-no-e2e` and
the CI test-checks lane; full `validate` inherits its verdict without rerunning
the live suite.

Live client behavior — transport, auth, publish and media round-trips — runs
against a real server through the self-booting harness
([ADR-0035](adr/0035-elisp-live-integration-harness.md)):
`jaunder-test--with-live-server`
(`elisp/test/jaunder-integration-helper.el:222`) spawns the server, discovers
the port from the `runtime.json` file `serve` writes, and provisions credentials
via `jaunder app-password-create`. The suite
(`elisp/test/jaunder-*-integration.el`, driven by
`elisp/scripts/run-integration-tests.el`) remains available host-side via
`JAUNDER_TEST_BINARY` for fast iteration. The coverage gate's combined producer
runs the harness hermetically as the sole authoritative live-suite execution in
the verification ladder. The self-booting harness remains the integration
boundary.

## Verification gates

### The verify ladder & git-enforced gate

#### `dev`-owned workflows

`dev`, a Python package in `tools/dev/` built on click and the OpenTelemetry
API/SDK, owns developer, hook, local-validation, CI-lane and Nix-sandbox
workflow composition
([Python `dev` runner replaces Just](adr/0251-dev-runner-replaces-just.md)).
That decision supersedes the Just-ownership parts of the
[Just-owned gate workflow decision](adr/0237-just-owned-gate-workflows.md),
[Just E2E workflow ownership](adr/0238-just-e2e-workflow-ownership.md),
[qualification workflow ownership](adr/0239-qualification-workflow-ownership.md)
(itself since superseded by the [upgrade test](adr/0265-upgrade-test.md)) and
[Just frontdoors with a host-only PR observer](adr/0240-just-frontdoors-host-pr-observer.md),
the `just perf*` front doors of the
[performance workflow ownership decision](adr/0241-performance-workflow-ownership.md)
and the `just sandbox` front door of the
[standalone UX sandbox lifecycle decision](adr/0244-standalone-ux-sandbox-lifecycle.md);
the workflows those decisions defined keep their names, arguments and steps as
`dev` subcommands. Direct tools and concern-owned host executables in the
`tools` workspace (`repository-policy`, `host-tool`, `coverage-check`) perform
the work. This is not a blanket Rust-necessity or permanent-ownership claim. The
Rust gate catalogs, phases, execution-policy switches and old cargo workflow
aliases are removed, not forwarded. A step is a Python function call that runs
one argv list without a shell. A gate is a declaration, the tuple of its steps,
run by one loop that catches nothing: the first failing step stops it, and the
gate exits with that child's status. Among the gates' steps, only precommit's
staging reconciliation, index custody's post-check and the e2e server-fn
inventory catch a step's failure, deliberately. Values passed between steps
(tool package outputs) live in an in-memory environment for the one gate run,
and there is no gate-wide result contract. Each host tool prints its own single
JSON step report on stdout, which `dev` renders, and its exit status is the
verdict. `dev static <name>` supplies formatting, Prettier, ast-grep,
byte-compilation, cargo-deny, TSC, ERT and the six Clippy definitions to host
and hermetic consumers. The obsolete static catalog, duplicate Leptosfmt source
and the compiled static-check command are retired. The remaining in-derivation
endpoints moved into the crates that own their logic
([Python `dev` runner](adr/0251-dev-runner-replaces-just.md)).

On the host the devShells' `dev` shim runs the checkout's own `tools/dev/` with
`python -P` under the pinned interpreter, so hooks and gates always run the
working tree's code; Nix checks run a `dev` package built from a filtered
`tools/dev/` source, so an edit there rebuilds them. A `checks.dev-python`
static check runs ruff, `mypy --strict` and pytest under coverage.py
(`fail_under = 100`, branch coverage on) over `tools/dev/`, deselecting the
tests marked `repository`, which need files, jq or Nix its sandbox lacks; CI's
host lane runs exactly those. Just is in no Nix input, so the gates passing
proves that nothing needs it; no source check guards against its return.

Each gate and each step is an OpenTelemetry span. A step span carries its
`jaunder.status` (`ok`, `failed`, `signalled`), `process.exit.code`, its command
line capped at 1 KiB and, for Nix build steps only (every Nix build `dev` runs
as a step, and each E2E producer step for the output its `build.json` selected),
`jaunder.cache`: `reused` when the store registered the build's printed output
path before the build started, otherwise `built` or `substituted` by
`nix path-info`'s `ultimate` flag. A flake step evaluates in an `eval` child
(`nix path-info --derivation`) and builds from the cached evaluation in a
`build` child, so it is evaluated once and the evaluation is timed; the value
describes only the output, which the step records as `jaunder.nix.output`, with
`jaunder.nix.fetched_bytes` for what substituters supplied to the build's
closure unless the output was reused. `scripts/nix-retry` runs the E2E
producer's build and CI's dev-shell entry once more when Nix exits 1, so a
dropped substitute download doesn't fail them; a builder failure also exits 1
and fails its second attempt. A host Cargo step that compiles labels its kache
events with a build tree of its own (`KACHE_EVENT_ROOT`, a path never created),
then asks `kache stats --last-build` for that tree and records
`jaunder.kache.hits`, `jaunder.kache.misses` and
`jaunder.kache.avoided_compile_ms`. A query that does not answer records nothing
([compiling steps label their kache events](adr/0278-dev-steps-label-their-kache-events.md)).
When a producer times its own phases where it cannot trace (the Rust coverage
producer's `status.json` stages, an E2E lane's VM phase manifest), `dev` writes
them afterwards as children of the step that ran it, at the producer's recorded
start and duration. Only phases inside that step are written, so a reused
output's or an earlier run's are left out
([producer-timed phases](adr/0263-dev-traces-producer-timed-phases.md)). Under
an E2E lane's `gate-execution` phase, `dev` likewise writes the lane's test tree
from its lifted OTLP capture: every span below the parent injected into
Playwright, with plain-valued attributes, `otel.status_code` and no
`jaunder.status`. It writes the whole tree only when every top-level span fits
inside the phase, and otherwise none of it
([e2e capture spans](adr/0271-dev-trace-shows-e2e-capture-spans.md)). Rust host
tools come from their flake packages, each built as its own `<package>-build`
Nix step and run from its output
([`dev` runs Nix-built host tools](adr/0258-dev-runs-nix-built-host-tools.md)),
and test runs compile in `--no-run` build steps first, so a tool or test span
never times the compiler. The root span records its runner (CPU model, usable
CPUs, cloud provider from the DMI vendor) and, in CI, the job's start from
setup-ci, which `dev trace summary` shows as a `before dev` row
([dev trace step accounting](adr/0254-dev-trace-step-accounting.md)). A
`substituted` static verdict is expected: static verdicts are sandboxed and
input-addressed, so a stamp fetched for an identical derivation counts. Coverage
and e2e verdicts are never substituted. Their `nonSubstitutable` wrapper holds
locally and in CI, where setup-ci turns off install-nix-action's
`always-allow-substitutes = true`. The Rust coverage producer and gate and each
e2e lane producer then fail, naming the verdict, unless `nix path-info` reports
the output `ultimate`, built by this machine's store. The Cachix `pushFilter`
also keeps every `jaunder-coverage*` and `jaunder-e2e*` output out of the cache
([CI honours non-substitutable verdicts](adr/0267-ci-honours-non-substitutable-verdicts.md),
superseding
[substitutable static verdicts](adr/0252-substitutable-static-verdicts.md)).
Child processes join through `TRACEPARENT`/`TRACESTATE` plus
`JAUNDER_TRACE_DIR`; the root is the `dev` process that finds the latter unset.
Every `dev` process appends start and end span records to its own file in
`.xtask/run/<run_id>.trace.d/`, in one format locked by a golden file. When the
root ends it always merges them into `<run_id>.trace.json`, Chrome trace JSON
that Perfetto opens. It assigns tracks from the span tree and reuses a track
once all of its slices have ended. It marks a span with no end or no parent
`incomplete`. `dev trace summary [PATH] [--markdown]` reads a run's records
locally or from a CI artifact; CI uploads `.xtask/run/` from every validation
and E2E job, and from the Mutants preflight and shards, and appends the summary
to its step summary, diagnostically only. Spans go only to files, never OTLP,
and tracing never changes a step's exit status or output. This replaces
traced-run's custom span mechanism (`JAUNDER_TRACED_RUN_CONTEXT`, trace
fragments and workflow folding). Product telemetry is unchanged. The root also
records its branch and HEAD (`vcs.ref.head.*`), and a failed gate names its
first unsuccessful span and why (`jaunder.failed_step`,
`jaunder.failed_reason`). Before `wt remove` deletes a worktree, a Worktrunk
`pre-remove` hook runs `dev keep-runs`. It copies the span records, merged
traces and `traced-run` summaries (`<id>.run.json`, never the parked output)
into a per-user store under `${XDG_STATE_HOME:-~/.local/state}/jaunder/runs/`
capped at 20 GiB, warning but never blocking removal on failure
([keep dev runs at worktree removal](adr/0274-keep-dev-runs-at-worktree-removal.md)).

The auxiliary repository-policy package owns only the fixed documentation
policies (`repository-docs`) and the fixed Rust/TypeScript source contracts
(`source-contracts`)
([narrowed repository-policy](adr/0268-narrow-repository-policy.md)). The
single-process Git/index safety owner is `dev precommit`/`dev prepush` itself
(`tools/dev/dev/index.py`), not this package. `dev` retains their independent
verdicts and order; the binaries do not select a workflow or emit an omnibus
result envelope. Shared source inventory, marker and server-function contracts
have one canonical home, reused by the remaining runtime coverage consumer
rather than cloned. Git and checkout admission (caller checkout selection,
untracked-input admission and `core.hooksPath` repair) live in the shared
`tools/host-tool` library beside the host-tool report contract, behind one
`prepare(owner, source_admits)` entry; repository-policy's executables pass
their compiled source predicate to it. host-tool's one executable,
`admit-inputs`, exposes untracked-input admission to `dev test-local` and
`dev e2e-local`. No in-derivation producer links host-tool, so `toolsSrc`
excludes its sources. The informational repository census and the Org timezone
extractor are retired. The narrow scoped-Leptosfmt adapter is the formatter
exception, not a general process runner.

Elisp artifact lifting (`coverage-check elisp-consume`) is a concern-owned host
command; doctests run only in Nix (`checks.doctests`, `checks.tools-doctests`).
The E2E workflow owns authoritative output selection and trace/snapshot
verification; its temporary `server-fn-flow` bridge is retired. Static
server-function inventory is now a native source contract, which
`source-contracts server-fn-inventory` also lists as JSON; runtime extraction,
regeneration and producer-artifact verification are `dev` Python
(`tools/dev/dev/e2e_evidence.py`, `tools/dev/dev/server_fn_coverage.py`) that
reads that listing without re-validating it
([tool-language verdicts](adr/0261-tool-language-by-maintainability.md)).
Devtool keeps its in-sandbox commands.

The explicit local workflows are:

- **`dev check-no-test`** runs host/static checks in **Fix** mode,
  repository-shape and type-safety checks, then auxiliary host tests.
  **`dev check`** adds the host coverage verdict (below), Nix `wasm-tests`, and
  `doctests`/`doctests-gate`.
- **`dev precommit`** is the hook entrypoint. It keeps single-process custody of
  the Git index itself, on the `git` CLI
  ([Python `dev` runner](adr/0251-dev-runner-replaces-just.md) moves it from
  Rust, preserving [ADR-0029](adr/0029-git-enforced-verify-gate.md)'s
  single-process custody). Before gate work it classifies the complete pre-run
  dirty-tree snapshot. The narrow `staged-markdown-only` class requires a
  nonempty tree with nothing unstaged or untracked whose staged diff is
  Markdown-only: every record adds, modifies or deletes a case-sensitive `.md`
  path that is a regular file on each side that exists. That rule is the one
  function CI's documentation-only scope also uses
  ([documentation-only CI scope](adr/0266-ci-documentation-only-scope.md)). A
  Markdown delete, and so a Markdown rename, is narrow; any unstaged, untracked,
  type-changing, non-Markdown, malformed, unparseable, or otherwise unsupported
  evidence takes the broad route. Classification precedes host execution and
  distinguishes `class=staged-markdown-only reason=isolated-staged-markdown`, or
  `class=broad reason=<stable-kebab-case-reason>`. Broad reasons have stable
  precedence: `uncertain-status`, `empty-state`, `untracked-path`,
  `unstaged-path`, `unsupported-change`, `unsupported-index-mode`, then
  `non-markdown-path`.

  The narrow host command runs `prettier-markdown`, `prettier-end2end`,
  sequence/identifier collision checks, the three ADR leaves, documentation
  links, and flow-document parity, in that order. It is not further path-routed:
  `prettier-markdown` owns `**/*.md` formatting and `prettier-end2end` owns
  global `end2end` formatting, ADRs project into `docs/README.md` and this
  document, and document links and flow documents consume repository-wide
  relationships. The isolated-tree predicate makes those reads and formatter
  writes represent the staged Markdown state. All other classifications run the
  existing broad host surface. The after-snapshot and conservative safe-staging
  reconciliation always run, including after failure: only formatter/check
  mutations to already-staged tracked paths with no pre-existing unstaged change
  are restaged; mixed tracked paths, newly-created untracked files, and changed
  delete/rename state fail closed. Pre-existing delete/rename state and
  untracked files stay unstaged and tolerated. On `x86_64-linux`, successful
  narrow host checks and this one reconciliation are followed by admission
  requiring no unstaged/nonignored-untracked changes, a staged diff that is
  still Markdown-only (or empty), and raw worktree/index blob identity for every
  tracked regular file (symlinks and gitlinks are not hashed), so no list of a
  check's inputs has to mirror its Nix source filter
  ([shared static verdicts](adr/0273-prepush-takes-shared-static-verdicts.md)).
  The ordinary Git-backed `static-docs` request then runs as a `dev` Nix-check
  step, so it uses `dev`'s one definition of Nix check flags and appears in the
  trace with its cache state. A post-request status/index check fails on
  tracked, staged, or nonignored-untracked mutation (including a rewritten
  `flake.lock`) without restaging. Host, staging, or admission failure skips the
  request; a failed request exits with its own status once the post-check
  passes, and remains recorded if the post-check also fails. Broad routing and
  non-x86 behavior remain host-only. The snapshot, host checks, after-snapshot,
  staging, admission, request and post-check are each a span directly under
  `dev precommit`. Every index query runs the `git` CLI (`status`, `diff`,
  `ls-files`, `hash-object`, `add`) with the hook's environment, so the evidence
  is the index `git commit` will write, including the temporary `GIT_INDEX_FILE`
  of `git commit <path>`; a library such as libgit2 could diverge from it on
  that index, on filters or on fsmonitor.

- **`dev prepush`** is the fast local push-hook entrypoint. It opens with the
  same clean-tree precheck as `validate`, then runs the verify-only host/static
  surface, the auxiliary `tools` non-doc tests, the host coverage verdict, and
  then the Nix `doctests` producer and `doctests-gate` as `dev` Nix-check steps;
  no host doctest run remains. The host coverage verdict, which `check` shares,
  runs the product Rust suite once, instrumented, through CI's own chain on the
  host: `pg-run coverage-sandbox emit` into `.xtask/coverage-local`,
  `coverage-sandbox validate-status`, then `coverage-check policy`. So a
  coverage gap fails the push, while CI's hermetic `coverage` check stays the
  authority and never reuses the host result
  ([pre-push runs CI's coverage policy](adr/0279-prepush-runs-ci-coverage-policy.md),
  [ADR-0192](adr/0192-split-ci-non-e2e-validation-lanes.md)). On `x86_64-linux`
  it takes five Nix checks in place of the host leaves they cover, each at the
  slot of its first leaf: `rust-format` (`fmt`, `leptosfmt`, `tools-fmt`),
  `static-docs` (`prettier-markdown`), `static-elisp` (`elisp-fmt`,
  `byte-compile`), `static-typescript` (`tsc`) and `static-ert` (`ert`). Their
  filtered sources let a verdict built for another tree, locally or by CI
  through Cachix, be reused
  ([shared static verdicts](adr/0273-prepush-takes-shared-static-verdicts.md)).
  Clippy, the instrumented product tests and the auxiliary host tests stay on
  the host by measured decision: their Nix forms rebuild from cold on most
  changes, and `dev-python` skips the tests that check `dev` against the rest of
  the repository. Index custody spans every check: after the clean-tree
  precheck, the `prepush-admission` phase requires raw/index identity for every
  tracked regular file, and the `prepush-post-check` phase at the end requires
  Git state unchanged, also after a failed step, whose status stays the gate's
  when the post-check passes. An edit made while the push runs therefore fails
  it. Other platforms run the host leaves.
- **`dev validate-no-e2e`** requires a clean tree, then runs Verify host/static
  checks, the platform contract, all nine Nix static checks (including
  `dev-python` and `tools-doctests`), the `csrBundle` build and `wasm-budget`,
  auxiliary host tests, wasm tests, public `dev coverage` and `dev doctests`,
  and Elisp producer/consumer. **`dev validate`** adds the currently landed E2E
  producers and final authoritative flow consumer; it never reruns live ERT.
  Each backend/browser pair owns its browser's retained shard lanes (Chromium
  three, Firefox five) and one reconciliation. `dev` owns coverage/doctest
  composition and hard status-gate requests. `dev e2e` owns the full local E2E
  workflow; CI calls its producer and reconciliation boundaries directly, using
  the shared enabled-lane catalog and artifact verifiers
  ([ADR-0238](adr/0238-just-e2e-workflow-ownership.md)). Local dispatch and
  distributed CI scheduling remain distinct; a producer-output join alone does
  not establish the complete reconciled verdict.

CI invokes four independent commands: `dev ci-validate-host`,
`dev ci-validate-hermetic`, `dev ci-validate-test-checks`, and `dev coverage`.
`hermetic` owns Nix static checks (including CI's only Clippy verdict, through
`static-code`'s `clippy-aggregate`), the `csrBundle` build and the wasm budget
([CI Clippy verdict from Nix](adr/0255-ci-clippy-verdict-from-nix.md)). `host`
repeats no verdict a hermetic check owns
([hermetic verdicts not repeated on host](adr/0277-ci-hermetic-verdicts-not-repeated-on-host.md)):
it runs only the docs-shape and source-contract checks, the platform contract,
`cargo-deny`'s RustSec advisories on a dependency change
([CI checks advisories only on a dependency change](adr/0276-ci-checks-advisories-on-dependency-change.md)),
the tools Cargo tests, and the `dev` tests marked `repository`, which need the
repository, jq or Nix and which `dev-python` therefore deselects; `test-checks`
owns wasm tests, doctests, and Elisp coverage; and `coverage` owns Rust coverage
plus its gate. Producer/consumer pairs never cross jobs. The coverage
source-filter probe remains a manually callable diagnostic, not an automatic CI
step
([on-demand source probes](adr/0227-on-demand-source-invalidation-probes.md));
the Nix derivation-identity matrix probe is retired
([retired matrix probe](adr/0248-retire-nix-source-invalidation-matrix-probe.md)).
Static verdicts in these lanes may be substituted from Cachix for an identical
derivation; the coverage and e2e verdicts never are
([CI honours non-substitutable verdicts](adr/0267-ci-honours-non-substitutable-verdicts.md)).
A result-only `Validate (no e2e)` job requires all four lanes, preserving the
stable branch-protection context. Local `dev validate-no-e2e` composes the same
required surfaces in success-path order, plus host Clippy
([split non-e2e validation lanes](adr/0192-split-ci-non-e2e-validation-lanes.md);
[distributed CI lane topology](adr/0203-distribute-ci-validation-and-firefox-e2e-lanes.md)).

A Markdown-only pull request or merge-queue entry runs none of those lanes
([documentation-only CI scope](adr/0266-ci-documentation-only-scope.md)). The
`ubuntu-slim` `Merge-queue verdict` job decides it with the image's own
`python3` and `git`, running `dev.scope` against the pull request's or queue
entry's base with the precommit's Markdown-only rule (`dev.rawdiff`); both
modules import only the standard library, and `dev`'s tests run them under the
pinned Python. The mutants report job runs `dev.mutants_report` the same way,
and `dev`'s tests hold it to the image's Python 3.12 grammar. A push has no
base, and anything it cannot establish runs everything. A documentation-only
change runs only `Validation docs` (`dev ci-validate-docs`: clean tree, Markdown
Prettier and the documentation-shape checks), and `Validate (no e2e)` then
requires the verdict job and that lane instead of the four. `Validation host`
waits for the seconds-long verdict job and runs for a merge-queue-tested push,
and when the verdict job fails. A new commit on a pull request cancels its
superseded run (one concurrency group per pull request, every other run its own
group), and the aggregates and reconciliation use `!cancelled()` so a cancelled
run starts no further jobs.

All `dev` gates **fail fast** on a required child failure. They return nonzero
without running later ordinary diagnostics or fabricating skipped success.
Precommit's single reconciliation and docs post-request check, and prepush's
post-check, still run on their required failure paths. Apart from precommit's
selected routing surface, the workflows remain broad and preserve success-path
ordering, clean-tree authority, and real check populations. Independent CI lanes
and job results remain authoritative. The only x86_64-linux host substitutions
are prepush's five shared static verdicts at their leaves' slots; prepush also
requests the Nix doctest producer and gate.

Enforcement is git-native ([ADR-0029](adr/0029-git-enforced-verify-gate.md)).
`.githooks/pre-commit` calls `dev precommit`, which owns Git/index
reconciliation in the same process as the host checks, not in the shell hook.
`.githooks/pre-push` calls `dev prepush`. Verify workflows share `dev`'s direct
clean-tree Git-status admission and refuse dirty or unavailable state before
expensive work. That simple check is not raw/index docs admission or precommit
reconciliation, which are `dev`'s index custody (`tools/dev/dev/index.py`). Only
that custody honours the `GIT_*` repository overrides a hook exports; every
step, including cargo test, nextest and pytest, runs without them, so a test's
scratch `git init` cannot reinitialise the hooked repository. There is no `dev`
`--allow-dirty` option; `SKIP_PRE_PUSH=1` remains a deliberate hook escape. The
hook proves the fast local lane ran on the committed tip with no uncommitted
files hiding; CI remains the non-bypassable hermetic authority; prepush's shared
static verdicts and its Nix doctest producer and gate are the deliberate
exceptions to its otherwise host-only gate
([Python `dev` runner](adr/0251-dev-runner-replaces-just.md) amends the #1117
supplement). Every repository-policy host tool self-heals `core.hooksPath` to
the tracked, relative `.githooks` before its workload
(`tools/host-tool/src/checkout.rs`: `ensure_hooks_installed`, the one owner of
that repair); `dev` itself, precommit and test-local included, does not touch
it. `SKIP_PRE_COMMIT=1` / `SKIP_PRE_PUSH=1` are deliberate local escapes; CI is
the non-bypassable authority.

#### Prepush parity by failure surface

The fast local lane and `dev validate-no-e2e` do not run the same tests in
different environments. They have the following explicit authority split
([ADR-0029](adr/0029-git-enforced-verify-gate.md), #1117 supplement):

| `dev validate-no-e2e` surface                            | `prepush` coverage                                                                                                                                                                 | Authority / rationale                                                                                                                  |
| -------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| Verify-only host/static surface                          | Runs the same host surface, except that `x86_64-linux` takes `rust-format`, `static-docs`, `static-elisp`, `static-typescript` and `static-ert` in place of the leaves they cover. | The shared verdicts check the same leaves in the sandbox and are reused across trees; the other host leaves have no cheaper Nix form.  |
| Auxiliary `tools` non-doc tests                          | Runs once.                                                                                                                                                                         | The host tests are the applicable verdict; they are outside the application coverage/Nix test gates.                                   |
| Product Rust tests                                       | Runs them once, instrumented, as the host coverage verdict's producer.                                                                                                             | Instrumentation costs about the same test run; the plain run would only repeat it.                                                     |
| Root-workspace doctests and fence reconciliation         | Runs the Nix `doctests` producer and `doctests-gate`.                                                                                                                              | The same sandboxed verdict validation requests; there is no host doctest run.                                                          |
| Nix static proof, including `tools-doctests`             | Only the five shared verdicts run, on `x86_64-linux`; `static-code`, `static-e2e-census`, `dev-python` and `tools-doctests` do not.                                                | `static-code`'s Clippy rebuilds from cold on any Rust change, and `dev-python` skips the repository-contract tests host `pytest` runs. |
| Rust coverage/CRAP                                       | Runs CI's producer, status gate and policy on the host.                                                                                                                            | An early verdict that blocks the push; the hermetic producer stays the authority and CI never reuses the host result.                  |
| Wasm browser tests                                       | Does not run.                                                                                                                                                                      | The verdict exercises wasm browser primitives unavailable to a cheap host lane.                                                        |
| Elisp coverage                                           | Does not run.                                                                                                                                                                      | The coverage VM is the authoritative execution environment.                                                                            |
| Wasm budget                                              | Does not run.                                                                                                                                                                      | The verdict is defined by the Nix-built artifact's size semantics.                                                                     |
| Server-function flow verification (full `validate` only) | Does not run.                                                                                                                                                                      | This is an e2e/full-validate responsibility outside the `dev validate-no-e2e` comparator.                                              |

The Nix doctest producer/gate is the only execution of the root-workspace
doctests and reconciles their fence population in both directions; it may not
silently shrink it. `prepush`, `check` and validation all request that same
derivation.

`dev` requests hermetic leaves directly with
`nix build -L --accept-flake-config --out-link .xtask/gcroots/<check> .#checks.x86_64-linux.<check>`,
one definition of their flags (`steps.py`) shared by every gate,
`dev nix-check <check>` and the index custody's shared requests, which add the
lock flags `--no-update-lock-file --no-write-lock-file` as the doctest and
coverage producers do. Their named output links retain producer evidence as GC
roots; failure stops the workflow. The wasm budget builds `.#csrBundle` the same
way as its own `csr-bundle` step, at `.xtask/gcroots/csr-bundle` (the step and
root `dev test-local` uses), then measures that output in-process as the
`wasm-budget` phase (`tools/dev/dev/wasm_audit.py`), which never runs Nix. The
budget verifies the Vite manifest and applies the raw-size budget. Its former
name-section check is dropped, because the ceiling's headroom is smaller than
the name section it guarded against
([ADR-0106](adr/0106-wasm-raw-size-budget.md)'s #2101 amendment). It realizes no
other Nix output and constructs no discarded Nix/phase/audit report metadata.
The public coverage/doctest workflows retain clean-tree admission, producer then
hard Nix status gate ordering, and output roots. Only after the coverage gate
succeeds does `coverage-check policy --out` consume reports and apply
source-aware coverage/CRAP policy; it does not validate producer status or
invoke Nix. No gate-wide report substitutes for producer status. The Elisp
producer returns `elisp-coverage/{lcov.info,summary.txt,status.json}` for
controlled outcomes; `coverage-check elisp-consume` lifts these diagnostics and
reconciles source, census, LCOV and same-line ignore markers. Uncontrolled
Nix/VM failures remain failures. The E2E workflow retains its own diagnostic
lift and reconciliation. Host tools remain host-only; Nix never invokes them
back ([ADR-0034](adr/0034-ci-e2e-matrix-distribution.md)).

### What the ladder actually runs

The host check groups run source consistency (`fmt`, `leptosfmt`,
`prettier-markdown`, `prettier-end2end`, `prettier-css`, `elisp-fmt`,
`tools-fmt`, `ast-grep-tests`, `no-full-reload`), compile/type checks
(`byte-compile`, `tsc`, `cargo-deny`, `product-core-clippy`,
`web-server-clippy`, `web-no-server-clippy`, `client-host-clippy`,
`wasm-clippy`, `tools-clippy`), then the `ert` runtime check. Between source
consistency and compilation, `dev` invokes the existing repository-shape checks
in their established order. The same host groups serve Fix and Verify workflows,
calling the shared `dev static` checks directly. ERT launches its retained timer
with locked Cargo from the checkout. The scoped Leptos formatter adapter comes
from the checkout's `packages.repository-policy` output, first on leptosfmt's
PATH. Every `dev` call sets `RUSTC_WRAPPER=kache`, `CARGO_INCREMENTAL=0` and
`KACHE_CACHE_EXECUTABLES=0` for host Cargo compilation, the same locally and in
CI, and clears inherited `GIT_*` overrides before calling Git. kache otherwise
runs on its defaults: one per-user store serves every worktree. The one
exception is the per-step `KACHE_EVENT_ROOT` of compiling steps above. It costs
`kache explain` its same-tree baseline for `dev` builds
([compiling steps label their kache events](adr/0278-dev-steps-label-their-kache-events.md)).
In CI only `validate-host` persists its store through the Actions cache, saved
by `main` and restored by pull requests and the merge queue. Dev and test builds
emit line-table debug info only
([kache compile cache](adr/0256-kache-compile-cache.md)).

The host _step_ above runs the listed sub-steps through host-local lanes. The
hermetic shared static surface runs the same checks with `--sandbox`:
`static-docs` runs `dev static prettier-markdown` over Markdown and formatter
configuration, `static-typescript` runs `dev static tsc` after its existing
dependency setup, `rust-format` runs `dev static rust-format`, and `static-code`
runs the residual non-Clippy shared checks outside TypeScript, Rust formatting
and standalone ERT with workspace-specific offline Cargo homes. Static-code
requests the narrow Clippy aggregate once; its six independently buildable
terminal leaves run lint and the aggregate does not rerun it. Each leaf inherits
a crane dependency build that runs the same `dev static` unit over a dummy
source, keyed on manifests, lockfiles, toolchain, vendored inputs and `dev`;
only workspace crates are re-linted from real source. `static-elisp` runs the
shared `elisp-fmt` Verify and `byte-compile` checks over the complete
non-Markdown Elisp source tree in a writable copy. The sandbox `dev` package,
`emacsForCi` and `TZDIR` replace its former compiled build input. It needs no
offline Cargo home, Node/Playwright, or Git. Like every static verdict, it may
be substituted for an identical derivation. This selected change does not
certify unrelated family coupling or discharge the recorded source-invalidation
deferrals. `static-ert` runs `dev static ert --sandbox` directly over its own
complete population. The old compiled ERT and TSC timing events are retired;
both are traced like any other `dev` step. The combined pure/live coverage
producer is unchanged. The obsolete compiled static catalog, group/all selectors
and duplicate Leptosfmt adapter are retired; the fixed `rust-format` group and
`dev static-all` preserve those populations. `dev static-all` runs every host
static leaf in order, each prepared from the current checkout as its host
`dev static` leaf is.

`dev validate-no-e2e` requests the independent static checks `dev` defines
before the Nix test surfaces. ADR-0178 established the original
two-group/two-leaf documentation split, not a generic extraction policy
([hermetic documentation/code static boundaries](adr/0178-split-hermetic-static-check-boundaries.md)).
The concrete further ERT extraction was separately approved in the
[ERT spec](https://github.com/jaunder-org/jaunder/blob/ba7fdf416d8ec7b14c86b163ead41feaf3dc12c7/docs/superpowers/specs/2026-11-03-issue-1864-elisp-ert.md)
(`issue1864-ert-spec-v1`, “approved, with the caveat that I don't think we
actually need an ADR for this, do we?”); no new ADR or generic policy is
implied. The separately approved TypeScript extraction is now integrated. The
shared groups and Nix leaves are ordered docs, typescript, rust-format, code,
elisp, ert in Nix validation. The complete `--all` inventory retains its
established order and uniqueness, with tsc at its former position and ERT last.

ERT retains its producer-owned, versioned stderr timing event around its child,
and every `dev` step is a span in the run's trace. `dev` consumes command exit
status, not a gate-wide timing projection. Neither request duration, local
validity, realization/reuse nor retained logs establish current execution.
Existing standalone producer diagnostics are not a new gate report protocol.

The Rust-format boundary runs the shared `rust-format` group (`fmt`, scoped
`leptosfmt`, `tools-fmt --all`) as one verdict because the two Cargo formatting
populations overlap. `leptosfmt` uses only `web/src` and `csr/src`, retaining
pinned defaults (`view` and `leptos::view`, full paths). Checked scoped glob
enumeration/reads and per-file error promotion close the pin's silent-success
failure paths without adding a Rust parser or a placement policy. Future
frontend roots are maintained explicitly in scope, Nix inputs and docs. Host Fix
and Git/index admission are unchanged.

`rust-format` directly admits Rust sources and Cargo/toolchain/formatter
configuration and the filtered `tools/dev/` source. Its full closure includes
the repository-policy adapter package (also admitting common/macros for the Org
extractor), both workspace offline Cargo homes, the pinned formatter/toolchain,
and their transitive build, source/vendor and embedded inputs. Direct filtering
is not full closure independence; valid local-store reuse is allowed and no
speedup is claimed. `static-code` runs residual non-Clippy shared definitions
outside TypeScript, Rust formatting, standalone ERT, Elisp verification and the
census verdict, with workspace-specific offline Cargo homes. It requests the
six-leaf Clippy aggregate once; the aggregate does not rerun lint. The separate
`static-elisp` leaf owns Elisp formatting/byte-compilation.
`dev validate-no-e2e` requests the independent static checks before Nix test
surfaces, with each shared definition consumed once. CI fails if a hermetic
boundary drifts from the host definitions
([hermetic documentation/code static boundaries](adr/0178-split-hermetic-static-check-boundaries.md);
[proposed devtool ast-grep enforcement](adr/0161-devtool-owns-ast-grep-enforcement.md)).

Nix's `setup-e2e-node-modules` executable owns the ignored dependency links,
shared by devShell entry for IDEs, host `dev static tsc` for the current
checkout, and the copied-source TypeScript and census leaves. Each caller
supplies the same pinned `e2ePackage/node_modules` and Nix `@playwright/test`
paths. Setup unlinks a stale destination symlink without touching its referent,
refreshes visible current packages while preserving unrelated entries, skips dot
entries, and overrides Playwright with the browser-matched pin. `dev static tsc`
owns the unchanged compiler argv; on the host it runs that setup first, and in
the sandbox the derivation has.

The TypeScript leaf sets up those dependencies before `dev static tsc --sandbox`
with the sandbox `dev` package and pinned TypeScript. Its direct filter admits
the filtered `tools/dev/` source, TypeScript sources, `tsconfig.json`, and
dependency manifests, but the existing `e2ePackage` still makes all `end2end/`
changes transitive inputs. `static-code` retains TypeScript formatting, but no
longer owns the census command. `static-e2e-census` runs the same setup
executable followed by `node end2end/e2eCensusContract.ts`, with a direct
non-Markdown `end2end` source filter that includes Playwright configuration,
selected tests, helpers, fixtures, and module-load assets. It is independently
requested by hermetic validation; its existing `e2ePackage` dependency remains a
broader transitive input, so its source/dependency changes may also invalidate
the census leaf. The existing whole-end2end `e2ePackage` also remains a
transitive input to TypeScript; no TypeScript input-isolation claim follows. The
TypeScript and census leaves refine the historical partition while preserving
the population split recorded in
([ADR-0178](adr/0178-split-hermetic-static-check-boundaries.md)). The
independently landed Rust-format boundary remains intact; the splits do not
equate distinct formatter or Clippy populations, permanently defer further
design, or close the parent issue.

The two CSR-facing source filters follow resolved target reachability rather
than crate names. The CSR closure contains workspace manifests, the sources
reachable from the `csr` target, required shell inputs, and deterministic
workspace placeholders. The client `wasm-tests` closure analogously contains
workspace manifests, sources reachable from the `client` wasm-test target, and
its required inputs/placeholders. `common` and `macros` remain in each closure
where reachable; unrelated `server`, `storage`, and other host-only sources are
excluded. The broad product, coverage, and workspace-doctest source sets remain
broad because their semantics require the full product graph.

Tooling dependency preparation uses Crane-generated dummy workspaces and a
file-scoped tools lockfile. Compiler/target/profile/features/configuration and
native dependencies remain artifact inputs; real local source and embedded data
remain final-consumer inputs. Nested tools Cargo and archive export/import share
the repository-root target directory, and tool builds require a nonempty
dependency archive. Imported external artifacts do not justify treating changed
local code as fresh. Release artifacts remain distinct from dev-profile clippy
preparation, which the Nix Clippy leaves own as one dev-profile dependency build
per leaf (#2038). Linux evidence does not establish Darwin execution or
cross-platform artifact reuse.

The source filters above assert representative membership inline; no tool
watches derivation identities for over-inclusion or wiring drift
([retired matrix probe](adr/0248-retire-nix-source-invalidation-matrix-probe.md)).
Identity stability alone is not local/remote cache or compiler freshness
evidence.

`dev validate` composes `dev validate-no-e2e` and the synchronous `dev e2e`
workflow, which settles all sixteen retained producers before every
backend/browser reconciliation; the SQLite/Chromium reconciliation owns
authoritative flow verification. Gate-wide JSON invalidation reports are
retired. The coverage source-filter probe remains an optional, named diagnostic;
evidence belongs in ignored run storage or the PR. Do not purge the store or run
routine measurement campaigns.

#### Sandboxed cargo-deny

The shared `dev static cargo-deny --sandbox` check retains the documented
sandbox policy: host mode keeps full `cargo deny check`, while sandbox mode
skips `advisories` and checks only `bans`, `licenses`, and `sources`
([Sandboxed cargo-deny skips advisories](adr/0145-sandbox-cargo-deny-skips-advisories.md)).

#### When CI checks advisories

cargo-deny checks both Cargo workspaces, the product and `tools/`, under the one
root `deny.toml`: `cargo-deny` and `tools-cargo-deny` run side by side
everywhere either runs. The hermetic `static-code` check is CI's bans, licenses
and sources verdict on every run. The CI host lane runs the full check on both
workspaces only when `dev.scope` finds that a pull request or merge-queue entry
changes a dependency file: any `Cargo.toml` or `Cargo.lock`, or `deny.toml`. An
unreadable diff counts as a change. A push to `main` never checks advisories.
The daily `advisories.yml` workflow runs `dev advisory-scan` on both workspaces
of `main` instead, and comments on or opens one issue per failing advisory.
Local gates keep the full check on both workspaces
([CI checks advisories only on a dependency change](adr/0276-ci-checks-advisories-on-dependency-change.md),
[cargo-deny checks every Cargo workspace](adr/0275-cargo-deny-checks-every-workspace.md)).

#### Shared static-check definitions

Named `dev static` checks own the migrated project/tool static invocations, with
distinct host and `--sandbox` execution lanes; the TSC check is also called by
hermetic Nix. ERT's existing timing owner invokes only the fixed
`dev static ert` check and labels its interval as request duration including
startup. The obsolete catalog/group/all and duplicate Leptosfmt source are
retired; the fixed `dev static` groups preserve their populations. The previous
ownership was recorded in [ADR-0052](adr/0052-devtool-unifies-static-checks.md),
[devtool owns compiling static-check definitions across host and Nix](adr/0146-devtool-owns-compiling-static-check-definitions.md),
[proposed devtool ast-grep enforcement](adr/0161-devtool-owns-ast-grep-enforcement.md).
Alongside the compiling definitions, `dev static` owns the non-compiling
ast-grep rule fixtures (`ast-grep-tests`) and `no-full-reload` repository scan.
Six Clippy units preserve product core, web/server, web/featureless,
client/host-CSR, CSR/wasm, and full tools workspace target configurations.
Product core excludes `web`, `client`, and `csr` as selected lint roots; those
packages may compile as dependencies. The wasm step deliberately omits
`--all-targets`, because `web` test dependencies are host-oriented and cannot
compile for `wasm32-unknown-unknown`. The former combined root web(server+CSR)
configuration is intentionally removed under approved request
`2f0929a1-ebbd-4735-9a6c-b53e99a7a141`; root/tools lock and test contexts remain
distinct. Host `dev` workflows execute each named definition while retaining
host-local Cargo artifacts and the kache compile cache for Rust-compiling
checks. Nix has independent documentation, TypeScript, Rust-format,
residual-code, Elisp-static, E2E-census and pure ERT leaves; residual code
requests the six-leaf Clippy aggregate once without rerunning lint. Native host
formatting remains required everywhere; native host Clippy remains required in
hooks and local gates, while CI takes the Nix aggregate as its only Clippy
verdict. The former standalone `xtask-format`/`xtask-clippy` leaves are retired
with the xtask workspace; host tools are formatted and linted with the tools
workspace (`tools-fmt`, `tools-clippy`), and Nix never executes them (ADR-0028).

[Verification-family decisions](../CONTRIBUTING.md#prepush-parity-by-failure-surface)
retain the bounded x86_64-linux Markdown shared verdict and full-local/CI E2E
producer/reconciliation sharing. Other formatting, TypeScript/census, Elisp
static/ERT/coverage, root/auxiliary Rust tests and Clippy, doctests, Rust
coverage, and wasm/browser checks retain their distinct mode, environment or
population authorities; for Clippy, CI consumes only the hermetic verdict, an
attributable-cost exception to the deferral below. `dev` composes consumers;
host safety owns Fix/index admission and reconciliation; Nix owns immutable
inputs/producer outputs; required status gates, policy consumers and CI joins
own their respective verdicts. This deliberately accepts repeated checks instead
of adding universal routing machinery. Further sharing/pruning is deferred
pending a concrete utility case. Retained sharing combines structural
identical-selector and declared-input Nix reasoning with actual successful
consumers, representative Markdown-input invalidation and executed
admission/topology/failure/handoff fixtures. Literal runtime production-output
reuse for Markdown/E2E and empirical E2E relevant-input invalidation are
deferred, not demonstrated. Revisit those observations only on a
consumer/input-contract change, unexpected reuse/invalidation behavior or
concrete maintenance defect. This does not claim universal workflow equivalence,
speedup, fresh execution from output availability or a cache attestation.

| Step                                       | Guards                                                                                                                                                           |
| ------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `identifier-collisions`                    | duplicate ADR/migration number prefixes, migration parity                                                                                                        |
| `adr-format`, `adr-readme-parity`          | ADR front-matter shape and the README table                                                                                                                      |
| `adr-view-parity`                          | every accepted ADR is cited in this document                                                                                                                     |
| `doc-links`                                | intra-doc link targets                                                                                                                                           |
| `flow-docs`                                | typed CSR route/endpoint/matrix declarations in `docs/flows/`; one flow owner per endpoint; checked snapshot status                                              |
| `test-backend-pattern`                     | dual-backend storage test shape                                                                                                                                  |
| `server-fn-registrar`                      | every `web` `#[server]` fn is in the explicit test registrar                                                                                                     |
| `server-fn-tracing`                        | each server fn's instrumentation                                                                                                                                 |
| `server-fn-coverage`                       | static lane of the flow-coverage snapshot                                                                                                                        |
| `traced-context`                           | context propagation                                                                                                                                              |
| `proffered-secret`                         | inbound-secret directional boundary                                                                                                                              |
| `ast-grep-tests`                           | committed native ast-grep rule fixtures                                                                                                                          |
| `no-full-reload`                           | one-exemption ast-grep repository scan: Rust in `web/src` and `client/src` must not chain `replace`, `assign`, `reload`, or `set_href` from `.location()`        |
| `e2e-goto-wrapper`, `e2e-scaffold`         | e2e harness shape; no committed `e2eSalt`                                                                                                                        |
| `target-arch-placement`                    | host/wasm split at module wiring only                                                                                                                            |
| `lint-suppression`                         | reviewed Rust lint expectation markers; no `#[allow]`                                                                                                            |
| `thin-components`                          | `#[component]` control-flow budget                                                                                                                               |
| `sqlx-newtype-bind`, `sqlx-newtype-decode` | typed SQLx admission and decode boundaries                                                                                                                       |
| `raw-html-door`, `html-sink`               | the two XSS DOM doors                                                                                                                                            |
| `xlang-literal`                            | Rust/TypeScript literal agreement                                                                                                                                |
| `tools-test`                               | auxiliary workspace unit tests the application coverage/Nix test gates do not execute ([workspace boundaries](adr/0141-cargo-workspace-execution-boundaries.md)) |

### How a gate is built

Three decisions shape every static gate above, and they were each paid for by a
gate that reported green for the wrong reason.

**A gate enumerates; it does not search.**
[ADR-0085](adr/0085-static-type-safety-gates-enumerate.md): a check that hunts
for the spelling its author anticipated can only confirm that hypothesis. So a
gate defines its population **structurally** — from what the AST plainly says —
denies by default, grants no automatic exemption from a pattern, scopes each
exemption to a single site (stating multiplicity where sites are genuinely
indistinguishable), parses rather than scans when the invariant spans lines, and
fails on input it cannot read. It also states, in its own module docs, what it
does not claim to cover.

**Typed storage admission is compiler-first, with a syntactic backstop.** The
sealed `StorageBind` registry makes normal query and builder value admission
fail at compile time unless an exact domain or persistence-role type is
approved. The residual `sqlx-newtype-bind` detector enumerates source-visible
raw SQLx admission doors and fails closed; it follows local aliases and
conservatively rejects unresolved receiver shapes, but is not type resolution or
SQL analysis. SQLx query macros are forbidden in its root because their
generated argument admission is outside that source AST
([typed storage bind admission](adr/0169-typed-storage-bind-admission.md)).

**Membership is structural and fails closed.**
[ADR-0110](adr/0110-gate-population-membership-is-structural.md) separates two
operations that look alike: deciding whether a site is _in_ the population, and
_exempting_ one that is. Only the second needs a human. A gate may therefore
read a path qualifier, a file's `use` bindings, or an enclosing `impl`'s
self-type to identify the door it guards — provided a site it cannot resolve (a
glob import, a generic parameter, a macro body) **stays in the population**.
Obscuring a qualifier buys a gate failure, not an exemption. The three XSS gates
share one traversal implementing this
(`tools/repository-policy/src/source_contracts/ident_gate/`), so a fix cannot
land in two copies out of three.

**An exemption is a marker at the site.**
[ADR-0094](adr/0094-gate-exemptions-in-source-markers.md): the form is
`// <gate-step-name>:allow <reason>`, on the line **immediately above** the site
— a position chosen because it was measured, not preferred. Written trailing, 7
of 12 live markers were relocated by `rustfmt`/`leptosfmt`; written above, all
twelve stayed put. A reason is required, block form does not exist, the marked
line must hold exactly one site of that gate, and an orphan marker fails. The
token is derived from the gate's step name, so it cannot drift; it is per-gate,
because one line can belong to two populations.

### Coverage gate

The coverage verdict is **stateless** — a pure function of
`(coverage report, source tree)`, with no committed baseline, manifest, or merge
driver ([ADR-0050](adr/0050-stateless-coverage-gate.md)). It replaced an earlier
stateful ratchet that re-anchored a committed baseline by text identity
([ADR-0030](adr/0030-coverage-reanchor-text-identity.md), superseded). The Nix
`coverage` derivation is the sole instrumented execution of the unfiltered
root-workspace nextest population. Its machine-readable census supplies expected
test identities; terminal execution records must reconcile exactly as
`expected = executed + ignored`. Every required producer subprocess has its exit
status checked, so diagnostics can explain a failure but cannot classify a
nonzero exit as success. The derivation runs the producer under `pg-run`
([pg-run as a Python script over a Unix socket](adr/0249-pg-run-python-unix-socket.md)),
giving the whole suite a throwaway PostgreSQL alongside SQLite, so
backend-common tests retain SQLite/PostgreSQL parity and
`storage/src/postgres/*` is instrumented rather than skipped
(`nix/checks.nix:643-729`). It writes a versioned status record validated by
both the sandbox Nix gate and the host consumer; the host also rejects missing
or empty text evidence and parsed reports with zero executable lines before
ordinary line/CRAP policy. The host-side gate (`coverage-check policy`,
`tools/coverage/src/host/policy/`) then applies:

- **One structural exemption**: a literal `unreachable!("msg")` with a non-empty
  message. It needs no marker because it is self-re-flagging — reaching the line
  panics the test, so no report is produced — and recognition is fail-closed
  (`mac.path.is_ident("unreachable")`, so `std::unreachable!` and aliases stay
  measured; `tools/coverage/src/host/policy/exempt.rs:56`). The `#[component]`
  exemption this gate once carried was **retired** (#520): components now live
  in wasm-only `component.rs` files
  ([ADR-0070](adr/0070-web-vertical-wasm-only-component-files.md)), so their
  lines never host-compile and never enter the denominator at all.
- **A tripwire**: the gate fails if any _covered_ report line falls inside an
  exempt span. With the `#[component]` arm gone it now protects the
  `unreachable!` exemption only — a covered `unreachable!` means the premise is
  violated.
- **Reason-bearing manual exclusions**: `// cov:ignore: <specific reason>`, or
  `// cov:ignore-start: <specific reason>` … `// cov:ignore-stop`, are the sole
  manual acceptance path, reviewable in the diff where they live. Reasons state
  why authoritative host coverage cannot honestly exercise the exact span;
  legacy/empty line or start forms, noncanonical stops, nested blocks, and
  unmatched or stray block boundaries fail closed. Removal through observable
  coverage or simplification is presumed; no arbitrary formatted block-size cap
  substitutes for semantic review. The point-in-time exception audit is review
  evidence in the pull request and issue rather than a committed repository
  snapshot
  ([reason-bearing coverage exceptions](adr/0185-reason-bearing-coverage-exceptions.md)).
- **A per-function CRAP threshold of 30**, exclusive, waived only by an
  in-source `crap:allow` within the function's span
  (`tools/coverage/src/host/policy/crap.rs:32`).

The coverage source is bounded to cargo sources, enforced by a `drvPath` probe
(`tools/coverage/src/host/policy/probe.rs`,
[ADR-0116](adr/0116-coverage-probe-dirty-tree-workaround.md)): on a clean
worktree nix's flake git-fetcher walks history for `revCount`, which fails on
CI's shallow checkout of a merge commit whose parents are grafted away. A dirty
tree makes nix copy the working directory and read only HEAD. The probe dirties
it with a new intent-to-add Markdown file of its own, so no tracked file is
load-bearing for it
([documentation-only CI scope](adr/0266-ci-documentation-only-scope.md)).
Because that file is filter-excluded, the dirtying is constant and never
perturbs the `drvPath` the probe measures — a filter that stopped excluding
`.md` would fail the probe loudly.

### Doctest gate

Running the doctests is half the gate; the other half is proving the run saw
every fence
([ADR-0095](adr/0095-doctest-gate-enumerates-the-fence-population.md)). The
scanner enumerates fences with `syn` and reconciles them against the run **in
both directions**: an unmatched fence means a proof was never evaluated, an
unmatched run entry means the scanner's own population shrank. The fence
vocabulary is closed to three exact strings — plain, `compile_fail`, `text` —
because `ignore` is collected and reported by rustdoc and would read as a
one-word self-exemption. Every `compile_fail` must carry a `#`-hidden prelude
whose every line appears in a plain fence **in the same doc comment**; the run
is `cargo test --workspace --doc`, never package-scoped. The Nix `doctests`
producer and `doctests-gate` are the only execution and reconciliation of that
population; `prepush`, `check` and validation request them as `dev` steps.
`tools/` is deliberately outside the fence population
(`tools/doctests/src/roots.rs`): it has no doctests, and `checks.tools-doctests`
runs its `cargo test --doc` without reconciliation
([Python `dev` runner](adr/0251-dev-runner-replaces-just.md) amends ADR-0095's
host half). Doctests feed no coverage: `llvm-cov --doctests` is unstable, so
`--doc` runs outside instrumentation.

### Server-fn gates

Host gates and an enumeration-independent runtime suite protect the server-fn
surface. `server-fn-registrar`
([ADR-0066](adr/0066-server-fn-test-registrar-guard.md), amended #848) parses
the `#[macros::server]` inventory and the sole explicit
`register_explicit::<web::<vertical>::<Type>>()` list in
`ensure_server_fns_registered()`. It rejects missing entries, malformed
registrar paths, and duplicate `(vertical, leaf)` type keys; its real-tree test
also proves the non-empty inventory count equals the deduplicated registrar
count. The helper still initializes that list once for integration tests.

The generated-type wire assertions in `server/tests/web/server_fn_wire.rs`
remain an enumeration-independent backstop: they assert each derived
`ServerFn::PATH` and pairwise distinctness, and their table count agrees with
the registrar count.

`server-fn-coverage` ([ADR-0081](adr/0081-empirical-server-fn-flow-coverage.md))
answers a question line coverage cannot: which server entry points a real
browser session drives. The claim is **derived from evidence, not asserted** —
the hit set is extracted from the OTLP traces of the reconciled SQLite/Chromium
e2e lanes, each lane extracted on its own and the coverage unioned, matched
forward from the inventory by `#[tracing::instrument]` span name plus
`code.namespace`. A documentary convention was rejected precisely because a doc
naming a spec that never touches the fn would stay green forever. The gate has
two lanes: a static `source-contracts -- server-fn-coverage` lane
(repository-policy) in `dev check`/`dev validate-no-e2e` that reads the sole
committed `docs/coverage/server-fns.json` snapshot plus the source-derived
inventory, and an e2e lane (the coverage pair's `dev e2e-reconcile` and
`dev e2e-regenerate-coverage`, `tools/dev/dev/server_fn_coverage.py`) that
recomputes that snapshot from the lifted SQLite/Chromium lane artifacts and
runtime catalog, after reconciling that pair
([split Chromium E2E lanes](adr/0253-split-chromium-e2e-lanes.md)). Static
inventory checking remains independent of E2E production; regeneration is
explicit.

No server-fn host gate carries an **endpoint-drift check**, and that is
deliberate ([ADR-0120](adr/0120-no-endpoint-drift-check.md)). The retired
`server-fn-endpoint` gate compared a hand-written `endpoint = "…"` literal
against the derived `/<vertical>/<ident>`; #714 removed the literal, so the
inventory now computes the endpoint with the very expression such a check would
compare it to — a value against itself, which passes for the wrong reason. What
verifies the computed endpoint instead is the seed cross-check, which matches
the live `web/src` inventory against the `(module, span name, URI path)` tuples
observed in a real captured run
(`the_derived_endpoint_matches_the_uri_a_real_run_requested` in
`tools/repository-policy/src/source_inventory.rs`, which owns the derivation;
[ADR-0120](adr/0120-no-endpoint-drift-check.md)). Endpoint correctness is
therefore asserted only where real traffic exists.

### Component thinness and cross-language literals

`thin-components` ([ADR-0086](adr/0086-enforced-thin-component-budget.md))
enforces the premise the coverage gate rests on. A `#[component]` body fails
above **2** units of raw Rust control flow on either of two surfaces — _setup_
(counted over the AST) and _view_ (counted over the `view!` token stream, since
`syn` cannot see inside a macro). Leptos's declarative `<Show>`, `<For>`, and
child components cost nothing, which makes the cheapest fix the idiomatic one.
There is **no `thin:allow`**: more budget is a design conversation.

`xlang-literal` ([ADR-0109](adr/0109-cross-language-literal-agreement.md))
covers the few constants that cannot be declared once because no import spans
their boundary — the CSR mount marker, the boot-mark prefix. A declared table of
pairs names each site by file, an **anchor** (the syntax introducing the
literal, never its value — a counterpart comment quotes the value, so a
value-anchor would let prose change the verdict), and the opening quote. The
anchor locates; only exact string inequality fails. Zero anchor matches, more
than one, or an unreadable file are all hard failures, because a locator that
has quietly stopped locating is the one thing this gate must never report as
green. The table also pairs Python sites with Rust: the capture layout's
`instance-`, `diag.log` and `otel-traces.jsonl` are spelled once in
`tools/dev/dev/traces.py` and paired with `host/src/capture.rs`
([ADR-0109](adr/0109-cross-language-literal-agreement.md)).

## Development tooling

Development tooling lives in concern packages in the `tools` workspace. Each
executable lives in the crate that owns its logic, and a single litmus test —
_where must this code execute?_ — separates the executables that run inside Nix
derivations from the host-only ones
([ADR-0028](adr/0028-devtool-vs-xtask-boundary.md), its in-sandbox crate
dissolved by the [Python `dev` runner](adr/0251-dev-runner-replaces-just.md)
decision).

Maintainability chooses the language of infrastructure
([infrastructure language by maintainability](adr/0261-tool-language-by-maintainability.md)).
A tool is Python unless it links product crates it genuinely needs or needs
Rust-specific parsing, such as `syn`, that no maintained standalone tool already
provides as consumable output. A thin command over logic a Rust owner keeps for
itself joins that owner, and repository contract tests are Python. Product facts
come from product commands or files rather than linked product code. A reader in
another language parses data its Rust writer has already validated, with no
generated schema and no second validation; format drift fails loudly at the
reader
([performance host reads validated data](adr/0270-perf-data-python-reads-validated-data.md)).
Bash is limited to `scripts/` host scripts that run commands and check their
results, with traps only for cleanup or failed-step reporting and concurrency
only from standard tools; signal forwarding, supervising long-lived children, or
data shaping beyond `jq` means Python. Shell inside Nix builders and workflow
`run:` steps is outside the rule. Under that decision `e2e-local` has already
moved into `dev` (#2066), the performance workflow's host work is now Python in
`dev perf*`, and `pr-observer` has already become the native `dev pr-watch`
([native observer decision](adr/0264-pr-watch-native-python-observer.md)), and
`qualification` has been retired for the
[upgrade test](adr/0265-upgrade-test.md).

The former `tools/host-proof` crate is retired, its executables moved or retired
one follow-up at a time (#2100–#2105):

- The e2e verdicts and `dev trace-analysis` are `dev`'s Python (#2100):
  `tools/dev/dev/e2e_evidence.py`, `server_fn_coverage.py` and
  `trace_analysis.py` on one trace core, `traces.py`. `dev wasm-audit` and the
  wasm budget are `tools/dev/dev/wasm_audit.py`, with `twiggy` for the breakdown
  (#2101).
- `admit-inputs` is `tools/host-tool`'s one executable, and `csr-prerequisite`
  is retired (#2102).
- The cache-safety probe is retired rather than ported: CI honours
  `nonSubstitutable` and `dev` checks each coverage and e2e verdict ran on the
  runner
  ([CI honours non-substitutable verdicts](adr/0267-ci-honours-non-substitutable-verdicts.md))
  (#2103).
- The repository contract tests are pytest (#2104).
- With no executable or test left, the crate and its `packages.host-proof`
  output are deleted (#2105).

The placements below describe the current tree:

- **Host concern packages** — the host-side dev/CI commands, each owned by the
  concern it serves rather than one driver: `tools/repository-policy`
  (`repository-docs`, `source-contracts`), `tools/host-tool` (`admit-inputs` and
  the shared `host_tool::report` contract), `tools/coverage` with its nondefault
  `host` feature
  (`coverage-check policy | elisp-consume | mutants-verify | probe-source | wasm-probe | wasm-measure`).
  `dev` owns gate composition. These commands invoke `nix build` and
  consume/analyze exfiltrated build artifacts (coverage gate, CRAP gate,
  reports). `coverage-check`, the one host tool that renders a verdict, prints
  exactly one JSON report on stdout (`host_tool::report`: `command`, `ok`,
  `duration_ms`, `steps[{name, ok, skipped, duration_ms, detail}]`, optional
  `exit_override` and optional structured `evidence`). The shared argument
  parser points fd 1 at stderr and reserves the real stdout for that report, so
  child output goes to stderr; the exit status is the verdict. `dev` renders the
  human view from it (`tools/dev/dev/report.py`).
- **`dev test-local`** sequences CSR admission (host-tool's `admit-inputs`), the
  `.#csrBundle` build, the image worker build (whose server build script
  validates the bundle) and `pg-run cargo nextest` itself, holding the
  checkout-local `flock` on `.xtask/host-artifacts.lock` for the whole run so a
  concurrent `test-local` in the same checkout cannot repoint the bundle's GC
  root or rebuild the image worker under running tests. The host coverage
  verdict holds the same lock and CSR bundle around its instrumented producer,
  and `dev mutants-shard` and `dev mutants-verify` hold both, with the worker,
  around cargo-mutants.
- **In-derivation executables** — the tools that must run inside Nix build
  sandboxes or VM guests, where `nix` and the host tools are unavailable. Each
  is its own Nix package, and each derivation takes only the executable it runs.
  `coverage-sandbox`, `doctests` and `perf-producer` share the tools source and
  dependency build. `system-artifacts` runs in every CSR bundle derivation,
  which the product derivation depends on, so it is built from its own Cargo
  closure like the host tools below; an edit to an unrelated tool leaves the
  product derivation unchanged
  ([Python `dev` runner](adr/0251-dev-runner-replaces-just.md);
  [devtool retirement owners](adr/0259-devtool-retirement-owners.md)). The
  executables: `coverage-sandbox` (`tools/coverage`: `emit` produces coverage
  artifacts into `$out` for exfiltration, `validate-status` gates them, and
  `dev check`/`dev prepush` also run both on the host for the host coverage
  verdict; `wasm` drives the browser WebAssembly coverage lifecycle, and
  `diagnostic-build` records the diagnostic CSR build's artifacts, reading wasm
  with `wasmparser`); `doctests` (`tools/doctests`: `emit` runs and reconciles
  the root workspace's doctests); `perf-producer` (`tools/perf-producer`:
  storage measurement and browser fragment validation in the performance
  producer VMs); and `system-artifacts` (`tools/system-artifacts`: stages the
  closed system styling inventory for every CSR bundle).
- **`tools/coverage`** — by default a pure-logic library shared by both sides,
  with no I/O policy of its own
  ([ADR-0028](adr/0028-devtool-vs-xtask-boundary.md)), plus the
  `coverage-sandbox` executable; its nondefault `host` feature adds the
  `coverage-check` consumer.
- **`scripts/pg-run.py`** — the single throwaway-PostgreSQL wrapper for host
  workflows and the coverage derivation, packaged by Nix onto the devShell PATH.
  It listens only on a Unix socket in its own short directory, exports the
  `JAUNDER_PG_*` URLs, passes signals on to the command, and tears down on exit,
  SIGINT and SIGTERM
  ([pg-run as a Python script over a Unix socket](adr/0249-pg-run-python-unix-socket.md),
  superseding ADR-0246's library placement).

The in-derivation/host split is a litmus test about where code _must_ execute,
not a ban on running an in-derivation executable from a shell. ADR-0028's own
Supplement (#158) originally extended the in-sandbox tool's `run` command to the
host; #1858 moves that responsibility to standalone `traced-run`, while the host
verify ladder now uses shared `dev static` checks, ERT included. `traced-run` is
the sole command-capture interface.

- **`traced-run [--timeout SECONDS] -- <cmd>`** is the standalone no-shell
  runner on the host/devShell path. `packages.traced-run` is an independent Nix
  derivation with a narrow runner source closure, not a binary bundled with
  another tool, and the only one of the tools workspace's outputs in the default
  and CI shells. Implementation edits to other tools do not invalidate that
  runner derivation. Shared tools lockfile, workspace manifests, configuration
  and toolchain remain inputs; changes to those may invalidate it. This is not
  whole-shell invalidation immunity. It parks stdout/stderr under
  `.xtask/run/<id>.{out,err}`, returns its JSON result and exits with the
  child's code. It records no spans: its former `--name`/`--launcher` span
  mechanism, recorder and workflow folding are retired in favour of `dev`'s
  OpenTelemetry spans
  ([Python `dev` runner](adr/0251-dev-runner-replaces-just.md);
  [ADR-0028](adr/0028-devtool-vs-xtask-boundary.md)).
- **Static argv lives in `dev static`**, including ERT and TSC's shared
  host/hermetic check; the compiled static-check command is retired. On the host
  a leaf first prepares what it needs from the current checkout (TSC links its
  pinned dependencies, Leptosfmt builds its adapter); `--sandbox` runs it in
  place as the Nix check prepared it. `rust-format` is a fixed group there;
  `dev static-all [fix|verify]` runs every host static leaf in order. The
  obsolete compiled group/all/sandbox selectors, Cargo builders and duplicate
  Leptosfmt implementation are removed. The host verify ladder calls the shared
  `dev static` checks, preserving host-local Cargo artifacts and the kache
  compile cache for Rust-compiling checks. Prettier is outside this inventory:
  host `dev` and Nix call the shared `dev static prettier-*` checks directly.
  Nix `static-docs` runs Markdown; `static-typescript`, `rust-format`,
  `static-code`, `static-elisp`, and `static-ert` run named `tsc`, Rust-format,
  residual code (including end-to-end and CSS Prettier), Elisp
  formatting/byte-compilation, and ERT respectively. Static-code requests the
  six-leaf Clippy aggregate once; its own derivation does not rerun those lints.
  Code retains workspace-specific offline Cargo homes; Cargo-deny checks both
  workspaces, using the full check on host and skipping `advisories` in sandbox
  mode. The CI host lane runs it only for a dependency change
  ([ADR-0052](adr/0052-devtool-unifies-static-checks.md),
  [Sandboxed cargo-deny skips advisories](adr/0145-sandbox-cargo-deny-skips-advisories.md),
  [CI checks advisories only on a dependency change](adr/0276-ci-checks-advisories-on-dependency-change.md),
  [cargo-deny checks every Cargo workspace](adr/0275-cargo-deny-checks-every-workspace.md),
  [devtool owns compiling static-check definitions across host and Nix](adr/0146-devtool-owns-compiling-static-check-definitions.md),
  [proposed devtool ast-grep enforcement](adr/0161-devtool-owns-ast-grep-enforcement.md),
  [hermetic documentation/code static boundaries](adr/0178-split-hermetic-static-check-boundaries.md)).

**Host tools are host-only — an enforced invariant.** Nix derivations never
invoke the host concern executables; the flow is strictly one-directional (host
tool → `nix build`). From `tools/`, the application source filter in
`nix/packages.nix` admits only the crates the root workspace's Cargo path
closure reaches (today `tools/performance`, through `test-support`), enforced by
evaluation-time assertions. An accidental host-tool invocation inside a
derivation therefore fails loudly rather than running a stale copy, and edits to
gate logic or any other tool never bust the product, coverage or e2e cache
([ADR-0028](adr/0028-devtool-vs-xtask-boundary.md);
[devtool retirement owners](adr/0259-devtool-retirement-owners.md)). `tools/` is
a standalone workspace outside the root cargo workspace (`tools/Cargo.toml:3`);
the explicit `tools-test` step compensates for the unit suites the application
coverage/Nix test gates do not execute
([Cargo workspace execution boundaries](adr/0141-cargo-workspace-execution-boundaries.md)).
[#1061](https://github.com/jaunder-org/jaunder/issues/1061) tracks the stale
`host_tests` source comment that overstated the related `tools/` Nix-exclusion
claim. Both virtual manifests pin `resolver = "3"` explicitly, because they
would otherwise default to resolver 1
([ADR-0104](adr/0104-edition-2024-unsafe-env-and-precise-capturing.md)).

**Independent host-tool packaging.** The
[Nix-cached tooling decision](adr/0225-nix-cached-host-tooling.md) distinguishes
building a host executable from executing its orchestrator inside a derivation.
`packages.host-tool`, `packages.coverage-check` and `packages.system-artifacts`
are built by one shared host-tool builder (`nix/host-tool.nix`) from each
package's own Cargo path closure, on a dependencies-only build that only the
lockfile, member manifests, toolchain and features change
(`nix/tools-workspace-package.nix`, which `packages.repository-policy` shares);
application coverage/E2E dependencies and explicit host-unit-test authorities
remain separate. `dev` runs every Rust host tool from these outputs and
`packages.repository-policy`, locally and in CI, so CI substitutes unchanged
tools from Cachix instead of compiling them. setup-ci caches no compiled tool
output; jobs that run host Cargo opt in to a cache of its downloads only
([`dev` runs Nix-built host tools](adr/0258-dev-runs-nix-built-host-tools.md)).

**Workspace layering.** The root workspace's shared crates are target-scoped
([ADR-0058](adr/0058-host-crate-layering.md),
[common/host target-reachability closure](adr/0159-common-host-target-closure.md)):
[#847](https://github.com/jaunder-org/jaunder/issues/847) subsumes
[#855](https://github.com/jaunder-org/jaunder/issues/855) at this target
boundary. For items currently in `common`, `common` owns types and operations
reached by CSR or another dual-target consumer, while `host` owns the unconsumed
`common` machinery; this does not make all server- or storage-only code `host`
code. `client` is the browser-infrastructure peer
([ADR-0069](adr/0069-client-crate-wasm-only-home.md)). `host` has no runtime
workspace dependency other than `common` and workspace leaf crates such as
`macros` and `image-strip`, which have no runtime workspace dependency of their
own
([host floor admits leaves](adr/0285-host-floor-admits-workspace-leaves.md)).
Two optional `common` capabilities are deliberate host-only exceptions to its
otherwise dual-target dependency purity: `common/sqlx`, required by orphan-rule
trait ownership, and `common/sanitize`, which keeps `ammonia` behind the host
rendering path. External dependencies remain allowed. A cargo-metadata gate
enforces the host invariant and rejects `common/sqlx` in the exact
target/feature-resolved CSR closure. That closure is also expected to omit
`common/sanitize` and `ammonia`; the wasm build and size gate exercise the
resulting browser artifact. The graph gate cannot classify an external
dependency's semantics, so review owns keeping sanitization host-only. The
`macros` proc-macro crate is orthogonal to that runtime trio — build-time
tooling compiled for the compiler host, home to all workspace proc-macros
including the three newtype derives `StrNewtype`, `IdNewtype` and `NumNewtype`
([ADR-0062](adr/0062-macros-crate-proc-macro-home.md),
[ADR-0063](adr/0063-domain-value-newtype-convention.md)). `macros` is itself a
workspace member, so the coverage source filter admits it and its expansion
logic is measured by in-crate `syn::parse_quote!` tests — ADR-0062 records that
correction itself (`:76-83`, #412).

**Dependency patching.** The workspace carries temporary exact-revision git
`[patch.crates-io]` entries for lettre's async `QUIT` timeout
([lettre fork for the QUIT timeout](adr/0289-lettre-fork-for-the-quit-timeout.md)),
Org export's `orgize`
([Org export fork](adr/0228-orgize-v010-special-string-export-fork.md)), and the
Passkey `webauthn-rs`/`webauthn-rs-core` pair
([Passkeys are additive cookie-Session credentials](adr/0194-passkeys-are-additive-cookie-session-credentials.md)).
The latter pins `jaunder-org/webauthn-rs` branch `feature/passkey-policy-apis`
at `6d0acc73fbf4436b1ed853fa5c8a219dac304a8e`, preserving upstream defaults
while supplying its narrowly selected safe-wrapper policies. Each patch and its
paired `deny.toml` source rationale are removed together once its audited
upstream release supplies the needed behavior.

**A pinned formatter.** The devShell's `leptosfmt` is not a released version:
the Nix package layer overrides `pkgs.leptosfmt` to a post-fix upstream rev
(`nix/packages.nix:270-294`,
[ADR-0118](adr/0118-leptosfmt-pinned-past-release.md)), because 0.1.33 mangles a
generic component tag that has to wrap and upstream's fix merged three days
after that release, with nothing shipped since. The override swaps `src`
wholesale rather than patching (the fix also moves a submodule pointer, which a
patch cannot do), restates `fetchSubmodules`, and overrides `cargoDeps` with
Crane's `static.crates.io` vendor output. A shared adapter serves this override
and the separately pinned `wasm-bindgen-cli`: it flattens Crane's registry-hash
directory and adds the `Cargo.lock` that `buildRustPackage` expects. This avoids
nixpkgs' crates.io-API vendor path, which returns 403 in clean CI. The override
deliberately keeps nixpkgs' `version` string, since upstream never bumped it and
`versionCheckHook` reads it. The consequence is that the pinned binary is
indistinguishable from the stock one by `--version`: only behaviour tells them
apart, which is one more reason to invoke the devShell's binary rather than
re-resolving one. Remove the override once a release later than 0.1.33 exists.

**Rust edition and exception-free unsafe code.** Every package in the root, and
`tools/` workspaces uses edition 2024
([ADR-0104](adr/0104-edition-2024-unsafe-env-and-precise-capturing.md)). Two
consequences are load-bearing for tooling:

- Edition 2024 made `std::env::set_var` / `remove_var` unsafe (RFC 3543). The
  repository performs no in-process environment mutation: executable, command,
  or test-harness composition roots resolve inherited inputs into typed
  configuration, while child environments are configured before spawn through
  `std::process::Command`. Cargo lint configuration forbids unsafe Rust without
  suppression at every package boundary in the root and `tools` workspaces
  ([peripheral process configuration](adr/0158-peripheral-process-configuration.md)).
- Return-position `impl Trait` captures every in-scope lifetime (RFC 3498). View
  helpers that borrow a parameter return `impl IntoView + use<>` — precise
  capturing (RFC 3617) — so the returned opaque type captures nothing (14 sites
  across `web/src/*/component.rs`).

Both the resolver and the formatting style are pinned rather than inferred:
`.rustfmt.toml` sets `edition = "2024"` **and** `style_edition = "2024"`, so a
future edition move changes the language and not the formatting
([ADR-0104](adr/0104-edition-2024-unsafe-env-and-precise-capturing.md)).

**Integration branches.** `main` is the current release line and keeps all the
automation: ADR promotion, the compile cache, performance baselines and
scheduled workflows. `next` carries later work and is not tied to a version.
`next` reaches `main` only at convergence. A milestone's `Base:` line decides
where its issues land
([integration branches decision](adr/0281-main-and-next-integration-branches.md)).
`next` is synced by rebasing it onto `main` and force-pushing it with a lease,
so `main` stays its ancestor and `next`'s own commits stay on top. When `next`
has commits of its own, `dev validate` runs on the rebased tree before the push,
since a push to `next` runs no CI. `next` has its own ruleset with no
non-fast-forward rule and an admin bypass. `main` is never rebased or
force-pushed
([sync by rebase draft](adr/0291-sync-next-by-rebasing-onto-main.md)).

**Landing changes: the merge queue and its observer.** `main` is behind a GitHub
merge queue ([ADR-0077](adr/0077-adopt-github-merge-queue.md)), and `next` needs
the same rules before anything can land on it: GitHub builds each PR combined
with its current base in a temporary `merge_group` branch and merges only if
that build is green, so the up-to-date-before-merge treadmill is gone while the
semantic-conflict guarantee is kept. `.github/workflows/ci.yml:11` carries the
`merge_group:` trigger that makes the required checks run in that context. That
queue run is the coverage and e2e verdict for the commit it lands; a
Markdown-only queue entry runs only the documentation checks, as its pull
request did
([documentation-only CI scope](adr/0266-ci-documentation-only-scope.md)). On
`main`, the `push` run for a queue-tested SHA runs only `Validation host`, which
writes `main`'s kache store, and skips the other lanes. A push without a passing
`merge_group` run, such as an admin bypass, validates in full
([merge-queue verdict draft](adr/0260-merge-queue-verdict-covers-landed-commit.md)).

Because green checks are only phase one under a queue — and an ejected PR leaves
the queue silently — `dev pr-watch [N]` owns ordinary PR observation, natively
in the `dev` package (`tools/dev/dev/pr_watch.py`) with no Nix-built tool
([native observer decision](adr/0264-pr-watch-native-python-observer.md)). By
default it follows checks until the next caller-actionable outcome: a green,
unarmed PR returns `ready-to-land`, while an already armed or queued PR
continues through the queue. `--until merged` explicitly requests passive
waiting across the ready handoff
([the actionable-handoff decision](adr/0135-pr-watch-actionable-handoff.md)).
The first snapshot fixes the PR's base, whose live rules and merge-queue runs
decide; a later base change is `stale`, even when the PR merged there.
`dev pr-land <PR> <approved-head-SHA> [--reenqueue]` requires previously
obtained and recorded exact PR/head human approval. `tools/dev/dev/pr_land.py`
validates repository/base (`main` or `next`, fixed by its first read)/head/local
divergence and readiness from the same observer, run in process, before each
`gh pr merge --auto --merge --match-head-commit` call. It verifies actual
arm/queue/complete merged readback and observes the same head until merged.
No-op or uncertain evidence never permits retry/rearming. `dev` cannot attest
that human approval exists. This replaces the former xtask ownership under the
[approved successor draft](adr/0240-just-frontdoors-host-pr-observer.md),
preserving [ADR-0087](adr/0087-xtask-github-pr-observation.md)'s capability
split. The observer's transport is `gh`: each call captures its exit status,
stdout and stderr, and a pure `classify` turns them into data or a typed error
(missing, unauthenticated, not-found, GraphQL errors, rate-limited, transport,
malformed); rate-limited, transport and malformed errors are transient strikes.
Pure parsers and a pure `decide` hold the verdict logic. There is no second
polling/classification implementation. The ruleset supplies the required
contexts and the positive readiness verdict: every ruleset context must have
succeeded on the current head, a pending re-run outranks an earlier failure, and
otherwise the latest completion wins. For early failure the observer uses
workflow membership rather than a job graph. A failed GitHub Actions check that
is not itself a ruleset context is required when its workflow file, read at the
PR head, defines a job whose literal name (or key) is a ruleset context; it then
ends observation as `checks-failed`. Every other failure — non-Actions contexts
outside the ruleset, other workflows, and workflow files that cannot be read or
parsed — is an optional warning, which at worst delays `checks-failed` until the
required aggregate fails. This replaced the job-graph classification of
[dynamic PR check classification](adr/0195-dynamic-pr-check-classification.md)
and its
[incomplete-evidence refinement](adr/0198-active-workflow-incomplete-pr-evidence.md)
([native observer decision](adr/0264-pr-watch-native-python-observer.md)). This
classification contains no maintained check, job or workflow name.
Distinguishing outcomes — including `ready-to-land`, `ejected`, `dequeued`,
`timed-out` ("GitHub never finished"), and `watcher-error` ("we could not tell")
— live in root `.outcome` in direct observer JSON, with `.pr` (number),
`.head_sha`, `.events`, and available phase/detail/log pointers. The former
xtask PR CLI, dispatch and result envelope are retired with the xtask workspace.
Observer exit 0 means ready OR merged, while land requires complete same-head
merged evidence; arm/queue readback alone is not success. Setup/native failure
may produce no report; honor process status.

Positive live same-head queued action readback is carried ONLY as read-only
`--observed-queued-head <SHA>`, requiring equality with `--expected-head`. It
seeds the observer's queue history so disappearance before the first poll
retains the confirmed same-head `dequeued` outcome; default behavior is
unchanged. Approval `issue-1896-observer-queue-continuation-v1`, request
`df5154f8-1d48-4725-9550-72460d456d8b` ("Approve queue-history input"),
authorizes this narrow history transfer, not a second classifier/poller,
mutation, trust registry or approval bypass.

A land invocation re-enqueues an observed ejection at most once. The observer
classifies each `ejected` run read-only and reports `.ejection`: failed jobs
that `need` another failed job of the run are derived, and every other failed
job must match a signature from the closed, reviewed `pr_watch.SIGNATURES` list,
each written from a real example job (today the Nix substitute failure). Only
then does `pr-land` re-enqueue automatically, at preflight or after arming,
printing the signature and run URL; classification failures and mixes are
unclassified and never change the outcome. Otherwise
`dev pr-land <PR> <approved-head-SHA> --reenqueue` permits that ONE native call
after separately authorized recovery. Either way, a later ejection in the same
invocation is terminal, and queued or auto-merge-armed PRs are refused.
`dev pr-land` captures the historical URL from live ejection preflight and
requires a second one-snapshot ready verdict from the SAME observer with only
that run acknowledged before action. Public read-only `--expected-head <SHA>`
and `--acknowledged-ejection <URL>` inputs bind that same observer;
acknowledgment requires an expected head. Human approval
`issue-1896-observer-continuation-v1` / request
`4fc22750-206c-49bd-9056-c7b3e07543a5` narrowly refines ADR-0220's original
no-operator-head/run-inputs assumption, not its guarantees. Current required
checks, merge readiness, local and remote head guards, native mutation-head
matching and GitHub queue rules remain authoritative. After arming, only the
acknowledged historical run URL is disregarded as an ejection discriminator,
without changing its failed verdict. Delayed fresh visibility uses the normal
observation deadline; a distinct fresh failure is terminal. Uncertainty never
falls back to ordinary rearming, and existing queue and check outcomes remain
intact. This narrowly refines ADR-0087 decision 4; `watch` gains no mutation
capability (decision: `docs/adr/0220-explicit-one-shot-pr-reenqueue.md`).

**Post-land checkout cleanup.** Root
`dev pr-cleanup <PR> <exact-head-SHA> unmanaged` is the explicit local-only
replacement frontdoor under the
[approved ownership direction](adr/0240-just-frontdoors-host-pr-observer.md),
preserving [ADR-0171](adr/0171-explicit-post-land-cleanup-command.md)'s guards.
The caller must positively establish unmanaged ownership; the argument is an
assertion, not runtime discovery or proof. Managed or uncertain ownership means
preserve the branch/checkout and do not invoke cleanup. The frontdoor requires
explicit PR/head identity, independently verifies complete evidence of a merge
into `main` or `next`, exact local branch/head (never local `main` or `next`)
and clean tree, then fails closed through fetch, ancestry verification against
that base on `origin`, detach there, safe deletion of only the captured branch,
and root cargo cleanup. Each ordered boundary stops on failure; a successful
direct JSON result retains captured head/merge evidence. Cleanup neither
approves nor revises the merge and never mutates tracker state, remote branches
or local `main` or `next`. The former xtask cleanup helper/dispatch is retired
along with the watch/land CLI, dispatch and report consumers and the xtask
workspace itself. The privileged ADR promoter is the separate
`tools/adr-promoter` package (`.#adr-promoter`); shared evidence
types/classification stay reusable.

### Residual tooling owners after xtask retirement

The [endpoint decision](adr/0246-retire-xtask-devtool-endpoints.md) is
implemented: the `xtask` workspace, its Nix package, launcher and lanes are
retired, and each residual capability kept a named real consumer and a
convenient single-command workflow. `dev` owns local composition and shared
named static invocation definitions; Nix pins and admits tools/immutable
inputs/outputs; native CI owns scheduling, artifacts and required aggregates.
Shared definitions do not equate distinct host/hermetic verdicts, modes,
populations or Git/index admission.

The residual homes are concern packages in the `tools/` workspace, not a generic
checker registry, runner, supervisor or replacement omnibus:

- `tools/repository-policy` — fixed repository-docs/source-contracts policy
  interfaces.
- `tools/host-tool` — the shared host-tool report contract, checkout admission
  and best-effort `core.hooksPath` preparation (every host tool calls it before
  its workload), and the `admit-inputs` executable that `test-local` and
  `e2e-local` admit through.
- `tools/coverage` (nondefault `host` feature) — `coverage-check` policy,
  benchmark, source probe, Emacs Lisp, WASM coverage and mutation evidence.
- `scripts/pg-run.py` (Nix package `pg-run`) — throwaway PostgreSQL.
- `tools/dev` — the `dev` workflow runner and its trace layer.
- `test-support seed-e2e` — the canonical e2e seed.

Each tool that renders a verdict prints one JSON report on stdout, from which
`dev` renders the human view
([draft decision](adr/0247-host-tool-json-report-contract.md)). The
experiment-only two-worker coverage endpoints (`coverage emit --experiment`,
`experiment-worker`, `experiment-aggregate`) and their `benchmark-local`
comparison harness are retired, and devtool is fully retired; a future
partitioning experiment rebuilds its own harness. The production producer and
build endpoints live in the crates that own them
([Python `dev` runner](adr/0251-dev-runner-replaces-just.md);
[devtool retirement owners](adr/0259-devtool-retirement-owners.md)). #1864's
distinct verdicts and #1933's selected passive observations/retention remain
separately owned.

## Documentation & decision process

The documentation architecture is event-sourced: ADRs in `docs/adr/` are
append-only decision events, and this document — `docs/ARCHITECTURE.md` — is the
materialized view folded from them
([the materialized-view ADR](adr/0127-architecture-view-materialized-from-adrs.md)).
An ADR's Decision text is never edited to track the present; when a decision
changes, a new ADR supersedes it with reciprocal pointers. In-place ADR edits
are limited to metadata and navigation (status lines, moved pointers, short
past-tense annotations), and any new addendum is written in past tense from
birth — "as of <date>, Y held" — never as a present-tense patch. The view is
kept current by two disciplines: committing a draft updates `ARCHITECTURE.md`
(and `CONTEXT.md` when the ubiquitous language changes) in the same feature
change, and a periodic replay audit re-derives the view from the log plus the
code to catch un-ADR'd drift
([the materialized-view ADR](adr/0127-architecture-view-materialized-from-adrs.md)).

The documentation landscape, per [ADR-0000](adr/0000-documentation-strategy.md)
as amended by
[the materialized-view ADR](adr/0127-architecture-view-materialized-from-adrs.md)
and the [delivery authority decision](adr/0283-github-delivery-authority.md):

- `docs/adr/` — the decision log (MADR-style, the "why"); a draft, proposal or
  stash is not an accepted decision. Each ADR's line-1 heading is
  `# ADR-NNNN: <title>` and its status is a single token on a canonical
  `- Status:` line, machine-checked by the `adr-format` gate
  ([ADR-0036](adr/0036-identifier-collision-policy.md)). A **numbered** ADR may
  carry only `{accepted, superseded, deprecated, rejected}`; `proposed` is
  rejected outright, because numbering is itself the acceptance event
  ([ADR-0088](adr/0088-promotion-is-the-acceptance-event.md)). A draft may say
  `proposed` — the drafts pen _is_ that state.
- `docs/ARCHITECTURE.md` — the materialized view; every claim cites its ADR(s),
  and current reality is kept distinct from committed direction.
- `CONTRIBUTING.md` — process (setup, verify, land); it cross-links the view
  rather than restating structure. Root `CONTEXT.md` — the domain glossary. Both
  are projections in the same sense.
- `docs/DESIGN.md` — functional behavior and operational model.
- GitHub milestones, issues and native links — the only delivery plan. A parent
  link is containment; only blocked-by is a prerequisite. The repository keeps
  no parallel status, sequence, issue checklist or dependency graph.
  `docs/ROADMAP.md` is navigation and history only, and design notes such as
  `docs/hub-architecture.md` are exploratory
  ([delivery authority decision](adr/0283-github-delivery-authority.md)).
- Working specs and necessary outlines are committed before implementation and
  deleted after conformance in a final cleanup commit. Non-squash Git history
  preserves them; maintained guides and ADRs carry enduring contracts and
  rationale. Execution reports remain in ignored run/session storage or
  explicitly retained external artifacts, not the source tree. Gates check
  current invariants rather than completed-work ledgers
  ([development artifact lifecycle](adr/0217-development-artifact-lifecycle.md)).

New ADRs are tracked, numberless `docs/adr/drafts/<slug>.md` files. A draft
carries `# ADR-DRAFT: <title>`, remains `proposed`, and is cited only by its
slug-bearing path; there is no parallel bare draft token. Feature PRs commit the
draft and its architecture projection but neither promote it nor edit the
generated index. ADR-0048 historically governed an out-of-git, ship-time form of
this numberless workflow; the tracked
[successor decision](adr/0152-adr-numbering-happens-after-merge.md) proposes
superseding those two requirements while preserving path-only identity and late
allocation.

### Committed direction

Issue #1896 has approved a replacement ownership design, recorded in the
proposed
[Just frontdoors with a host-only PR observer decision](adr/0240-just-frontdoors-host-pr-observer.md).
Implemented, and now as `dev` commands
([Python `dev` runner](adr/0251-dev-runner-replaces-just.md)), these are the
ordinary issue/PR frontdoors, using `gh`/`git` for operations and the read-only
native `dev pr-watch` observer (formerly the `tools/pr-observer/` host binary)
for polling and evidence classification. Its approval-bearing land and
caller-owned unmanaged cleanup frontdoors preserve the `ADR-0135`, `ADR-0171`,
`ADR-0220`, and `ADR-0077` safeguards above, and the native observer decision's
replacement of the `ADR-0195`/`ADR-0198` classification; `dev` does not claim to
attest prior human approval or infer assignment ownership. This approved
committed direction supersedes ADR-0087's xtask observer ownership and amends
ADR-0028's tool-placement boundary when its proposed draft is accepted. Current
implemented workflows remain as described in the preceding section until their
approved migration lands. The privileged ADR promoter remains unchanged.

ADR-0152's compact recovery model treats a promoter head and generated diff as
immutable while allowing the serialized Generate controller to clean up
incomplete controller-owned state and regenerate from fresh `main`. Generate
first reads the open exact promoter PR and stable ref. An open exact PR with an
absent ref is interrupted retirement: it closes and verifies that exact PR, then
regenerates. An open PR with a different ref fails closed.

With an open exact PR and exact stable ref, Generate first proves staleness
locally against freshly fetched `main`. This applies whether the PR is unarmed,
armed or queued. The generated head's sole parent must be strictly behind
`main`. An exact-object `git merge-tree` must then either conflict or yield a
tree that still cites `drafts/<slug>` for a draft the head promotes. Promotion
rewrites every such citation, so a remaining one means `main` cited the draft
later.

A stale attempt is retired: Generate lease-deletes the exact ref, verifies its
absence, closes and verifies that exact PR, then regenerates. A PR that GitHub
already closed with the same identity counts as verified. Fresh armed or queued
promoters remain `Existing`; fresh unarmed failed required checks remain
visible; fresh unarmed pending or green checks are armed and verified at the
exact head. With no open promoter PR, a stable ref is incomplete publication and
is lease-deleted at its exact SHA before regeneration; absent PR and ref
generates normally. A `dequeued` event remains exact-head auto-merge re-arm
recovery only.

The controller uses an exact-SHA lease only to delete `automation/adr-promoter`;
it never force-updates the branch. It reads exact postconditions after cleanup
and publication steps, and creates candidates from freshly fetched `main` using
a non-force push, exact create-or-read, and exact arm verification. The
controller-owned stable-branch trust boundary assumes repository administrators
do not mutate it during a run. Failure visibility is the PR, ref, check, and
workflow state. Serialized Generate runs converge when a later run finds the
exact armed or queued promoter.

After the feature reaches `main`, branch generation derives from fresh `main`,
runs the deterministic ADR promotion mutation, and opens a stable promoter PR.
Main-push and manual generation events share one coalescing concurrency group;
per-PR dequeue recovery is separate so generation cannot replace it. Promotion
stages the tracked-source rename, assigns the next free number, strips one `../`
level from draft-internal relative link targets, rewrites path citations and
`proposed` to `accepted`, and regenerates the index.

The promoter uses a dedicated GitHub App limited to Actions read, Contents
read/write, pull requests read/write, checks read, commit statuses read, and
mandatory Metadata read. Actions read supplies historical merge-group
workflow-run metadata for dequeue correlation; there is no Actions write,
direct-main, or branch-protection bypass. Promotion commits use a deterministic
App-bot author and committer, and only the ordinary merge queue writes the
promoted result to `main`.

There is at most one open promoter for its stable head/base identity. Its head
SHA and generated diff are immutable; drafts merged later wait until it lands
and a subsequent pass handles them, unless they cite a draft it promotes. In
that case the stale attempt is retired and its replacement promotes both. Queue
and auto-merge metadata may change as the PR advances or safely recovers. After
arming, exact-head auto-merge request or queue-membership state verifies
success; an immediately queued green PR need not retain an auto-merge request.
The normal pull-request and merge-group check interval is a healthy
proposed-decision lag. Failure to create, check, or merge the promoter is
different: the draft remains proposed until the visible automation failure is
diagnosed and repaired.

Promotion is also the **acceptance event**
([ADR-0088](adr/0088-promotion-is-the-acceptance-event.md)): in the same pass
that replaces the heading token, `promote` rewrites a `- Status: proposed` line
to `accepted`. Any other token a draft carries — `superseded`, `rejected`,
`deprecated` — is a deliberate authorial claim and survives untouched. The
rewrite alone would not hold the property, so `adr-format` enforces the other
half by rejecting `proposed` on any numbered file. Python's rewrite and table
projection preserve the status rule; independent Rust format/parity gates remain
the read-only check on the resulting documents.

Identifier collisions remain loud
([ADR-0036](adr/0036-identifier-collision-policy.md)): the
`identifier-collisions` gate in `dev check`/`dev validate` fails on duplicate
numeric prefixes in `docs/adr/` and the migration directories. The serialized
promoter prevents feature branches from allocating ADR numbers at all. The gate
still runs against the merge-queue tree, where GitHub stacks the PR on an
ephemeral queue branch and runs the required checks
([ADR-0077](adr/0077-adopt-github-merge-queue.md)).

The ADR index table in `docs/README.md` is a generated projection of the ADR
files' headings and Status lines: the selected Python package's `sync-readme`,
invoked by promotion, regenerates the number, link, and status cells between
`<!-- adr-table:begin/end -->` markers; titles stay hand-curated, and the
`adr-readme-parity` gate keeps table and directory in agreement, naming
`sync-readme` as its recovery
([ADR-0036](adr/0036-identifier-collision-policy.md)). Parity is not
correctness: the check compares two artifacts and stays green when both are
wrong in the same way, which is why the status rule is enforced at the file, not
at the table ([ADR-0088](adr/0088-promotion-is-the-acceptance-event.md)).

Three numbered-ADR gates ignore drafts. `identifier-collisions`, `adr-format`,
and `adr-readme-parity` share one enumeration rule — non-recursive `read_dir`
over `docs/adr/`, then `is_file` → `.md` → leading number — which excludes a
numberless file in a subdirectory twice over. `doc-links` deliberately differs:
it enumerates tracked Markdown, so it checks proposed drafts in feature PRs. The
`doc-links` gate has no ADR of its own; its decision lives in issue
[#682](https://github.com/jaunder-org/jaunder/issues/682), cited from
`tools/repository-policy/src/repository_docs/links.rs:2`.

A draft path is live because the file is tracked, not merely because it exists
in one working tree. Draft-internal links must use targets that resolve before
and after the one-directory move: a numbered sibling is `../NNNN-slug.md`, and
another draft is `../drafts/<slug>.md`. References elsewhere use the sole
repo-root identity `docs/adr/drafts/<slug>.md`. Promotion rewrites those path
forms to the numbered destination; a bare draft token or a different path form
would survive pointing at nothing.

### Host-side ADR promoter extraction — branch implementation, not shipped

In this branch, `.github/workflows/adr-promoter.yml` selects the Python package
directly, without a CI devShell or `dev` hop:

```text
nix run --accept-flake-config --no-update-lock-file --no-write-lock-file .#adr-promoter -- controller
```

The single standard `buildPythonApplication` under `tools/adr-promoter/` owns
controller policy, promotion and README synchronization. It uses locked Python
3.14.7, Marko 2.2.4 and PyGithub 2.8.1, with pinned Git/Prettier on its wrapped
entry point's PATH. PyGithub supplies transport, App-token authentication and
errors (`Auth.Token`, `retry=None`); auto-merge supplies `expected_head_oid`.
Only consumed queue/check observations absent from SDK methods use GraphQL, with
explicit bounded paging. Merge-group acquisition explicitly consumes the first
page of 100 runs, never automatic SDK iteration or implicit object loads. Policy
retains exact identity/parent/check correlation, pending-rerun precedence,
narrow lookup absence, rate-limit diagnostics and verified write postconditions.

One Python admission path consumes the authoritative Nix source predicate before
mutation. Tracked dirt and unrelated inputs do not require a clean tree;
generation separately retains clean-worktree and fresh-main guards. Marko GFM
link/image destination spans, including table cells, map back to original bytes;
there is no AST serialization or fallback scanner. The approved exclusions are
orphan textual link substrings, indented code and multiline code spans.
Promotion retains allocation, heading/admission-before-move ordering, complete
staging, curated README titles, warnings and staged Prettier-before-commit
ordering.

Rust public `adr promote`, `adr sync-readme` and `adr promoter`, their
delegates, and the dormant controller/armer and exclusive helpers are removed
together. Recovery uses the selected package's `sync-readme` action:

```text
nix run --accept-flake-config --no-update-lock-file --no-write-lock-file .#adr-promoter -- sync-readme
```

Feature authors still must not promote. Rust keeps independent read-only
`adr-format`, README/view parity, document-link and collision gates. Ordinary PR
observation stays in `dev pr-watch`. Integration with the base's performance
workflow extraction left no xtask consumer of the old PR re-exports or GitHub
transport facade, so those adapters and xtask's observer dependency were removed
before the xtask workspace itself was retired. The independent observer and
performance implementation remain unchanged; no cross-project logic changes or
dormant fallback are part of this extraction.

Trusted-main App permissions are unchanged. Open attempt heads/diffs remain
immutable; generation and per-PR recovery coalesce separately without active
cancellation. Generate-only orphan resumption and stale retirement require exact
identity and local merge proof, observed-SHA lease, verified absence and same-PR
close checks. Dequeue re-arm requires one correlated merge group and complete
green required contexts on both exact SHAs; pending reruns take precedence.
Failed writes succeed only with verified exact postconditions. Safe
refusals/successful outcomes exit zero; operational failures, unsafe state and
unverified writes exit nonzero.

Tests cover project-owned evidence selection, correlation, refusal/outcome and
postcondition policy, expected-head/retry arguments, complete original-byte
outputs, staging and admission. The three Marko exclusions remain covered in
whole-promotion output. Git boundary tests exercise our lease and
staleness-probe argv, exit interpretation and policy with supplied results; one
selected-package smoke uses temporary Git for runtime integration, not
bootstrap. Remove all tests redundant with consumed-library testing, even behind
our adapters. Trust PyGithub, Marko, Git and standard-library mechanics; do not
test parser/AST recognition, HTTP, SDK or pagination engines, provider/library
or unconsumed field/error matrices, or add a fake route framework. Normal locked
realization retains configured substitutes; it does not guarantee cold source
bootstrap or hide realization failures.

This branch is not delivered to or observed on trusted `main`; the numberless
[Python ADR promoter draft](adr/0242-adr-promoter-host-tool-extraction.md)
remains proposed. One cohesive PR #1917 requires its separate exact-head human
merge gate and ordinary required checks, then trusted-main observation as
rollout acceptance before completing #1897. On observation failure, diagnose and
use a scoped repair or revert; never retain or revive a dormant fallback. These
gates remain pending. Queue-only writes to `main` and promotion-as-acceptance
remain unchanged; source conformance does not ship or accept the decision.

This document is itself a gated artifact. The `adr-view-parity` step requires
every `accepted` ADR to be cited here, and fails the ladder by name and title
when one is not
([the materialized-view ADR](adr/0127-architecture-view-materialized-from-adrs.md)).
There is no allowlist and no exemption file: when the step names an ADR, the fix
is to describe it here. That closes the loop which otherwise depends entirely on
the replay audit remembering to run.

What the step does **not** see is worth stating plainly, per
[ADR-0085](adr/0085-static-type-safety-gates-enumerate.md). It tests that an ADR
is **cited**, not that the prose around the citation is true, and not that the
citation is in a sensible place — any occurrence of the link or of a bare
`ADR-NNNN` token satisfies it, including one inside a code fence, an HTML
comment, or a "superseded by" aside. It also cannot catch a `superseded` ADR
cited as though current, because the citation still counts. Those blind spots
are why the replay audit and the `jaunder-adr-projection` skill exist rather
than being replaced by the gate.

## Un-ADR'd reality

The former #938 gaps are now covered by accepted decisions: process
configuration ([ADR-0144](adr/0144-process-configuration-cli-contract.md)),
deployment/package outputs
([ADR-0142](adr/0142-declarative-nixos-deployment-package-outputs.md)),
workspace/gate boundaries
([ADR-0141](adr/0141-cargo-workspace-execution-boundaries.md)), and Emacs
credential storage
([ADR-0143](adr/0143-emacs-auth-source-app-password-storage.md)).

The derived `fallback_label` persistence policy is deliberately not ADR-backed:
[#754](https://github.com/jaunder-org/jaunder/issues/754) retains the existing
storage boundary rather than establishing a new durable architectural decision.

Two gaps a reader might expect here are absent because the system closed them.
The content-addressed media store is no longer un-ADR'd: ADR-0080 decides the
`<source>/<p1>/<p2>/<sha256>/<filename>` layout, ADR-0084 makes the encoded
filename canonical, and ADR-0090 decides what a media reference is. The
embedded-shell versus on-disk-wasm split no longer exists to document: #239
embedded the SPA shell and #237 embedded the CSR bundle, both closed, so "single
binary" needs no qualification.
