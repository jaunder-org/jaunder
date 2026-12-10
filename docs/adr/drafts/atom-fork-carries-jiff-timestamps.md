# ADR-DRAFT: The Atom fork carries Jiff timestamps

- Status: proposed
- Date: 2026-12-10
- Issue: [#2195](https://github.com/jaunder-org/jaunder/issues/2195)

## Context

[ADR-0172](../0172-temporary-atom-namespace-fork.md) pins `jaunder-org/atom`
(`atom_syndication` 0.13.0) at a user-accepted revision for its namespace-aware
model. That revision still used Chrono: `FixedDateTime` was
`chrono::DateTime<FixedOffset>`, and dates were parsed by `diligent-date-parser`
0.1, which also returns Chrono values. Chrono is unmaintained
(RUSTSEC-2026-0543), and both routes reached Jaunder through the fork.

[ADR-0182](../0182-jiff-time-model.md) removed first-party Chrono and let the
Atom and RSS adapters convert their upstream Chrono-backed models through string
surfaces. For Atom, that meant formatting every timestamp into a throwaway
`<entry>` or `<feed>` document and parsing it back, at four production sites.

The upstream maintainers discussed moving Atom to Jiff (rust-syndication/atom
#103). A Jiff port of `diligent-date-parser` is open upstream as
rust-syndication/diligent-date-parser#10, from
`jaunder-org/diligent-date-parser` revision
`86d54d8bcde1e60ac9118cf245c08bc44f1a2825`. `rss` still reaches the registry
`atom_syndication` 0.12 and `diligent-date-parser` 0.1 with Chrono APIs.

## Decision

The pinned `jaunder-org/atom` revision represents every Atom date as
`jiff::ZonedDateTime`, still named `FixedDateTime`, and has no Chrono
dependency:

- It depends on the `jaunder-org/diligent-date-parser` port at that exact
  revision, as a Cargo git dependency in atom's own manifest. The
  `jaunder-pin-86d54d8b` tag keeps that revision fetchable even if its pull
  request branch is rewritten. Jaunder adds no `[patch.crates-io]` entry for the
  parser, which would also replace the registry copy that `rss` reaches through
  `atom_syndication` 0.12.
- Atom's public `to_rfc3339` writes dates exactly as Chrono's `to_rfc3339` did:
  a numeric offset (`+00:00` for UTC) and 0, 3, 6 or 9 fractional digits. The
  optional serde representation also keeps Chrono's form, writing `Z` for UTC.
- Jaunder converts `UtcInstant` to an Atom date with
  `From<UtcInstant> for jiff::ZonedDateTime` (UTC), and reads one back through
  `TryFrom<&jiff::ZonedDateTime> for UtcInstant`. No Atom adapter round-trips a
  timestamp through XML text.

This qualifies ADR-0172 without rewriting it:

- Each new atom pin is a commit of a `jaunder-org/atom` fork pull request that
  the user has accepted, tagged `jaunder-pin-<sha8>`.
- The exit condition gains one requirement: upstream's release must also be free
  of Chrono, so leaving the fork does not bring back RUSTSEC-2026-0543.

It also narrows ADR-0182's protocol-adapter allowance, so that only the RSS
adapter converts a Chrono-backed upstream model.

The Jiff parser handles a few unusual inputs differently from the Chrono one, as
its pull request documents. For example, an unknown zone name such as `CET` is
read as UTC, `9999-12-31T23:59:59Z` is rejected, and a leap second becomes
`:59`. Jaunder accepts those differences rather than working around them in the
parser.

## Consequences

Atom and AtomPub documents are byte-identical on the wire, and the Syndication
Feed Atom renderer can no longer fail. The Collection and media-link renderers
still fail only on XML serialization. Inbound AtomPub `published` values still
fail with the existing error when they lie outside `UtcInstant`'s range.

The fork now carries a second fork through its manifest, and its minimum Rust
version rises to 1.85. The parser pin moves only with an atom pin. Crane fetches
it as an ordinary locked git source, like lettre, and the existing `jaunder-org`
cargo-deny allowance covers it. When upstream atom releases a Chrono-free,
namespace-aware API, the ADR-0172 exit removes both pins together. `rss` remains
the one route by which Chrono reaches Jaunder through a syndication crate.
`CONTEXT.md` is unchanged.
