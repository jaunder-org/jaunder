# Restore onto a target that only Jaunder has written to

Issue: [#2188](https://github.com/jaunder-org/jaunder/issues/2188)

## Outcome

`jaunder restore` accepts a target on which `jaunder serve` has run but which
holds no user data, such as a NixOS host whose service started at boot. It still
refuses a target holding any user data.

## Approach and tradeoffs

The restore preflight treats a database as empty when every table outside one
shared exemption list is empty. The list is by table: an exempt table may hold
any rows. Add the six tables that installing the built-in themes fills at every
`serve` start: `theme_content_eligibility`, `system_theme_revisions`,
`system_theme_revision_assets`, `system_theme_current`,
`system_theme_content_references` and `system_application_current`. Backups
include them, so restore already clears and reloads them. The list's name and
documentation change to cover tables filled at run time.

`theme_content_eligibility` is shared with custom themes. Exempting it is safe
because publishing a custom theme also writes `theme_retained_content_charges`,
which stays non-exempt, and collection removes the eligibility only once no
charge remains. Custom theme content therefore still blocks restore.

**Post refresh checkpoint.** `serve` re-renders current Posts once after certain
upgrades and records completion in `post_projection_refresh_progress`, which is
already exempt and is not in backups. Today a restore target has normally never
served, so the next start refreshes the restored Posts. A served target has
already recorded completion, so it would skip them and could leave stale HTML if
the backup's source had not finished its own refresh. Restore therefore resets
the checkpoint (cursor 0, not completed) in its import transaction, one
statement per backend. The cost is one re-render pass at the next `serve` start,
which a restore onto an unserved target incurs already.

Alternatives rejected:

- Check for specific theme rows: more code, and it would refuse an unused host
  that still holds rows from an earlier build.
- Also exempt `feed_cache` and `passkey_authentication_ceremonies`: visitors
  cannot fill either until `site.base_url` is set. That is a `site_config` row,
  which already blocks restore, and unsetting it through `site-config` clears
  the feed cache.
- Leave the checkpoint alone: the simplest code, but restored Posts could stay
  stale indefinitely.

Theme files on disk need no change. Restore copies the backup's
content-addressed files over them, and the next `serve` start installs its own
built-in themes and then removes orphans.

No ADR: this keeps ADR-0064's refusal of a database holding user data and
ADR-0115's clear-then-load order.

## Acceptance

Each test runs on both backends.

- After `init`, a `serve` start and stop, `restore` of a populated backup
  succeeds, the backup's data is present, and `serve` starts again. Run this
  first against the current code to confirm the reported failure.
- After that restore, a restored Post with stale rendered HTML is refreshed at
  the next `serve` start.
- Restore still refuses a served target holding a user, one holding a
  `site_config` row, and one with no users where a site-owned custom theme was
  published and then removed while its content is still retained.
- `docs/deployment.md` Recovery drops the "must never have run `serve`" warning
  and the steps that empty the host. It still says to stop the service first and
  to restore only onto a target with no user data.
- `docs/ARCHITECTURE.md` describes the exempt tables and the checkpoint reset.

## Boundaries

- No force-overwrite mode, and no change to the refusal messages.
- No change to which tables backups include, or to the backup format.
- The media directory check is unchanged. A `serve` start leaves only an empty
  temporary directory there, which it already accepts.
