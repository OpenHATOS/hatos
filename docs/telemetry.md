# Telemetry and gauges

[Wiki home](README.md) · [User guide](user-guide.md) · [GUI development](gui-wayland.md)

## Data ownership

[hatos-telemetry](../crates/hatos-telemetry/src/lib.rs) reads Linux interfaces in
the calling process's environment. In the VM, these are guest readings. In a
host test or native executable, the same absolute paths would describe the
host. No host temperature or memory values are forwarded to HATOS.

System Monitor owns a mutable `Sampler`, takes an initial sample, and schedules repeated
sampling through the shared Iced shell once per second while the app is visible. Hidden app
sampling pauses; activation resets CPU history, so a fresh pair of samples is
needed. A model conversion maps
library `Reading` values into UI `Gauge` records.

## Temperature

The sampler enumerates `/sys/class/thermal`, sorts the paths, and checks the
zone `type` for `cpu` or `soc`. It reads the first matching readable `temp`
value as a signed integer in millidegrees Celsius and divides by 1000. It does
not assume `thermal_zone0` always identifies the CPU.

The gauge displays Celsius and maps 0–100 °C to its fill. Numeric readings are
not clamped to that scale; the fill is clamped. This is visualization, not a
configured operating limit or thermal-control policy.

The QEMU Pi sensor model produces a fixed temperature near 25 °C. The current
Linux calibration reports roughly 25.2 °C in our VM. A steady value is expected;
it will not track guest CPU load or Fedora host temperature.

Required configuration includes `THERMAL`, `THERMAL_OF`, and `BCM2835_THERMAL`.
`HWMON` and `THERMAL_HWMON` are also enabled, but the sampler currently reads
thermal zones rather than enumerating arbitrary hwmon devices.

## CPU usage

The sampler reads the aggregate `cpu` line from `/proc/stat`, using the first
eight counters: user, nice, system, idle, iowait, irq, softirq, and steal.
The guest/guest_nice columns are excluded because they are already represented
in user/nice accounting.

For two samples:

```text
total_delta = total_after - total_before
idle_delta = (idle + iowait)_after - (idle + iowait)_before
usage = (total_delta - idle_delta) / total_delta
```

The result is an aggregate fraction across all guest CPUs. 100% means all
accounted CPU time was busy; it is not a single-core percentage that can reach
400%. This policy treats I/O wait as idle. Regressing counters, invalid input,
or an interval with no total increase produce an unavailable reading.

The first sample cannot supply a delta. The UI shows `Unavailable` with an
explanatory detail until a valid pair exists.

## RAM usage

The sampler reads `MemTotal` and `MemAvailable` from `/proc/meminfo`:

```text
used = MemTotal - MemAvailable
usage = used / MemTotal
```

It rejects missing, nonfinite, negative, zero-total, or inconsistent counters.
Details convert the kernel's kB fields to MiB by dividing by 1024. Available
memory accounts for reclaimable memory; the gauge is not simply
`MemTotal - MemFree`, nor the sum of application resident sizes.

QEMU is configured for 1 GiB, but Linux's reported usable memory is lower due
to reserved regions and kernel accounting. The RAM gauge uses that reported
total, not a hard-coded 1024 MiB.

## Runtime filesystem

PID 1 mounts `/run` as a 64 MiB tmpfs. The sampler calls POSIX `statvfs` there:

```text
total_bytes = f_blocks * f_frsize
used_bytes = (f_blocks - f_bfree) * f_frsize
usage = used_bytes / total_bytes
```

This reports allocated blocks, including the backing file held for the Wayland
frame even after that file's directory entry is unlinked. It is not a sum of
visible directory entries. Each native 1024×768×2-byte RGB565 client buffer consumes about 1.5 MiB. With a
64 MiB capacity, one buffer uses roughly 2.3%; the launcher and every running app retain
their own buffer. Values grow as apps start and fall as apps exit.

A failed query, zero capacity, or inconsistent counters produces `Unavailable`.
The filesystem is RAM-backed: its usage overlaps the RAM gauge and does not
represent physical storage. There is no disk filesystem in the current VM.

The FFI implementation isolates `statvfs` behind a safe helper. Its uninitialized
structure is read only after a successful system call.

## OpenTelemetry export to Kudzu

Separate from the in-guest gauges above, development guests can export
latency spans and metrics to OpenObserve on Kudzu (see
[services](services.md#opentelemetry-store-on-kudzu-openobserve) for the host side).

Implemented and tested:

- `crates/hatos-otel` reads `/proc/cmdline`. Export starts only with
  `hatos.otel=IP:PORT`; otherwise no thread starts and every call is a no-op.
  A malformed value leaves telemetry off and prints one `HATOS otel:` line.
  Other keys: `hatos.run=interactive|smoke|bench`, `hatos.board=qemu|pi3`,
  `hatos.kernel=rust|linux`, `hatos.instance=NAME` (1-32 of `a-z0-9-`).
- Transport is OTLP/HTTP protobuf over mutual TLS with the certificates in
  `/etc/hatos/syslog`. The collector being down only drops data; calls never
  block (bounded 512-span queue, 2 s connect and 5 s request timeouts).
- Every reading carries `host.name` (instance), `service.name`,
  `service.version` (git description), `service.instance.id`,
  `hatos.session.id`, `hatos.run`, `hatos.board` and `hatos.kernel`.
- Trace and root-span IDs derive from the session ID and a Wayland serial, so
  the compositor and a client record parts of the same trace independently.
- Privacy rule: no typed characters, note text, file names or file contents in
  any span name, attribute or label. Only timings, serials and sizes.

Not yet wired in: the compositor and UI do not record spans yet, and the Kudzu
launch recipes do not add `hatos.otel=` yet.

## Extending the sampler

Keep sensor discovery and parsing in the library, not in Iced views.
Every reading has a title, formatted value, source/detail text, fraction, and
availability flag. Preserve this distinction: an unknown source is not zero.

If adding another source, define its units and measurement policy, handle
missing interfaces independently, and add parser/error tests. Update the UI
model and layout if changing the fixed four-element result shape. If a kernel
driver or mount is needed, change the configuration or init alongside the library.
See [creating crates](creating-crates.md) and [kernel build](kernel-build.md).

## Verification

Unit tests cover CPU deltas, duplicate guest accounting, malformed counters,
memory availability, and missing sources. The Wayland smoke test additionally
requires all four readings to be available on a later guest timer update. It
verifies actual kernel interfaces and the rendered gauges rather than relying
only on host fixtures. See [testing](testing.md).

References: [Linux procfs](https://docs.kernel.org/filesystems/proc.html),
[thermal sysfs](https://docs.kernel.org/driver-api/thermal/sysfs-api.html),
[QEMU thermal model](https://gitlab.com/qemu-project/qemu/-/blob/master/hw/misc/bcm2835_thermal.c).
