# Issue #2210: a request span that never ends is lost without a report

## Outcome

A server span missing from the trace can no longer pass for an attribution leak.
Server-function coverage refuses such a capture as incomplete and says to re-run
the lane, never to regenerate the snapshot.

## Root cause (one observation)

CI run 46305509543, attempt 1, lane `sqlite-chromium-2-of-3`. The orphan
`web.posts.list_scheduled` ran 20:32:17.819 to .824 in "author schedules a post
through the creation disclosure". Its parent, request span `07019755e454102d`,
appears nowhere in the capture.

- **The span never ended while telemetry ran.** The batch processor exports
  spans in the order they end. The orphan's batch holds spans that ended up to
  20:32:20, with no request ending near .8246. No server span in the capture
  lasted more than a second. The slow-span layer reports every span that closes
  more than 5 s after it opened, and it logged the OTLP connections that closed
  at shutdown. It never reported a `request` span.
- **Why there was no report.** The SDK only sees a span when it ends. A span
  that never ends, or ends after provider shutdown, is dropped silently. The
  #2029 check reads the batch processor's diagnostics, so it can only catch
  spans that reached the processor.
- **Ruled out:** a full queue, export errors, and collector drops (the privacy
  transform fails a whole batch with an ERROR). Also ruled out are three holders
  of the span: the server-fn handler, the request body lifecycle, and the sqlx
  worker's span capture.
- **Not found: what held the span open.** One occurrence does not justify a
  production span tracker to find it. If the refusal below fires again, its
  message carries the lost span's id, and that is the point to open an issue for
  a server-side open-span report.

## Approach

In the attribution walk, an `unknown-parent` is refused as an incomplete
capture. The exception is the run-wide parent.

- The run-wide parent is the set of `parent_span_id` values of the
  `e2e.test.lifecycle` spans. It is derived the way `dev/e2e.py`'s
  `capture_tree` derives it, sharing one definition. When there are no lifecycle
  spans, nothing is exempt.
- A parent that some span references but the capture lacks can only mean a span
  was lost.
- The error says the capture is incomplete, names the missing parent id and the
  orphaned span, and says the lane must be re-run, not regenerated. It does not
  blame the server SDK, because a lost harness `e2e.test` export produces the
  same result.
- The run-wide parent stays a reported orphan. It is the legitimate pre-test
  window that `docs/observability.md` describes.
- This catches the symptom whatever the mechanism, including a span that ended
  after shutdown.
- Both `verify` and `regenerate` go through the refusal, so a truncated capture
  is never written into the snapshot.

Unchanged: the snapshot, `no-parent` and `depth-exceeded` orphans, server
telemetry, the SDK and collector configuration, and the queue size.

## Acceptance

- `tools/dev` tests show these cases:
  - an `unknown-parent` naming a non-run span refuses the capture, with a
    message saying to re-run and not to regenerate;
  - an `unknown-parent` naming the run-wide parent is still recorded as an
    orphan.
  - `test_an_unattributable_hit_is_an_orphan_with_its_reason` and the
    `sample_spans` fixture change to the run-wide-parent case: the fixture gains
    a lifecycle span.
- Replay the CI run 46305509543 attempt-1 SQLite/Chromium lane artifacts with
  `dev e2e-reconcile sqlite chromium <root>`.
  - Before the change, the replay fails with "snapshot out of date". This was
    already observed.
  - After the change, it fails with the capture-incomplete error naming
    `07019755e454102d`.
  - Record both results in the PR. The artifacts are copied to this session's
    scratch directory; GitHub keeps them only until 2026-12-13.
- One final `dev e2e-regenerate-coverage` on the finished tree passes, and
  `docs/coverage/server-fns.json` is unchanged.
- `docs/observability.md` (the flow-coverage truncation paragraph and the orphan
  reasons) and CONTRIBUTING's coverage-CLI sentence describe the refusal.

## Boundaries

- This change does not find or fix the span holder, and adds no server code.
- It does not tolerate orphans, and it does not change how `no-parent` or
  `depth-exceeded` are classified.
- A request span and its server-fn child both left open would still drop the hit
  without an orphan. That gap predates this issue and is left for the follow-up,
  if the refusal ever fires.
