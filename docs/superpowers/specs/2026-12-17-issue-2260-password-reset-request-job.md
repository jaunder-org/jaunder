# Admit password-reset requests through a durable job (#2260)

## Outcome

A password-reset request is stored as a durable Job in the request's own write
scope before the neutral answer, so a crash after the answer no longer loses it.
The in-process admission machinery (task tracker, shutdown drain, web admission
trait and its context plumbing) is deleted.

## Approach and tradeoffs

Today `request` hands the identifier to `PasswordResetAdmission`, whose server
implementation (`server/src/password_reset.rs`) spawns a tracked task that runs
`storage::mail_jobs::enqueue_password_resets`; `serve` joins those tasks before
the final backup.

After this change:

| Step                | Where                                       | What happens                                                                                                                                                                                                        |
| ------------------- | ------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1. Request          | `web` `password_reset::request`             | Opens a write scope and enqueues one `mail.password_reset_request` Job carrying the identifier; answers                                                                                                             |
| 2. Runner claims it | existing `JobRunner`                        | No change                                                                                                                                                                                                           |
| 3. Handler performs | new handler in `server/src/job_queue/mail/` | Looks the Users up (the logic of `enqueue_password_resets`, moved here as its only caller) and enqueues one `mail.password_reset` Job per verified User in one batch in a write scope of its own, or writes nothing |
| 4. Reset mail       | existing `TokenMailHandler`                 | No change                                                                                                                                                                                                           |

The new Job type lives beside the others in `storage/src/mail_jobs.rs`: payload
`{ "identifier": "<username or email>" }` (the identifier's existing string
serde), version 1, **keyed by the identifier's canonical string** (the same
`String::from` its serde uses, so payload and key share one spelling; a Username
cannot contain `@`, so it never collides with an Email), **expiring after 1
hour** like the reset mail it leads to. Repeats collapse only while the request
Job is pending; one arriving while it is claimed waits and runs after it. The
handler reuses the mail kinds' backoff schedule; with the 1-hour expiry its
fifth attempt, about 43 minutes in, is its last.

`enqueue_password_resets` moves out of `storage` into the handler, which needs
its write's outcome and the storage error's text for the diagnostic. The handler
treats an **unacknowledged commit as a retryable failure**, as feed handlers do,
since inside a Job "the user asks again" no longer holds and completing would
lose a request whose commit did not take effect. Lookup and enqueue failures use
the mail handlers' `courier::storage_failure` (class `storage`); only an
unencodable Job is `internal`. The storage error is the stored diagnostic; no
trace carries the identifier.

The issue assumed the runner must let a handler write in the runner's
transaction. It need not: a handler opening its own write scope to enqueue
follow-on Jobs is already the contract (feed regeneration does it), so the
runner and `Handler` do not change. Delivery is at-least-once: a rerun after the
handler's enqueue (a lapsed lease or restart) repeats the lookup; if the reset
mail is still pending the per-User key replaces it, but if it was already
claimed or sent, a second reset mail goes out with its own token. ARCHITECTURE
already allows a message to be sent more than once.

A failed write on the request path reaches the usual server-boundary report,
like the email-verification request's, which also enqueues a payload naming an
address; the request reads no account, so the error is account-independent.

Decisions taken with the user:

- **Raw identifier stored.** The payload and key hold the submitted username or
  address, including ones that match no account, until the Job finishes, or for
  seven days as a dead letter, and in any backup taken meanwhile. This follows
  `mail.invitation`'s recipient. A keyed hash was rejected: matching on it would
  need hashed username/email columns, a migration and backfill, for data that
  already sits in the database holding every real address.
- **A failed write answers with an error.** An enqueue that fails returns the
  usual internal server error; an unacknowledged commit answers neutrally. Both
  are independent of whether an account exists, so the response still reveals
  nothing about accounts. Today such a failure is swallowed after a neutral
  answer and the request silently lost.
- **Floods accepted.** Every request now takes the write lock and writes a row,
  including requests for unknown identifiers (today those write nothing).
  Repeats for one identifier are bounded by the key; many distinct identifiers
  are not. No rate limit is added; nothing limits a flood today either.

Removed: `PasswordResetAdmission` (web), `PasswordResetAdmissions` and
`server/src/password_reset.rs`, its context provision in `server/src/context.rs`
and the test `make_app!` helper, the `drain` step and `PreparedServer` field in
`commands/lifecycle.rs`, and the tests of each. Docs: `docs/ARCHITECTURE.md`'s
"Password-reset request boundary", the kinds sentence, Kinds table, Admission
and Shutdown paragraphs in "Background jobs", the drain sentences in the backup
and graceful-stop prose, `enqueue_password_resets`'s doc comment ("never takes
the write lock") and any glossary entry are rewritten to describe the Job. No
new ADR or addendum: this adds a kind to ADR-0286's queue under its existing
producer and handler contracts, as the other kinds were added; the changed
privacy and write-lock consequences belong in the ARCHITECTURE projection.

## Acceptance

Proof to execute (focused `dev test-local` lanes, both backends where storage is
touched):

- A request enqueues exactly one `mail.password_reset_request` Job with the
  identifier, for a matching and a non-matching identifier alike, and answers
  `Ok(())`; two requests for one identifier leave one pending Job.
- The request reads no account: its context holds no `UserStorage` (or one that
  panics if called), and its answer is identical for matching and non-matching
  identifiers.
- A request whose write fails returns an error; one whose commit is not
  acknowledged returns `Ok(())`.
- Running the request Job enqueues one `mail.password_reset` per verified User
  the identifier selects (Username and shared-Email cases), none otherwise; a
  rerun while the mail is pending leaves one mail Job per User.
- A lookup or enqueue failure inside the handler is a retried `storage` failure;
  an unacknowledged handler commit is a retried failure, not a completion; no
  trace contains the identifier.
- A request Job left by a stopped server becomes reset mail when it is reopened
  (extending `mail_left_by_a_stopped_server_is_sent_when_it_is_reopened`): the
  runner proof of request to mail. The no-secret lifecycle test performs its
  reset requests directly, so that the mail they enqueue is deterministic, and
  its failure half asserts the identifier appears in no trace (a failed request
  is retried, not dead-lettered, so it reaches no CLI output).
- The Users of a shared address are enqueued in one batch.
- The payload/kind stability and key/expiry tests cover the new kind.
- A scoped e2e run of `end2end/tests/password_reset.spec.ts` passes.
- `rg PasswordResetAdmission` finds nothing; the shutdown drain has no reset
  step.

Deliverables: the code above, updated tests, `docs/ARCHITECTURE.md` projection.

## Boundaries

- No change to the neutral confirmation, the form, or the reset mail and
  confirmation flow.
- No change to the job runner, `Handler` contract, or queue storage.
- No rate limiting; no hashing of identifiers.
- Pending admission tasks have no migration path: they never outlived a process.
