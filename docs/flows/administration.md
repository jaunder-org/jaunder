# Administration

Matrix: `matrix:docs/coverage/csr-e2e-matrix.md#administration`

## Routes

- `route:/admin/site`
- `route:/admin/backups`
- `route:/admin/websub`
- `route:/admin/smtp`

## Endpoint census

| Endpoint                                          | Status  | Surface                                                                                            |
| ------------------------------------------------- | ------- | -------------------------------------------------------------------------------------------------- |
| `endpoint:/api/site/get_identity`                 | Covered | Seeds the site title, optional Site Tagline, and base-URL form on the site-settings page.          |
| `endpoint:/api/site/get_default_audience`         | Covered | Seeds the operator-only Site Default Audience control.                                             |
| `endpoint:/api/site/update_default_audience`      | Covered | Independently persists the Site Default Audience for future Posts.                                 |
| `endpoint:/api/site/update_identity`              | Covered | Atomically persists the operator's title, optional Site Tagline, and base-URL aggregate.           |
| `endpoint:/api/site/get_media_uploads_enabled`    | Covered | Independently loads the site-wide Media Upload Capability for its dedicated admin card.            |
| `endpoint:/api/site/update_media_uploads_enabled` | Covered | Independently persists the Media Upload Capability without writing site identity settings.         |
| `endpoint:/api/site/is_base_url_warning_visible`  | Covered | Drives the soft shell warning when feeds and AtomPub are disabled by a missing base URL.           |
| `endpoint:/api/backup/is_warning_visible`         | Covered | Drives the soft shell warning when scheduled backups still lack a destination.                     |
| `endpoint:/api/backup/get_settings`               | Covered | Seeds the backup configuration form with the persisted schedule, destination, retention, and mode. |
| `endpoint:/api/backup/update_settings`            | Covered | Persists typed backup settings updates from the backups page.                                      |
| `endpoint:/api/backup/back_up_now`                | Covered | Writes one backup to the saved destination immediately and returns the written path.               |
| `endpoint:/api/smtp/get_settings`                 | Covered | Seeds the secret-free SMTP relay form and reports only whether a password exists.                  |
| `endpoint:/api/smtp/update_settings`              | Covered | Atomically persists operator-managed relay settings and paired credential intent.                  |
| `endpoint:/api/websub/get_websub_settings`        | Covered | Seeds the configured hub form from the coherent publisher snapshot.                                |
| `endpoint:/api/websub/update_websub_hub`          | Covered | Applies an operator-authorized, generation-fenced hub mutation.                                    |
| `endpoint:/api/websub/list_dead_letters`          | Covered | Pages feed-job dead letters, newest first, with each one's kind and feed path.                     |
| `endpoint:/api/websub/redrive_dead_letters`       | Covered | Atomically redrives the exact selected feed-job IDs as new Jobs, refusing any other kind.          |

Administration is split into four direct-entry operator routes: site identity,
backups, SMTP relay configuration, and `WebSub` recovery. Each page loads
persisted state first, then submits typed updates. Blank optional settings clear
configuration while malformed values fail before dispatch; SMTP passwords are
write-only and persisted SMTP changes require an external restart.

The warning endpoints belong here even though their banners render in shared
authenticated chrome. They are soft checks, not authorization challenges:
non-operators and stale cookie-only sessions simply hide the banners, while
operators get links into the exact admin page that resolves the warning. A
confirmed or commit-indeterminate site-identity save re-reads only the persisted
site-base-URL predicate; the equivalent backup-settings save independently
re-reads only the backup-destination predicate. Rollback-confirmed failures do
not revalidate either warning.

The routes themselves stay narrow. `/admin/site` owns the Local title, optional
Site Tagline, canonical base URL, Site Default Audience, and the independently
persisted Media Upload Capability. The Site Default Audience is only a fallback
for future Posts without an explicit Audience Selection or User override. One
Site Settings save validates all three identity values before dispatching their
atomic aggregate mutation; a blank tagline clears it. `/admin/backups` owns
storage destination, schedule, retention, and backup mode, plus **Back Up Now**:
an immediate backup to the saved destination that shows the written path. It is
disabled while a backup request is pending and until a destination is saved, and
a backup already in progress refuses it as a conflict. Destination, retention,
and mode apply from the next backup; the schedule, and whether scheduled backups
run at all, take effect after a restart. `/admin/smtp` owns persisted outbound
relay and paired credential intent; and `/admin/websub` owns the publisher hub
plus recovery of `feed.regenerate` and `feed.publish` dead letters.

For Passkeys, the canonical base URL is a credential-binding WebAuthn origin:
its exact origin is checked by the browser and its hostname is the RP ID.
Operators must use HTTPS, apart from browser-trustworthy `http` localhost-domain
development; IP literals are not valid RP IDs. A scheme and port are part of the
origin, and a nondefault HTTPS port is valid. Once any credential exists, the
hostname cannot be changed or unset through the site form, aggregate
configuration, or CLI; the guard deliberately permits a scheme or port change
because it compares hostname only. To move to another hostname, delete every
Passkey first. Password login and email reset remain the recovery route, and a
password reset does not delete Passkeys. Runtime mailer reload, scheduled and
shutdown backups, and publisher delivery live outside this CSR flow.
