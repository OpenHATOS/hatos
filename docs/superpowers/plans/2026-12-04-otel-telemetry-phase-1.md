# OpenTelemetry telemetry, phase 1: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An always-on OpenObserve on Kudzu that receives typing and app-switch latency spans and metrics from every development HATOS instance (QEMU and Pi 3 B), labelled with the git commit.

**Architecture:** Guest processes (`hatos-compositor`, `hatos-ui`) use a new `hatos-otel` library (opentelemetry-rust 0.33) that exports OTLP/HTTP protobuf over mutual TLS to `hatos-otel-gateway` on Kudzu. The gateway checks the client certificate against the existing HATOS development CA, adds OpenObserve credentials, and forwards to OpenObserve in a pinned Podman container on loopback. Export is enabled only when the kernel command line contains `hatos.otel=IP:PORT`; Kudzu's launch recipes add it by default.

**Tech Stack:** Rust 2024, `opentelemetry`/`opentelemetry_sdk`/`opentelemetry-otlp`/`opentelemetry-http` 0.33, `ureq` 3.5 with `rustls-rustcrypto`, `hatos-syslog` TLS helpers, Podman quadlet, OpenObserve v1.2.0, `just`, Python smoke scripts.

**Spec:** `docs/superpowers/specs/2026-12-04-otel-performance-telemetry-design.md` (read "Changes made while planning phase 1" first; it overrides earlier sections). Phase 1 covers spec goals 1–3; benchmark recipes, the history replay, the overhead report and no-expiry benchmark retention are phase 2, and kernel visibility is phase 3.

## Global Constraints

- Guest crates build for `aarch64-unknown-linux-musl` with no C; `just check-no-c` must pass. TLS uses `rustls` with `rustls-rustcrypto` only.
- OTel crates exactly: `opentelemetry = "0.33"`, `opentelemetry_sdk = { version = "0.33", default-features = false, features = ["trace", "metrics"] }`, `opentelemetry-otlp = { version = "0.33", default-features = false, features = ["trace", "metrics", "http-proto"] }`, `opentelemetry-http = "0.33"`. No tokio, reqwest, hyper or tonic in guest crates.
- New crates set `publish = false`, use `version.workspace`, `edition.workspace`, `license.workspace`, and `[lints] workspace = true`. `unsafe_code` is denied workspace-wide; any `unsafe` needs a local `#[expect(unsafe_code, reason = "...")]`.
- Telemetry never blocks or panics the compositor or UI loop. Disabled (no `hatos.otel=`) means no thread is started and every call is a no-op.
- No typed characters, note text, file names or file contents in any span name, attribute or metric label.
- OpenObserve UI and API listen on `127.0.0.1:5080` only. The gateway listens on `127.0.0.1:4318` by default; `HATOS_OTEL_BIND=0.0.0.0:4318` for the Pi.
- Every reading carries `host.name` = the instance name from `hatos.instance=` (1–32 chars of `a-z0-9-`). Kudzu defaults: `qemu-<ssh port>`, `pi3-<UART bridge USB serial, lowercased>` (today `pi3-uart0`), `pi3-sd` for SD-staged Pis; `HATOS_INSTANCE` overrides. See the spec's "Instance identity".
- Kudzu LAN address `192.168.1.199` (reserved in DHCP). QEMU guests reach Kudzu as `10.0.2.2`.
- OpenObserve image: `public.ecr.aws/zinclabs/openobserve:v1.2.0@sha256:896361d533cac56ef346d940b1ddd6664e04d5f9606bd80b4a2e28069a33020e`.
- Retention 14 days (`ZO_COMPACT_DATA_RETENTION_DAYS=14`). OpenObserve's own usage reporting off (`ZO_TELEMETRY=false`).
- Docs, `worklog.md` (append-only) and README change in the same commit as the code they describe. `just check` passes before every commit.
- Do not edit `crates/hatos-init/**`, `scripts/deploy-pi3.py`, `crates/hatos-compositor/src/lib.rs` beyond the hooks named here, or `kernel/**`: open PRs #53, #55 and #56 touch them. If `main` has moved, merge it before starting each task.

## Review Focus

