# Issue #2256 — reclaim a deleted media file through the durable job queue

## Outcome

Once the deletion of a Media Record commits, its content-addressed file is
removed, even when the process stops or the unlink fails. An unlink that keeps
failing becomes a dead letter, which an operator lists and redrives with
`jaunder job-queue` within the queue's seven-day retention. This closes a
privacy defect. `serve_response` (`server/src/media.rs`) serves any file at its
content-addressed path whether or not a Media Record exists, so a file left
behind by a failed or interrupted unlink stays public at its old URL.

## Approach and tradeoffs

**Today.** `MediaManager::delete_media` deletes the Media Record in one write
scope. A second scope then takes the storage-issued `ReclaimGuard` and unlinks
the file, reusing the delete's evidence snapshot. When the unlink fails, the
code reports `storage.media.reclaim_failure` and drops the error. A stop between
the two scopes leaves the file behind. Nothing sweeps canonical media files;
startup cleans only `media/tmp`.

**Change.** Reclaim becomes a Job kind, `media.reclaim`, on the durable job
queue (ADR-0286). Inline reclaim is removed, so reclaim has one path.

| Step                  | Where                                     | What happens                                                                                                                                                                                                                                                                    |
| --------------------- | ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Delete request        | `delete_media`, one write scope           | `try_delete_media`. When it returns `Deleted`, the same transaction enqueues `media.reclaim`. The response reports the delete's outcome as it does today and does not wait for the unlink.                                                                                      |
| Runner claims the Job | `JobRunner`, at its next poll (about 1 s) | Calls the new `MediaReclaimHandler`.                                                                                                                                                                                                                                            |
| Each attempt          | new `MediaManager::reclaim(&MediaRef)`    | Re-reads the file's references and re-resolves their ownership evidence. Then takes the content lock and a write scope that calls `reclaim_guard`, and unlinks while the guard holds. Returns `Unlinked`, `AlreadyGone`, `Kept` or `Unresolved`, or an `Io` or `Storage` error. |
| Result                | handler → runner                          | `Unlinked`, `AlreadyGone` and `Kept` complete the Job. `Unresolved` is a retryable `transient` failure. `Io` is a retryable `internal` failure. `Storage` is a retryable `storage` failure.                                                                                     |
| Retries exhausted     | runner                                    | The Job becomes a dead letter. Its diagnostic names the media path and the `io::Error` text, so an operator can tell which file failed.                                                                                                                                         |

**Telling a probe failure from a live reference.** Re-resolving evidence on each
attempt is stricter than reusing the delete's snapshot. The live resolver sends
a HEAD probe to check whether an absolute reference belongs to another instance.
It fails closed: a transport error or the overall timeout leaves the reference
unproven, and an unproven reference counts as live
(`server/src/media_ownership/resolver.rs`). On its own, a network blip at
reclaim time would therefore produce `Kept`, complete the Job, and leave the
file public with no Job left.

To prevent that, `MediaReferenceEvidence` records whether resolution was
incomplete. The resolver marks it when any probe errs or the operation times
out. An `Unknown` ownership answer is a real answer, not a failure. When no
guard is issued:

- with incomplete evidence, the attempt returns `Unresolved` and is retried;
- with complete evidence, it returns `Kept`.

So a reference genuinely added after the delete keeps the file without retries,
and a blip only delays the reclaim. The delete path ignores the flag and fails
closed as it does today.

**Details.**

- **Payload and key.** Payload version 1 holds `source`, `sha256` and
  `filename`, which already have validating serde. The key is
  `common::media::path(source, sha256, filename)`. It is unambiguous because
  `Filename` is percent-encoded, and it is at most about 330 bytes. There is no
  expiry and no user: the reclaim decision covers every user's Media Records for
  the file, as it does today.
- **Wiring.** `StorageFactory::media_manager` passes `self.job_queue()` into
  `MediaManager`. The enqueue uses `UtcInstant::now()`. `compose_media_services`
  moves into `prepare_server_with_trusted_proxies`, and its one `MediaManager`
  is passed to both the router and `job_runner`, which registers
  `MediaReclaimHandler`. The handler and the router share the resolver and, in
  tests, the unlink gate.
- **Indeterminate reclaim scope.** The reclaim scope writes nothing; it only
  holds locks. Its result is taken from the operation's value whether or not the
  commit is acknowledged.
- **Retry policy.** Reclaim uses the runner's single policy: seven attempts over
  about nine hours. A Job claimed when the process stopped runs again after its
  five-minute lease, and that attempt counts against the budget. Per-kind policy
  is #2259's.
