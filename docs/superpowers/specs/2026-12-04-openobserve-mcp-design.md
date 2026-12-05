# OpenObserve MCP endpoint (design, approved 2026-12-04)

## Intent
Let AI agents on Kudzu query HATOS telemetry in OpenObserve through MCP without ever seeing the OpenObserve password.

## Goals / non-goals
- Goals: read-only MCP over streamable HTTP on `127.0.0.1:5090` (`HATOS_MCP_BIND`), no token (owner decision: loopback, any local process may read). Reads `~/.config/hatos-openobserve/credentials.env` itself and calls `127.0.0.1:5080`.
- Non-goals: no writes, no raw SQL, no `hatos-logd` logs (later, leave a clear extension point), no guest changes, no LAN bind.

## Approaches
New host-only crate `crates/hatos-mcp` with the official `rmcp` SDK (chosen). Rejected: adding it to `hatos-otel-gateway` (mixes agent read path with the guests' write path); a shell wrapper (cannot speak MCP); hand-rolled JSON-RPC (not worth it). tokio via `rmcp` is acceptable: host-only, never shipped in a guest.

## Tools (fixed, structured arguments)
`list_instances` (host_name, last seen, commit); `latency_summary` (p50/p95 by kind, instance, commit over a window, from span durations); `search_traces` (instance, operation, service, min duration, time range; max 200 rows); `get_trace` (all spans of one trace id); `query_metrics` (PromQL range query, capped range and step); `list_dashboards` (titles, ids).

## Safety
Validate and quote every argument before building SQL (instance names `a-z0-9-`, 32-hex trace ids, bounded times/limits); cap response size; only OpenObserve search, stream-list and dashboard-list calls. Span columns are `service_host_name`, `service_service_version`; metric labels are `host_name`, `service_version`, `kind`.

## Delivery
systemd user unit `hatos-mcp.service` installed by `just telemetry-install`; `just smoke-mcp` calls the tools against the live instance. Tests: query-building/validation units, integration test against a fake OpenObserve. Update README, `docs/services.md`, `docs/telemetry.md`, the `hatos-collector` skill, `worklog.md` (append only). AGPL note: OpenObserve stays host-only.
