# ADR-DRAFT: Email is validated by lettre's Address

- Status: proposed
- Date: 2026-12-10
- Issue: [#2287](https://github.com/jaunder-org/jaunder/issues/2287)

## Context

`common::email::Email` validated addresses with `email_address`. The SMTP sender
converts each `Email` to a lettre `Mailbox` behind an `unreachable!`, on the
claim that every `Email` is an address lettre accepts.

lettre v0.11.26 is stricter than `email_address`:

- An address literal must be an IP address, so `user@[example.com]` is refused.
- An internationalized domain must still be a host name after IDNA mapping, so
  `user@１.２.３.４` (fullwidth digits) is refused.

Neither address can receive mail. RFC 5321 allows only IP literals or
IANA-registered tags in an address literal, and `IPv6:` is the only registered
tag. Even so, Jaunder would have accepted them at signup or invite, and the
sender would then have panicked.

## Decision

`Email::from_str` parses with `lettre::Address::from_str`. It keeps its own
normalization: the ASCII domain is lowercased, and an address literal is kept
verbatim. lettre is the single rule, so every address Jaunder accepts is one it
can send to.

`common`, which is also compiled to wasm for the browser, depends on lettre with
no features. That brings only the address parser, whose new dependency is `nom`.
Only `server` enables lettre's transport and message-builder features.

`common::mailbox::Mailbox` still parses the display form with `email_address`.
When the address part fails `Email`, it returns `InvalidMailbox::Address`
instead of panicking.

## Consequences

- The browser and the server reject the same addresses, as
  [ADR-0065](../0065-client-side-domain-validation.md) requires.
- `Email` gains one form: a quoted local part containing ` <`, such as
  `"a <b"@example.com`. `email_address` read that as display text. lettre's
  parser and message builder both handle it.
- No data migration. A stored address that lettre refuses now fails to decode:
  - A mail job carrying one fails terminally as an undecodable payload.
  - A `users` row or the `smtp.sender` setting carrying one returns a decode
    error on read.

  Such an address could never be delivered to.

- `Email` no longer has to track `email_address`; only `Mailbox`'s display-form
  parsing still uses it, and it defers the address to `Email`. The test sample
  in `server/src/mailer/smtp.rs` still checks that every `Email` survives
  lettre's display-form parser and message builder.
