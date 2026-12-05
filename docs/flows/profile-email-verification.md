# Profile and email verification

Matrix: `matrix:docs/coverage/csr-e2e-matrix.md#profile-and-email-verification`

## Routes

- `route:/profile`
- `route:/profile/email`
- `route:/verify-email`

## Endpoints

- `endpoint:/api/profile/get`
- `endpoint:/api/profile/update`
- `endpoint:/api/profile/get_default_audience`
- `endpoint:/api/profile/set_default_audience`
- `endpoint:/api/profile/get_default_post_format`
- `endpoint:/api/profile/set_default_post_format`
- `endpoint:/api/profile/get_content_license`
- `endpoint:/api/profile/set_content_license`
- `endpoint:/api/email/request_verification`
- `endpoint:/api/email/verify`

`/profile` reads the authenticated user's stored profile, seeds the editable
display-name and bio fields from that payload, and dispatches updates through
typed optional values so omission clears a field instead of sending a special
sentinel. The same page owns the optional User Default Audience override and
shows the inherited Site value; selecting `Use site default` clears the
override, while Named Audiences remain explicit per-Post choices. It also owns
the persisted default post-format preference: it loads the saved format once,
lets the user choose a new one from the supported editor formats, and saves only
a real parsed token. It also loads and persists the author's typed
publication-wide Content License; changing that setting atomically schedules
regeneration of every affected public Syndication Feed representation. The
profile also exposes the persisted public-presentation settings. Every
authenticated author selects `Your pages theme`, with `Site default` deleting
their optional override; operators additionally select the site-wide
`Site theme`. Each button writes immediately, then re-reads the persisted typed
value.

`/profile/email` is a direct-entry settings page. It reuses the profile payload
to show the current email and verification status, then submits a new address
for verification. The server refuses at once when the site has no absolute base
URL or no way to send mail; otherwise it enqueues a Job and the page says that a
link will be sent. The job runner mints a 24-hour token and sends the
`/verify-email?token=...` link out-of-band, retrying a failed send as
[Background jobs](../ARCHITECTURE.md#background-jobs) describes. A newer request
replaces a User's waiting Job, whatever the address. A request expires the
User's earlier unused links for other addresses in the transaction that enqueues
its Job, and the new token does so again when it is minted. A link for the same
address stays valid.

`/verify-email` reads the token from the query string, parses it client-side as
a typed token before any request, and then calls the verification server fn on
mount. A valid token marks the stored email as verified; a malformed or spent
token renders the error directly on the landing page.

## Verification round trip

```mermaid
sequenceDiagram
    participant Browser
    participant Request as email/request_verification
    participant Site as SiteConfigStorage
    participant Jobs as JobQueue
    participant Runner as job runner
    participant Tokens as EmailVerificationStorage
    participant Mailer
    participant Verify as email/verify
    participant Users as UserStorage

    Browser->>Request: submit new email on /profile/email
    Request->>Site: require base URL
    Note over Request,Jobs: one transaction
    Request->>Tokens: expire links for other addresses
    Request->>Jobs: enqueue verification mail
    Request-->>Browser: link will be sent
    Runner->>Jobs: claim
    Runner->>Site: read base URL
    Runner->>Tokens: create 24h verification token
    Runner->>Mailer: send /verify-email?token=... link
    Runner->>Jobs: complete
    Mailer-->>Browser: delivered message
    Browser->>Verify: load /verify-email?token=...
    Verify->>Tokens: consume token
    Tokens-->>Verify: user id + verified address
    Verify->>Users: persist email and verified flag
    Verify-->>Browser: render verified state
```
