# ADR-DRAFT: Each Job kind has its own runner slots

- Status: proposed
- Date: 2026-12-31
- Issue: [#2302](https://github.com/jaunder-org/jaunder/issues/2302)

## Context

[ADR-0286](../0286-durable-job-queue-in-the-application-database.md) gave
`JobRunner` one concurrency shared by every kind: four Jobs at once, claimed
once a poll, the longest due first whatever their kind. A backlog of one kind
that was older than everything else therefore took every slot. Feed Jobs waiting
one by one on the publisher gate each held a slot, so a hub fan-out delayed mail
by about a minute ([#2280](https://github.com/jaunder-org/jaunder/pull/2280)). A
flood of password-reset requests could hold up verification mail, Invitations
and feeds behind it
([#2301](https://github.com/jaunder-org/jaunder/issues/2301)).

## Decision

- **Slots per kind.** Each registered kind has four slots of its own. A Job
  holds one of its kind's slots for its whole attempt, and gives it back however
  the attempt ends. No kind gets fewer slots than the whole runner had, and no
  kind's backlog takes another's.
- **One claim, with a limit per kind.** A poll still makes one read and at most
  one write transaction. It selects only the kinds with a free slot, each with a
  limit of its free slots. The claim's sweeps run once over those kinds, then
  one claim statement per kind takes up to its limit, the longest due first
  within the kind. Kinds share no row and no key, so no statement waits for a
  row an earlier one holds, and ADR-0286's no-deadlock order still holds.
- **A full kind is left out of the poll** until a slot frees, its sweeps
  included. What a sweep would settle is never claimable, and a lapsed Job that
  newer work supersedes holds back only its own key. So the sweep waits only
  until an attempt ends, within its deadline, and a full kind with nothing else
  to claim opens no write scope.
- **Claims stay on the poll.** A slot that frees up is filled at the next poll.

The bound this gives: a kind's longest-due claimable Job is claimed at the first
poll at which its kind has a free slot, whatever the other kinds hold.

This supersedes ADR-0286's rule that a claim takes the longest-due Jobs first
whatever their kind, and its single concurrency shared by every kind. The
deadline, lease and poll interval stay shared.

Alternatives considered:

- _Slots per group of kinds_ (mail, feed, media). Every handler would have
  needed a group, and kinds within a group could still have held one another up.
- _A runner, or a claim call, per kind._ No storage change, but up to one read
  and one write transaction per kind on every poll instead of one of each.
- _A reserved slot per kind plus a shared pool._ Burst throughput for one kind,
  at the cost of a claim in two phases.
- _A claim that rotates across kinds._ State carried between polls, and no hard
  bound.
- _A slot count per kind._ A setting that no kind needed yet.
- _Waking the poll when a Job ends._ It would raise throughput, at the cost of a
  write per Job during exactly the bursts this decision is about. Throughput was
  not the problem.

## Consequences

- The runner can run up to four Jobs of every kind at once: 28 with the seven
  kinds when this was decided, rather than 4. That is reached only when every
  kind is busy together, but it allows up to 12 SMTP sends at once across the
  three sending mail kinds. It also allows up to 28 settlement writes, plus the
  handlers' own write scopes, competing for SQLite's single writer and the
  connection pool alongside requests. None of this has been measured.
- Each kind's throughput is still capped at four Jobs a poll.
- A full kind's expired and exhausted Jobs wait for a free slot before a claim
  settles them.
- A new kind gets its four slots by registering. A kind that needs a different
  count would need a per-kind setting and its own decision.

Current state:
[ARCHITECTURE.md, "Background jobs"](../../ARCHITECTURE.md#background-jobs).
