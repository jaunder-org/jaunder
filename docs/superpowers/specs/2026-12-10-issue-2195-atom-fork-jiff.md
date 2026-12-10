# Issue #2195 — move the atom fork off `chrono`

## Outcome

`jaunder-org/atom` (`atom_syndication` 0.13.0) represents Feed, Entry and Source
timestamps with `jiff` and no longer depends on `chrono`, directly or through
`diligent-date-parser`. Jaunder pins that revision in both Cargo workspaces and
in the flake, and sets Atom timestamps directly from its own `jiff` values. Atom
and AtomPub documents on the wire are byte-identical to today's.

## Approach and tradeoffs

**Atom fork (new branch `issue-2195-jiff-timestamps`, stacked on the pinned
`921118c`).**

- `FixedDateTime` stays the public name but becomes an alias of
  `jiff::ZonedDateTime`. This is the type the `jiff` port of
  `diligent-date-parser` returns, and it keeps the source offset, so `-05:00`
  documents round-trip unchanged. Rejected: `jiff::Timestamp`, which drops the
  offset and would rewrite every timestamp as UTC.
- `diligent-date-parser` comes from the `jaunder-org` fork at exactly
  `86d54d8bcde1e60ac9118cf245c08bc44f1a2825`, given as a full SHA. That commit
  is the head of the open upstream PR rust-syndication/diligent-date-parser#10.
  This is a Cargo git dependency in atom's own manifest, not a Jaunder
  `[patch.crates-io]`. A patch would also replace the crates.io copy that `rss`
  reaches through `atom_syndication` 0.12, which still uses chrono's API.
  Rejected: waiting for an upstream release, which would block this issue on
  work we don't control.
  - The commit is reachable only from a PR branch that review may rewrite. A
    `jaunder-pin-86d54d8b` tag keeps it fetchable, following the existing
    `jaunder-pin-921118c3` practice.
- Writing XML: one public atom helper, `to_rfc3339(&FixedDateTime) -> String`,
  replaces chrono's `to_rfc3339()`. It produces the same text.
  - It uses jiff's `DateTimePrinter::print_timestamp_with_offset`, which prints
    no `[zone]` annotation and writes UTC as `+00:00`. The helper's only logic
    is choosing a precision of 0, 3, 6 or 9 fraction digits, as chrono's
    `AutoSi` does.
  - It is needed because `ZonedDateTime`'s `Display` adds a `[zone]` annotation
    and jiff's `%.f` trims the fraction.
  - The helper is public so that tests and downstream users still have a
    one-call rendering.
- `default_fixed_datetime()` returns `ZonedDateTime::UNIX_EPOCH`.
- Tests and doctests that build `FixedDateTime` with `from_str("…-05:00")` build
  it from jiff values instead. jiff rejects a `ZonedDateTime` string that has no
  zone annotation, so that call now fails at runtime. The CHANGELOG notes this
  breaking change.
- The `with-serde` feature keeps chrono's exact string form, through a small
  `serde(with = …)` module. Serializing uses chrono's serde form, which writes
  `Z` for a zero offset, unlike the XML text. Deserializing parses RFC 3339
  through `jiff::fmt::temporal::Pieces`, keeping the offset, as the parser port
  does. `jiff/serde` is not needed.
- `rust-version` rises from 1.83 to 1.85, the minimum for jiff 1.0.
- Review before pinning: the change goes to the user as a `jaunder-org/atom`
  fork PR. Jaunder pins the commit the user accepts, tagged
  `jaunder-pin-<sha8>`. Upstream submission stays user-owned, as in ADR-0172.

**Jaunder (branch `issue-2195-atom-fork-jiff`, base `main`).**

