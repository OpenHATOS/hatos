# Observability: kernel records, panics and the event drainer

This page describes how HATOS records kernel panics and kernel events, and how
they reach the OpenObserve instance on Kudzu ("o2"). It covers the work of
phase 1 of the [full-observability design](superpowers/specs/2026-12-16-full-observability-design.md).
The decisions behind it are in
[ADR 0008](adr/0008-kernel-event-ring-and-panic-transport.md). Details of each
part are in [kernel build](kernel-build.md#kernel-panic-record) (kernel side) and
[telemetry](telemetry.md#kernel-event-drainer-hatos-obsd) (drainer, gateway,
`hatos-obs`).

Implemented and tested in QEMU: the panic record, panic screen and event ring on
both Rust kernels (AArch64 and x86-64), the x86-64 panic datagram over VirtIO
net and QEMU's `igb`, the panic target from all three sources, the
`hatos-obsd` drainer, the Kudzu receiver and the symbolizer. Not yet verified on
hardware: the mini PC panic screen in the Flint capture, the igc panic datagram
on the mini PC's I225/I226, and a panic record arriving in o2 from the mini PC.

## Record format

Every kernel record is UTF-8 text, at most 1200 bytes, so one record fits one
Ethernet-frame datagram. The codec is the `no_std`
[`hatos-obs-record`](../crates/hatos-obs-record) crate (MIT OR Apache-2.0),
which the kernels use as `kernel_core::obs::record`.

```text
HATOS1 kind=panic sev=fatal cpu=0 pid=0 tid=0 t=1898844784 comm=kernel
msg=hatos.test=panic
loc=crates/hatos-kernel/src/aarch64_main.rs:137
build=3f2a9c01d4e5b678
bt=0xffffff80000ca3e8
bt=0xffffff800008f620
```

- The header is `HATOS1` (the `1` is the schema version), then `kind`
  (`panic`, `fault`, `stall`, `oom`, `gap`, `log`), `sev` (`debug`, `info`,
  `warn`, `error`, `fatal`), `cpu`, `pid`, `tid`, `t` (kernel monotonic time
  in nanoseconds) and `comm`. In a panic record `tid` repeats `pid`: the
  panic path knows the process, not the thread.
- Body lines are `key=value`. A panic record has `msg=` (the panic message on
  one line; a newline in it shows as `\x0a`), `loc=` (file and line),
  `build=` (the [build ID](#build-id-and-symbols) of the image) and one
  `bt=0x<address>` line per frame. The first `bt=` is the program counter in
  the panic handler; later frames come from a frame-pointer walk and can be
  stale, because the kernels are built without frame pointers.
- Bytes outside printable ASCII, and `\` itself, are written as `\xNN`. Only
  the body keeps raw newlines, as the line separator.
- A record that does not fit ends with the line `...truncated`.

## The panic path

When a Rust kernel panics, the first CPU to enter the handler masks interrupts,
stops the other CPUs, builds the record without allocating, and then:

| Step | AArch64 (Pi 3 B, QEMU `raspi3b`) | x86-64 (mini PC, QEMU q35) |
| --- | --- | --- |
| Stop other CPUs | They park at their next IRQ (wait at most 50 ms; no IPI yet) | Stop NMI to all others (wait at most 50 ms) |
| Serial | PL011 UART | COM1 when boot found a 16550 (the mini PC has none) |
| Event ring | Cut copy (256-byte slot) | Cut copy (256-byte slot) |
| Screen | RGB565 framebuffer, when initialised | UEFI GOP framebuffer (XRGB8888) |
| Network | None (no panic transmitter for `smsc95xx`) | One UDP datagram through VirtIO net or igc, when a target and next hop are known and every other CPU stopped |

The event ring keeps only the first 256 bytes of the panic record (one ring
slot), cut with the `...truncated` line, so most `bt=` lines are missing
there. The full record is on serial, the screen and the datagram.

Then the CPU halts. A second panic on the same or another CPU prints
`HATOS panic: re-entered` and halts. The forced-panic option
`hatos.test=panic` panics on purpose after the drivers start; the panic smoke
tests use it.

### Panic screen

The panic screen fills the framebuffer with a dark blue background (`#101828`),
draws the HATOS hat, the title `HATOS kernel panic`, and then the record text in the kernel's 8x13 font, wrapped and clipped to the
screen. The text is the same record as on serial, so a photo or capture of the
screen holds the message, location, build ID and frames. The screen stays until
power-off.

The hat is an 88x56 palette bitmap in
`kernel/crates/kernel-core/src/obs/logo_data.rs`, which `just gen-panic-logo`
makes from `assets/hatos-hat.svg` (cropped to the hat's bounding box) and which
is checked in. The screen centres it one text row below the top edge and scales
it by a whole number so that it takes at most a quarter of the screen height
and never more than its width (3x, 264x168 pixels, at 1024x768; 4x at
1920x1080). To look at the layout on the host, run
`cd kernel && cargo test -p kernel-core render_panic_screens -- --ignored`,
which writes 1024x768 and 1920x1080 PPM images to `$HATOS_PANIC_SCREEN_DIR`
(default: the temporary directory). Without a framebuffer, the record still goes to serial and the
network.

### Panic datagram (x86-64)

The x86-64 kernel sends the full record as the payload of one UDP datagram from
port 6600 to the panic target. It uses a preallocated "send one frame now"
routine in the VirtIO net or igc driver, and addresses learned while the system
was healthy (MAC, leased address, gateway, next-hop MAC). The frame is sent
once; there is no retry and no acknowledgement. A panic before the first DHCP
lease has no next hop and sends nothing.

## Panic target

The target is an IPv4 address and UDP port. The x86-64 kernel keeps one value
per source and uses the first one set, in this order:

1. **Kernel command line**: `hatos.panic=IP:PORT`, for example
   `hatos.panic=10.0.2.2:6600` in QEMU (QEMU user networking forwards
   `10.0.2.2` to the host).
2. **Panic-target file**: the first that exists of
   `/etc/local/hatos/panic-target` (on the data volume, bound from
   `/data/var/lib/hatos/etc-local` after `storage.service` mounts it) and
   `/etc/hatos/panic-target` (in the image). The kernel cannot read files
   while panicking, so `hatos-obsd` reads the file every 500 ms and writes
   valid text to `/proc/hatos/panic-target`. The format is plain text,
   root-owned, with no secrets:

   ```text
   # Kudzu panic receiver
   ip=192.168.1.10
   port=6600
   ```

3. **DHCP option 224** (private use) in the current lease: 6 bytes, the IPv4
   address and then the port, both big-endian. For example, a dnsmasq server
   could send `dhcp-option=224,c0:a8:01:0a:19:c8` for `192.168.1.10:6600`
   (this dnsmasq line is an example and was not tested here; the QEMU smoke
   test uses its own DHCP server). The kernel reads the option only from the
   `DHCPACK` for its leased address. A renewal without the option, or the end
   of the lease, clears the DHCP value.

Explicit settings beat discovered ones: a file value never overrides
`hatos.panic=`, and DHCP fills in only when neither is set. The file value
takes effect only after storage mounts and the drainer runs, so an early panic
uses the command line or DHCP. Each change of the target in effect writes
`panic target IP:PORT source=SOURCE` to COM1 and a `kind=log` record to the
ring. When the first lease arrives and no source has a target, COM1 gets
`panic target: none ...` and the ring gets a `msg=no panic target` warning.

Once a file value is set it cannot be cleared until the next boot: deleting
the file does not remove it, and a new valid file text replaces it.

The AArch64 kernel has no panic transmitter, so it reads no target and has no
`/proc/hatos/panic-target`.

## Kernel interfaces

- `/proc/hatos/events` (both Rust kernels, read-only): the event ring, 256
  slots of 256 bytes, drop-oldest. Each `read` returns one record; records the
  reader missed come back first as a `# lost N` line. A read returns 0 when the
  reader has caught up, and `poll` reports `POLLIN` only when there is
  something to read. See [kernel build](kernel-build.md#panic-target-and-prochatos).
- `/proc/hatos/panic-target` (x86-64 only, write-only, root): one write holds
  the whole `ip=`/`port=` text. Invalid text fails with `EINVAL` and leaves
  the target unchanged.

The Linux fallback kernel has neither file.

## Event drainer (`hatos-obsd`)

`obsd.service` runs on every boot target that requires it: `multi-user.target`
(so also `graphical.target` and `console.target`) and the x86 COSMIC
`cosmic-probe.target`, including its Wi-Fi, update and Firefox variants.
`storage.service`, `network.service` and `otel-collector.service` are ordered
after it; other services, such as `clock.service` and `sshd.service`, are not.
If it fails, the target continues degraded. It replays every record the
ring still holds, then polls for new ones every 500 ms, and ships them as
OTLP logs to the guest collector socket (`/run/hatos-otlp.sock`). When the
collector is absent or fails, it writes them to the journal instead. It also
applies the panic-target file (see above). See
[telemetry](telemetry.md#kernel-event-drainer-hatos-obsd) for the fields and
the restart cursor.

## Kudzu receiver

`hatos-otel-gateway` on Kudzu receives panic datagrams on UDP port 6600 of the
address it listens on for OTLP (loopback by default;
`HATOS_OTEL_BIND=0.0.0.0:4318 just telemetry-install` opens both to the LAN).
It decodes each datagram with `hatos-obs-record`, drops malformed or
rate-limited ones, and stores each record in the o2 stream `hatos_events`. See
[telemetry](telemetry.md#kernel-panic-records-hatos_events) for fields and
drop rules.

## Where records land in OpenObserve

Kernel records reach o2 by two routes and land in **two different streams**.
This is a known limitation: there is no single stream for all kernel records
yet.

| Route | What | o2 stream | Identify by |
| --- | --- | --- | --- |
| Panic datagram, x86-64 only | The full panic record, sent while panicking | `hatos_events` | `kind`, `severity`, `host_name` (sender IP address), `body` |
| `hatos-obsd`, both Rust kernels | Ring records drained while the system runs (log, gap and, after a reboot, nothing from the panic: the ring is RAM) | default OTLP logs stream `default` | `service_name = 'hatos-obsd'`, `hatos_event_kind` |

OpenObserve flattens OTLP attribute names, so `hatos.event.kind` becomes
`hatos_event_kind`. When telemetry export is off, drained records stay in the
guest journal (`hatosctl logs obsd.service`); journal forwarding to Kudzu then
carries them to `hatos-logd` and its `hatos_logs` stream.

Query the panic stream in the OpenObserve Logs page in SQL mode. Saved queries
are in [config/openobserve/queries/hatos_events.json](../config/openobserve/queries/hatos_events.json):

```sql
SELECT _timestamp, host_name, kind, severity, cpu, pid, comm, body, truncated
FROM "hatos_events" WHERE kind = 'panic' ORDER BY _timestamp DESC
```

Find the panics of one image by its build ID:

```sql
SELECT _timestamp, host_name, body FROM "hatos_events"
WHERE kind = 'panic' AND body LIKE '%build=3f2a9c01d4e5b678%'
```

Query the drained events (an example: the field names follow OpenObserve's
attribute flattening and were not yet checked against a live o2):

```sql
SELECT _timestamp, hatos_event_kind, severity_text, process_command, body
FROM "default" WHERE service_name = 'hatos-obsd' ORDER BY _timestamp DESC
```

Agents can run the same SQL through the read-only `hatos` MCP endpoint
(`search_logs` reads `hatos_logs`; use the OpenObserve search API for the other
streams). Never print the credentials in `~/.config/hatos-openobserve/credentials.env`.

## Build ID and symbols

Each kernel image holds a 24-byte build-ID slot (`kernel_core::obs::buildid`).
After linking, `scripts/kernel_build_id.py stamp` sets it to the first 8 bytes
of the SHA-256 of the stamped file with the ID bytes zeroed: the kernel ELF on
AArch64 (before `objcopy` makes `Image` from it, so `Image.sym` and `Image`
carry the same ID) and the `.efi` on x86-64. Every build, also from a dirty
tree, has its own ID. Panic records carry it as `build=<16 hex digits>`; an image that was
not stamped reports `build=0000000000000000`.

| Build | Image | Symbol file | Build ID |
| --- | --- | --- | --- |
| `just build-rust-kernel` | `build/rust-kernel/Image` | `build/rust-kernel/Image.sym` (ELF) | `build/rust-kernel/Image.build-id` |
| `just build-rust-kernel-slim`, SD-root build | `build/rust-kernel/Image-slim`, `Image-sdroot` | `Image-slim.sym`, `Image-sdroot.sym` | `Image-slim.build-id`, `Image-sdroot.build-id` |
| `just build-x86-rust-desktop` | `build/x86-rust-desktop/boot*.efi` | `boot*.pdb` beside it | `boot*.build-id` beside it |
| `scripts/build-x86-cosmic.sh` (COSMIC and mini PC images) | `build/x86-cosmic/*.efi` | `*.pdb` beside it | `*.build-id` beside it |
| `just smoke-x86-rust-panic` | stamped in a temporary directory | not kept | printed in the PASS line |

Other x86-64 kernel builds (for example `smoke-x86-rust-uefi`, the installer
and the ABI fixtures) are not stamped and report zeros.

Resolve the frames of a record with the symbolizer:

```sh
python3 scripts/hatos_symbolize.py record.txt build/rust-kernel/Image.sym
```

`record.txt` can be a serial log, a datagram, or the `body` column of a
`hatos_events` row (`-` reads standard input). Each `bt=` line gets
`function+offset`, or `?? (unknown)` when no function covers the address.
Names are demangled with `c++filt` when it is installed. If the record's
`build=` differs from the symbol file's ID, the script warns that the names are
likely wrong.

The symbolizer reads ELF symbol files only. For an x86-64 image use the PDB,
for example `llvm-symbolizer --obj=boot.efi 0x10012345` (an example: this
command was not run against a HATOS PDB here); addresses match only
when the firmware loaded the image at its preferred base (0x10000000 for
builds made from `kernel/`, as the mini PC builds are), because the record does
not carry the load base.

## Testing

- `cargo test -p kernel-core obs::` (in `kernel/`): record codec, ring, panic
  record (including the build line), build-ID slot, target parsing, frame
  builder, screen layout.
- `cargo test -p hatos-obs-record`, `cargo test -p hatos-otel-gateway`,
  `cargo test -p hatos-obsd`, `cargo test -p hatos-obs`.
- `python3 -m unittest tests/test_symbolize.py` (part of `just check-python`):
  the symbolizer against a fixture ELF written by the test, and the build-ID
  stamp.
- `just smoke-rust-panic` (AArch64, QEMU): one record on serial, the panic
  screen, `build=` equal to `Image.build-id`, and the first frame resolved to
  the kernel panic handler by `hatos_symbolize.py`.
- `just smoke-x86-rust-panic` (x86-64, QEMU): four boots; each checks the
  record, `build=` against the stamped image, the panic screen and halted
  CPUs, and three check the datagram (VirtIO net, igb, target from DHCP
  option 224).
- `just smoke-telemetry` checks the Kudzu OTLP path; see
  [testing](testing.md).

## Limits

- Drained records and panic datagrams land in different o2 streams (see
  [above](#where-records-land-in-openobserve)).
- Only x86-64 sends panic datagrams, only through VirtIO net and igc, and the
  igc path is verified only on QEMU's 82576 (`igb`). The Pi sends none.
- The ring is RAM: after a reboot the drainer cannot recover the panic record.
  The panic record reaches o2 only as a datagram.
- `hatos_events` rows carry the sender's IP address but not the board, commit
  or kernel name; use `build=` to find the image.
- Backtraces after the first frame can be stale (no frame pointers), and x86-64
  frames resolve only for images loaded at their preferred base.
- The AArch64 kernel parks other CPUs only at their next IRQ; a CPU spinning
  with IRQs masked keeps running.
