# OpenTelemetry performance telemetry: design

Status: approved by the owner on 2026-12-04, with the guest exporter built on
the opentelemetry-rust crates and the OpenObserve UI on Kudzu's loopback only.

## Intent

HATOS has felt sluggish over the last few versions, mostly when typing and
switching apps on the physical Raspberry Pi 3 B. The owner wants a local
record of performance that shows how each change affects it, so a regression
can be traced to the change that caused it.

Kudzu (the development workstation) runs a self-hosted OpenObserve instance
all the time. Every running HATOS instance that Kudzu launched or deployed,
QEMU or Pi, streams telemetry to it, not only during benchmark runs. A manual
benchmark adds repeatable, commit-labelled numbers on top of that stream.

## Goals

1. **Always-on ingest.** OpenObserve runs on Kudzu as a user service and keeps
   data from every development instance, QEMU and Pi, across reboots.
2. **Typing and app-switch breakdown.** For each key press and app switch,
   record how long each stage took on the guest's own monotonic clock:
   - USB/input driver receives the event.
   - Kernel delivers it on `/dev/input/event*`.
   - `hatos-compositor` reads it (`input::dispatch`) and sends it to the
     focused client.
   - The client (`hatos-ui`, Iced) handles it, updates, and redraws.
   - Damage is converted to RGB565 and transferred through the shared buffer.
   - The compositor presents the frame to the framebuffer.

   For an app switch, measure from the Super key or launcher click until the
   new app's first frame is presented. Today's `focus_ms` stops at the
   control-plane marker and does not cover that.
3. **Commit labelling.** Every reading carries the git commit, whether the tree
   was dirty, the target (`qemu` or `pi3`), the kernel (`rust` or `linux`),
   the boot ID and the run kind (`interactive`, `smoke` or `bench`), so
   OpenObserve can compare commits.
4. **Manual, repeatable benchmark.** On the Pi, `just bench-pi3` drives the
   ESP32-S3 HID injector to type a fixed text into Notes and cycle through all
   six apps a fixed number of times. `just bench-qemu` runs the same script in
   QEMU for quick checks. `just bench-pi3-history N` replays the benchmark on
   the last N commits to find where a slowdown started.
5. **Kernel visibility (phase 3).** Per-process CPU and memory, per-syscall
   counts and time, kernel heap statistics, and a statistical PC sampler, all
   reported through the same pipeline.

## Non-goals

- Shipping OpenObserve, or anything that enables telemetry, in a HATOS
  release image. Telemetry is a development-launch option only.
- Cloud or hosted services (New Relic, Grafana Cloud and so on).
- The automatic per-commit watcher. It comes later, after the manual flow
  works.
- Pixel-to-photon latency (would need a camera or the HDMI capture).
- Instrumenting the `no_std` kernel with OpenTelemetry directly. Kernel data
  leaves through `/proc` and a userspace process.

## Anti-goals

- Telemetry that makes the Pi noticeably slower. Its own overhead must be
  measured and stay small (see Constraints).
- Telemetry that delays or breaks boot, input, or rendering when Kudzu is
  down or unreachable.
- Leaking user content: no typed characters, note text, file names, or file
  contents in span names, attributes or log bodies.

## Constraints

