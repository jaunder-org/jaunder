# ADR-DRAFT: A Copyright Declaration carries the Post's publication year

- Status: proposed
- Date: 2027-01-01
- Issue: [#2344](https://github.com/jaunder-org/jaunder/issues/2344)

## Context

[ADR-0206](../0206-user-wide-current-content-rights.md) composes a Post's
Copyright Declaration from its immutable creation year. Creation is when the row
was written. An imported or backdated Post is created long after it was
published, so a Post dated 2017 and imported in 2026 declared `© 2026`.

## Decision

A Copyright Declaration carries the year of the Post's publication instant, read
in UTC. The Post's permalink uses the same instant and calendar, so the two
years always agree. This amends only ADR-0206's "immutable creation year"; its
current-author, current-license and projection rules stand.

The creation instant stays the time the row was written. Importers do not
falsify it to obtain a year.

## Consequences

- Changing a Post's publication date can change its declared year, as it changes
  its permalink.
- A Post published within hours of New Year can display a local date in one year
  and declare the other, because the displayed date uses the Post's own
  timezone.
- A draft has no publication instant and no declaration.
- The migration that ships this empties the feed cache, because cached feeds
  hold the creation year.
