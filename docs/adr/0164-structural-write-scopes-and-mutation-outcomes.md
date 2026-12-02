# ADR-0164: Structural Write Scopes and Mutation Outcomes

- Status: accepted
- Date: 2026-08-30
- Issue: [#363](https://github.com/jaunder-org/jaunder/issues/363)

## Context

Application storage mutations must sometimes compose across storage traits, but
a pool-backed mutation or a storage-owned transaction makes that composition
non-atomic. The former leaves a later operation unable to roll back an earlier
one; the latter makes the transaction boundary an implementation detail of one
storage handle rather than an explicit caller-owned boundary.

The boundary must preserve each backend's existing concurrency discipline.
SQLite must use `BEGIN IMMEDIATE` for a write scope so it does not attempt a
deferred read-to-write upgrade. PostgreSQL must retain the row locks required by
the operation, including the post-row and slug-ordered tag locks used by
post-tag reconciliation. An unfinished scope must not return an open transaction
or a SQLite write lock to the pool.

A callback failure can be reported as an operation failure because the scope did
not commit. A commit acknowledgement failure is different: a PostgreSQL
connection can fail after the server has committed but before that fact reaches
the client. Treating it as rollback-confirmed would tell callers a result that
the database may contradict.

## Decision

The runtime-selected storage backend factory mints a concrete, backend-erased
`WriteScope` beside the exact object-safe storage trait handles it supplies to
server context and workers. `WriteScope` is factory-owned: downstream code can
enter a scope, but cannot construct one, choose a backend, look up storage from
it, or execute arbitrary SQL through it. `WriteScope::run` is the explicit,
smallest-coherent-set commit boundary.

`WriteScope::run` gives its callback a sealed, backend-erased mutable
`WriteTransaction` capability. The audited application surface is a closed
census of 48 methods: `AudienceStorage` (5), `EmailVerificationStorage` (2),
`FeedCacheStorage` (2), `FeedEventStorage` (7), `InviteStorage` (1),
`MediaStorage` (2), `PasswordResetStorage` (2), `PostStorage` (7),
`SessionStorage` (3), `SiteConfigStorage` (6), `SubscriptionStorage` (2),
`UserConfigStorage` (2), `UserStorage` (5), and `AtomicOps` (2). Every one takes
`&mut WriteTransaction`; it has no pool-backed, auto-committing, standalone,
alias, or compatibility form. The adapter creates the concrete transaction
behind that capability; a backend mismatch is an internal wiring error, not an
application choice.

The structural contract derives the observed trait census and compares it with
the closed authoritative 48-method list. It rejects an unknown, missing, or
duplicate declaration, requires the mutable capability on every audited method,
and rejects production transaction starts that bypass the
`WriteScope`/`WriteTransaction` composition. Administrative lifecycle work
(migrations, backup and restore, and PostgreSQL bootstrap), backend dialect
code, and internal helpers are outside that application-method census.

On callback `Err`, the scope rolls back or drops the transaction and returns
`WriteScopeError::Operation`: that failure is rollback-confirmed. On callback
`Ok`, it makes exactly one commit attempt: a successful acknowledgement returns
`MutationOutcome::Confirmed`, while any commit error returns
`MutationOutcome::CommitIndeterminate`, never a rollback-confirmed operation
failure. The scope records this bounded outcome on the span that owns the
decision, following [ADR-0147](0147-decision-path-observability.md).

Server mutation outputs preserve the same outcome algebra: a rollback-confirmed
`WriteScopeError`, `MutationOutcome::Confirmed`, or
`MutationOutcome::CommitIndeterminate`. Confirmed and indeterminate results both
cause client invalidation and revalidation; indeterminate remains visibly
error-like rather than claiming a confirmed result.

## Consequences

Callers acquire a scope only for the narrow set of mutations that must be
atomic. They prepare validation, rendering, ordinary password hashing, streamed
upload bytes, filesystem work, and network work before acquisition or after
completion. A composition-root-owned, cross-process, per-content file-lock seam
is shared by media upload/reclamation and Post create/update. Writers acquire
multiple content hashes in stable order before their short database
identity-lock scopes and retain them through placement or cleanup; no database
transaction spans filesystem I/O. Existing claim-before-Argon2 cases remain
explicit. This preserves bounded SQLite write-lock occupancy without permitting
a Post reference writer to race file removal.

The post-tag and media reconciliation paths prove the boundary while retaining
SQLite `BEGIN IMMEDIATE`, PostgreSQL post-row and slug-ordered tag locks,
snapshot ordering, and injected-error behaviour. Every audited application
mutation uses the same capability; no cutover retains a second mutation path or
a general SQL executor.

This decision supersedes [ADR-0021](0021-sqlite-transaction-discipline.md)'s
single-statement-autocommit preference for the audited application mutations
only. Administrative lifecycle operations, including migrations, whole-store
backup/restore, and PostgreSQL bootstrap, retain their top-level transaction or
connection ownership. It does not create a distributed transaction across the
database and filesystem, SMTP, WebSub, or any other remote system.

## Addendum (2026-10-21): Theme Copy and editor scoped capabilities (#1750)

The approved Theme Copy and editor Save work added four audited `ThemeStorage`
capabilities: `validate_system_copy_source` revalidated installed
revision/assets; `copy_snapshot` read a coherent saved package and presentation;
`selection_for_update` serialized the selection read with selection writers for
conditional publication; and `create_theme_automatic` composed owner-local name
allocation, quota admission and draft creation. All four used the sealed mutable
`WriteTransaction` within a caller-owned `WriteScope`, not independent commits
or internal-capability exclusions. The audit adaptation increased ThemeStorage
from 18 to 22 methods and the then-current global census from 98 to 102, without
changing capability, exclusion or bypass rules. The original 48-method Decision
above remained the historical record. Current state:
[Storage](../ARCHITECTURE.md#storage).

## Addendum (2026-12-02): a scope ends its transaction before it returns (#2240)

The Decision above let a rejected scope roll back or drop its transaction. With
sqlx's `Transaction`, a drop only queued the rollback on the connection, which
went back to the pool, so a caller could go on, and release what it held, with
the transaction still open. A panic in the callback, a rejected `COMMIT` and a
cancelled scope all ended that way. The durable job runner (#2227) needed that
release to wait, because a job's outcome could hold a resource that had to
outlive the transaction.

`run` was therefore changed, for every caller, to hold a pooled connection
itself and issue `BEGIN IMMEDIATE` (SQLite) or `BEGIN`, `COMMIT` and `ROLLBACK`
on it, in place of sqlx's `Transaction`. Holding the connection, rather than
lending it to a `Transaction`, let `run` wait for the end of the transaction on
every path:

- A callback error was rolled back before `WriteScopeError::Operation` was
  returned.
- A panic in the callback was caught, rolled back, then resumed.
- A rejected `COMMIT` was rolled back, since SQLite keeps the transaction open
  after a deferred constraint fails it. It was still returned as
  `CommitIndeterminate`, as the Decision required.
- A scope dropped with its transaction open closed its connection, instead of
  returning it to the pool, so the database discarded the transaction.

A rollback that failed was reported, left the callback's error unchanged, was
recorded as `rollback_unconfirmed` in place of `rollback_confirmed`, and closed
its connection. Keeping sqlx's `Transaction` and lending it the held connection
was rejected: `WriteTransaction` would have needed a lifetime parameter, which
every audited method declared through `async_trait` and `mockall` would have had
to name. Current state: [Storage](../ARCHITECTURE.md#storage).

<!--
Shipping an ADR includes updating docs/ARCHITECTURE.md (and CONTEXT.md when
the ubiquitous language changes) in the same change — the view is the home
of current truth. Later addenda to a shipped ADR are written in past tense
("as of <date>, Y held; current state: ARCHITECTURE.md §Z"), never as
present-tense patches: an ADR is an immutable event. See
docs/adr/0127-architecture-view-materialized-from-adrs.md.
-->