1. **Collector down or unreachable** (Kudzu off, gateway stopped, Pi off the LAN): the guest must boot, type and switch apps exactly as with telemetry off, and drop data. Test in Task 3 (`export_to_closed_port_does_not_block`).
2. **Malformed or hostile requests to the gateway** (no client cert, wrong path, oversized or chunked body, slowloris head): reject without forwarding and without exhausting threads. Tests in Task 4.
3. **Wrapped or reused Wayland serials** (serial wraps at `u32::MAX`, app restarts reuse a window): IDs stay distinct per session and a stale pending key never produces a span with a negative or huge duration. Tests in Tasks 2 and 6.
4. **Malformed `hatos.otel=` values** (missing port, hostname instead of IP, repeated option, empty): telemetry stays disabled and logs one diagnostic. Test in Task 1.
5. **Clock mismatch on the Linux fallback** (evdev timestamps in `CLOCK_REALTIME`): spans must not report hour-long latencies. Test in Task 6 (`rejects_timestamp_from_other_clock`).

---

### Task 1: `hatos-otel` crate: configuration and build information

**Files:**
- Create: `crates/hatos-otel/Cargo.toml`, `crates/hatos-otel/src/lib.rs`, `crates/hatos-otel/src/config.rs`, `crates/hatos-otel/README.md`

**Interfaces:**
- Produces:
  - `pub struct Config { pub endpoint: std::net::SocketAddr, pub instance: String, pub run: RunKind, pub target: String, pub kernel: String }`
  - `pub enum RunKind { Interactive, Smoke, Bench }` with `fn as_str(self) -> &'static str` returning `"interactive" | "smoke" | "bench"`
  - `pub fn Config::from_cmdline(cmdline: &str) -> Result<Option<Config>, ConfigError>`; `Ok(None)` when `hatos.otel=` is absent.
  - `pub const COMMIT: &str` = `option_env!("HATOS_BUILD_COMMIT").unwrap_or("unknown")`
  - Command-line keys: `hatos.otel=IP:PORT`, `hatos.run=interactive|smoke|bench` (default `interactive`), `hatos.board=qemu|pi3` (default `qemu`), `hatos.kernel=rust|linux` (default `rust`), `hatos.instance=NAME` (1–32 chars of `a-z0-9-`; missing or invalid gives `instance = "unnamed"` and `ConfigWarning::Instance`, without disabling export).
  - `pub fn Config::from_cmdline` returns `Result<Option<(Config, Vec<ConfigWarning>)>, ConfigError>`; callers print each warning once.

- [ ] **Step 1: Write failing tests in `config.rs`**

```rust
#[test] fn absent_option_is_disabled() { assert_eq!(Config::from_cmdline("rdinit=/init").unwrap(), None); }
#[test] fn parses_endpoint_and_defaults() {
    let (c, _) = Config::from_cmdline("x hatos.otel=10.0.2.2:4318 y").unwrap().unwrap();
    assert_eq!(c.endpoint, "10.0.2.2:4318".parse().unwrap());
    assert_eq!((c.run, c.target.as_str(), c.kernel.as_str()), (RunKind::Interactive, "qemu", "rust"));
}
#[test] fn parses_run_board_kernel() {
    let (c, _) = Config::from_cmdline("hatos.otel=192.168.1.199:4318 hatos.run=bench hatos.board=pi3 hatos.kernel=linux").unwrap().unwrap();
    assert_eq!((c.run, c.target.as_str(), c.kernel.as_str()), (RunKind::Bench, "pi3", "linux"));
}
#[test] fn rejects_malformed_endpoint() {
    for bad in ["hatos.otel=", "hatos.otel=10.0.2.2", "hatos.otel=kudzu:4318", "hatos.otel=1.2.3.4:4318 hatos.otel=1.2.3.4:4319"] {
        assert!(Config::from_cmdline(bad).is_err(), "{bad}");
    }
}
#[test] fn parses_instance() {
    let (c, w) = Config::from_cmdline("hatos.otel=1.2.3.4:4318 hatos.instance=pi3-uart0").unwrap().unwrap();
    assert_eq!((c.instance.as_str(), w.len()), ("pi3-uart0", 0));
}
#[test] fn bad_or_missing_instance_is_unnamed() {
    for line in ["hatos.otel=1.2.3.4:4318", "hatos.otel=1.2.3.4:4318 hatos.instance=Pi_1", "hatos.otel=1.2.3.4:4318 hatos.instance=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] {
        let (c, w) = Config::from_cmdline(line).unwrap().unwrap();
        assert_eq!((c.instance.as_str(), w.len()), ("unnamed", 1), "{line}");
    }
}
#[test] fn rejects_unknown_run_kind() { assert!(Config::from_cmdline("hatos.otel=1.2.3.4:4318 hatos.run=x").is_err()); }
```

