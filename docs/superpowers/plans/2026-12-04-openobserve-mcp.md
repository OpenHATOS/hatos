# OpenObserve MCP Endpoint Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A read-only MCP server on `127.0.0.1:5090` that lets local AI agents query the HATOS telemetry in OpenObserve without seeing its password.

**Architecture:** New host-only crate `crates/hatos-mcp`. Pure functions build validated SQL/PromQL (`query.rs`); a small blocking client talks to OpenObserve with Basic auth read from `credentials.env` (`openobserve.rs`); `rmcp` tool handlers (`tools.rs`) glue them; `main.rs` serves streamable HTTP. Tools take structured arguments only, never raw SQL.

**Tech Stack:** Rust 2024, `rmcp` 3.12 (features `server`, `macros`, `transport-streamable-http-server`; verify exact feature names with `cargo info rmcp`), `tokio` (host only), `ureq` 3 for plain HTTP to OpenObserve, `serde_json`, `schemars` (via rmcp).

**Spec:** `docs/superpowers/specs/2026-12-04-openobserve-mcp-design.md`

## Global Constraints

- Host-only crate: never added to the guest image; the existing `just check-no-c` list is NOT extended (it covers guest crates). tokio is allowed here only.
- Bind `127.0.0.1:5090` by default; `HATOS_MCP_BIND` overrides. Refuse any non-loopback address (exit 2 with a message).
- No token (owner decision). Read-only forever: the only OpenObserve requests are `POST /api/{org}/_search?type=traces|metrics`, `GET /api/{org}/streams`, `GET /api/{org}/prometheus/api/v1/query_range`, and `GET /api/{org}/dashboards`. Any other path is a bug.
- Credentials come from `~/.config/hatos-openobserve/credentials.env` (`ZO_ROOT_USER_EMAIL`, `ZO_ROOT_USER_PASSWORD`; override path with `HATOS_OTEL_CREDENTIALS`). They never appear in any tool output, error text or log.
- No raw SQL tool. Every tool argument is validated before it reaches a query: instance/host names match `^[a-z0-9-]{1,32}$`; trace ids `^[0-9a-f]{32}$`; operation and service names `^[A-Za-z0-9._-]{1,64}$`; `limit` 1..=200 (default 50); time window max 7 days, default last 1 h; PromQL step 1 s..=3600 s, at most 11 000 points; response text capped at 256 KiB (truncated with a marker line).
- Column names in OpenObserve: spans carry resource attributes with a `service_` prefix (`service_host_name`, `service_service_version`, `service_hatos_app`); metric labels are plain (`host_name`, `service_version`, `kind`, `le`). Streams: traces `default`; metrics `hatos_input_latency*`, `hatos_ui_frame*`.
- OpenObserve search times are microseconds since epoch.
- Update README, `docs/services.md`, `docs/telemetry.md`, `.agents/skills/hatos-collector/SKILL.md`, append `worklog.md`, in the same commit as the code. Run `just check` before each commit. Commit trailer: `Co-Authored-By: Claude Sonnet 5.5 <noreply@anthropic.com>`.

## Review Focus