- **Licences.** OpenObserve is AGPL-3.0. It is acceptable because it runs only
  on Kudzu and is never linked, shipped or enabled in HATOS (owner decision,
  2026-12-04). Everything that ships in the guest follows the project policy:
  GPL-2.0-or-later project, no GPLv3-family dependencies, and Apache-2.0-only
  dependencies only with a reason (they block a future move to GPL-2.0-only,
  issue #40). The owner chose the opentelemetry-rust crates
  (`opentelemetry`, `opentelemetry_sdk`, `opentelemetry-otlp`, and their
  `prost` dependency), which are Apache-2.0 only, over a hand-written
  exporter, and others are handling the project's licence questions
  separately (PR #41).
- **No C in the guest.** Guest crates must build for
  `aarch64-unknown-linux-musl` without C. TLS uses `rustls` with
  `rustls-rustcrypto`, as `hatos-syslog` does.
- **Both kernels.** Userspace telemetry must work on the Rust kernel (default)
  and the Linux fallback.
- **The UI is a synchronous poll loop.** `hatos-ui` and `hatos-compositor` do
  not run an async runtime. The exporter must not add one to those processes,
  and must never block their loops. Export happens on a background thread
  with a bounded queue that drops data rather than blocking.
- **Overhead budget.** With telemetry on, the idle CPU and the typing and
  app-switch medians on the Pi must stay within 2% of the same build with
  telemetry off. The benchmark measures this.
- **Security.** The Pi sends over the LAN. Guests authenticate with the
  existing development CA and client certificates used by journal forwarding
  (`just journal-install`). OpenObserve itself listens on `127.0.0.1` only.
- **Documentation and worklog** change in the same commits as the code
  (AGENTS.md).

## Approaches considered

1. **OpenTelemetry in the guest, sending directly to OpenObserve on Kudzu
   (chosen).** The fewest moving parts. OpenObserve is one active Rust binary
   (v1.2.0, Nov 2026) that accepts OTLP logs, metrics and traces and has its
   own UI and dashboards.
2. **The same with Vector on Kudzu in front of OpenObserve.** Vector (MPL-2.0,
   v0.63.0) could also fold the existing syslog stream into the same store.
   Deferred: a second service to configure, and it converts OTLP metrics into
   log events. Can be added later without guest changes.
3. **Jaeger plus Prometheus (Apache-2.0).** Two separate UIs, or Grafana
   (also AGPL), and logs stay in SQLite. Only worth it if AGPL were a problem,
   and the owner said it is not.

Tremor was also reviewed and dropped: its last release is a release
candidate from October 2024 and the repository has had no push since July 2025.

## Design

### Kudzu side

- `just telemetry-install` installs a pinned OpenObserve release binary,
  checked against a recorded SHA-256, as a user systemd service
  (`hatos-openobserve.service`) that starts at login and restarts on failure.
  Data lives under `${XDG_STATE_HOME:-~/.local/state}/hatos-openobserve`. The
  generated admin credentials are stored mode 0600 under
  `${XDG_CONFIG_HOME:-~/.config}/hatos-openobserve`. The web UI is at
  `http://127.0.0.1:5080` and is reachable from Kudzu only (owner decision).
- A mutual-TLS front end on Kudzu accepts OTLP/HTTP from guests, checks client
  certificates against the HATOS development CA, and forwards to OpenObserve
  on loopback. Its listen address follows the journal collector's pattern:
  loopback by default, which QEMU guests reach as `10.0.2.2`, and a LAN
  address when the installer is given one for the Pi
  (`HATOS_OTEL_BIND`, `HATOS_OTEL_EXTRA_IPS`). Kudzu's LAN address,
  192.168.1.199, is reserved in the DHCP server (owner confirmed), so it can
  go into the server certificate and Pi images. The OTLP port is 4318.
  Kudzu's firewall already allows TCP 1025–65535.
- Retention: traces and raw metrics 14 days, benchmark summary results with
  no expiry. Both are configurable in the installer.
- Dashboards and saved queries are kept in the repository under
  `config/openobserve/` and imported by the install recipe, so they are
  reviewed like code.
- The `hatos-collector` skill and `docs/services.md` gain the matching
  operate-and-query instructions.

### Guest side

- A new workspace library crate, `hatos-otel`, owns exporting. It wraps the
  opentelemetry-rust crates: `opentelemetry_sdk` tracer and meter providers
  with batch processors on their own thread (no async runtime), and
  `opentelemetry-otlp` sending OTLP/HTTP to Kudzu. The HTTP transport must
  use `rustls` with `rustls-rustcrypto` and compile no C; if no built-in
  `opentelemetry-otlp` client meets that, `hatos-otel` supplies its own
  implementation of the crate's HTTP client trait (for example over `ureq`,
  already in the workspace). It sets resource attributes, bounds every queue,
  and drops data silently when the collector is unreachable. Other crates only call a small API
  (start and end a span with a numeric ID, record a histogram value, add to a
  counter) so the backend can change without touching callers.
- `hatos-compositor` and `hatos-ui` emit spans for the stages in Goal 2. A key
  press or switch is given one trace ID in the compositor, and the ID is
  passed to the client so the client's spans join the same trace.
- Histograms, exported every 10 seconds: input-to-present latency, frame
  render time and damage area.
- Configuration follows journal forwarding. The kernel command line option
  `hatos.otel=IP:PORT` enables export. `hatos-init` reads it and passes the
  endpoint to services through the unit environment. Without the option
  nothing is exported, and the exporter thread is not started.
- Build information (`git describe --always --dirty` and the commit hash) is
  embedded at build time through the existing build scripts.

### Launch defaults on Kudzu

When the collector's credentials exist on Kudzu, the development launch
recipes add `hatos.otel=...` and `hatos.clock_unix=...` automatically:
`run`, `gui`, `boot`, `boot-gui`, the smoke recipes, `deploy-pi3` and
`install-pi3-sd` (the last writes it to `cmdline.txt`). Setting `HATOS_OTEL=off`
turns it off for one launch. The image itself never contains an endpoint.
The run kind (`interactive`, `smoke`, `bench`) is passed the same way.

### Benchmarks (phase 2)

- `just bench-pi3`: power-cycles and deploys through the existing
  `deploy-pi3` path, waits for the launcher, then drives the HID injector
  with a fixed script. Results come from the guest spans in OpenObserve, plus
  a JSON summary under `build/`. The injector's send timestamps on Kudzu give
  a coarse end-to-end figure, reported separately because the two clocks
  drift.
- `just bench-qemu`: the same script through QEMU's input path, extending
  today's `bench-ui`.
- `just bench-pi3-history N`: for each of the last N first-parent commits,
  build in a temporary worktree, deploy, run the benchmark, and label the
  results with that commit. It only covers commits that build with the
  benchmark tooling; older commits get the spans only if they contain
  `hatos-otel`, and otherwise only the coarse end-to-end figure.
- Each run also measures telemetry overhead by repeating part of the
  workload with `HATOS_OTEL=off` and comparing the coarse figures.

### Kernel visibility (phase 3)

- Procfs: `/proc/<pid>/stat`, `status` and `statm` with CPU time and resident
  memory per process. `/proc/hatos/syscalls` with counts and total time per
  syscall, and `/proc/hatos/heap` with kernel heap usage.
- A PC sampler on the timer tick that records the interrupted PC, PID and
  mode, exposed as `/proc/hatos/profile`. On Kudzu, a script symbolizes it
  against unstripped copies of the kernel and binaries kept under `build/`,
  and produces a flamegraph.
- A small guest service reads these files every few seconds and exports
  them as OTLP metrics through `hatos-otel`. On the Linux fallback, it reads
  the matching Linux procfs files.
- A `profiling` Cargo profile keeps symbols and frame pointers for the
  unstripped copies. Kernel panics print a frame-pointer backtrace.

### Order of work

1. Kudzu side, `hatos-otel`, compositor and UI spans, launch defaults.
2. Benchmark recipes and the history replay.
3. Kernel visibility.

Each phase has its own implementation plan and is merged on its own.

## Decisions settled after review

These were open after the first draft. Items marked *(my call)* were settled
by the designer, not the owner; the owner can overrule them.

- **Coarse end-to-end marker** *(my call)*. When the launch passes
  `hatos.bench=1`, the compositor writes a one-line marker to the serial
  console when it presents the frame that follows a benchmark input. This is
  independent of telemetry, so runs with `HATOS_OTEL=off` and older commits
  that include the marker can still be timed. Kudzu timestamps the marker
  when it arrives over the UART bridge. Commits without the marker are timed
  by the existing launcher and focus markers only.
- **Overhead budget is reported, not a gate** *(my call)*. Each benchmark
  reports the on/off difference with its run-to-run spread. It warns when the
  difference exceeds 2% and is larger than the spread; it does not fail the
  run or block merges. Idle CPU on the Pi is computed inside the guest from
  `/proc/stat` before and after the idle window and printed at the end, so
  nothing polls the guest during the measurement.
- **Certificates** *(my call)*. Reuse the existing development CA and the
  guest client identity. The journal installer is changed to keep `ca.key`
  (mode 0600, under the same private directory) so the telemetry installer
  can issue its own server certificate with the right SANs. Existing client
  certificates and images stay valid. Guest images embed the client
  certificates when either journal forwarding or telemetry is enabled.
- **What ships** *(my call)*. HATOS has no separate release build yet. The
  exporter code is built into the guest but stays inactive unless the kernel
  command line names an endpoint; there is no Cargo feature. The licence
  constraint therefore applies to every crate `hatos-otel` depends on.
- **Phase 1 input timestamps** *(my call)*. The evdev event timestamp counts as
  "driver received", and the compositor's read time counts as "delivered".
  The Rust kernel already stamps events with monotonic uptime. On the Linux
  fallback, the compositor sets `EVIOCSCLOCKID` to `CLOCK_MONOTONIC`. Finer
  kernel stages come in phase 3.
- **History replay tooling** *(my call)*. `bench-pi3-history` uses the current
  checkout's deploy, injector and benchmark scripts to drive each older
  build. A commit whose image the current tooling cannot boot is reported as
  skipped.

## Changes made while planning phase 1

Found while reading the code for the phase 1 plan; they simplify the
approved design without changing what it delivers.

- **`hatos-init` is not changed.** `hatos-otel` reads `hatos.otel=` and the
  run kind from `/proc/cmdline` itself (both kernels provide it). This
  replaces "`hatos-init` reads it and passes the endpoint through the unit
  environment", and avoids conflicts with open PR #55.
- **Session ID instead of boot ID.** The syslog boot ID is generated in
  memory inside `hatos-init` and is not shared. The compositor generates a
  random 128-bit session ID at start and passes it to every app it spawns as
  `HATOS_SESSION_ID`. Readings carry it as `hatos.session.id`.
- **No new certificates.** Kudzu's existing collector certificate
  (`~/.config/hatos-logd/tls/server.pem`) already names 127.0.0.1, 10.0.2.2
  and 192.168.1.199. The telemetry gateway reuses it with
  `hatos_syslog::server_config`, so the journal installer keeps deleting
  `ca.key` and the "Certificates" decision above is superseded.
- **The mutual-TLS front end** is a small workspace binary,
  `hatos-otel-gateway`, following `hatos-logd`'s blocking-thread pattern. It
  adds OpenObserve's credentials on Kudzu, so no OpenObserve password goes
  into a guest image.
- **Trace correlation without a protocol change.** Trace and root-span IDs
  are derived from the session ID and the Wayland serial of the key event or
  focus configure, which both the compositor and the client already see.

## Instance identity (owner request, 2026-12-04)

Several instances will send at the same time: the VM and the Pi while
debugging today, and more Pis later for parallel work. Every reading must say
which instance sent it, so OpenObserve can filter and group by instance.

- **`host.name` is the instance name** (OpenTelemetry's standard attribute;
  OpenObserve shows it as `host_name`). It comes from the kernel command line
  option `hatos.instance=NAME`, which Kudzu's launch recipes always set.
  Names are 1–32 characters of `a-z`, `0-9` and `-`.
- **Defaults on Kudzu**, overridable with `HATOS_INSTANCE=NAME`:
  - QEMU: `qemu-<ssh port>`, for example `qemu-2222`. Parallel VMs already
    need different forwarded SSH ports, so the default is unique.
  - Pi deployed over UART: `pi3-<bridge serial>`, from the UART bridge's
    USB serial number, lowercased (today `HATOS-UART0` gives `pi3-uart0`).
    Each bench station has its own bridge, so adding Pis adds names
    automatically.
  - Pi booted from an SD card staged with `install-pi3-sd`: `pi3-sd` unless
    `HATOS_INSTANCE` is set; set it when more than one SD-booted Pi runs.
- Launch recipes refuse an invalid `HATOS_INSTANCE`. If the guest still sees
  a missing or invalid name, it exports with `host.name = unnamed` and
  prints one diagnostic, rather than losing the data.
- The other identity attributes stay: `hatos.board` (`qemu` or `pi3`),
  `hatos.session.id` (one per compositor start, so reboots of the same
  instance are separable), `service.instance.id` (`<instance>/<pid>`, one
  per process) and `service.name` (`hatos-compositor` or `hatos-ui`, with
  `hatos.app` for the app).
- Dashboards have an instance filter, and their charts group by
  `host_name`.

## Left to the builder

- Which mutual-TLS front end to use on Kudzu (for example a small Rust proxy
  in the workspace, or a packaged reverse proxy), within the constraints
  above.
- Protobuf or JSON OTLP encoding, and the HTTP client, within the no-C
  constraint.
- Span and metric names, following OpenTelemetry semantic conventions where
  they exist.
- How the trace ID crosses the Wayland boundary (private protocol, request
  argument or another side channel).
- The exact benchmark text, the number of repetitions and the statistics
  reported.