- [ ] **Step 2:** Run `cargo nextest run -p hatos-otel` — expect compile failure (types missing).
- [ ] **Step 3:** Implement `Config`, `RunKind`, `ConfigError` (`thiserror` not required; a `Display` enum is fine), and `COMMIT` in `lib.rs`. Add the crate README: purpose, command-line keys, licence of the OTel crates (Apache-2.0), and that export is off without `hatos.otel=`.
- [ ] **Step 4:** Run `cargo nextest run -p hatos-otel` — PASS. Run `just check-licenses` — PASS.
- [ ] **Step 5:** Commit `feat(otel): add hatos-otel configuration parsing`.

### Task 2: Deterministic trace IDs and the recording API

**Files:**
- Create: `crates/hatos-otel/src/ids.rs`, `crates/hatos-otel/src/telemetry.rs`
- Modify: `crates/hatos-otel/src/lib.rs`

**Interfaces:**
- Consumes: `Config` (Task 1).
- Produces:
  - `pub type SessionId = [u8; 16];` `pub fn session_from_env() -> Option<SessionId>` (reads 32 lowercase hex chars from `HATOS_SESSION_ID`), `pub fn session_to_hex(id: &SessionId) -> String`.
  - `pub enum Flow { Key, Switch }`
  - `pub fn trace_id(session: &SessionId, flow: Flow, serial: u32) -> opentelemetry::trace::TraceId` and `pub fn root_span_id(session: &SessionId, flow: Flow, serial: u32) -> opentelemetry::trace::SpanId`. Both use SHA-256 (`sha2`, already in the workspace) over `session || flow byte || serial (LE)`; take the first 16 / 8 bytes; never all-zero (replace with `1` in the last byte if zero).
  - `pub struct Telemetry` (cheap `Clone`), `pub fn Telemetry::disabled() -> Telemetry`, `pub fn Telemetry::is_enabled(&self) -> bool`.
  - `pub fn Telemetry::span(&self, name: &'static str, flow: Flow, serial: u32, root: bool, start_ns: u64, end_ns: u64, attrs: &[(&'static str, i64)])`: records a finished span. `root == true` uses `root_span_id` as the span's own ID; otherwise the span is a child of that root with a random ID. `start_ns`/`end_ns` are `CLOCK_MONOTONIC` nanoseconds, converted to `SystemTime` with an anchor taken at init. Ignored when `end_ns < start_ns` or the duration exceeds 60 s.
  - `pub fn Telemetry::latency_ms(&self, name: &'static str, kind: &'static str, value: f64)`: records to a histogram `name` with attribute `kind`.
  - `pub fn monotonic_ns() -> u64` (via `rustix::time::clock_gettime(ClockId::Monotonic)`).

- [ ] **Step 1: Write failing tests**

```rust
#[test] fn ids_are_stable_and_distinct() {
    let s = [7u8; 16];
    assert_eq!(trace_id(&s, Flow::Key, 5), trace_id(&s, Flow::Key, 5));
    assert_ne!(trace_id(&s, Flow::Key, 5), trace_id(&s, Flow::Switch, 5));
    assert_ne!(trace_id(&s, Flow::Key, u32::MAX), trace_id(&s, Flow::Key, 0));
    assert_ne!(trace_id(&s, Flow::Key, 5), trace_id(&[8u8; 16], Flow::Key, 5));
    assert_ne!(root_span_id(&s, Flow::Key, 5), opentelemetry::trace::SpanId::INVALID);
}
#[test] fn session_hex_round_trips() { /* session_to_hex then parse via env helper on a 32-char string */ }
#[test] fn session_rejects_bad_hex() { /* 31 chars, uppercase, non-hex → None */ }
#[test] fn disabled_is_noop() {
    let t = Telemetry::disabled();
    assert!(!t.is_enabled());
    t.span("x", Flow::Key, 1, true, 10, 20, &[]);
    t.latency_ms("x", "key", 1.0);
}
#[test] fn rejects_bad_durations() { /* with an in-memory exporter (opentelemetry_sdk testing feature, dev-dependency only): end < start and 61 s spans export nothing; a 5 ms span exports one span whose trace_id equals trace_id(&s, Flow::Key, 9) */ }
```

