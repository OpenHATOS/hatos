# Full observability implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every kernel panic, user fault, stall and userland error in HATOS-written code reaches o2 on Kudzu with commit, board, kernel and run labels, and every kernel panic is also readable on screen.

**Architecture:** A versioned text record format and a lock-free event ring live in the host-testable `kernel-core` crate. Each Rust kernel (aarch64, x86-64) emits records into the ring and, on panic, to serial, the framebuffer (hat-logo panic screen) and, on `igc` and `virtio_net`, one UDP datagram. A userland drainer (`hatos-obsd`) ships ring events and `/proc/hatos/*` counters through the existing OTLP collector; `hatos-obs` gives every userland binary logs, spans, error events and a panic hook. `hatos-otel-gateway` on Kudzu turns panic datagrams and events into o2 streams.

**Tech Stack:** Rust 2024 (`no_std` kernel, `kernel-core`, `smoltcp`), `tracing`, `hatos-otel` (OpenTelemetry), OpenObserve, `just`, Python smoke scripts, QEMU.

**Spec:** `docs/superpowers/specs/2026-12-16-full-observability-design.md`

## Global Constraints

- AGENTS.md: Rust only in the guest, no C; docs, tests and config change in the same commit; run `just check` and the relevant smoke recipes before each PR; topic branch plus PR, never push to `main`; each PR description lists affected wiki pages (or "none").
- SonarCloud gate per PR: at least 80% coverage on new lines, at most 3% duplication. Logic goes in `kernel-core` or a userland crate so host tests cover it.
- `kernel/` is `no_std`; the panic path must not allocate, take a blocking lock, read a file or depend on the compositor.
- Kernel command line is limited to 192 bytes on the A/B boot selector: new options are `hatos.panic=IP:PORT` only.
- `hatos-ui` and `hatos-compositor` stay synchronous; export runs on a background thread with a bounded queue that drops, never blocks.
- No user content in log bodies, span names or attributes (typed text, note text, file names or contents). Fault records carry addresses and binary names only.
- Overhead budget: typing and app-switch medians within 2% of the same build without telemetry (existing `just bench-*`).
- Panic target precedence: command-line option, then `/etc/hatos/panic-target`, then DHCP option, then none.
- Panic network send exists only for `igc` and `virtio_net`; the Pi (`smsc95xx`) uses serial, screen and a best-effort send that waits on no lock.
- Both Rust kernels (aarch64, x86-64) are in scope; the Linux fallback gets the userland layer only and must not fail where `/proc/hatos/*` is absent.
- Telemetry stays a development-launch option; release images contain no endpoint.

## Review Focus

Each line has a test in the named task.

1. Re-entrant panic: a panic inside the panic path, or on a CPU holding the scheduler or allocator lock, must not deadlock. A second panic prints one minimal line and halts. (Task 5)
2. Torn ring record: a CPU panics while another is mid-push; the reader must skip the partial slot, not emit garbage. (Task 2)
3. Framebuffer missing, odd pitch or unexpected pixel format at panic: the text record still goes to serial and nothing faults. (Task 4)
4. Control characters, non-UTF-8 bytes or over-long values in `comm` and paths must not break line framing on the UART or the UDP datagram; oversize records truncate with a visible marker. (Task 1)
5. Kudzu unreachable, no panic target, or gateway MAC not cached: the panic still halts within a bounded time (no unbounded spin on a full TX ring). (Task 7)
6. A hostile or oversized datagram sent to the Kudzu panic receiver is rejected without crashing the gateway or filling disk. (Task 9)

## File Structure

| Path | Responsibility |
|---|---|
| `kernel/crates/kernel-core/src/obs/mod.rs` | Re-exports the observability modules. |
| `kernel/crates/kernel-core/src/obs/record.rs` | Record types, text encoder and decoder. |
| `kernel/crates/kernel-core/src/obs/evring.rs` | Lock-free drop-oldest event ring. |
| `kernel/crates/kernel-core/src/obs/target.rs` | Panic target parsing and precedence. |
| `kernel/crates/kernel-core/src/obs/frame.rs` | Allocation-free Ethernet/IPv4/UDP frame builder. |
| `kernel/crates/kernel-core/src/obs/screen.rs` | Panic-screen layout over a `PixelSink`. |
| `kernel/crates/kernel-core/src/obs/logo_data.rs` | Generated hat bitmap (checked in). |
| `scripts/gen-panic-logo.py` | Rasterizes `assets/hatos-hat.svg` into `logo_data.rs`. |
| `kernel/crates/hatos-kernel/src/obs.rs` | aarch64 glue: static ring, panic handler, `/proc/hatos/*`. |
| `kernel/crates/hatos-kernel/src/x86_64/obs.rs` | x86-64 glue: same, plus panic transmitters and cached target. |
| `crates/hatos-obs/` | Userland library: `init`, error events, panic hook. |
| `crates/hatos-obsd/` | Drainer service. |
| `config/units/obsd.service` | PID 1 unit for the drainer. |
| `crates/hatos-otel-gateway/src/panic_rx.rs` | Kudzu receiver for panic datagrams and events. |
| `scripts/hatos_symbolize.py` | Turns raw backtraces into function names. |
| `docs/observability.md` | Operator guide: streams, queries, record format, panic screen. |

