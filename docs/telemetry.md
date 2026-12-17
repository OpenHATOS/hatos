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

## Guest OTLP collector

Set `HATOS_OTEL_ENDPOINT=https://receiver.example.test/otlp` when launching
QEMU or staging with `just install-pi3-sd`. This sets
`hatos.otel=https://receiver.example.test/otlp` independently of the local
gateway installation. `HATOS_OTEL=off` suppresses generated export arguments.
On SD, the generated clock seed reflects staging time. HTTPS and telemetry
timestamps require a valid wall clock at each boot.

Provision a PEM CA bundle at `/etc/hatos/otlp/ca.pem` on the deployed guest
root filesystem. If the receiver requires headers, provision a root-readable
`/etc/hatos/otlp/headers` with one `Name: value` per line and permissions
`0600`. The collector loads these files at startup. Restart
`otel-collector.service` after changing them. Keep credentials outside kernel
arguments and shared images.

`just install-pi3-sd` stages a standalone initramfs. For a disposable boot,
copy the CA and optional header file into `/etc/hatos/otlp` after startup, then
run `/bin/hatosctl restart otel-collector.service`. Repeat after each boot
because those files are in RAM. For persistent provisioning, use a private
[SD-root image](storage.md#prepare-a-pi-3-b-image).
With the card offline, mount the system root partition on the host, install
the files under its `etc/hatos/otlp` directory, and unmount it before booting.
Set the same `hatos.otel=` argument in the SD card's boot configuration.
For a single-root card, append it to the existing line in `cmdline.txt` on the
boot partition. On an A/B card, use the
[boot selector's extra arguments](storage.md#the-ab-ab1-layout). Provision each
slot that will boot with telemetry enabled and repeat provisioning when
replacing its root image.

The A/B boot selector accepts up to 192 bytes for the full kernel command
line. Count the built-in console, init, and slot arguments, any target and
clock arguments, the `hatos.otel=` argument, and the separating spaces.
An oversized line can leave the guest without the receiver setting. Use a
shorter HTTPS receiver URL or use the single-root SD boot configuration.

Guest processes running as root send OTLP/HTTP requests over the Unix socket
`/run/hatos-otlp.sock`. The built-in compositor and UI use this socket in
collector mode. Other apps can use an OTLP exporter with Unix socket transport,
or send HTTP directly. The following example requires a guest-compatible
`curl` supplied separately. The standard guest image has no `curl`.

```sh
curl --unix-socket /run/hatos-otlp.sock \
  -H 'Content-Type: application/x-protobuf' --data-binary @batch.pb \
  http://localhost/v1/logs
```

The collector forwards `POST /v1/logs`, `POST /v1/metrics` and
`POST /v1/traces` under the configured HTTPS base URL. It forwards payloads
up to 4 MiB and allows four app requests in flight. Overload or upstream
connection failure returns HTTP 503 so exporters can apply their retry policy.
Only the collector reads upstream credentials.

The collector also reads the existing service journal by cursor and emits
OTLP protobuf logs. Records retain their timestamp, unit, PID, stream, sequence
and truncation status. The journal cursor is in memory. Entries can expire
during an outage, and a collector restart can replay retained entries. The
collector advances past pages rejected with a permanent HTTP error. It retries
connection failures and HTTP 429, 502, 503, and 504.
Collector diagnostics are available locally through `hatosctl logs` and are
excluded from journal export. Use a single journal export path per guest to
avoid duplicate delivery alongside the legacy syslog forwarder.

## hatos-obs userland library

`crates/hatos-obs` is the one call a guest program makes to get journal logging,
error reports and panic capture. Implemented and tested with host unit tests
(`cargo test -p hatos-obs`):

- `hatos_obs::init("service")` installs a `tracing` subscriber and the panic
  hook, and returns a `Guard`. Hold it until exit; dropping it flushes
  OpenTelemetry (2 s limit). If another subscriber is already installed, it is
  kept (the journal and OpenTelemetry layers are then not added), and the panic
  hook is still installed.
- The journal layer writes one stderr line per event:
  `LEVEL target: message service=.. commit=.. board=.. kernel=.. run=.. boot_id=.. key=value`.
  `board`, `kernel` and `run` come from `hatos.board=`, `hatos.kernel=` and
  `hatos.run=` in `/proc/cmdline`; `boot_id` from `hatos.boot_id=` or
  `/proc/sys/kernel/random/boot_id`. Missing values read `unknown`.
- `report_error(source, &err)` emits an `error` event (`kind="error"`) with the
  `Display` text of the error and its sources (`a <- b <- c`). Wrap paths and
  other user content in `Private<T>`; it prints `<private>`.
- The panic hook records `kind="panic"`, `panic_service` (the service given to
  `init`, so the event names its program even under a subscriber that another
  library installed first), `msg`, `loc`, `thread` and a forced
  backtrace (cut to 4 KiB with a `...truncated` marker) as one `error` event, then
  runs the previous hook. A one-line `HATOS panic in SERVICE` goes to stderr first,
  so a panic inside the recorder still leaves a trace; such a nested panic aborts
  the process (Rust does not unwind out of a panic hook) and skips the previous
  hook. `msg` is the
  panic text verbatim, so `unwrap`/`expect` messages may carry user content such as
  paths; avoid putting such values in panic messages.
- The OpenTelemetry layer does nothing unless `hatos.otel=` enables export. When
  it does, each `error` event adds a sample to histogram `hatos.error`
  (`kind=panic|error`). `hatos-otel` has no counter API, so this is a zero-valued
  histogram sample whose count is the signal; the event text is not exported.

Limits: events are not yet encoded as HATOS1 records for the drainer, and
`init` does not attach `hatos.session.id` to journal lines.

## Kernel event drainer (hatos-obsd)

`crates/hatos-obsd` runs as `obsd.service` (`kind = "notify"`). It is required
by `multi-user.target` and by the x86 COSMIC `cosmic-probe.target` (and the
Wi-Fi, update and Firefox variants that `scripts/stage-x86-cosmic.py`
generates; the script fails if the target does not require it).
`storage.service`, `network.service` and `otel-collector.service` are ordered
after it, so they start once it is ready or has failed; `clock.service`,
`sshd.service` and the COSMIC units are not ordered after it. A failed
`obsd.service` cannot stop the boot: `hatos-init` keeps the target running
degraded and starts units ordered after a failed unit. It does three things:

- **Replay, then follow.** It opens `/proc/hatos/events` and reads until the
  kernel returns 0, which replays every record the ring still holds (see
  [kernel build](kernel-build.md#panic-target-and-prochatos) for the read
  rules). Each `read` is decoded on its own as one record or one `# lost N`
  line, so a record body line that looks like a header or a gap line stays in
  the body. After reading the replay and checking the panic-target file it
  signals readiness, then ships the replay, so a slow collector cannot hold up
  startup. It then polls the same open file every 500 ms.
  A `# lost N` line becomes a `kind=gap sev=warn` record with body `lost=N`.
  The monotonic time of the newest record is kept in `/run/hatos-obsd.cursor`,
  so after a service restart the replay skips records it already delivered.
  Records whose time is at or before that cursor are skipped only during the
  replay; two records with the same nanosecond time can lose the second one
  on a restart.
- **Ship.** New records go as one OTLP/HTTP protobuf `POST /v1/logs` to the
  [guest collector](#guest-otlp-collector) socket `/run/hatos-otlp.sock`.
  Resource `service.name=hatos-obsd` plus `hatos.board`, `hatos.kernel`,
  `hatos.run`, `hatos.boot_id` and `service.version`; each log has
  `hatos.event.source=kernel`, `hatos.event.kind`, `hatos.event.cpu`,
  `hatos.event.mono_ns`, `hatos.event.truncated`, `process.pid`, `thread.id`,
  `process.command`, the OTLP severity and the record body. When the socket is
  absent (telemetry disabled, or the collector not yet started at replay time)
  or answers with a non-2xx status, the records go to the journal instead as
  `INFO hatos_obsd: kernel event kind=.. sev=.. comm=.. body=..` lines, which
  the collector's journal export also forwards when telemetry is on.
- **Panic target.** On every poll it reads the first existing file of
  `/etc/local/hatos/panic-target` (the data volume, bound from
  `/data/var/lib/hatos/etc-local` once `storage.service` mounts it) and
  `/etc/hatos/panic-target` (the image). When the text changed and holds a
  valid target in the kernel's `ip=`/`port=` format, it writes the text to
  `/proc/hatos/panic-target` in one write and logs
  `panic target applied target="IP:PORT"`. Invalid text is logged once as a
  warning and not written. A failed write is logged once per file text and
  retried on each poll. Without the control file (AArch64, Linux) it logs
  that the file was not applied.

On the Linux fallback kernel `/proc/hatos/events` does not exist. The drainer
logs `kernel event ring absent (Linux fallback)`, signals readiness and keeps
polling only the panic-target file. Any other error opening the ring is logged
and the panic-target file is still handled. No error from the ring, the collector or
the panic-target file stops the service.

Tested by host unit tests (`cargo test -p hatos-obsd`) with a ring stub that
returns one record per `read` like the kernel, file fixtures for the
panic-target files, and a Unix-socket stub collector.

Limits: drained records reach OpenObserve as ordinary OTLP logs (the default
logs stream, `service_name=hatos-obsd`), not the `hatos_events` stream that the
gateway fills from panic datagrams; see
[observability](observability.md#where-records-land-in-openobserve) for how to
query both. Deleting the panic-target file does not
clear the kernel's file value until reboot. The poll interval is fixed.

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

Recorded (verified on QEMU):

- `hatos-compositor` records one trace per key press (`input.key`, with children
  `compositor.read`, `client`, `compositor.present`) and per Super-key app switch
  (`app.switch`, same children), plus histogram `hatos.input.latency` (ms, `kind=key|switch`).
- `hatos-ui` adds `ui.update_render` and `ui.transfer` (attribute `damage_px`) under the
  same trace and histogram `hatos.ui.frame` (ms, `kind` = app id). Resource attribute `hatos.app`.
- A key's trace finishes when its window commits and the compositor presents; a switch
  finishes at the first present after the focus change, because the compositor shows the new
  app's cached frame at once (the client stage is then zero). Entries older than 5 s are dropped.
- Evdev timestamps use `CLOCK_MONOTONIC`; a timestamp more than 60 s from the read time
  (the Linux fallback defaults to the realtime clock, and `EVIOCSCLOCKID` is attempted) is
  replaced by the read time.

Launching: the QEMU launcher (`scripts/hatos_launch.py`, behind `just boot`, `just boot-gui` and
the other boot recipes), the Linux QEMU recipes (through `scripts/qemu-journal.sh`) and
`just install-pi3-sd` append the arguments printed by `scripts/otel-env.sh`. For a UART
deploy set them yourself: `HATOS_EXTRA_CMDLINE="$(bash scripts/otel-env.sh pi3)" just deploy-pi3`.
The arguments are
`hatos.otel=<Kudzu>:4318 hatos.instance=<name> hatos.clock_unix=<epoch> hatos.board=<qemu|pi3>
hatos.kernel=<rust|linux>`. They are omitted when OpenObserve is not installed or
`HATOS_OTEL=off`. The instance name is `qemu-<ssh port>`, `pi3-<UART bridge serial>`
(`pi3-uart0` today), `pi3-sd` for an SD-staged Pi, or `HATOS_INSTANCE` (1-32 of `a-z0-9-`).
`scripts/build-rust-kernel.sh` embeds the development client certificate in the image
when OpenObserve is installed (development images only) and sets the build commit
(`git describe --always --dirty --abbrev=12`) as `service.version`.

In OpenObserve, span columns carry the resource attributes with a `service_` prefix
(`service_host_name`, `service_service_version`, `service_hatos_app`); metric labels are
plain (`host_name`, `service_version`, `kind`). The `HATOS latency` dashboard
(`config/openobserve/dashboards/latency.json`, imported by `just telemetry-install`)
shows p50/p95 input latency by `kind`, instance and commit and p95 frame time per app,
with an instance filter.

Limits: the physical Pi 3 B path (`just deploy-pi3` with the variable above) builds and boots with the
arguments, but its end-to-end export has not been verified: the bench Pi had no
Ethernet link and `deploy-pi3` uploads the slim initramfs, which has no certificates.
An SD-staged Pi (`just install-pi3-sd`) bakes `hatos.clock_unix` into `cmdline.txt` at staging
time, so every boot starts its wall clock at that moment; successive boots overlap in time and
OpenObserve may reject the readings as outside its ingest window (not tested). It needs a real
time source on the Pi.
Modifier keys (Ctrl, Shift, Alt, Caps Lock, Super) are not latency samples. Histogram bounds
are 1 ms to 5 s (1, 2, 4, 8, 12, 16, 24, 33, 50, ...) so frame-scale values resolve.
Re-running `just telemetry-install` without `HATOS_OTEL_BIND` returns the gateway to loopback.
The `hatos.run=smoke|bench` kinds exist but no smoke script sets them yet.
Compositor key and focus hooks have unit tests for the tracker only; the wiring is
verified by the QEMU end-to-end run.

### Kernel panic records (`hatos_events`)

For the whole path (record format, panic screen, target sources, drainer and
queries) see [observability](observability.md).

A panicking x86-64 Rust kernel sends its `HATOS1` record as one UDP datagram to
the panic target (see [kernel build](kernel-build.md#panic-target-and-prochatos)).
`hatos-otel-gateway` receives these on UDP port 6600 of the IP address it listens
on for OTLP (`127.0.0.1` by default, the `HATOS_OTEL_BIND` address when set), so
`HATOS_OTEL_BIND=0.0.0.0:4318 just telemetry-install` also opens the panic receiver to
the LAN. Point a guest at it with `hatos.panic=<Kudzu>:6600` or DHCP option 224.

- The gateway decodes the datagram with `hatos_obs_record::decode` from
  [crates/hatos-obs-record](../crates/hatos-obs-record) (MIT OR Apache-2.0, `no_std`),
  the same codec the kernels use as `kernel_core::obs::record`, and stores
  it in the OpenObserve stream `hatos_events` through the `_json` ingest API, with
  the host-side credentials.
- Fields: `_timestamp` (receipt time), `host_name` (the datagram's source IP
  address, which is not authenticated: any host that can reach the port can send a
  record under any address it can spoof),
  `source` (`kernel`), `schema` (1), `kind`, `severity`, `cpu`, `pid`, `tid`,
  `mono_ns` (kernel monotonic time), `comm`, `body` (the `msg=`, `loc=`, `build=`
  and `bt=` lines; resolve the frames with
  [`hatos_symbolize.py`](observability.md#build-id-and-symbols)) and `truncated`. Control characters in `comm` are stored as `\xNN`, so a
  task name cannot add lines; Unicode bidirectional controls (such as U+202E) in
  `comm` and `body` are stored as `\xNN` too, so text cannot be shown reordered. The body keeps its newlines (other control characters
  become `\xNN`), so a hostile sender can put forged `msg=`, `loc=` or `bt=` lines in
  it; treat the body as untrusted text.
- Dropped and counted, never stored: datagrams over 1500 bytes, without the `HATOS`
  magic, of another schema version or malformed, and more than 20 per second from
  one sender address. The gateway logs the 1st, 2nd, 4th, 8th, ... drop of each
  kind to its journal, and one line per accepted record. The limit is keyed on
  the unauthenticated source address and tracks at most 4096 senders per
  second, so it limits load, not abuse: a host that spoofs a guest's address
  can use up that guest's 20 per second, and one that spoofs 4096 or more
  addresses fills the table, after which datagrams from senders not yet in it
  are dropped until the one-second window ends. Expose the port only to a
  trusted LAN.
- If UDP port 6600 cannot be bound, the gateway logs `panic receiver disabled` and
  keeps serving OTLP.
- There is no retry or queue: if OpenObserve is down when the datagram arrives, the
  record is lost from the stream (it is still on the guest's serial console and
  panic screen) and the gateway logs `could not store panic record`. The store
  runs on the receiver thread, so while one request to OpenObserve is slow, later
  datagrams wait in the socket's receive buffer and can be dropped by the host
  when it fills.
- Saved SQL for the stream is in
  [config/openobserve/queries/hatos_events.json](../config/openobserve/queries/hatos_events.json)
  (recent panics, panics per host, truncated records, counts by kind). Paste a query
  into the OpenObserve Logs page in SQL mode; the installer does not import them.

Tested: host tests in `crates/hatos-otel-gateway` (`cargo test -p hatos-otel-gateway`)
cover decoding, each drop reason, the per-sender limit, control-character escaping,
the UDP listener loop and the `_json` request. End to end, an x86-64 Rust kernel
panic in QEMU (`hatos.test=panic`, `hatos.panic=10.0.2.2:6600`, VirtIO NIC) was
stored as one `hatos_events` row by a gateway and a throwaway OpenObserve container
on separate ports. The aarch64 kernel sends no panic datagram yet.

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

## MCP endpoint for AI agents

`hatos-mcp` (`crates/hatos-mcp`, `hatos-mcp.service`, installed by `just telemetry-install`) is a
read-only [MCP](https://modelcontextprotocol.io) server over the OpenObserve data, streamable HTTP
at `http://127.0.0.1:5090/mcp` (`HATOS_MCP_BIND` may only name a loopback address). There is no
token: any local process on Kudzu can read all telemetry; reach it from another machine through an
SSH tunnel. It reads `~/.config/hatos-openobserve/credentials.env` itself, so agents never see the
password, and it only makes search, PromQL range and dashboard-list requests.

Add it to an agent: `claude mcp add --transport http hatos http://127.0.0.1:5090/mcp`.

| Tool | Returns |
| --- | --- |
| `list_instances` | instances (`service_host_name`) with commit, last-seen time and span count, last 24 h |
| `latency_summary` | p50/p95 span duration (microseconds) and count by operation, instance and commit |
| `search_traces` | spans filtered by instance, operation, service, minimum duration; at most 200 rows |
| `get_trace` | every span of one trace id |
| `search_logs` | guest logs forwarded by `hatos-logd` (see [services](services.md#forward-logs-to-openobserve)), filtered by boot hostname, unit and message words; `host` is the per-boot `hatos-<32 hex>` name, not the instance |
| `query_metrics` | a PromQL range query over `hatos_input_latency_*` and `hatos_ui_frame_*` |
| `list_dashboards` | dashboard titles and ids |

Arguments are validated (instance `a-z0-9-` up to 32, trace ids 32 hex digits, windows 1 min to
7 days, PromQL up to 512 restricted characters), there is no raw-SQL tool, answers are capped at
256 KiB, and requests with a foreign `Host` or any `Origin` header get 403. Span `start_time` is in
nanoseconds and durations in microseconds. `just smoke-mcp` checks the live service. Not covered:
`hatos-logd` journal logs (a later addition), and the tools were exercised on QEMU data only.
