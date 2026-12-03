# ADR-DRAFT: The host floor admits workspace leaf crates

- Status: proposed
- Date: 2026-12-03
- Issue: [#2247](https://github.com/jaunder-org/jaunder/issues/2247)

## Context

[ADR-0058](../0058-host-crate-layering.md) made `host` the workspace floor: it
depends on no workspace crate except `common`, so the crate graph stays acyclic
and `host` never reaches up into `storage` or higher abstractions.
[ADR-0159](../0159-common-host-target-closure.md) enforced that with a
cargo-metadata gate that names `common` and build-time `macros` as the only
allowed workspace edges.

#2247 moved upload metadata removal into its own `image-strip` crate. The
walkers take bytes and return bytes, do no I/O and depend on no workspace crate;
`host`'s preparation worker runs them. The gate rejects `host -> image-strip`,
although that edge cannot cycle and reaches nothing above `host`. Both of the
rule's reasons concern crates above the floor, not crates below it.

## Decision

`host` may depend at runtime on `common` and on any workspace crate that has no
runtime workspace dependency of its own: a workspace leaf. A leaf sits below the
floor, so the edge can neither cycle nor carry `host` into a higher abstraction.
`common` keeps its named place; a crate that depends on `common` or any other
workspace crate is not a leaf and stays forbidden. `macros` is a leaf, so its
separate proc-macro exception is retired rather than kept beside the rule.

The `common-host-target-closure` gate decides leafness from the same resolved
host graph it already reads, so only runtime edges count. Its violation names
the upward edge (`host -> crate -> workspace dependency`). Missing resolve data
is reported as an omission and fails the gate.

## Consequences

- A self-contained, I/O-free concern that `host` needs can live in its own
  crate, with the compiler rather than review keeping it apart from the rest of
  `host`. `image-strip` is the first.
- A leaf that later gains a workspace dependency breaks the gate at that change;
  it must then drop the dependency, or `host` must stop depending on it.
- The CSR closure invariant is unchanged.
