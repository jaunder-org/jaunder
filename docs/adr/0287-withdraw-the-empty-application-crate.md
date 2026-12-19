# ADR-0287: Withdraw the empty `application` crate

- Status: accepted
- Date: 2026-12-09
- Issue: [#2259](https://github.com/jaunder-org/jaunder/issues/2259)

## Context

[ADR-0284](0284-application-core-crate.md) added a host-only `application` crate
for application decisions, with `feed_publication` as its first module. It said
that if milestone 7 rejected the boundary, the crate would be removed and a
later ADR would supersede it.

#2259 moves feed publication onto the durable job runner and deletes
`feed_publication`, the crate's only module. The crate is then empty and nothing
depends on it, but every build and gate still includes it.

## Decision

The `application` crate is removed from the workspace, and this decision
supersedes ADR-0284. The crate is withdrawn only because it is empty.

This is not [#2218](https://github.com/jaunder-org/jaunder/issues/2218)'s
decision on the server's decision/effect shape. Whether a decision crate or
boundary returns stays #2218's decision.

## Alternatives considered

Keeping the empty crate until #2218 decides would hold the boundary in place,
but it costs every build and gate for a crate with no code. Putting a crate back
later costs little.

## Consequences

The workspace has one member fewer. Until #2218 decides, nothing structural
stops a decision from reaching storage; only review does. A later ADR, for
example from [#1420](https://github.com/jaunder-org/jaunder/issues/1420), may
propose a crate again through the ADR process.

## Addendum (2026-12-18): #2218 decided

As of 2026-12-17, #2218 decided the shape this ADR left open. This withdrawal
stood and no decision crate returned: request decisions were to be pure
functions in the module that owns each workflow, and a crate would need its own
ADR made on evidence across workflows
([server application shape](drafts/server-application-shape.md)). Current state:
[Workspace](../ARCHITECTURE.md#workspace) and
[Background jobs](../ARCHITECTURE.md#background-jobs).
