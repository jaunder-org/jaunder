# Password-reset admission: a global limit and a fail2ban signal (#2301)

## Outcome

A flood of password-reset requests can no longer swamp the shared job queue.

- **A global limit.** The server admits reset requests up to a fixed global
  rate. Beyond it, requests get "try again later" and write nothing.
- **A logged signal.** Every reset request that reaches the endpoint carries a
  constant response header. Caddy logs it, so an operator's fail2ban can ban a
  flooding client (#2304).

Neither the refusal nor the header depends on whether the request names an
account. Decided as D9 on #2218; the comparison behind it is on #2301.

## Approach and tradeoffs

`password_reset::request` (`web/src/password_reset/api.rs`) keeps its design: it
reads no account and enqueues one `mail.password_reset_request` before it
answers. Before that write, in this order, it:

1. **Sets the signal header.** It sets `Jaunder-Signal: password-reset-request`
   through `leptos_axum::ResponseOptions`, which every `/api` request gets.
   `leptos_axum` merges these headers into the response whether the function
   returns Ok or Err, so the 200, the 503 and the 500 all carry it.
   - A request whose arguments fail to decode never reaches the body, so it
     carries no header. It writes nothing either, so fail2ban does not need to
     count it.
   - The name drops the `X-` prefix deliberately (RFC 6648), unlike the older
     `x-jaunder-instance`.
2. **Takes a token from a global admission limit.**
   - With no token left, it returns `WebError::Unavailable` (503) with the
     message "Too many password-reset requests right now. Try again in a few
     minutes.", and opens no write scope.
   - 503 fits better than 429, because the limit belongs to the server. The
     existing 429 is for a per-user telemetry limit that the caller caused.
   - The refusal is reported with the client error class, so it logs at DEBUG
     and a flood writes no WARN line per request. The existing
     `jaunder.errors{kind=unavailable}` metric counts refusals for the operator.
   - It sends no `Retry-After`. The only client is Jaunder's own form, which
     shows the message, and no automated client retries.

**One shared token bucket.** `host` gains a keyless `TokenBucket`, built from a
burst size and a refill period, whose `try_take(now)` is passed the current
instant. It replaces the private buckets in `host/src/theme_operations.rs` and
`server/src/client_telemetry.rs`, which keep their own per-caller maps,
in-flight gates and clocks. A third copy would be the simplest diff but not the
simplest system.

- **Refill rule:** whole refill periods add tokens up to the burst, and time
  spent full is discarded. That is the telemetry bucket's rule. For theme
  operations it is a small change: a refill no longer drops the fraction of a
  second it has already waited. Their existing tests must still pass, and get
  amended only where they pinned the dropped fraction.
- **The password-reset limit** is `PasswordResetAdmission`, in the
  password-reset vertical (`web/src/password_reset/server.rs`). It holds one
  `TokenBucket` behind a mutex. Its tests pass the instant in, as
  `TokenBucket`'s do, instead of injecting a clock. It is one instance per
  process (ADR-0016), and the endpoint reads it with `expect_context`, as it
  reads `ResponseOptions`, so missing wiring fails loudly.
- **Wiring sites:**
  - the production composition root (`server/src/commands/lifecycle.rs`) and
    `server/src/context.rs`'s `account_context_provider`, beside the
    password-reset storage and queue, including its exhaustive provider tests;
  - `make_app!`'s `provide_contexts` (`server/tests/helpers/http.rs`), so that
    every test app gets a fresh limiter;
  - the unit test's guard comment in `api.rs`, which becomes "write scope,
    queue, limit and response options".
- **Starting constants:** a burst of 30, refilled at one token every 2 s (0.5/s,
  about 1,800 an hour).
  - That is far above real reset demand, and about 12.5% of the runner's ~4
    jobs/s ceiling.
  - They are constants, not configuration.
  - Protecting other job kinds in general is #2302's lanes, not this limit.
- **Accepted:** one source, or many, can use up the budget and deny password
  reset to everyone until it refills. Other work is unaffected. Per-client
  banning is fail2ban's (#2304).

The header's name and value are a stable contract, documented for #2304. The
header is constant, so it leaks nothing. Whether Caddy strips it from what the
client receives is #2304's to decide.

## Acceptance

Proof to execute; storage-touching tests run on both backends:

- **`host` `TokenBucket` unit tests:**
  - a full bucket gives a burst of tokens, then refuses;
  - whole periods refill it, up to the burst;
  - time spent full does not accumulate.
- **The existing tests still pass:** theme operations, and the client-telemetry
  limiter's refill and cleanup.
- **`PasswordResetAdmission` unit test:** a burst is admitted, then one request
  per period.
- **Unit tests (no backend), `web` `password_reset::api`:**
  - with tokens left, a request enqueues one job and answers `Ok`;
  - after the burst, a request, for a hit or a miss alike, answers
    `WebError::Unavailable` and makes no `enqueue_many` call;
  - each request, whatever it names, takes exactly one token;
  - the response carries `Jaunder-Signal: password-reset-request` on an admitted
    request, a refused request and a failed write.
- **HTTP test (`server/tests/web/web_password_reset.rs`):**
  - a real request to `/api/password_reset/request` returns the header;
  - requests sent in a loop reach a 503 within 100 requests. Refill could only
    prevent that if the 100 requests took more than 140 s;
  - the 503 also carries the header.
- `dev e2e-local password_reset.spec.ts` passes.

Deliverables to commit:

- the code and tests above;
- `docs/ARCHITECTURE.md` "Password-reset request boundary": the limit, the 503,
  the header contract, decode failures, and the remaining flood behaviour;
- `docs/flows/password-reset.md`, updated the same way.

## Boundaries

- No change to the request Job, its handler, the queue or the runner.
  Dead-letter retention is #2303 and lanes are #2302. `retry` and `dead_letter`
  in `store.rs` stay untouched (#2271).
- No per-client limit inside the application, and no fail2ban or NixOS
  configuration (#2304).
- No signal on any other endpoint.
- The confirmation path is unchanged.
- The theme and telemetry limiters change only their bucket. Their keys, gates,
  limits and responses stay as they are.
