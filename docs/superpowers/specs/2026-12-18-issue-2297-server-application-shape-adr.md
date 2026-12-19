# Issue #2297: record the server application shape (D8, amended by D9)

## Outcome

Human decision D8 on #2218, with item 6 as D9 amended it, becomes a numberless
proposed ADR. `docs/ARCHITECTURE.md` and `docs/hub-architecture.md` describe it
as current, and nothing outside history still says "#2218 decides".

## Approach and tradeoffs

Documentation only; no code changes. One PR:

- **New draft** `docs/adr/drafts/server-application-shape.md` (`# ADR-DRAFT:`
  heading, `Status: proposed`). Decision items 1 to 5 are D8's wording,
  condensed. Item 6 quotes D9's amended text exactly. Alternatives: Crux
  (#2217), the per-module effect-trait crate (ADR-0284), apalis, and the rest of
  #2217's survey. Consequences: D8's accepted costs, plus #2277 (Post update's
  stale-title decision is still made outside the lock). D9's own costs belong to
  password-reset admission and stay where the view already has them.
- **ARCHITECTURE.md**, citing the draft as
  `adr/drafts/server-application-shape.md` with descriptive link text, never
  `ADR-DRAFT`:
  - Workspace (line 54): the open question becomes item 3. There is no decision
    crate; one would need its own ADR.
  - Background jobs (line 601): "whether other work adopts it is open" becomes
    item 1. Deferred work caused by a mutation is a Job kind; periodic work
    stays on scheduled loops (ADR-0282); offline code migrations stay on their
    queue (ADR-0226).
  - Background jobs also gets the rest of the shape: item 2 (request decisions
    are pure functions in the owning module, called inside `WriteScope::run`;
    job handlers may keep theirs inline), item 4 (no Crux) and item 5 (modules
    connect only through durable state). The Admission paragraph takes item 6.
- **hub-architecture.md.** One dated note in §3, by line 87: the server runs no
  Crux-style application runtime. It leaves the shared library of item model,
  protocol adapters and render function as it was. The client question stays
  with #2216, #1418 and Q8 (§7). The draft is cited by plain path.
- **Past-tense addenda** to ADR-0284, ADR-0286 (both places) and ADR-0287, each
  linking `drafts/server-application-shape.md` and the view section. Their
  Decision text stays as written.
- **CONTEXT.md.** Considered; no new term, so no change.

The ADR records what D8 and D9 decided and nothing more. If writing it shows a
gap, the gap goes to #2218 rather than into the ADR.

## Acceptance

- `traced-run -- dev check` passes. For the draft, that means `doc-links`; for
  the view and numbered ADRs, `adr-format` and `adr-view-parity` as well.
- `rg -n 2218 docs` finds only past-tense addenda, citations of D8 as the
  draft's source, and this spec, which the final cleanup commit deletes.
- The human approves the ADR text before merge, since promotion on merge is
  acceptance (ADR-0088).

## Boundaries

- No runner, handler, workflow or client-architecture change.
- No edits to `docs/README.md` (generated) and no ADR number.
- Lands before #2273, which also edits ADR-0286 and Background jobs.
