# ADR-0284: Put application decisions in a host-only core crate

- Status: superseded
- Date: 2026-11-29
- Issue: [#2217](https://github.com/jaunder-org/jaunder/issues/2217)

## Context

Feed publication interleaves its decisions (which phase, whether to retry, when
to give up) with database writes, a file lock and HTTP. Testing a decision means
arranging a database or mocks for each of them. Milestone 7 is proving whether
decisions can live in composable modules whose effects a separate shell
performs.

Those modules need a home. `common` compiles to wasm and holds domain types, not
workflows. `host` and `storage` carry the facilities the modules must not reach.
`server` depends on everything, so nothing there would stop a decision from
calling storage directly.

## Decision

Application decisions live in a host-only crate, `application`, with one module
per workflow area. `feed_publication` is the first module.

The crate depends on `common` only. It does not depend on `storage`, `host`,
`server`, a database driver or an async runtime, so a decision cannot reach them
without a visible manifest change. It owns the plain input types its modules
see; `server` maps storage and host types into them.

A module's decisions are ordinary functions, `async` where they wait on an
effect. Each module defines the trait of effects it needs; there is no event or
effect type shared between modules. A resource one effect returns and another
needs, such as the publisher gate's guard
([ADR-0173](0173-publisher-generation-gate.md)), is an associated type of the
trait, passed as a value.

`server` implements each trait in a type whose dependencies are constructor
parameters ([ADR-0016](0016-dependency-injection-and-appstate.md)). Modules
connect only through durable state, never through in-memory events.

Whether more workflows move here is decided separately by #2218. This decision
is the boundary.

## Alternatives considered

A module inside `server` is smaller, but only review would keep effects out of
it. Modules in `host` would sit beside rendering, mail and telemetry, with the
same weakness. Depending on `storage` for its record types would avoid the
mapping code, but would bring sqlx and the storage traits into reach.

The Crux library was tried first for `feed_publication` (#2217). It supplied
effects as data, but one effect type shared by every module means a second
module changes the code performing the first one's effects, and a resource held
outside the core turns a missing gate from a compile error into a runtime fault.

## Consequences

Decisions are tested with a hand-written implementation and no runtime. The
mapping between storage records and a module's inputs is code to maintain, and a
new field a decision needs is added in both places. A workspace crate is added
to every build and gate. If the milestone rejects the boundary, the crate is
removed and a later ADR supersedes this one.

_Superseded by #2259:_ as of 2026-12-09, the crate was withdrawn once it was
empty, without deciding the server's decision/effect shape
([empty application crate withdrawal](0287-withdraw-the-empty-application-crate.md)).

_Addendum (2026-12-18):_ the "decided separately by #2218" above was decided on
2026-12-17: no workflow moved into a decision crate, request decisions were to
be pure functions in the module that owns each workflow, and Crux took no server
role ([server application shape](drafts/server-application-shape.md)). Current
state: [Background jobs](../ARCHITECTURE.md#background-jobs).
