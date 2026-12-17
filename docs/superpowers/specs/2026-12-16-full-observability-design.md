# Full observability for HATOS: design

Status: draft for owner approval, 2026-12-16. Builds on, and does not replace,
[the OTel performance telemetry design](2026-12-04-otel-performance-telemetry-design.md).

## Intent

During development the owner tests HATOS in QEMU VMs (Rust kernel and Linux
fallback, aarch64 and x86-64) and on two physical machines: the Raspberry Pi 3 B
and the x86-64 mini PC (Ryzen 5 5600U, NVMe, Intel I225-V, HDMI captured by the
Flint card, no serial cable). The goal is **full coverage**: every error,
panic, fault, failure, hang and exception in HATOS-written code (the Rust
kernel `kernel/` and all userland crates) lands, with enough context to
diagnose it, in the OpenObserve instance ("o2") on Kudzu, labelled by commit,
board, kernel and run. Unknown problems should be easy to spot later, not only
the ones someone already suspects.

## Evidence for the design

Reviewed on 2026-12-16: the o2 agent streams (`kudzu_codex`, `kudzu_claude`,
`kudzu_antigravity`, `kudzu_app_logs` for Oh My Pi; no stream was found for pi)
and the 166 open GitHub issues. Agent streams record mostly harness noise
(network, auth, compaction). The Codex tool output was the one place that
showed HATOS failures, by keyword match (counts are approximate):

