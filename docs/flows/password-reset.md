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

The request hands the identifier to a server-owned admission task and answers
without waiting for it. The task looks the identifier up and enqueues one Job
per selected User: a Username selects its User, and an Email every User with
that exact canonical Email, in both cases only with a verified address. Without
one it writes nothing. A crash, or a failed lookup or enqueue, before the Job is
stored loses the request without telling the browser; a graceful stop waits for
the task. The browser has no delivery-status surface.

The job runner sends the mail to the address verified at that moment, with a
token it mints just before. It retries a temporary failure, across restarts,
until the Job expires an hour after the request. A repeated request replaces a
User's waiting Job. Each User's Job is independent, so one failure does not
prevent delivery to another verified duplicate match.

`/reset-password` remains the confirmation boundary: it reads the reset token
from the absolute emailed link, validates the new password, atomically claims
the token, replaces the password, revokes sessions, and redirects to `/login`.

## Reset request to login hand-off

```mermaid
sequenceDiagram
    participant Browser
    participant Request as password_reset/request
    participant Admission as admission task
    participant Users as UserStorage
    participant Jobs as JobQueue
    participant Runner as job runner
    participant Site as SiteConfigStorage
    participant Resets as PasswordResetStorage
    participant Mailer
    participant Confirm as password_reset/confirm
    participant Account as account mutations

    Browser->>Request: submit username or email on /forgot-password
    Request-)Admission: hand over the identifier
    Request-->>Browser: immediate neutral confirmation
    Admission->>Users: select matching User(s), verified Email only
    Admission->>Jobs: enqueue one Job per selected User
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
