# ADR-DRAFT: GitHub is the delivery plan and ROADMAP is navigation

- Status: proposed
- Date: 2026-11-30
- Issue: [#1421](https://github.com/jaunder-org/jaunder/issues/1421)

## Context

[ADR-0000](../0000-documentation-strategy.md) made `ROADMAP.md` the living
record of future milestones, the "When". Delivery is planned in GitHub instead:
milestones hold outcomes, issues hold work, and native links hold dependencies.
The roadmap's M0–M21 ladder drifted from that plan, and its numbers were easily
confused with GitHub milestone numbers. `docs/feed-reading.md` had grown a
second hand-kept issue table and dependency graph.

## Decision

Each question has one owner:

| Question                                              | Owner                                                |
| ----------------------------------------------------- | ---------------------------------------------------- |
| What is planned, in what state, and what it waits for | GitHub milestones, issues and native links           |
| What was decided                                      | Accepted ADRs; a draft, proposal or stash is not one |
| What exists now, and committed direction              | `docs/ARCHITECTURE.md`                               |
| What is being explored                                | Design notes such as `docs/hub-architecture.md`      |
| Where to look                                         | `docs/ROADMAP.md`, for navigation and history only   |

The repository holds no parallel delivery status, sequence, issue checklist or
dependency graph. A working spec or outline for an issue in progress is not one.

In GitHub, a parent contains its sub-issues and nothing more. Only a blocked-by
link is a prerequisite.

This amends ADR-0000's fourth tier. Deleting `ROADMAP.md` was rejected because
readers look for it. Keeping a table of the retired identifiers was rejected as
one more list to maintain.

The M0–M21 identifiers are retired. Their uses, and the same plan's `tags.N`
labels, were removed from code comments, living documents, the visibility Layer
C working design, and [ADR-0015](../0015-atompub-serialization-surfaces.md) and
[ADR-0020](../0020-content-visibility-and-subscription-model.md), where the
capability's name replaced the number or the label was dropped. That edited
accepted Decision text, which
[ADR-0127](../0127-architecture-view-materialized-from-adrs.md) otherwise
forbids. It changed no decision, and it is a one-off exception, not a precedent.

## Consequences

- The plan is readable only with access to GitHub, and the repository alone does
  not show what comes next.
- The old ladder survives at a
  [pinned commit](https://github.com/jaunder-org/jaunder/blob/2797b4475e88713c213624307be63f7ff11d5b55/docs/ROADMAP.md).
  A
  [comment on #1421](https://github.com/jaunder-org/jaunder/issues/1421#issuecomment-7284093809)
  records where each item went as of 2026-11-30, and is not maintained.
- Exploratory notes may describe ideas that have no issue. They become planned
  only when an issue exists.