- [ ] **Step 2:** Run `cargo nextest run -p hatos-otel` — FAIL.
- [ ] **Step 3:** Implement. `Telemetry` holds `Option<Arc<Inner>>` with an `SdkTracerProvider`, `SdkMeterProvider`, session, and the monotonic-to-wall anchor. Add a crate-private constructor `Telemetry::with_exporters(...)` used by tests and Task 3.
- [ ] **Step 4:** Run tests — PASS.
- [ ] **Step 5:** Commit `feat(otel): derive trace ids from Wayland serials`.

### Task 3: Mutual-TLS OTLP transport and `Telemetry::init`

**Files:**
- Create: `crates/hatos-otel/src/transport.rs`
- Modify: `crates/hatos-otel/src/telemetry.rs`, `crates/hatos-otel/Cargo.toml`

**Interfaces:**
- Consumes: `Config`, `SessionId`, `Telemetry` (Tasks 1–2); `hatos_syslog::client_config` is *not* used (ureq builds its own rustls config).
- Produces:
  - `pub struct MtlsClient` implementing `opentelemetry_http::HttpClient`; `pub fn MtlsClient::new(tls_dir: &Path) -> io::Result<MtlsClient>` loading `ca.pem`, `client.pem`, `client.key`. Uses `ureq` with `rustls-no-provider`, `unversioned_rustls_crypto_provider(rustls_rustcrypto::provider())`, the CA as the only root, the client certificate, a 2 s connect and 5 s overall timeout. Blocking I/O inside `send_bytes` is acceptable: the SDK runs exporters on its own thread.
  - `pub fn Telemetry::init(service: &'static str, cmdline: &str, session: Option<SessionId>) -> Telemetry`: returns `disabled()` when `hatos.otel=` is absent, when the config is invalid, or when `/etc/hatos/syslog` cannot be loaded, printing one `HATOS otel: ...` line to stderr in the last two cases. Otherwise builds span and metric exporters with `.with_endpoint(format!("https://{endpoint}/v1/traces"))` and `/v1/metrics`, `BatchSpanProcessor` with `max_queue_size = 512`, `max_export_batch_size = 128`, `scheduled_delay = 5 s`, and a `PeriodicReader` every 10 s with delta temporality.
  - Resource attributes: `host.name = config.instance`, `service.name = service`, `service.version = COMMIT`, `service.instance.id = "<instance>/<pid>"`, `hatos.session.id`, `hatos.run`, `hatos.board`, `hatos.kernel`.
  - `pub fn Telemetry::init_from_proc(service: &'static str) -> Telemetry` reads `/proc/cmdline` and `session_from_env()` and calls `init`.

- [ ] **Step 1: Write failing tests** (test certificates are generated at test time with the `openssl` CLI into a `tempfile` directory, mirroring `scripts/install-journal.sh`: CA, `server` with `IP:127.0.0.1`, `client`):

```rust
#[test] fn posts_protobuf_with_client_certificate() { /* rustls server thread using hatos_syslog::server_config on 127.0.0.1:0; MtlsClient sends one request; server sees POST /v1/traces, content-type application/x-protobuf, and a verified client cert */ }
#[test] fn rejects_server_from_other_ca() { /* second CA signs the server; send_bytes returns Err */ }
#[test] fn export_to_closed_port_does_not_block() { /* init with hatos.otel=127.0.0.1:<closed>; record 10_000 spans; each call returns in < 1 ms; shutdown completes in < 7 s */ }
#[test] fn missing_tls_dir_disables() { /* init with a cmdline but a nonexistent tls dir (use the crate-private init_with_tls_dir) → !is_enabled() */ }
```

