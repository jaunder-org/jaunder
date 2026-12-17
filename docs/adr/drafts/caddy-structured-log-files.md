# ADR-DRAFT: Caddy Logs Reach VictoriaLogs as Fields Through Files and the Collector

- Status: proposed
- Date: 2026-12-17
- Issue: [#2294](https://github.com/jaunder-org/jaunder/issues/2294)

## Context

[ADR-0215](../0215-caddy-native-journald-upload.md) routed Caddy's JSON logs
through stdout, the `jaunder` journal namespace and `systemd-journal-upload` to
VictoriaLogs' journald receiver. That receiver stores the journal `MESSAGE` as
`_msg` verbatim: it has no message-parsing option and accepts only `A-Z0-9_`
field names. Every Caddy record therefore arrived as one escaped JSON string,
and every query had to `unpack_json` at read time, the slow path VictoriaLogs
advises against.

The human route decision for #2294 chose the existing OpenTelemetry Collector
over a new vlagent daemon or query-time parsing, all Caddy logs to files, and no
rewrite of already-stored records (VictoriaLogs cannot update in place).

## Decision

**Supersedes ADR-0215.** The managed stack no longer sets Caddy's
`LogNamespace`, enables `services.journald.upload` or overrides the uploader.

Caddy writes JSON to files under `services.caddy.logDir`, each with `mode 0640`:
every managed vhost's NixOS `logFormat` is
`output file <logDir>/access-<host>.log`, and the global logger
(`services.caddy.logFormat`) writes `<logDir>/caddy.log` at `level ERROR`. A
systemd-tmpfiles `z` rule sets exactly those paths to `0640`, Caddy's user and
group, so files created earlier with the NixOS default `0600` are readable. The
Collector's DynamicUser receives Caddy's group as its only supplementary group;
it never receives `systemd-journal`.

A `file_log/caddy` receiver tails exactly those files, not a directory glob, so
operator vhosts sharing the directory are not shipped. Its default
`start_at: end` leaves content that predates the first Collector start
unshipped. A `json_parser` takes the timestamp from Caddy's `ts` (epoch `s.ns`)
and severity from `level`, then `msg` becomes the body; the resource carries
`service.name = caddy`. The `logs/caddy` pipeline sends to a dedicated
`otlphttp/caddy` exporter for the existing VictoriaLogs OTLP endpoint, which
flattens nested attributes into dotted fields (`request.uri`,
`resp_headers.Set-Cookie`). File offsets and that exporter's sending queue are
persisted by one `file_storage` extension (`create_directory: true`, because the
module validates the configuration at build time, where the state directory does
not exist); the exporter retries without an elapsed-time limit.

**Amends [ADR-0224](../0224-native-otlp-process-logs.md)'s shared-policy rule**
to Jaunder-source pipelines: `transform/jaunder_privacy` precedes every durable
exporter of Jaunder's own logs and traces. Caddy is not a Jaunder source and was
always outside that policy; `logs/caddy` has no processor, and Caddy's native
redaction of `Cookie`, `Set-Cookie`, `Authorization` and `Proxy-Authorization`
remains its only redaction. Do not enable `log_credentials`.

## Consequences

Caddy access and service records are queryable by field without `unpack_json`.
Records stored before the change keep the old string shape until native
retention expires them.

Delivery is weaker than ADR-0215's. The uploader advanced its cursor only after
a successful upload; filelog advances offsets once records enter the pipeline.
The persisted queue carries records through Collector restarts and VictoriaLogs
outages until the queue is full; beyond that, records are dropped. If the
Collector is down across a Caddy roll, Caddy compresses the rolled file, and its
unread tail is lost. Replay after a restart remains possible; exactly-once
delivery is not promised.

Caddy CLI messages printed before its logger is configured (startup, reload's
`using config from file`) stay in the default journal and are no longer stored.
Local diagnostics use `<logDir>/*.log` and `journalctl -u caddy.service`.

The Collector can read anything readable by Caddy's group; Caddy's `0700` state
directory, which holds its certificates, stays unreadable. Because the access
file name is the NixOS default, an operator fail2ban jail reading it receives
live records again.

See [the current architecture](../../ARCHITECTURE.md#what-the-flake-ships) for
the implemented projection.
