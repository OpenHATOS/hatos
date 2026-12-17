---
name: hatos-collector
description: Operate and troubleshoot the guest OTLP collector and the host TLS syslog collector. Use for telemetry ingestion checks, service control, and searching retained journal records.
---

# HATOS collectors

## Guest OTLP collector

For guests configured with an HTTPS receiver, run `/bin/hatosctl status otel-collector.service`
and `/bin/hatosctl logs otel-collector.service` inside the guest. Confirm that
`/run/hatos-otlp.sock` exists. Check guest time, receiver reachability, and runtime
TLS configuration from the [collector setup guide](../../../docs/telemetry.md#guest-otlp-collector).
Query the configured receiver by guest instance to verify built-in telemetry.
For app payloads without `host.name`, query by application service name or
remove the instance filter.
The guest journal remains available through `hatosctl logs` during receiver outages.

## Host TLS syslog collector

Kudzu runs the collector as the current user's `hatos-logd.service`, listening on
`127.0.0.1:6514`. Forwarding-enabled guests use `10.0.2.2:6514`. Run host commands
on Kudzu, outside the guest. See the [collector guide](../../../docs/services.md#forward-the-journal-to-kudzu)
for forwarding setup and retention.

## Operate the service

- Inspect with `systemctl --user is-active hatos-logd.service` and
  `journalctl --user -u hatos-logd.service -n 50 --no-pager`. The systemd journal
  contains collector diagnostics. Forwarded records live in SQLite and gzip archives.
- Start an installed service with `systemctl --user start hatos-logd.service`.
  Use `restart` or `stop` when requested. Verify the resulting service state.
  Use `just journal-install` for initial installation or a requested update.
  It provisions credentials as needed, enables the service, and restarts it.
- For an ingestion check, query the database even if systemd reports the unit
  active. A read-only check needs no restart, credential changes, or VM boot.
  If ingestion is missing, check the listener with `ss -ltn 'sport = :6514'`,
  then inspect collector diagnostics and confirm that the guest opted into forwarding.

## Host development gateway

In the development gateway setup, latency telemetry goes to OpenObserve through `hatos-otel-gateway`. Check
`systemctl --user is-active hatos-openobserve.service hatos-otel-gateway.service`
and `ss -ltn 'sport = :5080 or sport = :4318'` (5080 must be loopback only).
`just telemetry-install` installs or updates both; `just smoke-telemetry` proves
ingest. Search traces with `POST /api/default/_search?type=traces` using the
Basic credentials in `~/.config/hatos-openobserve/credentials.env` (never print
them), for example SQL `select * from "default" where service_host_name = 'qemu-2222'`.

Agents should prefer the MCP endpoint `http://127.0.0.1:5090/mcp` (read-only, loopback,
no token; it reads the credentials itself): `claude mcp add --transport http hatos
http://127.0.0.1:5090/mcp`. Tools: `list_instances`, `latency_summary`, `search_traces`,
`get_trace`, `query_metrics`, `search_logs`, `list_dashboards`. Check it with `just smoke-mcp`.

## Kernel panic records and kernel events

Kernel records reach OpenObserve by two routes, in two streams (a known limit; see
[observability](../../../docs/observability.md#where-records-land-in-openobserve)):

- Panic datagrams from the x86-64 Rust kernel arrive at the gateway on UDP 6600 and land
  in `hatos_events`. Query with SQL such as
  `SELECT _timestamp, host_name, kind, body FROM "hatos_events" WHERE kind = 'panic' ORDER BY _timestamp DESC`
  (saved queries: `config/openobserve/queries/hatos_events.json`). If none arrive, check
  `journalctl --user -u hatos-otel-gateway.service` for `panic receiver disabled` or drop lines,
  and that the guest had a panic target (`panic target ... source=` on serial).
- Events drained by `hatos-obsd` in the guest are ordinary OTLP logs in the `default` stream:
  `SELECT _timestamp, hatos_event_kind, body FROM "default" WHERE service_name = 'hatos-obsd'`
  (an example: the field names were not yet checked against a live o2; adjust them to what the
  stream shows).
  Without telemetry export they stay in the guest journal (`hatosctl logs obsd.service`).

Resolve `bt=` frames with `python3 scripts/hatos_symbolize.py RECORD build/rust-kernel/Image.sym`
(the `body` column can be the record). Match the record's `build=` to the build's
`*.build-id` file. Never write test records into the real `hatos_events` stream.

## Search forwarded records

Use `sqlite3 -readonly` on
`${XDG_STATE_HOME:-$HOME/.local/state}/hatos-logd/recent.sqlite3`.
The [ingestion queries](../../../docs/services.md#verify-ingestion-on-the-host)
count entries and boot IDs, show the latest receipt time, and list lifecycle
events. Count distinct `host` values for boots. Each guest boot has a different
`host` value, shared by its startup and shutdown messages.

For free text, join `logs` and `logs_fts` on `logs.id = logs_fts.rowid` and use
`logs_fts MATCH`. Qualify `logs.host`, `logs.unit`, and `logs.message` in the
projection. For an exact unit or boot ID, filter on the corresponding `logs`
column. Use bound parameters for user-supplied search terms. Filter by
`received_at` for host receipt time. The `timestamp` column is guest-reported UTC
when present.

If the requested history predates recent SQLite retention, search the
`archives/*.jsonl.gz` files under the same state directory. Read them as JSON
Lines using `gzip -dc`. A missing shutdown record can reflect a still-running
VM, an abrupt QEMU exit, or a forwarding gap. Confirm which evidence is
available before reporting a cause.
