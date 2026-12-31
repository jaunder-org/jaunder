# Issue #2334: structural binary serde encodings for `text_enum`, `UtcInstant` and `PermalinkDate`

## Outcome

`#[text_enum]` enums, `common::time::UtcInstant` and
`common::time::PermalinkDate` keep their text encodings in human-readable serde
formats (JSON, `serde_qs`). In binary formats they encode as their structure: an
enum variant index, a `{ seconds, nanos }` struct, or a `{ year, month, day }`
struct. Crux's core/shell bridge (bincode, #1418) then carries bytes that match
the types `facet` generates for foreign shells.

## Approach and tradeoffs

**Rule (new ADR draft).** A type's binary serde encoding must match its
structure. Only its human-readable encoding may be a custom text form. Each
`Serialize`/`Deserialize` impl picks a branch on
`Serializer::is_human_readable()` / `Deserializer::is_human_readable()`. The
rule is written as a new numberless draft in `docs/adr/drafts/` and projected
into `docs/ARCHITECTURE.md`: the `common` crate row and the Time section stop
saying `UtcInstant` and `PermalinkDate` wrap jiff types, and say their text
forms apply to human-readable formats. ADR-0091 (the `text_enum` serde bridge),
ADR-0182 (the jiff time model, "wraps `jiff::Timestamp`", "transparent RFC 3339
serde") and ADR-0245 (shared fixed-nine output) each get a dated annotation
pointing to it. ADR-0072's implementation parts are already superseded by
ADR-0182, so it gets none. It gets its own draft rather than an ADR-0075
amendment because it covers all three types. The draft also states the rule's
reach:

- It holds for values that a serializer reaches directly or through derived
  structs, enums and sequences. serde's internal buffering for `flatten`,
  `untagged` and internally tagged containers reports human-readable, so values
  inside those containers take the text branch. Bincode cannot decode those
  containers anyway.
- Crux also ships a JSON bridge format. Under it, these types emit text where
  the generated types expect structure, so #1418 must use the bincode format.

**The binary branch delegates to `#[derive(Serialize, Deserialize)]` on a
private structural mirror.** We write no visitors by hand. The bytes are
therefore the ones a plain derive would produce, and an out-of-range variant
index, a wrong field count and similar errors come from serde's own derived
code, not ours.

- **`text_enum`.** The macro emits a hidden unit enum with the same variant
  idents, in declaration order and renamed to the enum's name, inside a
  `const _: () = { … };` block. In the binary branch, `Serialize` maps `self` to
  the mirror and `Deserialize` maps back. The human-readable branch is today's
  code unchanged: the strum token, an owned `String` through `FromStr`, and the
  named `Invalid<Name>` error. Variant discriminants and `#[strum]`/`#[default]`
  attributes are not copied, because serde's derive uses the declaration index.
  A variant's `#[cfg]` attributes are copied, so a cfg-gated variant drops out
  of the mirror and the mapping together. `StrNewtype` keeps its string-only
  bridge, since its structure already is a string. `no_serde` emits nothing, as
  now.
- **`UtcInstant`.** It stores `seconds: i64` and `nanos: i32`, jiff's own
  canonical pair (`as_second()` / `subsec_nanosecond()`, where nanos carry the
  sign of seconds), in place of a `jiff::Timestamp`. Crux 0.20's `facet` cannot
  describe `Timestamp`. jiff's own internal timestamp is this same pair.
  `value()` becomes a `const fn` that rebuilds the `Timestamp` with
  `Timestamp::constant`, which can panic only if the invariant is broken.
  `From<UtcInstant> for Timestamp` calls `value()`. `MIN` and `MAX` become
  literal field pairs, `(-62_135_596_800, 0)` and
  `(253_402_207_200, 999_999_999)`, because jiff's accessors are not `const`. A
  test checks them against the current `Timestamp` values. Every constructor
  still goes through `from_timestamp`'s bounds check. The public API,
  `MIN`/`MAX`, `Display`, `FromStr` and the Postgres and SQLite sqlx encodings
  stay as they are. The derived ordering of `(seconds, nanos)` matches instant
  order under this sign convention. `Debug` is hand-written to print
  `UtcInstant(<timestamp>)`, the same as today.
  - Human-readable: RFC 3339, as today.
  - Binary: a derived private mirror struct `{ seconds: i64, nanos: i32 }`,
    renamed to `UtcInstant` for serde. Decoding builds the instant with
    `Timestamp::new(seconds, nanos)` and then `from_timestamp`. A pair whose
    signs differ is **normalized** by jiff's rule (`(2, -999_999_999)` becomes
    `(1, 1)`), not rejected. An instant outside the application bounds, or
    `|nanos| ≥ 1s`, is an error.