- [ ] **Step 2:** Run `cargo nextest run -p hatos-otel` — FAIL.
- [ ] **Step 3:** Implement. Keep the TLS directory a parameter of a crate-private `init_with_tls_dir` so tests do not need `/etc/hatos/syslog`.
- [ ] **Step 4:** Run tests — PASS. Run `cargo build --release --target aarch64-unknown-linux-musl -p hatos-otel` and `just check-no-c` — PASS.
- [ ] **Step 5:** Commit `feat(otel): export OTLP over mutual TLS`.

### Task 4: `hatos-otel-gateway` on Kudzu

**Files:**
- Create: `crates/hatos-otel-gateway/Cargo.toml`, `src/main.rs`, `src/http.rs`, `README.md`

**Interfaces:**
- Consumes: `hatos_syslog::server_config(dir)`.
- Produces:
  - Binary `hatos-otel-gateway`. Environment: `HATOS_OTEL_BIND` (default `127.0.0.1:4318`), `HATOS_OTEL_TLS_DIR` (default `${XDG_CONFIG_HOME:-~/.config}/hatos-logd/tls`), `HATOS_OTEL_UPSTREAM` (default `127.0.0.1:5080`), `HATOS_OTEL_CREDENTIALS` (default `${XDG_CONFIG_HOME:-~/.config}/hatos-openobserve/credentials.env`, read for `ZO_ROOT_USER_EMAIL` and `ZO_ROOT_USER_PASSWORD`), `HATOS_OTEL_ORG` (default `default`).
  - `pub fn rewrite_head(head: &[u8], org: &str, basic_auth: &str) -> Result<(Vec<u8>, usize), Reject>` returning the upstream request head and the body length. Accepts only `POST /v1/traces`, `/v1/metrics`, `/v1/logs` with HTTP/1.1, a `Content-Length` ≤ 4 MiB, and no `Transfer-Encoding`. Rewrites the path to `/api/{org}/v1/{signal}`, drops any incoming `Authorization`, adds `Authorization: Basic {basic_auth}`, and keeps `Content-Type` and `Content-Encoding`.
  - One thread per connection, at most 32 concurrent connections (refuse beyond), 10 s read timeout for the head, request head limited to 16 KiB, keep-alive supported. Rejections answer `400`, `404`, `411`, `413` or `503` and close.

- [ ] **Step 1: Write failing tests in `http.rs`**: `rewrites_traces_path_and_auth`, `drops_client_authorization`, `rejects_get_and_unknown_path` (404), `rejects_chunked` (411), `rejects_oversized` (413), `rejects_oversized_head` (400 when no `\r\n\r\n` within 16 KiB). Plus an integration test in `main.rs`: a fake upstream on `127.0.0.1:0` records the request; a TLS client with the test client cert posts a body; the upstream sees the rewritten head and identical body bytes, and a client without a certificate fails the handshake.
- [ ] **Step 2:** Run `cargo nextest run -p hatos-otel-gateway` — FAIL.
- [ ] **Step 3:** Implement following `crates/hatos-logd/src/main.rs` (blocking `TcpListener`, `rustls::StreamOwned`).
- [ ] **Step 4:** Tests PASS.
- [ ] **Step 5:** Commit `feat(otel): add mutual-TLS gateway for OpenObserve`.

### Task 5: Install OpenObserve and the gateway on Kudzu

**Files:**
- Create: `scripts/install-telemetry.sh`, `config/systemd-user/hatos-openobserve.container`, `config/systemd-user/hatos-otel-gateway.service`, `scripts/smoke-telemetry.py`
- Modify: `justfile` (recipes `telemetry-install`, `smoke-telemetry`), `.claude/skills/hatos-collector/SKILL.md`, `docs/services.md`, `docs/telemetry.md`, `docs/performance.md`, `README.md`, `worklog.md`