- Move the atom revision in `Cargo.toml`, `tools/Cargo.toml`, the `atom-fork`
  flake input and `flake.lock` together (ADR-0172's "one reviewed unit"). The
  new parser git dependency is fetched the way the `lettre` and `webauthn-rs`
  git pins already are: `vendorPinnedFork` passes non-atom/orgize sources
  through, and cargo-deny's `allow-org.github = ["jaunder-org"]` covers it.
- Four production sites currently build an atom timestamp by formatting a
  throwaway `<entry>`/`<feed>` XML string and parsing it back:
  `host/src/feed/atom.rs`, `host/src/atompub/entry/collection.rs`,
  `host/src/atompub/entry/media_member.rs` and `server/src/atompub/mapping.rs`.
  Each now converts its `UtcInstant` to a UTC `ZonedDateTime` and assigns the
  field directly. Effects:
  - `render_atom` becomes infallible. Its caller's error mapping
    (`server/src/feed/regenerate.rs`) and `host/src/feed/metadata.rs` simplify
    to match.
  - `render_feed` and the media-link entry renderer stay fallible through XML
    serialization.
  - The inbound `published` value in `mapping.rs` converts with
    `UtcInstant::try_from(zdt.timestamp())`. `PublishedTime` remains, because
    `UtcInstant` has a narrower range.
- Test sites that use chrono's API convert to the same `timestamp()` route. The
  assertions keep their meaning. The sites are `mapping.rs`'s `.timestamp()`
  checks, `server/tests/atompub/atompub_posts/timezone.rs` and
  `collection_reads.rs`.
- A numberless ADR draft qualifies ADR-0172:
  - The fork now carries jiff timestamps and pins a tagged
    `diligent-date-parser` fork through atom's manifest.
  - The exit condition gains "upstream atom is chrono-free".
  - Each new atom pin is a user-accepted fork PR commit.

  `docs/ARCHITECTURE.md` gets the projection. Its "Chrono-backed models"
  wording, and ADR-0182's, becomes true only of RSS, so the projection notes
  this and the draft qualifies ADR-0182 likewise. The `deny.toml` fork comment
  lists atom and the parser.

**Accepted parsing differences.** Inbound Atom dates (AtomPub writes and feed
reading) are parsed by the jiff port. PR #10 documents unusual inputs that it
treats differently:

- **Now accepted:**
  - Unknown zone names (`CET`) are read as UTC (RFC 5322 §4.3).
  - The zone name `UTC`, compact ISO 8601, stray RFC 2822 whitespace and offsets
    of 24 hours or more.
- **Now rejected:**
  - `9999-12-31T23:59:59Z`, and any year above 9999.
  - Zero-padded five-digit years.
  - Dates containing a non-breaking space.
- **Read differently:**
  - `…21.125 +01 00` drops its malformed offset and is read as UTC.
  - `+02002017` is read as year 17.
  - Leap seconds become `:59`.
  - Fractions longer than 9 digits are discarded.
  - Several non-RFC 3339 forms (`+0100`, `+01`, `[Europe/Paris]`, fractions of
    any length) now keep their offset or fraction.

The issue says "accepts the same inputs". This spec reads that as "every
standard RFC 3339 / RFC 2822 form", and accepts these edge-case differences
rather than adding workarounds to the parser.

## Acceptance

- `cargo tree --workspace --target all -i chrono`, in both Jaunder workspaces,
  lists no path through `atom_syndication` 0.13.
- In the atom fork, `cargo tree -i chrono --all-features` finds nothing.
- Atom fork tests and doctests pass with default features, without default
  features and with `with-serde`.
  - New tests pin the helper: UTC → `+00:00`, a non-UTC offset, and fractions of
    0, 3, 6 and 9 digits.
  - A serde test pins `Z` for UTC and the round trip.
  - Existing XML round-trip expectations keep the same text.
- Jaunder's feed and AtomPub timestamp tests keep their assertions. That
  includes `uses_feed_representation_time_for_updated` → `+00:00`. One added
  test pins a sub-second `UtcInstant` reaching the wire with chrono's digit
  count.
- The Nix build and Jaunder's gate pass. The four XML-workaround sites are gone.
- `jaunder-pin-*` tags exist for both pinned commits.

## Boundaries

- `rss` and its `atom_syndication` 0.12 stay on chrono (out of scope per the
  issue). The other chrono paths (`axum-embed`, `croner`,
  `tokio-cron-scheduler`) are untouched.
- No change to atom's namespace model or other ADR-0172 behavior. No upstream PR
  or release work.
- `diligent-date-parser` is consumed as is. Its behavior is PR #10's business.