- **`PermalinkDate`.** The same treatment, for the same reason: `facet` cannot
  describe jiff's `civil::Date` either.
  - _Representation:_ it stores `year: i16, month: i8, day: i8` (jiff's
    `year()`/`month()`/`day()`) in place of a `civil::Date`. `value()` becomes a
    `const fn` that rebuilds the date with `civil::Date::constant`. `from_ymd`,
    `From<civil::Date>`, `Display` and the public API are unchanged. `Debug` is
    hand-written to print what it prints today.
  - _Human-readable formats:_ unchanged. They serialize the ISO `YYYY-MM-DD`
    form and use the strict canonical-string `Deserialize`.
  - _Binary formats:_ a derived private mirror struct
    `{ year: i16, month: i8, day: i8 }`, renamed to `PermalinkDate` for serde.
    Decoding goes through `civil::Date::new`, so an impossible date
    (`2026-02-30`, month 13, a year outside jiff's range) is an error.

**Test format: `postcard`, not bincode.** bincode is RUSTSEC-2025-0141
(unmaintained), and `deny.toml`'s `unmaintained = "workspace"` fails on a direct
dependency, dev-only ones included. Crux brings bincode in only transitively.
The proof does not depend on the format: postcard is non-human-readable, like
bincode 1.3 (checked in its source), and it encodes variant indices and struct
fields. A derived mirror yields the same serde calls for every binary format.
Cost accepted: postcard encodes every integer as a varint, so its bytes show
neither integer width nor the difference between a struct and a tuple. Rust's
types fix the widths (the mirror's fields are `i64`/`i32`, with no implicit
widening), and the mirror is a derived struct by construction. No test runs
bincode's exact bytes. The tests also pin literal golden bytes, so they do not
only compare one derive with another. `postcard` is a dev-dependency only, with
`default-features = false` plus `alloc`. `dev deny` must stay green, and so must
its `all` unmaintained mode, so that postcard brings in no unmaintained crate
transitively.

## Acceptance

Proof to run (`dev test-local`, `-p macros`, `-p common`, then the gate):

- Existing `text_enum` and `UtcInstant` JSON, form-transport and storage tests
  pass unchanged. JSON output is byte-identical.
- `macros/tests/text_enum.rs`: a `text_enum`'s postcard bytes equal those of a
  plain derived enum with the same variants for every variant, match literal
  golden bytes, and round-trip. Out-of-range variant-index bytes are a decode
  error, not a panic.
- `common` time tests: `UtcInstant`'s postcard bytes equal those of a derived
  `struct { seconds: i64, nanos: i32 }`, including `MIN`, `MAX` and a pre-1970
  fractional instant, match literal golden bytes, and round-trip. Out-of-bounds
  seconds and `nanos = 1_000_000_000` are rejected. A mixed-sign pair decodes to
  its normalized instant. Ordering and `Debug` match the `Timestamp` they
  replace.
- `common` time tests: `PermalinkDate`'s postcard bytes equal those of a derived
  `struct { year: i16, month: i8, day: i8 }`, including jiff's range endpoints,
  match literal golden bytes, and round-trip. An impossible date is rejected.
  `Debug` output is unchanged.

Deliverables to commit: the macro and `UtcInstant` changes, the tests, the
`postcard` dev-dependency, the ADR draft and its `ARCHITECTURE.md` projection.

## Boundaries

- No `facet` derives, no Crux dependency, and no new non-test use of a binary
  format. Those belong to #1418.
- Other hand-written serde types are unchanged: `StrNewtype`s, `SmtpPort` and
  the numeric newtypes already encode as their structure.
- No change to storage column encodings or to any human-readable wire form.