**Interfaces:**
- Produces: user units `hatos-openobserve.service` (quadlet-generated) and `hatos-otel-gateway.service`, both `WantedBy=default.target`, `Restart=on-failure`. Credentials file `~/.config/hatos-openobserve/credentials.env` (mode 0600) with `ZO_ROOT_USER_EMAIL=admin@hatos.local` and a random 32-character password, created once and kept. Data under `${XDG_STATE_HOME:-~/.local/state}/hatos-openobserve` mounted at `/data` with `:Z`. Container environment: `ZO_DATA_DIR=/data`, `ZO_TELEMETRY=false`, `ZO_COMPACT_DATA_RETENTION_DAYS=14`, `PublishPort=127.0.0.1:5080:5080`.
- `just telemetry-install` requires `just journal-install` to have run (the TLS directory exists) and fails with that instruction otherwise. `HATOS_OTEL_BIND=0.0.0.0:4318 just telemetry-install` writes a `listen.conf` drop-in like `install-journal.sh` does. It runs `loginctl enable-linger "$USER"` if lingering is off, so the services run without a login session, and reports if that is refused.

- [ ] **Step 1:** Write `scripts/smoke-telemetry.py`: posts one OTLP/HTTP protobuf span (built with a tiny hand-encoded protobuf or JSON body with `Content-Type: application/json`) through the gateway using `curl --cacert/--cert/--key` from the TLS directory, with a unique `service.name`; then polls OpenObserve's search API (`POST /api/default/_search?type=traces` with the root credentials) for up to 60 s until the span is found. Prints `PASS: telemetry ingest` or fails.
- [ ] **Step 2:** Run `just smoke-telemetry` before installing — expect a connection failure.
- [ ] **Step 3:** Implement the installer, units and recipes.
- [ ] **Step 4:** Run `just telemetry-install`, then `just smoke-telemetry` — PASS. Run `systemctl --user is-active hatos-openobserve.service hatos-otel-gateway.service` — both `active`. Run `ss -ltn` — 5080 bound to `127.0.0.1` only. Reboot is not required.
- [ ] **Step 5:** Update docs: services.md (install, operate, query), telemetry.md (new section: OpenTelemetry export, attributes, privacy rule), performance.md (how to see latency in OpenObserve), README (Kudzu dev tools: OpenObserve, AGPL-3.0, host-only and never shipped), the `hatos-collector` skill (OpenObserve status and a search query). Append a worklog entry. Commit `feat(otel): install OpenObserve and gateway on Kudzu`.

### Task 6: Compositor latency spans

**Files:**
- Create: `crates/hatos-compositor/src/latency.rs`
- Modify: `crates/hatos-compositor/Cargo.toml` (depend on `hatos-otel`), `crates/hatos-compositor/src/main.rs` (init, session, input timestamps, present hook), `crates/hatos-compositor/src/input.rs` (pass event timestamp), `crates/hatos-compositor/src/lib.rs` (only: `configure_app_command` adds `HATOS_SESSION_ID`; `State` gains `pub latency: latency::Tracker`; `focus` calls `latency.switch_configured(...)`)

**Interfaces:**
- Consumes: `Telemetry`, `Flow`, `monotonic_ns`, `session_to_hex` (Tasks 2–3).
- Produces: `pub struct Tracker` with
  - `fn key_delivered(&mut self, serial: u32, event_ns: u64, read_ns: u64, window: ClientId)`
  - `fn super_pressed(&mut self, event_ns: u64)` and `fn switch_configured(&mut self, serial: u32, window: ClientId)`
  - `fn committed(&mut self, window: &ClientId, now_ns: u64)`
  - `fn presented(&mut self, now_ns: u64) -> Vec<Finished>` where `Finished { flow: Flow, serial: u32, event_ns: u64, read_ns: u64, commit_ns: u64, present_ns: u64 }`. A pending key or switch finishes at the first `presented` after a `committed` from its window. Pending entries older than 5 s are dropped. At most 64 pending entries; the oldest is dropped first.
  - Spans per finished flow (all with the same derived trace): root `input.key` or `app.switch` from `event_ns` to `present_ns`; children `compositor.read` (`event_ns`→`read_ns`), `client` (`read_ns`→`commit_ns`), `compositor.present` (`commit_ns`→`present_ns`). Histogram `hatos.input.latency` (ms, `kind = key|switch`).
