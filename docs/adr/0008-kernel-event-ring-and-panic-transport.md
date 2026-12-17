---
number: 8
title: Kernel event ring and panic transport
status: accepted
date: 2026-12-17
---

# Kernel event ring and panic transport

## Context and Problem Statement

Before this decision a panic in either Rust kernel left little or nothing. The x86-64 panic
handlers were `loop {}`, and the mini PC has no serial port, so a panic there was silent. The
kernel had no structured record of faults or other events, and nothing carried kernel events to
OpenObserve ("o2") on Kudzu. The full-observability design
([spec](../superpowers/specs/2026-12-16-full-observability-design.md)) asks that every kernel
panic leave a record on the screen, on serial where one exists, and on the network, and that the
`no_std` kernel can emit events for a userland drainer.

How do the kernels record events and deliver a panic record, given that the panic path must not
allocate, lock or depend on the network stack, and the record must be readable on a 1024x768
screen, a UART and one UDP datagram?

## Decision Drivers

* The panic path must never allocate, take a lock it could wait on forever, or wait on ARP or DHCP.
* One record format for both Rust kernels and userland, readable by people on a screen capture.
* A record must fit one Ethernet-frame datagram.
* Writers include interrupt, fault and panic handlers on any CPU, so the ring cannot block.
* The kernel crates are GPL-2.0-or-later; the Kudzu gateway is MIT OR Apache-2.0 and must decode
  records without linking GPL code.
* The kernel does not run OpenTelemetry; export stays in userland and never blocks boot.
* The A/B boot selector limits the kernel command line to 192 bytes.

## Considered Options

* Ring, text record, dedicated panic transmitters and a userland drainer (chosen)
* Send the panic record through the normal network stack (`smoltcp`), best effort
* Store the panic record on disk or in RAM that survives a warm reboot, and read it after the
  next boot

## Decision Outcome

Chosen option: "Ring, text record, dedicated panic transmitters and a userland drainer", because
it is the only option that reaches the mini PC's screen and Kudzu without depending on any state
the panic may have broken. The parts are:

* **Event ring.** `kernel_core::obs::evring::EventRing` is a fixed `static` (256 slots of
  256 bytes) with a per-slot seqlock. `push` never allocates, never locks and never waits: when the
  ring is full the oldest record is overwritten, and a writer that finds its slot still being
  written by another drops its own record and marks the slot. Readers see such losses as
  `# lost N`. The ring is the kernel's flight recorder and is read through `/proc/hatos/events`.