- **Signals.** `storage.media.reclaim_failure` is removed. The runner's
  `job.attempt.ended` carries the kind and the failure class.
- **Simpler alternative rejected.** Keep the inline unlink and use the Job only
  as a fallback. That leaves two reclaim paths, and the delete would have to
  settle its own Job. The cost accepted: after a delete, the file can be fetched
  until the runner's next poll, about a second unless all four concurrent Job
  slots (shared with mail) are busy.
- **No new ADR.** This applies ADR-0286 and keeps the guard contract of ADR-0183
  and ADR-0154. Probes still finish before locks are taken. It is projected into
  `docs/ARCHITECTURE.md`: the media lock/reclaim paragraph, the Job section's
  kind list, and a `media.reclaim` row. A comment on #2218 records it as the
  queue's second kind.

**Concurrent orderings.** D is a delete, R a reclaim attempt, U an upload of the
same file, P a post write that adds a reference. All four take the content lock
for the sha256, which is an OS file lock and so holds across processes. They
then take the database media lock (on SQLite, its single writer).

1. U commits between D and R: R finds a Media Record, gets no guard, and returns
   `Kept`.
2. U and R overlap: the lock orders them. If R goes first, it unlinks and U
   places a fresh copy. If U goes first, R returns `Kept`.
3. P adds a reference between D and R: the evidence is complete and the
   reference is live, so R returns `Kept`.
4. P and R race: once D has committed, P gets no Media Record either way
   (ADR-0183: delete wins). The order decides only whether the file survives. If
   R goes first, P's post has a broken link. If P goes first, the file is kept,
   referenced but without a record.
5. Two Media Records share one file and are deleted in turn: each delete
   enqueues under the key. A reclaim that runs between the two deletes finds the
   remaining record and returns `Kept`. The second delete's Job, which waits
   while the first is claimed, then unlinks. If both deletes commit first, the
   later Job finds the file gone.
6. A lapsed lease lets two attempts overlap: the lock orders them, and the
   second returns `AlreadyGone`.
7. A stop after D commits: the pending Job runs after restart. A stop after the
   unlink but before completion: the re-claimed Job returns `AlreadyGone`.
8. D's commit acknowledgement is lost: the Job committed exactly when the delete
   did, and the guard decides either way.

## Acceptance

Storage and handler-integration tests run on both backends
(`#[apply(backends)]`) in a deterministic order: gates and explicit performs, no
sleeps.

- A delete commits exactly one `media.reclaim` Job, and the file is still
  present when `delete_media` returns.
- Stop after commit: a fresh `MediaManager` and handler, built on the same
  database and storage path, perform the claimed Job and remove the file.
- Transient failure: blocking the path with a directory makes the attempt fail
  as a retryable `internal` failure. After the obstruction is cleared, the next
  attempt removes the file.
- Terminal failure: a Job that runs out of attempts is listed as a
  `media.reclaim` dead letter whose diagnostic names the path. After a redrive,
  the next attempt removes the file.
- Re-upload between delete and reclaim: `Kept`, and the file remains.
- A reference added between delete and reclaim: `Kept`.
- A resolver that proves a reference foreign at delete time but fails its probe
  at reclaim: `Unresolved`, so the attempt is retried. When the probe succeeds
  again, the file is removed.
- A file that is already gone gives `AlreadyGone`, and the Job completes.
- Successor to `reclaim_guard_stays_live_until_manager_finishes_unlink`: with
  the unlink gate in `MediaManager::reclaim`, the guard's transaction is open at
  the gate, and an upload of the same content waits until the gate is released.
- Serve's composition registers the `media.reclaim` handler (test in
  `lifecycle`).
- A unit test, with no database, checks that the handler maps each typed outcome
  and error to the Job result in the table.
- Retired or rewritten tests:
  - `delete_media_reuses_one_snapshot_and_evidence_for_guard_and_reclaim`:
    becomes a check that the delete uses one snapshot.
  - `delete_media_retains_file_when_commit_is_indeterminate`: now an
    indeterminate delete that did commit is reclaimed by its Job.
  - `delete_media_reclaim_failure_preserves_confirmed_outcome`: replaced by the
    transient-failure test.
  - Tests that expected the file removed inline now perform the reclaim.

Deliverables to commit: the code, the tests, and the `ARCHITECTURE.md`
projection.

## Boundaries

- No general sweep of the media directory. Files orphaned before this change,
  and files whose dead letter is pruned unredriven after seven days, are not
  reclaimed.
- No change to deletion policy, reference classification or `ReclaimGuard`
  semantics. The resolver changes only to report incompleteness.
- No theme content and no per-kind runner policy (#2259).
- The serve handler still serves by path; removing the file is the fix.