---

# Phase 1: Foundation and crash capture

### Task 1: Record format

**Files:**
- Create: `kernel/crates/kernel-core/src/obs/mod.rs`, `kernel/crates/kernel-core/src/obs/record.rs`
- Modify: `kernel/crates/kernel-core/src/lib.rs` (add `pub mod obs;`)

**Interfaces:**
- Produces:
  - `pub const SCHEMA_VERSION: u8 = 1;` `pub const MAX_RECORD: usize = 1200;` (fits one Ethernet-frame datagram).
  - `pub enum Kind { Panic, Fault, Stall, Oom, Gap, Log }` and `pub enum Severity { Debug, Info, Warn, Error, Fatal }`, both with `as_str()` and `parse(&str) -> Option<Self>`.
  - `pub struct Record<'a> { pub kind: Kind, pub severity: Severity, pub cpu: u8, pub pid: u32, pub tid: u32, pub mono_ns: u64, pub comm: &'a [u8], pub body: &'a [u8] }`.
  - `pub fn encode(rec: &Record<'_>, out: &mut [u8]) -> usize` writes `HATOS1 kind=… sev=… cpu=… pid=… tid=… t=… comm=…` as the first line, then the body lines; returns bytes written, never more than `out.len()` or `MAX_RECORD`; ends with `\n...truncated\n` when it had to cut.
  - `pub fn decode(buf: &[u8]) -> Result<DecodedRecord, DecodeError>` where `DecodedRecord` owns its strings (alloc-using, host and userland only).
- Wire format: UTF-8 text lines. Bytes outside printable ASCII in `comm` and body values are written as `\xNN`, so no value contains a raw `\n`, `\r` or NUL.

- [ ] **Step 1: Write failing tests** in `record.rs`: `encode_decode_roundtrip`, `comm_with_newline_is_escaped` (comm `b"a\nb\x00\xff"` encodes to `a\x0ab\x00\xff` with no raw control bytes), `oversize_body_truncates_with_marker` (4000-byte body → length ≤ `MAX_RECORD`, output ends with `...truncated\n`), `decode_rejects_unknown_schema` (`HATOS9` → `DecodeError::Schema`), `decode_rejects_garbage`.
- [ ] **Step 2:** Run `cd kernel && cargo test -p kernel-core obs::record` — expect compile failure (module missing).
- [ ] **Step 3:** Implement the signatures above. The encoder must not allocate (fixed `out` slice, manual writer).
- [ ] **Step 4:** Run the same command — expect PASS.
- [ ] **Step 5:** Commit: `feat(kernel-core): add observability record format`.

### Task 2: Lock-free event ring

**Files:**
- Create: `kernel/crates/kernel-core/src/obs/evring.rs`

**Interfaces:**
- Consumes: `MAX_RECORD` from Task 1.
- Produces:
  - `pub const SLOT: usize = 256;` (records longer than `SLOT` are stored truncated with the Task 1 marker; the full record goes to serial and screen on panic).
  - `pub struct EventRing<const N: usize>` with `pub const fn new() -> Self` (all state in the struct so it can be a `static`; no allocation).
  - `pub fn push(&self, bytes: &[u8]) -> u64` returns the sequence number; safe from any context including fault and panic handlers; drops the oldest when full.
  - `pub fn read(&self, seq: u64, out: &mut [u8; SLOT]) -> ReadResult` where `pub enum ReadResult { Ok(usize), Lost, NotYet }`; a slot being written (torn) reads as `NotYet`, an overwritten one as `Lost`.
  - `pub fn head(&self) -> u64` next sequence to be written.

- [ ] **Step 1: Write failing tests**: `push_then_read_in_order`, `overflow_drops_oldest_and_reports_lost`, `torn_slot_reads_not_yet` (simulate a writer that claimed a slot but has not published), `concurrent_push_loses_no_published_record` (4 host threads × 1000 pushes into a ring of 64: every `Ok` read is a record some thread pushed, none corrupted), `empty_read_not_yet`.
- [ ] **Step 2:** Run `cd kernel && cargo test -p kernel-core obs::evring` — expect compile failure.
- [ ] **Step 3:** Implement with per-slot sequence stamps (seqlock): writer bumps stamp odd, copies, stamps even. Use `core::sync::atomic` only; no `std`.
- [ ] **Step 4:** Run — expect PASS.
- [ ] **Step 5:** Commit: `feat(kernel-core): add lock-free event ring`.