* **Versioned text record.** `HATOS1 kind=.. sev=.. cpu=.. pid=.. tid=.. t=.. comm=..` then
  `key=value` body lines, at most 1200 bytes, non-printable bytes escaped as `\xNN`, and a visible
  `...truncated` marker when cut. Text was chosen over a binary form so the same bytes can be
  drawn on screen, written to a UART and sent in a datagram. The `1` is the schema version. A
  panic record carries `msg=`, `loc=`, `build=` (the image's build ID) and `bt=` lines.
* **Dedicated panic transmitters** for `virtio_net` (QEMU) and `igc` (mini PC) only. Each driver
  keeps a preallocated buffer and a polled "send one frame now" routine. The panic handler stops
  the other CPUs, writes serial, the ring and the screen, then builds one Ethernet/IPv4/UDP frame
  from values cached while the system was healthy (target, MAC, address, gateway, next-hop MAC)
  and sends it once, with a bounded wait. The Pi's `smsc95xx` gets no transmitter: a Pi panic
  reaches serial and the screen only.
* **Target sources and precedence.** The panic target comes from `hatos.panic=IP:PORT` on the
  command line, then a panic-target file (`/etc/local/hatos/panic-target` on the data volume, else
  `/etc/hatos/panic-target` in the image) written to `/proc/hatos/panic-target` by the drainer,
  then DHCP private option 224 (IPv4 address and port). Explicit settings beat discovered ones.
* **Permissive codec crate.** The record encoder and decoder live in `crates/hatos-obs-record`
  (MIT OR Apache-2.0, `no_std`, no dependencies). `kernel-core` re-exports it as
  `kernel_core::obs::record`, and the Kudzu gateway depends on it directly, so the gateway does not
  link GPL kernel code.
* **Userland drainer.** `hatos-obsd` (`obsd.service`, required by `multi-user.target` and the x86
  COSMIC `cosmic-probe.target`) replays and follows `/proc/hatos/events` and ships records
  through the guest OTLP collector, falling back to the journal. Panic datagrams go to a UDP receiver in `hatos-otel-gateway` on Kudzu, which writes the `hatos_events` stream.

### Consequences

* Good, because a panic on the mini PC is designed to be visible on its screen (and so in the
  Flint HDMI capture) and, with a target and a working NIC, to arrive on Kudzu, even when the
  network stack or another CPU holds a lock. This is tested in QEMU only; the mini PC screen and
  its I225/I226 datagram are not yet verified on the hardware.
* Good, because the record is plain text: smoke tests, the screen, the gateway and
  `scripts/hatos_symbolize.py` read the same bytes.
* Good, because the gateway's licence stays permissive.
* Bad, because each new NIC driver needs its own panic transmitter before it can send panic
  datagrams; only VirtIO net and igc have one, and the igc path is verified only on QEMU's 82576.
* Bad, because the frame is sent once with no acknowledgement or retry, and a panic before the
  first DHCP lease or ARP learning has no next hop and no datagram.
* Bad, because ring slots are 256 bytes: the ring copy of a panic record is cut, and only the
  serial, screen and datagram copies are complete.
* Bad, because drained ring records and panic datagrams reach o2 by two routes and land in two
  streams (the default OTLP logs stream with `service_name=hatos-obsd`, and `hatos_events`), see
  [observability](../observability.md#where-records-land-in-openobserve).
* Neutral, because the text format costs more bytes than a binary one; 1200 bytes still holds a
  panic record with a short message and the full 32-frame walk.

### Confirmation

* Host tests in `kernel-core` (`cargo test -p kernel-core obs::`) and `hatos-obs-record` cover the
  codec, the ring (overflow, wraparound, concurrent writers), the panic record, target parsing,
  the frame builder and the screen layout.
* `just smoke-rust-panic` and `just smoke-x86-rust-panic` force a panic in QEMU and check the
  serial record, the build ID, the panic screen and, on x86-64, one datagram per run for VirtIO
  net, igb and a target from DHCP option 224.
* `cargo test -p hatos-otel-gateway` and `cargo test -p hatos-obsd` cover the receiver and the
  drainer.

## Pros and Cons of the Options

### Ring, text record, dedicated panic transmitters and a userland drainer

* Good, because nothing on the panic path waits on a lock, an allocation or the network stack.
* Good, because the ring doubles as a flight recorder that the drainer replays after boot.
* Bad, because it adds driver-specific code to every NIC that should send panic datagrams.

### Send the panic record through the normal network stack, best effort

* Good, because it works with every NIC driver the stack supports.
* Bad, because the panic may hold the stack's or the driver's lock, or have corrupted their state,
  and waiting on it can hang the panic path before the screen is drawn.

### Store the panic record on disk or in warm-reboot RAM

* Good, because it needs no network and no screen.
* Bad, because the record is read only after a reboot that may never come, and writing NVMe from a
  panic needs a polled storage driver; the owner chose the screen and the network instead.

## More Information

* [Full-observability design](../superpowers/specs/2026-12-16-full-observability-design.md)
* [Observability](../observability.md), [kernel build notes](../kernel-build.md#kernel-panic-record)
  and [telemetry](../telemetry.md#kernel-panic-records-hatos_events)
* Revisit when another NIC needs panic datagrams, or when the record schema needs a version 2.