- Evdev timestamp: bytes 0..16 of the 24-byte event (`tv_sec: i64`, `tv_usec: i64`). On the Rust kernel this is `CLOCK_MONOTONIC`. On the Linux fallback, call `EVIOCSCLOCKID` with `CLOCK_MONOTONIC` when opening each device in `discover_inputs`; if the ioctl fails, or a timestamp is more than 60 s from `monotonic_ns()`, use `read_ns` as `event_ns`.

- [ ] **Step 1: Write failing tests in `latency.rs`**: `key_finishes_after_commit_and_present`, `present_without_commit_does_not_finish`, `commit_from_other_window_does_not_finish`, `switch_measured_from_super_press`, `stale_entries_expire_after_5s`, `pending_is_bounded_to_64`, `serial_wrap_keeps_entries_distinct`, `rejects_timestamp_from_other_clock` (an event 3600 s in the past is replaced by `read_ns`).
- [ ] **Step 2:** `cargo nextest run -p hatos-compositor latency` — FAIL.
- [ ] **Step 3:** Implement `Tracker` and wire it: `main.rs` generates the session ID with `rustls_rustcrypto` random or `getrandom` (whichever is already in the lock file), calls `Telemetry::init_from_proc("hatos-compositor")` with it, and records `Finished` items after `output::present`.
- [ ] **Step 4:** Run `cargo nextest run -p hatos-compositor` — PASS (including the existing `testing.rs` fixtures).
- [ ] **Step 5:** Commit `feat(compositor): record key and app-switch latency spans`.

### Task 7: UI client spans

**Files:**
- Create: `crates/hatos-ui/src/latency.rs`
- Modify: `crates/hatos-ui/Cargo.toml`, `crates/hatos-ui/src/wayland.rs` (key serial, configure serial, frame timings), `crates/hatos-ui/src/main.rs` (init)

**Interfaces:**
- Consumes: `Telemetry`, `Flow`, `monotonic_ns`, `session_from_env` (Tasks 2–3).
- Produces: `pub struct ClientTracker` with `fn key(&mut self, serial: u32, now_ns: u64)`, `fn configured(&mut self, serial: u32, now_ns: u64)`, and `fn frame(&mut self, update_start_ns: u64, render_end_ns: u64, commit_ns: u64) -> Vec<(Flow, u32, u64)>` returning the serials covered by this commit with their receive time. For each, `wayland.rs` records child spans `ui.update_render` (`update_start_ns`→`render_end_ns`) and `ui.transfer` (`render_end_ns`→`commit_ns`) under that serial's root; `ui.transfer` carries attribute `damage_px` (total damaged pixels). Histogram `hatos.ui.frame` (ms, `kind = app id`). At most 64 pending serials.

- [ ] **Step 1: Write failing tests**: `frame_claims_pending_keys`, `frame_without_pending_returns_empty`, `configure_serial_tracked_as_switch`, `pending_bounded_to_64`.
- [ ] **Step 2:** `cargo nextest run -p hatos-ui latency` — FAIL.
- [ ] **Step 3:** Implement and wire: in `wl_keyboard::Event::Key` take `serial`; in `xdg_surface::Event::Configure` take `serial`; around `shell.poll`/`shell.frame()`/`write_damage`/`commit` take `monotonic_ns()`. `main.rs` calls `Telemetry::init_from_proc("hatos-ui")` (service name; the app id goes in attribute `hatos.app`).
- [ ] **Step 4:** `cargo nextest run -p hatos-ui` and `just ui-compare` — PASS.
- [ ] **Step 5:** Commit `feat(ui): record client frame spans for input and focus`.

### Task 8: Launch defaults, image contents and end-to-end verification

**Files:**
- Create: `scripts/otel-env.sh` (prints the extra kernel arguments, or nothing)
- Modify: `scripts/build-rust-kernel.sh`, `scripts/build-qemu.sh` (export `HATOS_BUILD_COMMIT="$(git describe --always --dirty --abbrev=12)"` for the cargo build; embed `/etc/hatos/syslog/*` when telemetry is installed), `scripts/qemu-journal.sh` (also add `hatos.otel`), `justfile` (`boot-rust-kernel`, `boot-gui-rust`, `deploy-pi3`, `smoke-pi3`, `install-pi3-sd`, Linux boot recipes), smoke scripts' `-append` (add `hatos.run=smoke`), docs as in Task 5, `worklog.md`