### Task 3: Panic target parsing

**Files:**
- Create: `kernel/crates/kernel-core/src/obs/target.rs`

**Interfaces:**
- Produces:
  - `pub struct PanicTarget { pub ip: [u8; 4], pub port: u16 }`.
  - `pub fn from_cmdline(cmdline: &str) -> Option<PanicTarget>` (`hatos.panic=192.168.1.199:6600`).
  - `pub fn from_file(text: &str) -> Option<PanicTarget>` (`key=value` lines: `ip=…`, `port=…`; comments with `#`).
  - `pub fn from_dhcp_option(data: &[u8]) -> Option<PanicTarget>` (6 bytes: IPv4 then big-endian port).
  - `pub fn resolve(cmdline: Option<PanicTarget>, file: Option<PanicTarget>, dhcp: Option<PanicTarget>) -> Option<PanicTarget>` returns the first present in that order.
  - `pub const DHCP_OPTION: u8 = 224;` (private-use; documented in `docs/observability.md`).

- [ ] **Step 1: Write failing tests**: `cmdline_parses_ip_port`, `cmdline_rejects_port_zero_and_bad_octets`, `file_ignores_comments_and_unknown_keys`, `dhcp_option_needs_exactly_six_bytes`, `precedence_cmdline_then_file_then_dhcp`, `resolve_none_when_all_absent`.
- [ ] **Step 2:** Run `cd kernel && cargo test -p kernel-core obs::target` — expect FAIL.
- [ ] **Step 3:** Implement; no allocation.
- [ ] **Step 4:** Run — expect PASS.
- [ ] **Step 5:** Commit: `feat(kernel-core): add panic target sources and precedence`.

### Task 4: Panic-screen layout and hat bitmap

**Files:**
- Create: `scripts/gen-panic-logo.py`, `kernel/crates/kernel-core/src/obs/logo_data.rs` (generated), `kernel/crates/kernel-core/src/obs/screen.rs`
- Modify: `justfile` (add `gen-panic-logo` and `check-panic-logo`; add the latter to `check`)

