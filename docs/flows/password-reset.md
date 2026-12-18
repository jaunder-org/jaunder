# Password reset

Matrix: `matrix:docs/coverage/csr-e2e-matrix.md#password-reset`

## Routes

- `route:/forgot-password`
- `route:/reset-password`
- `route:/login`

## Endpoints

- `endpoint:/api/password_reset/request`
- `endpoint:/api/password_reset/confirm`

`/forgot-password` is a direct-entry recovery form with one `Username or email`
control. Its typed request boundary treats input containing `@` as an Email and
other input as a Username. Username parsing canonicalizes lowercase; Email
parsing canonicalizes only the DNS domain and preserves the local part. Every
structurally valid request immediately renders the same neutral confirmation,
that a reset link will be sent to a verified address if there is one, whether or
not it selects an eligible User.

The request reads no account. It first takes a token from the server's global
password-reset limit; with none left it answers "Too many password-reset
requests right now. Try again in a few minutes." (503) and writes nothing.
Otherwise it stores a Job carrying the identifier and answers once that commits,
so an answered request survives a crash; a failed write answers with an error
instead. Every request that reaches the endpoint carries the constant
`Jaunder-Signal: password-reset-request` response header, for an operator's
fail2ban; one whose identifier fails to decode never reaches it, carries no
signal and writes nothing. The limit counts requests, not whom they name, so a
flood from one source or many can deny password reset to everyone until it
refills. The job runner then looks the identifier up and enqueues one mail Job
per selected User: a Username selects its User, and an Email every User with
that exact canonical Email, in both cases only with a verified address. Without
one it writes nothing; a failed lookup or enqueue is retried within the
request's hour. The browser has no delivery-status surface.

The job runner sends the mail to the address verified at that moment, with a
token it mints just before. It retries a temporary failure, across restarts,
until the Job expires an hour after it was enqueued. A repeated request replaces
a User's waiting Job. Each User's Job is independent, so one failure does not
prevent delivery to another verified duplicate match.

`/reset-password` remains the confirmation boundary: it reads the reset token
from the absolute emailed link, validates the new password, atomically claims
the token, replaces the password, revokes sessions, and redirects to `/login`.

## Reset request to login hand-off

```mermaid
sequenceDiagram
    participant Browser
    participant Request as password_reset/request
    participant Users as UserStorage
    participant Jobs as JobQueue
    participant Runner as job runner
    participant Site as SiteConfigStorage
    participant Resets as PasswordResetStorage
    participant Mailer
    participant Confirm as password_reset/confirm
    participant Account as account mutations

    Browser->>Request: submit username or email on /forgot-password
    Request->>Request: take a token from the global limit, or answer 503
    Request->>Jobs: enqueue the request's Job
    Request-->>Browser: neutral confirmation
    Runner->>Jobs: claim the request's Job
    Runner->>Users: select matching User(s), verified Email only
    Runner->>Jobs: enqueue one mail Job per selected User, then complete
    loop each Job, retried until sent or expired
        Runner->>Jobs: claim
        Runner->>Users: read the currently verified address
        Runner->>Site: read absolute base URL
        Runner->>Resets: create 1h reset token
        Runner->>Mailer: send absolute /reset-password?token=... link
        Runner->>Jobs: complete
    end
    Mailer-->>Browser: delivered message
    Browser->>Confirm: submit token + new password
    Confirm->>Account: confirm password reset
    Confirm-->>Browser: redirect to /login
```
