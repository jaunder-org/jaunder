# Issue #2294 — Caddy logs reach VictoriaLogs as structured fields

## Outcome

In a `jaunder-stack` deployment, each Caddy access and service log record is
stored in VictoriaLogs as individual fields (`request.uri`, `request.host`,
`status`, `duration`, `resp_headers.*`, …) with Caddy's `msg` as `_msg` and
Caddy's `ts` as `_time`, instead of one escaped JSON string in `_msg`. Queries
such as `status:>=500 request.host:"example.org"` work without `unpack_json`.

## Why the current route cannot do this

Caddy writes JSON to stdout → journal namespace `jaunder` →
`systemd-journal-upload` → VictoriaLogs `/insert/journald`
([ADR-0215](../../adr/0215-caddy-native-journald-upload.md)). The pinned
VictoriaLogs journald receiver stores `MESSAGE` verbatim as `_msg`, has no
message-parsing option, and rejects field names outside `A-Z0-9_`, so no Caddy
or uploader setting can make that route structured. Query-time `unpack_json`
works but is the slow path VictoriaLogs' docs advise against.

## Approach and tradeoffs

New route, replacing the journal route entirely (`<logDir>` is
`services.caddy.logDir`, default `/var/log/caddy`):

| Hop               | Mechanism                                                                                                                                                                                                                                                                                                                                                                                        |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Caddy → file      | Each managed vhost's NixOS `logFormat` becomes `output file <logDir>/access-<host>.log { mode 0640 }` + `format json` (the module's own default file, now JSON and group-readable; no `logFormat = null`, no `log` in `extraConfig`). Global logger (`services.caddy.logFormat`): the same to `<logDir>/caddy.log`, keeping `level ERROR`.                                                       |
| file → Collector  | A `file_log/caddy` receiver in the existing OTel Collector with an explicit include list: the managed access files and `caddy.log` (operator vhosts' files are not shipped). Default `start_at: end` for files present at first start, so pre-existing content is not backfilled; offsets persist in a `file_storage` extension (`create_directory: true`) under the Collector's StateDirectory. |
| parse             | `json_parser` into attributes, timestamp from `ts` (epoch `s.ns`, sub-microsecond precision lost to float64), severity from `level`, then `msg` moved to the body. Resource `service.name = caddy`; the default `log.file.name` attribute identifies the source file.                                                                                                                            |
| Collector → store | A separate `logs/caddy` pipeline to a Caddy-only `otlphttp` exporter (same VictoriaLogs OTLP endpoint) whose sending queue is persisted in `file_storage`. VictoriaLogs flattens nested attributes into dotted field names; arrays are stored as JSON strings (e.g. `request.headers.Cookie` = `["REDACTED"]`).                                                                                  |

- **Collector, not vlagent** (user decision): no new daemon; the Collector is
  already the stack's log hop. Cost: stanza operator config we maintain.
- **Caddy stays outside the Jaunder privacy policy.**
  `transform/jaunder_privacy` is not in `logs/caddy`; Caddy's native four-header
  redaction (`Cookie`, `Set-Cookie`, `Authorization`, `Proxy-Authorization`)
  remains the only redaction, as today. This contradicts ADR-0224's "one shared
  policy precedes every durable log/trace exporter": the ADR draft qualifies
  that rule to Jaunder-source pipelines (Caddy was always outside it, on the
  journal route), and the dedicated exporter keeps the two sources visibly
  separate.
- **File access.** Managed Caddy log files are mode `0640`, owner
  `services.caddy.user`/`group`; a systemd-tmpfiles `z` rule on those exact
  paths also corrects pre-existing files (the NixOS default creates them
  `0600`). The Collector's dynamic user gains supplementary group
  `services.caddy.group` — still no `systemd-journal`. Accepted cost: the
  Collector can read anything group-readable by that group; Caddy's state
  directory (certificates) is `0700` and stays unreadable.
- **Removed:** `LogNamespace=jaunder` on Caddy, `services.journald.upload` and
  the `systemd-journal-upload` `ExecStart` override. Caddy CLI messages printed
  before its logger is configured (startup, `using config from file` on reload)
  stay in the default journal and are no longer stored in VictoriaLogs.
  Diagnostics become `<logDir>/*.log` plus `journalctl -u caddy.service`.
- **Delivery semantics differ from ADR-0215.** The journal uploader only
  advanced its cursor after a successful upload; filelog advances offsets once
  records enter the pipeline. The persisted exporter queue (retries without an
  elapsed-time limit) keeps a VictoriaLogs outage or Collector restart from
  losing queued records, up to the queue's capacity; beyond it records are
  dropped. Replay after restart remains possible; no exactly-once promise. If
  the Collector is down across a Caddy roll, the rolled file is compressed to
  `.gz` and its unread tail is lost.
- **Existing records** are not rewritten; VictoriaLogs cannot update in place.
  They expire with native retention; queries spanning the cutover use
  `| unpack_json` for them.
- **fail2ban side effect:** `access-<host>.log` is the NixOS default name, so an
  operator jail reading it (as tendentious-nix's does) receives live data again.
  No jaunder-side fail2ban config.
- **ADR:** a draft supersedes ADR-0215 and qualifies ADR-0224's policy rule,
  with the matching `docs/ARCHITECTURE.md` projection (Collector groups and
  receivers, Caddy log route) in the same commit.

## Acceptance

Proof to execute:

- Eval checks in `nix/checks.nix` updated: no Caddy `LogNamespace`, no journal
  upload; each managed vhost's `logFormat` is the JSON `output file` at
  `access-<host>.log`; Collector settings, receivers, extensions and pipelines
  match the design (`file_log/caddy`, `file_storage`, `logs/caddy` without
  `transform/jaunder_privacy`), supplementary groups exactly the Caddy group;
  the Collector config still passes the module's build-time validation.
- The focused VM (replacing `jaunder-caddy-journal-upload`) shows, by querying
  VictoriaLogs:
  - an application-host and an observability-host request with a unique marker
    stored once each, with `request.uri` containing the marker, a separate
    `status` field equal to the response code, `_time` within 1 µs of Caddy's
    `ts`, `_msg` = `handled request`, `request.headers.Cookie`,
    `request.headers.Authorization` (and the Proxy- variant) and
    `resp_headers.Set-Cookie` equal to `["REDACTED"]`;
  - a Caddy service error (app host request with `jaunder.service` stopped
    → 502) stored with `log.file.name` = `caddy.log` and level `error`;
  - a record written while the Collector is stopped arrives after restart, and
    earlier records are not duplicated by that restart;
  - a record written while VictoriaLogs is stopped arrives after it restarts.
  - The old reload-message and journal-cursor proofs are retired with the route.
- The runtime-credential VM's Caddy log assertions move from the journal
  namespace to VictoriaLogs fields, and its Collector supplementary-group
  assertion changes to the Caddy group.

Deliverables to commit: `nix/nixos.nix`, `nix/checks.nix`, ADR draft,
`docs/ARCHITECTURE.md`, any `docs/deployment.md` operator note.

## Boundaries

- No changes to tendentious-nix, Jaunder application logging, the Jaunder OTLP
  pipelines or VictoriaLogs retention.
- No backfill of already-stored records or pre-existing file content.
- No new log daemon; no Caddy plugins.
