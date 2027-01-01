# Issue 2344: a Post's copyright year is its publication year

## Outcome

A public Post's Copyright Declaration shows the year the Post was published. A
Post dated 2017 and imported in 2026 says `© 2017`, not `© 2026`, on web pages
and in Atom, RSS and JSON Feeds. The feed rights test that broke on 2027-01-01
no longer depends on the current date.

## Problem

The declaration takes its year from `created_at`, which is when the row was
written. For an imported or backdated Post that is the import date, so the
production blog shows 2026 on Posts from 2017. ADR-0206, `CONTEXT.md` and the
issue's invariant all describe that rule; this change replaces it.

## Approach and tradeoffs

- `CopyrightDeclaration::for_post` takes the publication instant. Its two
  callers, the web Post footer and the Syndication Feed items, pass
  `published_at`. Drafts still show no declaration.
- The year is read in UTC, the calendar the Post's permalink already uses, so
  `/~user/2017/…` always says `© 2017`. The accepted limitation: a Post
  published within hours of New Year can display a local date in one year and a
  copyright in the other, as its permalink does. Using the Post's own timezone
  would match the displayed date and disagree with the permalink instead.
- A migration on both backends empties `feed_cache`, as migrations 0038 and 0040
  did. Without it, a feed of older Posts keeps the wrong year until something
  else regenerates it. Each feed renders again on its next read, and polling
  readers download it once more. WebSub subscribers are not pinged; they get the
  correction at the feed's next regeneration.
- The migration test that expects a malformed `feed_cache` row to fail the
  timestamp normalization stops at a version before this migration, so it still
  proves that failure.
- A new ADR draft records the publication-year rule and amends ADR-0206, whose
  other decisions stand. `CONTEXT.md`, `docs/ARCHITECTURE.md` and
  `docs/DESIGN.md` are updated with it, including the `CONTEXT.md` entry that
  currently tells readers to avoid a "publication-year notice".

Alternative: have the importer set `created_at` to the original date. That
repairs neither existing Posts nor manually backdated ones, and it falsifies
when the row was created.

If an author changes a Post's publication date, its copyright year follows, as
its permalink does.

## Acceptance

- A Post whose creation and publication years differ shows the publication year
  in the web footer and in all three feed formats.
- `regenerated_feeds_use_current_rights_and_preserve_content_projection` pins
  `published_at` to a fixed past date, expects that year, and passes on SQLite
  and PostgreSQL. It still checks the Username fallback, then the current
  Display Name and license.
- After the migration, `feed_cache` is empty on both backends.
- No assertion in `server/tests` ties a literal copyright year to the clock.

## Boundaries

No change to stored Post timestamps, the importer, licenses, author names or
permalinks.
