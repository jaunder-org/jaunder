# Issue #2287 — repin the lettre fork to v0.11.26 plus the QUIT timeout fix

## Outcome

Jaunder builds lettre from `jaunder-org/lettre` at
`b09947884fe3bb634e69f01a870fae6f223d9b0a` (tag `jaunder-pin-b099478`, branch
`stack/quit-timeout`). That is upstream `master` at `e05be4d` (v0.11.26 plus
seven docs and dependency commits) with two commits on top: the async SMTP QUIT
timeout fix (lettre/lettre#1191) and its test. Jaunder picks up the v0.11.26
security fixes and upstream's own domain-literal fix (`15fb55d`), and drops our
earlier domain-literal commits.

`Email` validates addresses with lettre's `Address`. So the addresses Jaunder
accepts are the addresses it can send to.

## Why `Email` changes

`Email` (in `common`) validates with `email_address`, and the SMTP sender
converts it with `unreachable!("an Email always parses as a lettre Mailbox")`
(`server/src/mailer/smtp.rs`). v0.11.26 is stricter than `email_address`:

- An address literal must be an IP address, so `user@[example.com]` is refused.
- A Unicode domain must still be a host name after IDNA mapping, so
  `user@１.２.３.４` is refused.

`Email` still accepts both. After the repin, a mail job addressed to either
would panic. Neither is a deliverable address: RFC 5321 allows only IP literals
or IANA-registered tags, and `IPv6:` is the only tag registered.

## Approach and tradeoffs

- **The pin.** Update the lettre `rev` in `[patch.crates-io]` in `Cargo.toml`
  and `tools/Cargo.toml`.
  - In the root workspace, re-resolve with `cargo update -p lettre`.
  - The tools workspace never resolves lettre: `tools/Cargo.lock` holds it only
    as a `[[patch.unused]]` entry, so `cargo update -p lettre` fails there.
    Re-resolve it with `cargo update --workspace` instead, and check that the
    entry's rev changed.
- **`Email` defers to lettre.** `Email::from_str` parses with
  `lettre::Address::from_str` and keeps its current normalization: the ASCII
  domain is lowercased, and a literal is left verbatim.
  - `common` uses the workspace `lettre` entry, which stays
    `default-features = false` with no features. `server` adds its
    tokio/rustls/SMTP/builder features on its own dependency line.
  - In a scratch probe, lettre with no features passes
    `cargo check --target wasm32-unknown-unknown`. The only new crate in the
    wasm graph is `nom`; `email_address` and `idna` are already there.
  - The browser shares this rule (ADR-0065), so forms reject the same addresses.
  - `InvalidEmail` and its user-facing message are unchanged.
- **One widening.** `Email` will accept `"a <b"@example.com`, a quoted local
  part containing ` <`. `email_address` refuses it, because it reads ` <` as the
  start of display text. lettre's `Mailbox` parser and `Message` builder both
  handle it, so sending stays sound. It goes into the corpus.
- **`common::Mailbox`.** It still parses the display form with `email_address`.
  Its `unreachable!` around the re-parse as `Email` becomes
  `InvalidMailbox::Address`. `SmtpSender`'s message then reads "invalid mailbox
  address: invalid email address".
- **Simplest alternative rejected:** keep `Email` and replace the sender's
  `unreachable!`s with a `MailError`. Then Jaunder would keep accepting
  addresses at signup or invite that it can never deliver to, and the problem
  would only show up later, in retries and dead letters. Rebuilding lettre's
  rules on top of `email_address` would mean two parsers to keep in step.
- **Accepted cost: no data migration.** A stored address that v0.11.26 refuses
  fails to decode, because the serde/SQLx bridge re-runs `FromStr`. The blast
  radius:
  - A mail job with such an address fails terminally as `UndecodablePayload`. It
    does not panic.
  - A `users` row or the `smtp.sender` setting returns a `ColumnDecode` error on
    read, so that user cannot load, or a listing that includes them fails.

  Such an address was never deliverable, and none is expected to exist.

- **Tests.**
  - The corpus in `smtp.rs` is widened to cover:
    - a non-ASCII local part
    - a bare IP domain
    - lowercase and untagged IPv6 literals
    - a quoted pair
    - a fullwidth host
    - `"a <b"@example.com`
  - The newly refused forms are asserted as `Email` parse failures.
  - Its doc comment no longer calls it the patch's tripwire: crates.io v0.11.26
    would pass it too.
- **Decision records (ADR-0127: a changed decision is superseded, not edited).**
  - A numberless draft, "lettre is patched to a rev-pinned fork for the QUIT
    timeout", supersedes ADR-0119. It keeps ADR-0119's pinning and `deny.toml`
    pairing, gives the QUIT fix as the reason, and states the exit condition:
    the patch goes once a lettre release bounds async QUIT (lettre/lettre#1191,
    or #1157 if it lands first). It also corrects the re-resolve instructions
    for the tools workspace.
  - ADR-0119 → `superseded`, with a pointer to the draft, and `sync-readme` is
    run.
  - A second draft records that `Email` is validated by lettre's `Address`.
  - Both drafts are projected into `docs/ARCHITECTURE.md`; ~707 then says the
    fork bounds `QUIT` and the other post-connect reads wait for #1157.
- **Comments that would become false.**
  - The `Cargo.toml` rev note and reason.
  - The `deny.toml` lettre rationale; the allow entry itself is unchanged.
  - `common/src/mailer.rs:5-10` and `server/src/mailer/mod.rs:5-8`: these say
    `common` stays lettre-free. After this change, only lettre's SMTP stack is
    kept out.
  - `common/src/email.rs:7-18`.
  - `web/src/forms/field.rs:202`.
  - `smtp.rs`: `:67-68`, `:132-134` (citing #297) and `:423`.

## Acceptance

- Both lockfiles contain
  `jaunder-org/lettre?rev=b09947884fe3bb634e69f01a870fae6f223d9b0a`. The PR
  lists any other package that moved.
- Unit tests:
  - `Email` rejects `user@[example.com]` and `user@１.２.３.４`.
  - `Email` accepts `user@[192.0.2.1]`, `user@[IPv6:2001:db8::1]`,
    `user@münchen.de` and `"a <b"@example.com`.
  - `Mailbox` parses `Name <user@[example.com]>` to `InvalidMailbox::Address`
    rather than panicking.
  - Every corpus entry survives lettre's `Mailbox` parser and
    `Message::builder().build()`.
- The wasm build stays within its size budget (ADR-0106).
- `dev validate-no-e2e` passes on the PR head. The PR reports the command, the
  revision and the outcome.

## Boundaries

- The fork stays (non-goal: dropping it). The orgize, atom and webauthn patches
  are untouched.
- No change to the fork itself, and no upstream PR work.
- No data migration, and no change to SMTP transport behavior.
- `common::Mailbox` keeps its `email_address` display-form parser.