**Interfaces:**
- Produces:
  - Generated `pub const LOGO_W: usize`, `pub const LOGO_H: usize`, `pub static LOGO: [u8; LOGO_W * LOGO_H]` (palette index, 0 = transparent), `pub const PALETTE: [u32; N]` (0xRRGGBB from the SVG's six colours).
  - `pub trait PixelSink { fn size(&self) -> (u32, u32); fn put(&mut self, x: u32, y: u32, rgb: u32); }`
  - `pub fn draw_panic(sink: &mut impl PixelSink, record_text: &[u8])`: dark background, hat scaled by integer factor to about one fifth of the height and centred at the top, title `HATOS kernel panic`, then the record text in the kernel's `font` glyphs, wrapped to the width, never writing outside `size()`.
- `scripts/gen-panic-logo.py` rasterizes `assets/hatos-hat.svg` with `magick` (a development-time tool, as in `docs/uboot-network.md`), quantizes to the palette, and writes `logo_data.rs`. `just check-panic-logo` regenerates to a temp file and fails if it differs from the checked-in copy.

- [ ] **Step 1: Write failing tests** in `screen.rs`: `draws_inside_bounds_for_1024x768_and_1920x1080` (a `Vec<u32>` sink that panics on an out-of-range `put`), `tiny_sink_does_not_panic` (64×64 sink), `zero_sized_sink_is_a_noop`, `long_record_wraps_and_clips`, `logo_has_transparent_corner_and_opaque_centre`.
- [ ] **Step 2:** Run `cd kernel && cargo test -p kernel-core obs::screen` — expect FAIL.
- [ ] **Step 3:** Write the generator, run `just gen-panic-logo`, commit the output; implement `draw_panic` over `crate::font::{GLYPHS, WIDTH, HEIGHT}`. Pixel format conversion (RGB565 versus BGRX) belongs to the arch `PixelSink`, not here.
- [ ] **Step 4:** Run the tests and `just check-panic-logo` — expect PASS.
- [ ] **Step 5:** Commit: `feat(kernel-core): hat-logo panic screen`.

### Task 5: Panic path core (re-entrancy guard and record assembly)

**Files:**
- Create: `kernel/crates/kernel-core/src/obs/panicpath.rs`

**Interfaces:**
- Consumes: Tasks 1–4.
- Produces:
  - `pub struct PanicState` with `pub const fn new() -> Self` and `pub fn enter(&self) -> Entry` where `pub enum Entry { First, Reentrant }` (atomic, once only).
  - `pub fn build_panic_record(out: &mut [u8], cpu: u8, pid: u32, mono_ns: u64, comm: &[u8], message: &core::fmt::Arguments<'_>, location: Option<(&str, u32)>, frames: &[u64]) -> usize` writes a Task 1 record of kind `Panic` with body lines `msg=`, `loc=file:line`, `bt=0x…`.
  - `pub struct SliceWriter<'a>` implementing `core::fmt::Write` over a byte slice, truncating without error.
- Reentrant panics return a fixed minimal line `HATOS panic: re-entered\n` and the caller halts.

- [ ] **Step 1: Write failing tests**: `second_enter_is_reentrant`, `panic_record_contains_message_location_and_frames`, `message_with_newline_is_escaped`, `record_fits_max_record_with_64_frames`, `slice_writer_truncates_instead_of_erroring`.
- [ ] **Step 2:** Run `cd kernel && cargo test -p kernel-core obs::panicpath` — expect FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run — expect PASS.
- [ ] **Step 5:** Commit: `feat(kernel-core): panic record assembly with re-entrancy guard`.

### Task 6: aarch64 kernel integration

**Files:**
- Create: `kernel/crates/hatos-kernel/src/obs.rs`
- Modify: `kernel/crates/hatos-kernel/src/aarch64_main.rs:359` (panic handler), `kernel/crates/hatos-kernel/src/drivers/fb.rs` (a `PixelSink` over the Pi framebuffer, RGB565), `kernel/crates/hatos-kernel/src/main.rs:34` (the `loop {}` handler), `scripts/` smoke (below), `justfile`

**Interfaces:**
- Consumes: Tasks 1–5.
- Produces: `pub static RING: EventRing<256>`; `pub fn emit(rec: &Record<'_>)` (encode and push, callable from any context); `pub fn panic(info: &PanicInfo<'_>) -> !` (enter guard, other CPUs stopped via the existing SMP stop path, frame-pointer chain walk bounded to 32 frames and stack-range checked, record to serial through `kprintln!`, to the screen if the framebuffer is initialised, to the ring, then `arch::halt_forever()`).
- A `forced-panic` kernel command-line option (`hatos.test=panic`) triggers a deliberate panic after boot, for the smoke test only.

- [ ] **Step 1: Write the failing smoke test** `scripts/smoke-rust-panic.py` (pattern: `scripts/smoke-rust-enosys.py`): boot with `hatos.test=panic`, expect on serial a line starting `HATOS1 kind=panic sev=fatal`, containing `msg=`, `loc=` and at least one `bt=`; then take a QMP screendump and assert the hat region is non-background and the text `HATOS kernel panic` area has more than 200 foreground pixels. Add `just smoke-rust-panic: build-rust-kernel`.
- [ ] **Step 2:** Run `just smoke-rust-panic` — expect FAIL (no record).
- [ ] **Step 3:** Implement the glue. The framebuffer `PixelSink` clamps to the real width, height and pitch and returns without drawing when the framebuffer is uninitialised or the format is unknown. Never allocate in `panic`.
- [ ] **Step 4:** Run `just smoke-rust-panic` and `just check-kernel` — expect PASS.
- [ ] **Step 5:** Commit: `feat(kernel): structured panic record on aarch64`.

### Task 7: x86-64 kernel integration and panic transmitters

**Files:**
- Create: `kernel/crates/kernel-core/src/obs/frame.rs`, `kernel/crates/hatos-kernel/src/x86_64/obs.rs`
- Modify: `kernel/crates/hatos-kernel/src/x86_64/main.rs:16`, `x86_64/entry.rs:730`, `x86_64/igc.rs:197` (add `panic_send`), `x86_64/virtio_net.rs:182` (add `panic_send`), `x86_64/gop.rs` and `x86_64/fb.rs` (a `PixelSink`, 32-bit BGRX, honouring pitch), `net/mod.rs` and `x86_64/ethernet.rs` (cache local MAC/IP, gateway MAC), `justfile`

**Interfaces:**
- Consumes: Tasks 1–6.
- `frame.rs` produces `pub fn build_udp_frame(out: &mut [u8], src_mac: [u8; 6], dst_mac: [u8; 6], src_ip: [u8; 4], dst_ip: [u8; 4], src_port: u16, dst_port: u16, payload: &[u8]) -> Result<usize, FrameError>` with correct IPv4 header checksum and a zero UDP checksum (permitted for IPv4); `FrameError::TooLarge` over 1514 bytes.
- `x86_64/obs.rs` produces `static NET: PanicNet { target, local_mac, local_ip, gateway_mac }` (atomics, preallocated 1514-byte TX buffer), `pub fn set_target(PanicTarget)`, `pub fn set_link(local_mac, local_ip, gateway_mac)`, and the x86 `panic` function mirroring Task 6.
- `panic_send(&mut self, frame: &[u8]) -> bool` on `igc` and `virtio_net`: no lock, no allocation, writes the next TX descriptor of the running ring, rings the doorbell, polls completion for at most 50 ms (bounded), returns whether it was sent. The panic path reaches the driver through a raw pointer registered at driver init.
- The x86 panic order: guard, stop other CPUs, serial, screen, network send (only if target and gateway MAC are known), halt. On the minipc the screen stays up until power-off.

- [ ] **Step 1: Write failing tests** for `frame.rs` in `kernel-core`: `udp_frame_has_valid_ip_checksum` (verify by recomputing over the header), `udp_frame_fields_roundtrip` (parse back MACs, IPs, ports, payload), `too_large_payload_errors`.
- [ ] **Step 2:** Run `cd kernel && cargo test -p kernel-core obs::frame` — expect FAIL.
- [ ] **Step 3:** Implement `frame.rs`, then the x86 glue and both transmitters. Cache gateway MAC from the ARP the stack already performs, refreshed on lease renewal.
- [ ] **Step 4:** Run the `frame.rs` tests — expect PASS.
- [ ] **Step 5:** Add `scripts/smoke-x86-rust-panic.py` and `just smoke-x86-rust-panic` (QEMU with `virtio-net`, `hatos.panic=10.0.2.2:6600` and a host UDP listener started by the script; boot with `hatos.test=panic`). Assert the datagram arrives, decodes via the Python decoder in `scripts/hatos_symbolize.py`, and the screendump shows the panic screen. Add a test that, with no target set, the panic still halts and serial shows the record. Run it — expect PASS.
- [ ] **Step 6:** Commit: `feat(kernel): x86-64 panic record, screen and network transmitters`.

### Task 8: DHCP option and `/proc/hatos/panic-target`

**Files:**
- Modify: `kernel/crates/hatos-kernel/src/net/mod.rs:228-250` (DHCP `Configured` handling), `kernel/crates/hatos-kernel/src/syscall/fs.rs` (procfs write path), `kernel/crates/kernel-core/src/procfs.rs`

**Interfaces:**
- Consumes: Task 3, Task 7 `set_target`.
- Produces: option 224 read from the DHCP reply and passed to `obs::set_target` with source `dhcp`; write-only `/proc/hatos/panic-target` (root only) accepting `ip=…\nport=…\n`, validated through `target::from_file`, applied through `resolve` with the stored cmdline and DHCP values so precedence holds; read-only `/proc/hatos/events` exposing the ring (one record per read, `Lost` reported as an `# lost N` line).
- Investigation first: confirm whether `smoltcp`'s `dhcpv4::Config` exposes unknown options. If it does not, parse option 224 from the raw reply at the Ethernet receive hook and keep the rest of the design unchanged.

- [ ] **Step 1: Write failing tests** in `kernel-core::procfs`/`target`: `procfs_write_applies_precedence` (file value does not override a cmdline value), `procfs_write_rejects_garbage_and_keeps_old_target`.
- [ ] **Step 2:** Run `cd kernel && cargo test -p kernel-core obs::target procfs` — expect FAIL.
- [ ] **Step 3:** Implement. Record a `Log`/`Warn` event `no panic target` once after DHCP completes with no source.
- [ ] **Step 4:** Run tests, then extend `smoke-x86-rust-panic` with a case where the target arrives only by DHCP option (the script runs a tiny DHCP server answering option 224) — expect PASS.
- [ ] **Step 5:** Commit: `feat(kernel): panic target from DHCP option and procfs`.

### Task 9: Kudzu receiver and o2 streams

**Files:**
- Create: `crates/hatos-otel-gateway/src/panic_rx.rs`, `config/openobserve/` saved queries for `hatos_events`
- Modify: `crates/hatos-otel-gateway/src/main.rs`, `scripts/install-telemetry.sh` (open UDP port 6600 on the configured bind address)

**Interfaces:**
- Consumes: record text format from Task 1 (parsed by a copy of the decoder, or `kernel-core` as a dependency with `std`).
- Produces: `pub fn handle_datagram(buf: &[u8], peer: SocketAddr) -> Result<LogRecord, Reject>` and a UDP listener task. Datagrams over 1500 bytes, with a bad magic or schema, or beyond 20 per second per peer are dropped and counted. Accepted ones go to o2 as `hatos_events` with `host_name` from the peer and fields from the record.

- [ ] **Step 1: Write failing tests**: `valid_panic_datagram_becomes_event`, `oversize_datagram_rejected`, `bad_magic_rejected`, `rate_limit_drops_excess_per_peer`, `control_bytes_in_comm_do_not_reach_stream_field_unescaped`.
- [ ] **Step 2:** Run `cargo test -p hatos-otel-gateway panic_rx` — expect FAIL.
- [ ] **Step 3:** Implement; bind to loopback by default and to `HATOS_OTEL_BIND` when set, as the existing gateway does.
- [ ] **Step 4:** Run tests; then run `smoke-x86-rust-panic` against a real gateway instance with `just smoke-telemetry` style ingest check — expect the event in o2.
- [ ] **Step 5:** Commit: `feat(gateway): receive kernel panic datagrams into hatos_events`.

### Task 10: `hatos-obs` userland library

**Files:**
- Create: `crates/hatos-obs/Cargo.toml`, `crates/hatos-obs/src/lib.rs`, `crates/hatos-obs/src/panic_hook.rs`, `crates/hatos-obs/src/error_event.rs`
- Modify: workspace is `crates/*`, so no manifest edit; `docs/creating-crates.md` if it lists crates.

**Interfaces:**
- Consumes: `hatos_otel::{Telemetry, COMMIT, LOCAL_RECEIVER}`.
- Produces:
  - `pub fn init(service: &'static str) -> Guard` sets up `tracing` with a journal layer (stderr lines with level, target, fields), an OTel layer that is a no-op when telemetry is disabled, and the panic hook; dropping the guard flushes.
  - `pub fn report_error(source: &'static str, err: &(dyn std::error::Error + 'static))` emits an `error` event with the source chain, no payload content.
  - `pub fn install_panic_hook(service: &'static str)` records `msg`, `loc`, thread name and `std::backtrace::Backtrace::force_capture()` as an `error` event with kind `panic`, then calls the previous hook.
- Standard fields on every event: `service`, `commit`, `board`, `kernel`, `run`, `boot_id` (read from `/proc/cmdline` and the existing unit environment as `hatos-otel` already does).

- [ ] **Step 1: Write failing tests**: `panic_hook_emits_event_with_location` (run a closure that panics inside `std::panic::catch_unwind` with an in-memory sink), `report_error_includes_source_chain`, `report_error_never_includes_display_of_paths_marked_private` (an error wrapper type `Private<T>` is rendered as `<private>`), `init_without_endpoint_starts_no_exporter_thread`.
- [ ] **Step 2:** Run `cargo test -p hatos-obs` — expect FAIL.
- [ ] **Step 3:** Implement with `tracing` and `tracing-subscriber` (already used in `hatos-ff-search`).
- [ ] **Step 4:** Run — expect PASS; run `just check-userspace`.
- [ ] **Step 5:** Commit: `feat: add hatos-obs userland observability library`.

### Task 11: Drainer service

**Files:**
- Create: `crates/hatos-obsd/` (binary `hatos-obsd`), `config/units/obsd.service`
- Modify: `config/units/multi-user.target` (wants), the image manifests that list binaries (`scripts/linux-guest-manifest.sh` and the Rust-kernel image list; follow how `otel-collector` is listed), `docs/services.md`

**Interfaces:**
- Consumes: Task 8 procfs files, Task 10 `hatos-obs`.
- Produces: unit `kind = "notify"` that starts before other services; on start replays all of `/proc/hatos/events`, then follows; reads `/etc/hatos/panic-target` and writes it to `/proc/hatos/panic-target` when the data volume is mounted; ships events through `LOCAL_RECEIVER`; treats a missing `/proc/hatos/events` (Linux fallback) as normal and exits ready.
- `pub fn parse_events(buf: &str) -> Vec<DecodedRecord>` and `pub fn next_cursor(...)` are the testable units.

- [ ] **Step 1: Write failing tests**: `replays_existing_events_once_then_follows`, `lost_marker_becomes_a_gap_event`, `missing_proc_file_is_not_an_error`, `panic_target_file_written_to_proc_when_valid`, `invalid_target_file_is_logged_not_applied`.
- [ ] **Step 2:** Run `cargo test -p hatos-obsd` — expect FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run tests and `just check-userspace`; boot QEMU (`just smoke-x86-rust-uefi`-style) and confirm `hatosctl status obsd.service` is active — expect PASS.
- [ ] **Step 5:** Commit: `feat: add hatos-obsd kernel event drainer`.

### Task 12: Symbolizer, docs, ADR and phase wrap-up

**Files:**
- Create: `scripts/hatos_symbolize.py`, `docs/observability.md`, ADR via `just adr-new "Kernel event ring and panic transport"`
- Modify: `docs/telemetry.md`, `docs/testing.md`, `docs/commands.md`, `docs/services.md`, `README.md`, `.claude/skills/hatos-collector` (and `.agents` copy), `justfile` (kernel builds write the symbol file and a build ID under `build/`; `check` includes the new tests)

**Interfaces:**
- Produces: `scripts/hatos_symbolize.py RECORD_FILE SYMBOLS_ELF` prints `bt=` frames as `function+offset`; tests in `tests/` using a tiny fixture ELF.
- The build ID is added to every record as `build=`; it is the first 8 bytes of the kernel ELF's GNU build ID or a hash of the image.

- [ ] **Step 1: Write failing tests**: `symbolize_resolves_known_address_in_fixture`, `symbolize_marks_unknown_address`.
- [ ] **Step 2:** Run `python3 -m pytest tests/test_symbolize.py` — expect FAIL.
- [ ] **Step 3:** Implement; write docs describing the record format, option 224, the config file path and precedence, the panic screen, and how to query `hatos_events`. Remove stale statements about silent x86 panics.
- [ ] **Step 4:** Run `just check`, `just smoke-rust-panic`, `just smoke-x86-rust-panic`, `just smoke-telemetry` — expect PASS. Physical check on the minipc: boot an image with the forced-panic option, confirm the panic screen in the Flint capture and the event in o2; record the result in the PR.
- [ ] **Step 5:** Commit and open the Phase 1 PR; the description lists wiki pages to update (observability, telemetry, testing) and, after merge, publishes them.

---

# Phase 2: Syscall and gap counters (both Rust kernels)

### Task 13: Counter store and `/proc/hatos/syscalls`

**Files:** Create `kernel/crates/kernel-core/src/obs/counters.rs`; modify `kernel/crates/hatos-kernel/src/syscall/mod.rs` (dispatch), `x86_64/user.rs` and `x86_64/gap_log.rs`, `kernel-core/src/procfs.rs`.
**Interfaces:** `pub struct SyscallCounters` (static array indexed by number, atomics: `ok`, `err`, `enosys`, `stub`); `pub fn record(&self, nr: u32, outcome: Outcome)`; `pub fn text(&self) -> String` for procfs (`nr name ok err enosys stub`). Stub syscalls found in issue #77 (`fchown`, `fchownat`, `sigaltstack`, TTY ioctls, `faccessat`, futex wake counts) call `record(nr, Outcome::Stub)`.
**Tests:** `counts_each_outcome`, `stub_outcome_listed_separately`, `text_output_is_sorted_and_stable`, and a QEMU smoke `smoke-rust-syscall-counters` that runs a program calling an unimplemented syscall 1000 times and asserts the counter and **zero** UART lines (keeps `smoke-rust-enosys.py` passing).

### Task 14: Generalize K8 gap lines into events

**Files:** Modify `kernel-core/src/gap_log.rs`, `x86_64/gap_log.rs`, `scripts/firefox_gaps.py`, `scripts/firefox_gaps_run.py`, `crates/hatos-gap-line`.
**Interfaces:** Gap lines become `Gap` records through `obs::emit`; add option lines for `setsockopt`, `ioctl`, `fcntl`, `prctl` and non-UTF-8 paths; the per-process 128-key cap emits one `Warn` record `gap cap reached` instead of silent dropping; `kind=fault` lines are replaced by Task 15 fault records.
**Tests:** host tests for each new option class and the cap warning; update `firefox_gaps` tests to read structured records; `just smoke-x86-rust-syscall-log` still passes (#455 closed).

### Task 15: Fault records on both kernels

**Files:** Modify `x86_64/signal.rs:246` (`user_fault`), `arch/exceptions.rs:160`, `sched/mod.rs:1578`, `kernel-core/src/fault.rs`.
**Interfaces:** `pub fn emit_fault(pid, tid, comm, signal, pc, addr, regs: &[u64], maps: &[Mapping<'_>], last_syscalls: &[u16])` in the glue; body lines `sig=`, `pc=`, `addr=`, `map=path+offset`, `regs=`, `sys=`. Last-syscall history is a per-task 16-entry array.
**Tests:** `fault_record_names_mapping_for_pc`, `pc_outside_any_mapping_marked_unmapped`, `history_keeps_last_16`, and smoke `smoke-rust-fault` (a program writing to address 0 on each kernel) asserting a `kind=fault` record with `sig=11`, `addr=0x0` and the program as `comm`; the existing K1 smokes keep passing.

# Phase 3: Stall watchdog, readiness spans and gauges

### Task 16: Readiness and first-frame spans
**Files:** `crates/hatos-init/src/*` (service start, ready notification), `crates/hatos-compositor` (first frame), `crates/hatos-obs`.
**Interfaces:** PID 1 emits `service.start` and `service.ready` spans with `unit` and duration from the notify protocol; the compositor emits `first_frame`. Boot ID and unit names are labels; no user content.
**Tests:** unit tests with a fake clock for span timing; smoke asserts a `service.ready` span for every unit on boot (extend `smoke-services`).

### Task 17: Kernel stall watchdog
**Files:** `kernel/crates/hatos-kernel/src/sched/mod.rs`, `kernel-core/src/obs/watchdog.rs`, `x86_64/obs.rs`, `obs.rs`.
**Interfaces:** `pub struct Deadline { id: u32, budget_ms: u32 }`, `pub fn arm(...)`, `pub fn tick(now_ms)`, and a `Stall` record with every task's state and the last syscalls. Budgets come from PID 1 through `/proc/hatos/watchdog` (spawn 30 s, service ready per unit).
**Tests:** host tests for arm/expire/disarm; smoke injecting a spawn that never completes (covers #382 signature) asserting a `kind=stall` record within budget plus 2 s.

### Task 18: Lock, IRQ-off and memory gauges
**Files:** `kernel-core/src/lock.rs`, `hatos-kernel/src/sync.rs:18-60` (IrqSpinLock), `mm/mod.rs`, `kernel-core/src/oom.rs`.
**Interfaces:** `/proc/hatos/locks` (per named lock: acquisitions, max wait, max hold), `/proc/hatos/heap` (current, high-water, failures), IRQ-off high-water in `/proc/hatos/irq`, and an `Oom` record naming victim and reason. Counters are relaxed atomics; no extra cost when unread beyond the increments.
**Tests:** host tests for the counters; overhead check: `just bench-qemu` within 2%.

# Phase 4: Input and display attribution

### Task 19: Per-layer input counters and trace ID
**Files:** `kernel/crates/hatos-kernel/src/x86_64/xhci.rs`, `drivers/hid.rs`, `drivers/dwc2.rs`, `kernel-core/src/hid.rs`, `crates/hatos-compositor/src/input.rs`.
**Interfaces:** `/proc/hatos/input` with per-stage `received`, `dropped`, `queue_high_water` (USB report, 256-event queue from #489, evdev); the compositor adds `input.dispatch` spans carrying the existing trace ID from `hatos-otel`.
**Tests:** host tests of the queue-drop counter including #489's mixed gamepad and keyboard case; smoke with the HID injector script checks counters match injected events.

### Task 20: Session and compositor journal to o2
**Files:** `crates/hatos-compositor`, `crates/hatos-ui`, `config/units/compositor.service`.
**Interfaces:** both call `hatos_obs::init`; applet and D-Bus failures (#434) emit `error` events.
**Tests:** unit tests for the init path; QEMU smoke asserts events arrive in `hatos_qemu`.

# Phase 5: Test results and flight-recorder upload

### Task 21: Structured result records
**Files:** `scripts/hatos_launch.py`, a new `scripts/obs_result.py`, `justfile` smoke and bench recipes.
**Interfaces:** `obs_result.emit(name, status, stage, duration_s, commit, board, kernel)` posts to the gateway; every `smoke-*` and `bench-*` recipe wraps its script with it so `hatos_test_runs` has one row per run.
**Tests:** pytest for the emitter with a stub receiver; a failing smoke produces a `status=fail` row naming the last stage reached.

### Task 22: Flight-recorder bundle on failure
**Files:** `scripts/obs_result.py`, `scripts/firefox_gaps_run.py`.
**Interfaces:** on failure upload boot log, drained events, `/proc/hatos/*` snapshot and the symbol file to Kudzu under `build/` and as a `hatos_test_runs` attachment reference; symbolized backtraces go with it.
**Tests:** pytest creating a failing fixture run and asserting the bundle contents; a deliberate-failure smoke is excluded from the default suite.

# Phase 6: Per-crate userland sweep

### Task 23: Sweep by group (separate PRs, one issue each)
Groups in order: (a) services `hatos-init`, `hatos-net`, `hatos-mount`, `hatos-sshd`, `hatos-service`, `hatos-syslog`, `hatos-logd`; (b) GUI `hatos-compositor`, `hatos-ui`, `hatos-apps`, `hatos-console`, `hatos-graphics`; (c) tools and utilities (`hatosctl`, `hatos-rack`, `hatos-git`, `hatos-image`, installer, imager); (d) compat (`hatos-pe`, `hatos-win32`, `hatos-winsrv`, `hatos-russh`).
Per crate: call `hatos_obs::init`, replace diagnostic `println!`/`eprintln!` with `tracing` events, add spans at service and IPC boundaries, report handled errors with `report_error`, and add a test that a failing path emits an event. Open one GitHub issue per group and link it from the PR. A lint check (`scripts/check-no-println.py`, advisory first) lists remaining ad hoc output.

---

## Self-review

- **Spec coverage:** goals 1 to 3 and 9 are Tasks 1 to 12 and 23; goal 4 is Tasks 13 to 14; goal 5 is Tasks 16 to 17; goal 6 is Task 18; goal 7 is Tasks 19 to 20; goal 8 is Tasks 21 to 22. Panic screen (hat bitmap) is Task 4 and 6 to 7; DHCP, command-line and file sources are Tasks 3 and 8; symbols and build ID are Task 12; Pi behaviour (no transmitter) is Task 6; Linux fallback tolerance is Task 11.
- **Known unknowns carried into execution:** whether `smoltcp` exposes DHCP option 224 (Task 8 fallback is defined); exact `PixelSink` pitch handling on the Pi framebuffer (Task 6 test covers odd pitch); whether frame pointers can be enabled kernel-wide within the 2% budget (Task 6 ships PC plus bounded frame chain first; enabling `-C force-frame-pointers` is a separate measured change).
- **Phases 2 to 6** list interfaces and tests but not every step; expand each into step-level detail when its phase starts, after Phase 1's interfaces exist.