1. Quote injection: a tool argument containing `'`, `"`, `;`, `--`, `\`, newline or a unicode quote must be rejected, not escaped into SQL (Task 1 test `rejects_injection_attempts`).
2. Credential leakage: an OpenObserve error body or connection error that echoes the Authorization header or password must not reach the agent (Task 2 test `errors_never_contain_credentials`).
3. Huge result sets: a window with millions of spans returns at most `limit` rows and at most 256 KiB (Task 2 `caps_response_size`).
4. OpenObserve down or returning 401/5xx: the tool returns an MCP tool error with a short fixed message; the server keeps serving (Task 3 `upstream_down_is_a_tool_error`).
5. Non-loopback bind or a browser page POSTing to the endpoint (DNS rebinding / CSRF): non-loopback bind refused; requests with a non-loopback `Host` or any `Origin` header are rejected with 403 (Task 3 `rejects_foreign_host_and_origin`).

---

### Task 1: Validation and query builders

**Files:**
- Create: `crates/hatos-mcp/Cargo.toml`, `crates/hatos-mcp/src/main.rs` (stub `fn main() {}` plus `mod query;`), `crates/hatos-mcp/src/query.rs`
- Modify: `justfile` (no change yet), workspace picks the crate up through `members = ["crates/*"]`

**Interfaces:**
- Produces (all in `query.rs`, pure, no I/O):
  - `pub struct Window { pub start_us: i64, pub end_us: i64 }`; `pub fn window(now_us: i64, last_minutes: Option<u32>, start_us: Option<i64>, end_us: Option<i64>) -> Result<Window, ArgError>` (default last 60 min; max span 7 days; start < end).
  - `pub enum ArgError` implementing `Display` with fixed messages naming the argument, never echoing the value.
  - `pub fn instance(s: &str) -> Result<&str, ArgError>`, `trace_id`, `operation`, `service`, `limit(Option<u32>) -> Result<u32, ArgError>`.
  - `pub fn search_traces_sql(f: &TraceFilter, limit: u32) -> String` where `TraceFilter { instance: Option<String>, operation: Option<String>, service: Option<String>, min_duration_ms: Option<f64> }` (validated before construction through `TraceFilter::new(...) -> Result<_, ArgError>`).
  - `pub fn get_trace_sql(trace_id: &str) -> String`, `pub fn list_instances_sql() -> String`, `pub fn latency_summary_sql(instance: Option<&str>) -> String`.
  - `pub fn promql_range(query: &str, w: &Window, step_s: u32) -> Result<PromRange, ArgError>` (PromQL is accepted only as a free string, validated by `^[A-Za-z0-9_:{}()\[\]=",.~!<>+*/ -]{1,512}$`, no newline; step/points caps above).

- [ ] **Step 1: Write failing tests in `query.rs`** (`#[cfg(test)] mod tests`, classes `positive`/`negative`/`robustness` per `docs/testing.md`): `window_defaults_to_last_hour`, `window_rejects_over_seven_days_and_inverted`, `instance_accepts_qemu_2222_and_pi3_uart0`, `rejects_injection_attempts` (for each of `qemu'--`, `a" or "1"="1`, `x;drop`, `a\nb`, `a\\`, `ａ` (fullwidth) on every validator and on `TraceFilter::new`), `limit_bounds_0_1_200_201`, `search_traces_sql_filters_by_service_host_name` (asserts the exact SQL: `SELECT trace_id, span_id, operation_name, service_host_name, service_service_version, start_time, duration FROM "default" WHERE service_host_name = 'qemu-2222' AND operation_name = 'input.key' ORDER BY start_time DESC LIMIT 50`), `latency_summary_sql_groups_by_operation_instance_commit`, `promql_rejects_newline_and_overlong`, `promql_caps_points`.
- [ ] **Step 2:** `cargo nextest run -p hatos-mcp` → FAIL (items not defined).
- [ ] **Step 3: Implement** the interfaces above. Validators use hand-written byte checks (no regex dependency). SQL is built only after validation; string values are single-quoted without escaping because validation forbids quotes.
- [ ] **Step 4:** `cargo nextest run -p hatos-mcp` → PASS; `cargo clippy -p hatos-mcp --all-targets -- -D warnings` clean.
- [ ] **Step 5: Commit** `feat(mcp): validated OpenObserve query builders`.

### Task 2: OpenObserve client and response shaping

**Files:**
- Create: `crates/hatos-mcp/src/openobserve.rs`
- Modify: `crates/hatos-mcp/Cargo.toml` (ureq 3 with default features minus TLS, serde_json, base64), `main.rs` (`mod openobserve;`)
- Test: in `openobserve.rs`, with a fake upstream built on `std::net::TcpListener` serving canned responses and recording request lines/headers.

**Interfaces:**
- Consumes: `query::{Window, PromRange}`.
- Produces: `pub struct Client` with `pub fn from_env() -> Result<Client, ClientError>` (reads credentials file, base URL `HATOS_OTEL_UPSTREAM` default `127.0.0.1:5080`, org `HATOS_OTEL_ORG` default `default`) and `pub fn with(base: &str, org: &str, email: &str, password: &str) -> Client`; methods `search(&self, kind: Stream, sql: &str, w: &Window, limit: u32) -> Result<serde_json::Value, ClientError>`, `prom_range(&self, p: &PromRange) -> Result<Value, ClientError>`, `dashboards(&self) -> Result<Value, ClientError>`; `pub fn truncate(text: String) -> String` (256 KiB cap, appends `\n[truncated]`); `ClientError` has fixed `Display` strings (`"OpenObserve is not reachable"`, `"OpenObserve rejected the request (status NNN)"`), timeouts 3 s connect / 20 s total.

- [ ] **Step 1: Failing tests:** `search_posts_to_search_path_with_basic_auth_and_times` (fake sees `POST /api/default/_search?type=traces`, Basic header, body `query.start_time`/`end_time`/`size`), `only_read_paths_are_used` (every request line across all client methods matches the allow-list in Global Constraints), `errors_never_contain_credentials` (fake echoes the Authorization header in a 500 body and closes mid-reply on another request; assert `ClientError` strings contain neither the password nor the base64), `caps_response_size` (`truncate` of 1 MiB → ≤ 256 KiB + marker), `upstream_down_is_an_error_not_a_panic` (closed port → `ClientError::Unreachable`).
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement** `Client`; read the credentials file once at construction, keep only the pre-computed header in memory; map every ureq error to the fixed variants without including `{err}` text.
- [ ] **Step 4:** run → PASS, clippy clean.
- [ ] **Step 5: Commit** `feat(mcp): read-only OpenObserve client`.

### Task 3: MCP server, tools and loopback guard

**Files:**
- Create: `crates/hatos-mcp/src/tools.rs`
- Modify: `crates/hatos-mcp/src/main.rs`, `Cargo.toml` (rmcp, tokio rt-multi-thread + net, axum only if rmcp's streamable-http service needs it)
- Test: `crates/hatos-mcp/tests/server.rs` (spawns the server on `127.0.0.1:0` against the Task 2 fake upstream; speaks MCP JSON-RPC over HTTP with `ureq`)

**Interfaces:**
- Consumes: `query::*`, `openobserve::Client`.
- Produces: `pub struct HatosTools` with `#[tool]` methods `list_instances`, `latency_summary { instance?, last_minutes? }`, `search_traces { instance?, operation?, service?, min_duration_ms?, last_minutes?, limit? }`, `get_trace { trace_id }`, `query_metrics { promql, last_minutes?, step_seconds? }`, `list_dashboards`; each returns pretty JSON text through `openobserve::truncate`; validation errors and `ClientError` become MCP tool errors (`isError: true`) with the fixed message. `main.rs`: parse `HATOS_MCP_BIND` (default `127.0.0.1:5090`), refuse non-loopback, serve at path `/mcp`, wrap with a layer that returns 403 when `Host` is not `127.0.0.1:<port>`/`localhost:<port>` or when any `Origin` header is present. Server instructions string: one paragraph naming the column conventions in Global Constraints.

- [ ] **Step 1: Failing tests (`tests/server.rs`):** `lists_exactly_the_six_tools` (`tools/list`), `search_traces_calls_upstream_with_validated_sql` (assert the fake saw the Task 1 SQL), `invalid_argument_is_a_tool_error_without_upstream_call`, `upstream_down_is_a_tool_error` (then a second call still works after the fake restarts), `rejects_foreign_host_and_origin` (403 for `Host: evil.example` and for `Origin: http://evil.example`), `refuses_non_loopback_bind` (unit test on the bind parser: `0.0.0.0:5090`, `192.168.1.199:5090`, `[::]:5090` → Err; `127.0.0.1:0`, `[::1]:5090` → Ok).
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3: Implement** the tools and server. Credentials are read via `Client::from_env()` at startup; startup fails with a clear message if the file is missing.
- [ ] **Step 4:** `cargo nextest run -p hatos-mcp` → PASS; `cargo tree -p hatos-mcp` must not appear in any guest crate's tree (`cargo tree -p hatos-init -i hatos-mcp` prints nothing/err).
- [ ] **Step 5: Commit** `feat(mcp): MCP tools over streamable HTTP on loopback`.

### Task 4: Install, smoke test and docs

**Files:**
- Create: `config/systemd-user/hatos-mcp.service` (`ExecStart=%h/.local/bin/hatos-mcp`, `After=hatos-openobserve.service`, `NoNewPrivileges=yes`, `Restart=on-failure`), `scripts/smoke-mcp.py`
- Modify: `scripts/install-telemetry.sh` (install binary and unit like the gateway, enable and restart it), `justfile` (`telemetry-install` builds `-p hatos-mcp`; new `smoke-mcp` recipe), `docs/services.md`, `docs/telemetry.md`, `docs/testing.md`, `README.md`, `.agents/skills/hatos-collector/SKILL.md` (how to add the server to an agent: URL `http://127.0.0.1:5090/mcp`, example `claude mcp add --transport http hatos http://127.0.0.1:5090/mcp`), `worklog.md` (append), `crates/hatos-mcp/README.md`
- Test: `tests/test_smoke_mcp.py` is not needed; `scripts/smoke-mcp.py` is the check.

**Interfaces:**
- Consumes: the running service from Tasks 1-3 and data from earlier telemetry runs.
- Produces: `just smoke-mcp` prints `PASS: mcp tools` after: `initialize`, `tools/list` (6 tools), `list_instances` returns without `isError`, `search_traces` with `limit: 1` returns without `isError`, a bad `instance` returns `isError: true`, and the OpenObserve password string appears in none of the responses.

- [ ] **Step 1:** Write `scripts/smoke-mcp.py` first; run `just smoke-mcp` → FAIL (connection refused: service not installed).
- [ ] **Step 2:** Add unit, installer changes and recipes; run `just telemetry-install` → `systemctl --user is-active hatos-mcp.service` prints `active`.
- [ ] **Step 3:** `just smoke-mcp` → `PASS: mcp tools`. Also check `ss -ltn` shows 5090 on `127.0.0.1` only.
- [ ] **Step 4:** Write the docs and worklog entry; `just check` → exit 0.
- [ ] **Step 5: Commit** `feat(mcp): install and document the OpenObserve MCP endpoint`.