- Syscall and path gaps found by running Firefox, tracked by hand
  (#455, #469, #470; ~184 `ENOSYS`, ~154 `not implemented` hits). The
  aarch64 kernel is silent on ENOSYS by design (`smoke-rust-enosys.py`
  asserts zero UART lines) and keeps no counters. The x86-64 kernel has an
  opt-in gap log (`hatos.syscall-log=1`, K8) with known holes (#455).
- User faults (SIGSEGV at address 0 in libxul, #487, #482) known only from
  `status=139` plus hand-copied fault PCs; the gap tool misses SIGSEGV lines
  and truncated serial lines (#483).
- Init death with no cause (`Attempted to kill init!`) on Linux-fallback runs.
- Intermittent hangs found after the fact by perf sampling (#382, ~1 in 9
  boots; #480 startup timeouts under load).
- Screen liveness guessed from pixel statistics ("blank screen?").
- x86 panic handlers that are `loop {}` (`kernel/crates/hatos-kernel/src/main.rs`,
  `x86_64/main.rs`); the minipc has no serial, so a panic there leaves nothing.
- Input loss with no layer attribution (#428 lost Shift, #489 queue drops).
- Silent-wrong behaviour: syscall stubs that return success (#77).
- Kernel concurrency and memory faults (#39, #50, #21, #23) with no lock,
  heap or scheduler visibility.
- Userland: only `hatos-compositor` and `hatos-ui` use `hatos-otel`; a few
  crates use `tracing` (`hatos-ff-search`) or `log` (`hatos-rg`); ~157 files
  use ad-hoc `println!`-style output; no crate installs a panic hook.

## Goals

1. **Panics and faults always leave a record.** Kernel panics on aarch64 and
   x86-64 produce a structured record (message, location, backtrace, CPU and
   task state, recent events) that is shown on screen (framebuffer) on the
   minipc, written to the serial console where one exists, and sent over the
   network to Kudzu. Userland panics and fatal signals do the same.
2. **A kernel event channel.** The `no_std` kernel emits structured events
   (faults, panics, stalls, OOM, lock warnings, gap lines) into a bounded
   ring. A userspace drainer ships them to o2. The kernel does not run
   OpenTelemetry itself.
3. **Both kernels, one record format.** The Linux fallback is covered by the
   userland layer and by what Linux already exposes; the Rust kernel gets the
   event ring. Records use one schema so queries work on either.
4. **Syscall visibility.** Per-syscall counters keyed by number and outcome on
   both Rust kernels, always on, with stubs that return success marked as
   such. The K8 gap log is generalised into this (option lines for
   `setsockopt`, `ioctl`, `fcntl`, `prctl`; missing `/proc`, `/sys`, `/dev`
   paths; fault lines; non-UTF-8 paths; a visible, not silent, cap).
5. **Stall detection.** A watchdog notices a service start, child spawn or
   first frame that exceeds its budget and records stacks, task states and
   the last syscalls. Per-service readiness and first-frame spans exist on
   every boot.
6. **Kernel gauges.** Lock wait and hold times, the IRQ-off high-water mark,
   heap and frame watermarks, OOM-kill reasons, and a scheduler task-state
   dump.
7. **Input and display attribution.** Per-layer event and drop counters (USB
   report, input queue, evdev, compositor, client) and a trace ID that follows
   an input event through the layers.
8. **Test runs report themselves.** Every smoke and bench run uploads a
   structured result and, on failure, a flight-recorder bundle (boot log,
   events, counters) to o2, labelled with the commit.
9. **Userland coverage.** Every HATOS binary initialises one shared layer
   (`hatos-obs`) that provides structured logs, spans, error events and a
   panic hook, with standard fields.

## Non-goals

- Shipping telemetry endpoints, OpenObserve, or any of this enabled by default
  in a release image (carried over from the OTel design: development-launch
  option only). Always-on in-kernel counters and the in-RAM ring are allowed
  because they export nothing without an endpoint.
- Third-party code: Firefox, COSMIC and Rack payload binaries, the pinned
  upstream `linux/` submodule. Their failures are observed through the kernel
  (faults, syscalls) and the journal, not instrumented in source.
- Pixel-to-photon latency; hosted cloud services; a debugger (#10).
- A new log backend on Kudzu. o2 and the existing `hatos-logd` stay.

## Anti-goals

- Instrumentation that perturbs the failures it should observe, for example
  logging inside a lock held on the failing path, or a UART line per syscall
  (see `smoke-rust-enosys.py`).
- Instrumentation that blocks boot, input or rendering when Kudzu is down.
  Export drops data under pressure and never waits.
- Leaking user content: no typed text, note text, file names or contents in
  span names, attributes or log bodies (unchanged from the OTel design).
  Fault records carry addresses and binary names, not memory contents.
- A record format only one kernel can produce.
- A panic screen whose artwork needs an allocator, a decoder, a file read or
  any state that could itself fail while panicking.

## Constraints

- AGENTS.md rules apply: Rust only, no C in the guest, documentation and
  tests in the same commit, `just check` and relevant smoke tests, topic
  branches and PRs, SonarCloud gate (80% coverage on new lines).
- `kernel/` is `no_std`. Shared kernel logic that can be host-tested lives in
  `kernel-core` (which already has `fault.rs`, `gap_log.rs`, `ring.rs`,
  `procfs.rs`, `lock.rs`); the event ring and record encoder go there.
- Userland services (`hatos-ui`, `hatos-compositor`) are synchronous poll
  loops and must not gain an async runtime; export stays on a background
  thread with a bounded queue (existing `hatos-otel` rule).
- Telemetry overhead budget from the OTel design (within 2% on typing and
  app-switch medians) still applies; the new kernel counters must be cheap
  enough to keep that true.
- The minipc has no serial and a Flint HDMI capture; the Pi has UART and an
  ESP32-S3 HID injector; QEMU has serial and QMP.
- The A/B boot selector limits the kernel command line to 192 bytes; new
  options must be few and short, or read from a file.

## Approaches considered

1. **Wire up crate by crate.** Cheap, but conventions diverge per crate and
   the kernel stays dark. Rejected.
2. **Test-harness only** (scrape serial and screenshots into o2). No code
   changes, but the minipc has no serial and the harness cannot see kernel
   or app decisions. Rejected as the main approach; the harness upload in
   phase 5 is part of the chosen one.
3. **One foundation plus a kernel event channel and crash capture
   (chosen by the owner, 2026-12-16).** A shared `hatos-obs` crate for
   userland, a kernel event ring and counters exported through a userspace
   drainer, and a panic/fault record path that reaches the screen and the
   network.

Owner decision on the panic network path (2026-12-16): **a dedicated panic
transmitter for `igc` (mini PC) and `virtio_net` (QEMU), from phase 1**, not a
best-effort send through the normal stack. Each of those drivers gets a
lock-free, preallocated "send one frame now" routine that the panic handler
calls after stopping other CPUs. The Pi's `smsc95xx` gets no dedicated
transmitter in this project: on the Pi a panic reaches serial and the screen,
plus a best-effort send through the normal stack without waiting on any lock.
Kudzu's address, MAC or gateway handling and port must be known to the panic
path without the stack (for example resolved and cached while the system is
healthy, and configured through a short kernel option or a boot file; the
192-byte command-line limit applies).

**Where the panic path learns the Kudzu address (owner decision, 2026-12-17):**
the DHCP option is the primary source, with the kernel command-line option as
the fallback, and a small persistent config file as a third source.

- **DHCP option.** The DHCP server hands out a private-use option (224 to 254,
  number chosen by the builder and documented) or vendor option 43 carrying
  Kudzu's IPv4 address and the panic UDP port. The kernel's existing DHCP
  client reads it when the lease completes.
- **Kernel command-line option** (short, for example `hatos.panic=IP:PORT`,
  within the 192-byte limit). Used by the QEMU launch recipes (default
  `10.0.2.2`, as the journal forwarder already does) and as an override.
- **Config file on the persistent volume** (planned path
  `/etc/hatos/panic-target`, plain `key=value` text, root-owned, no secrets;
  builder to confirm the path with the storage layout). It exists for
  machines where neither of the others is practical, such as a minipc on a
  network whose DHCP server cannot carry custom options. The kernel cannot
  read files while panicking, so a userland service (the drainer) reads it
  after the data volume mounts and passes the values to the kernel through a
  write-only `/proc/hatos/` control file; the kernel validates and caches
  them. The same service may write back the last good target it learned from
  DHCP, so a later boot with no DHCP option still has an address.
- **Precedence (designer's call):** explicit command-line option, then the
  config file, then the DHCP option, then none. Explicit settings beat
  discovered ones, and the file is specific to one machine.
- **Timing:** the command line and DHCP values are available from early boot.
  The file value arrives only after storage and the drainer start, so a panic
  before then uses whatever the first two sources provided. If no source
  gave an address, the panic still reaches serial and the screen, and a
  "no panic target" event is recorded so a mis-set network is visible.
- **Gateway MAC:** resolved (ARP) and cached in the kernel while the system is
  healthy, refreshed on lease renewal, so the panic path never waits on ARP.

Owner decision on the minipc panic record: **network plus on-screen panic**.
The record is drawn on the framebuffer (visible in the Flint capture) and sent
to Kudzu over the network. A reserved-NVMe-area or warm-reboot-RAM store was
not chosen. Consequence to design for: a panic before the NIC is up, or one
that kills the network stack, reaches only the screen; the on-screen record
must therefore be self-contained and complete enough to read from a capture.

## Design

### Record format

A small, versioned, schema shared by both kernels and userland, defined in a
host-testable crate (planned home: `kernel-core`, re-exported to userland).
Fields common to every record: schema version, monotonic and wall time when
known, board, kernel, commit, run kind, boot ID, kind (`panic`, `fault`,
`stall`, `oom`, `gap`, `log`, ...), severity, pid, tid, comm, CPU, and a
kind-specific body. Encoded compactly (key=value text lines or a small binary
form; builder's choice, see below) so it can be written to a UART, drawn on
screen, and sent in one datagram.

### Kernel (`no_std`)

- **Event ring.** A fixed-capacity, lock-light, drop-oldest ring in `.bss`
  (no allocation on the panic path), written from any context including
  fault and panic handlers. It doubles as the flight recorder.
- **Panic handler** on aarch64 and x86-64 (replacing `loop {}`): stop other
  CPUs, write the record to serial, draw it on the framebuffer when one is
  initialised, push it to the network path if the NIC is up, then halt.
  Backtraces use frame-pointer unwinding (builder to confirm the toolchain
  and `-C force-frame-pointers` cost) with symbolisation on Kudzu from the
  build's symbol file, not in the kernel.
- **Fault records** at the point user faults are delivered as signals
  (SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGTRAP): pid, comm, PC, fault address,
  registers, the mapping and file offset containing the PC, and the last N
  syscalls of the task.
- **Counters** exposed as `/proc/hatos/*` (syscalls, faults, heap, locks,
  scheduler, input queues), read by the drainer. Syscall counters generalise
  K8; the opt-in log remains for ad hoc runs.
- **Watchdog**: per-service and per-spawn deadlines (from PID 1's readiness
  notifications) trigger a stall record.

### Userland

- **`hatos-obs`** (new library crate): `init("service-name")` sets up
  `tracing` with a journal layer, an OTel layer that reuses `hatos-otel`'s
  transport, a panic hook that records message, location and backtrace, and
  standard resource fields. Existing `hatos-otel` span and metric calls stay;
  `hatos-obs` wraps them.
- **Drainer**: a new small service reads the kernel ring and `/proc/hatos/*`
  and forwards records and counters through the existing collector socket
  (`/run/hatos-otlp.sock`) to Kudzu. If the collector is absent, records stay
  in the journal.
- **Error events**: a helper turns returned errors at service and IPC
  boundaries into events (kind, source crate, error chain) so failures that
  are handled still leave a trace.
- **Per-crate sweep** (last): replace `println!`/`eprintln!` diagnostics with
  `tracing` events, add spans at boundaries, and add tests for new paths.

### Network and screen path

- Normal events go to Kudzu through the existing OTLP route. The panic path
  cannot use it: it sends one self-contained datagram per record (a small UDP
  frame, wire format left to the builder) through the dedicated `igc` and
  `virtio_net` panic transmitters, to a receiver in `hatos-otel-gateway` or
  `hatos-logd` that converts it into a `hatos_events` record. Kudzu accepts them in the existing gateway and writes to a
  new `hatos_events` stream in o2.
- On-screen panic: a minimal renderer in the kernel (the kernel already has
  `font.rs`, `text_console.rs`, `gop.rs`) draws the record at full contrast;
  it must not allocate or depend on the compositor.
- **Panic screen look (owner decision, 2026-12-16):** based on the HATOS hat
  logo, `assets/hatos-hat.svg` (the cap with a shell prompt; six flat colours
  on a 256x256 viewBox). The kernel cannot render SVG at runtime, so a build
  step converts the SVG into a static palette-indexed bitmap embedded in the
  kernel image (generated by a script or `build.rs`; the SVG stays the single
  editable source, as `docs/uboot-network.md` already treats it). The
  panic screen shows the hat at the top, a clear "HATOS kernel panic" title,
  then the record in a monospaced block, laid out for the 1024x768 RGB565
  display and for the 1920x1080 mini PC framebuffer so a Flint capture is
  legible. The logo is decoration only: if the framebuffer is missing or in an
  unexpected format, the text record is still written, and the logo draw can
  never itself fail the panic path. The same hat-based frame is reused for
  userland fatal-error screens where the compositor has to show one.

### Kudzu side

- New o2 streams (`hatos_events`, `hatos_counters`, `hatos_test_runs`) and
  saved queries and dashboards in `config/openobserve/`.
- A symbolisation helper that turns raw backtraces into function names using
  the build's symbols.
- The existing `hatos` MCP gains search over the new streams so agents can
  read failures directly.
- `hatos-collector` skill and `docs/telemetry.md`, `docs/services.md`,
  `docs/testing.md` document how to query.

### Test harness

- `smoke-*` and `bench-*` recipes emit one structured result record
  (pass/fail, stage reached, duration, commit, board, kernel) and upload the
  flight-recorder bundle on failure. `scripts/firefox_gaps*.py` read the new
  structured fault and gap records instead of parsing serial text.

## Phases

1. **Foundation and crash capture.** Record format, `kernel-core` event ring,
   panic handlers on both kernels, on-screen and serial output, the `igc` and
   `virtio_net` panic transmitters and Kudzu receiver,
   `hatos-obs` crate with panic hook, drainer, o2 streams, symbolisation.
2. **Syscall and gap counters** on both Rust kernels (generalise K8, mark
   stubs, make the cap visible, fault lines).
3. **Stall watchdog, readiness spans, lock and memory gauges.**
4. **Input and display attribution.**
5. **Test result and flight-recorder upload** from smoke and bench runs.
6. **Per-crate userland sweep** by priority (services first: `hatos-init`,
   `hatos-sshd`, `hatos-net`, `hatos-mount`; then GUI; then tools).

Each phase is an independent PR with its own docs and tests. Phase 1 is
the prerequisite for all others.

## Verification

- Host unit tests for the record format, ring (overflow, wraparound,
  reentrancy), encoder and symbolisation helper, to meet the SonarCloud gate.
- QEMU smoke tests that force a kernel panic, a user fault, an OOM and a
  stall on both kernels, and assert the record appears on serial and in o2.
- A physical-hardware check on the minipc: force a panic and confirm the
  record is readable in the Flint capture and arrives at Kudzu.
- The existing overhead benchmark stays within the 2% budget with the
  counters compiled in.

## Designer's calls (from the builder check, 2026-12-16)

These were settled without the owner because a sensible builder could decide
them and a different answer would not change what gets built. Review and
correct them.

- **Kudzu components are in scope.** `crates/hatos-otel-gateway`,
  `crates/hatos-otel-collector`, `crates/hatos-logd`, `scripts/install-telemetry.sh`
  and `config/openobserve/` are in this repository and may be changed. Phase 1
  still ships a stand-in receiver for tests so CI does not need Kudzu.
- **"Both kernels" means the aarch64 and x86-64 Rust kernels** for the event
  ring, counters, panic and fault records, and for the forced-failure smoke
  tests. The Linux fallback is covered by the userland layer only. The drainer
  and smoke assertions treat the ring and `/proc/hatos/*` as absent on Linux
  without failing. Linux pstore or `dmesg` capture is out of scope; the Linux
  kernel's own oops text still reaches the journal where it does today.
- **Early boot.** The ring exists from the first instruction after the
  allocator-free setup. PID 1 starts the drainer first among services; the
  drainer replays the whole ring on start, so early events are not lost once
  userland runs. Before PID 1, or if userland never starts, a panic or stall
  still reaches serial and the screen, and the network where the NIC is up.
- **Pi and aarch64 panic screen.** Drawn wherever the kernel already has a
  framebuffer (Pi HDMI, QEMU `ramfb`); skipped, with serial only, when none
  is initialised. Pixel formats in scope: RGB565 (Pi, QEMU) and 32-bit
  GOP/BGRX (mini PC). The record stays on screen until power-off.
- **Backtraces.** First cut records PC, LR/frame pointer chain where valid,
  and a bounded raw stack dump, symbolised on Kudzu. Kernel-wide
  `-C force-frame-pointers` is enabled only if the overhead benchmark stays
  inside the 2% budget; otherwise the first cut ships without it.
- **Symbols.** Each kernel build writes its build ID and symbol file under
  `build/`, the record carries the build ID (so dirty trees are
  distinguishable), and the run upload sends the symbol file to Kudzu.
  Symbol archival beyond that (CI artifacts) is not in scope.
- **Phase 6 is several PRs**, one per group of crates, tracked as separate
  GitHub issues. Phases 1 to 5 are one PR each, or more if a phase is large.
- **`hatos-obs` lives in `crates/hatos-obs`.**

## Left to the builder

- Wire encoding (text lines versus binary), within the datagram-size and
  no-allocation constraints.
- Backtrace method and symbolisation details.
- Panic-screen layout details (colours, bitmap scaling, text size per
  resolution), and whether the bitmap is built by `build.rs` or a checked-in
  generated file with a freshness check.
- Exact `tracing` layer composition and field names in `hatos-obs`.
- Counter storage layout, and which locks and gauges to cover first in
  phase 3.
- The priority order of the phase 6 sweep.

## Open items

- No pi (agent harness) stream was found in o2; whether it logs elsewhere is
  not established. Not blocking.
- The agent streams do not retain Claude tool output, so the evidence is
  Codex-biased. Not blocking.
