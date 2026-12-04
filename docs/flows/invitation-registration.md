# Invitation registration

Matrix: `matrix:docs/coverage/csr-e2e-matrix.md#invitation-registration`

## Routes

- `route:/invites`
- `route:/register`

## Endpoints

- `endpoint:/api/invites/create`
- `endpoint:/api/invites/list`

`/invites` is the author-side invitation surface. It first checks that the site
is in invite-only mode; otherwise the CSR shell stays mounted but the page
renders the local not-found fallback. When enabled, the page shows invite
metadata only: expiry and redemption timestamps, never the raw invite code.

Creating an invite accepts a recipient email and an optional TTL. The server
refuses at once when the site has no absolute base URL or no way to send mail.
Otherwise one transaction stores an expiring code and enqueues the Job that
mails the registration link, and the page says that the invitation will be
emailed. The job runner sends nothing for one that is used, expired or gone, and
retries a failed send as [Background jobs](../ARCHITECTURE.md#background-jobs)
describes. The code never travels back through the browser response body.

The invitee side lands on the shared `/register?invite_code=...` route. That
page reads the invite code from the query string once at mount, keeps the user
on the normal registration form when a code is present, and relies on the shared
registration submit path documented in the authentication flow for account
creation and session establishment.

## Invite to registration hand-off

```mermaid
sequenceDiagram
    participant Operator as Browser
    participant Invites as invites/create
    participant Site as SiteConfigStorage
    participant InviteStore as InviteStorage
    participant Jobs as JobQueue
    participant Runner as job runner
    participant Mailer
    participant Invitee as Browser
    participant Register as registration/register
    participant Atomic as AtomicOps
    participant Sessions as SessionStorage

    Operator->>Invites: submit recipient + optional TTL
    Invites->>Site: require base URL
    Note over Invites,Jobs: one transaction
    Invites->>InviteStore: create expiring invite code
    Invites->>Jobs: enqueue invitation mail
    Invites-->>Operator: invitation will be emailed
    Runner->>Jobs: claim
    Runner->>InviteStore: check the invite is still live
    Runner->>Site: read base URL
    Runner->>Mailer: send /register?invite_code=... link
    Runner->>Jobs: complete
    Mailer-->>Invitee: delivered message
    Invitee->>Register: submit username/password + invite_code
    Register->>Atomic: create user and redeem invite
    Register->>Sessions: create sign-up session
    Register-->>Invitee: Set-Cookie + redirect("/app")
```