**Interfaces:**
- `scripts/otel-env.sh <board> [ssh-port|uart-port]` prints `hatos.otel=<addr>:4318 hatos.instance=<name> hatos.clock_unix=<epoch> hatos.board=<board> hatos.kernel=<rust|linux>`. `<name>` is `HATOS_INSTANCE` if set (exit 2 with a message if it is not 1–32 chars of `a-z0-9-`); otherwise `qemu-<ssh-port>` for `qemu`, `pi3-<serial>` for `pi3` with a UART port (the USB serial in the `/dev/serial/by-id/usb-..._<SERIAL>-if00` name, lowercased; `HATOS-UART0` → `pi3-uart0`), and `pi3-sd` for `pi3` without one where `<addr>` is `10.0.2.2` for `qemu` and `192.168.1.199` for `pi3`; prints nothing when `HATOS_OTEL=off` or `~/.config/hatos-openobserve/credentials.env` does not exist.
- QEMU recipes append its output to `-append`. Pi recipes pass it through `HATOS_EXTRA_CMDLINE` when building `Image-slim` (already supported, see `docs/kernel-build.md`) and through `--cmdline-extra` for `install-pi3-sd`.

- [ ] **Step 1:** Add a `tests/test_otel_env.py` (run by `just check-python`): with a fake `HOME` and no credentials it prints nothing; with credentials and board `pi3` plus the default UART port it prints `hatos.otel=192.168.1.199:4318`, `hatos.board=pi3` and `hatos.instance=pi3-uart0`; board `qemu` with port `2223` gives `hatos.instance=qemu-2223`; `HATOS_INSTANCE=pi3-b` overrides; `HATOS_INSTANCE=Bad_Name` exits 2; with `HATOS_OTEL=off` it prints nothing. Run — FAIL.
- [ ] **Step 2:** Implement `otel-env.sh` and the recipe changes. Run the test — PASS.
- [ ] **Step 3 (QEMU end to end):** `just gui`, type ten keys in Notes and press Super twice, then query OpenObserve for traces with `service_version` equal to `git describe --always --dirty --abbrev=12`. Expect `input.key` roots with three children and `app.switch` roots, all with `host_name = qemu-2222`. Record the median `hatos.input.latency` in the worklog.
- [ ] **Step 4 (Pi end to end):** `HATOS_OTEL_BIND=0.0.0.0:4318 just telemetry-install` (once), `just deploy-pi3`, then type ten keys and switch apps through the HID injector (`hatos-hid-injector` skill). Expect the same spans with `hatos_board = pi3` and `host_name = pi3-uart0`. With the QEMU GUI from Step 3 still running, confirm OpenObserve separates the two instances by `host_name`. Record the medians and the per-stage split in the worklog; this is the first real data on the sluggishness.
- [ ] **Step 5 (overhead and fallback):** Repeat Step 4 with `HATOS_OTEL=off` and compare `just bench-ui`-style idle CPU on QEMU with and without telemetry; record both. Stop the gateway (`systemctl --user stop hatos-otel-gateway.service`), boot QEMU, confirm typing and switching still work and `HATOS otel` prints no repeated errors; restart the gateway.
- [ ] **Step 6 (dashboard):** In the OpenObserve UI, build one dashboard with a `host_name` filter variable, `hatos.input.latency` p50/p95 by `kind`, `host_name` and `service_version`, plus `hatos.ui.frame` p95 by app. Export it as JSON to `config/openobserve/dashboards/latency.json`, and make `install-telemetry.sh` import every file in that directory through OpenObserve's dashboard API (idempotent: replace by title).
- [ ] **Step 7:** Run `just check`, `just smoke-rust-gui`, `just smoke-telemetry`. Update docs, append the worklog, commit `feat(otel): enable telemetry in Kudzu launch recipes`. Fetch `origin/main`, merge if it moved, rerun checks, push the branch and open a PR.
