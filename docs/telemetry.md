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

Installed x86 builds can also send the previous boot's log. `hatos-init` writes
one file per boot to `/data/var/log/hatos` (see `docs/services.md`).
`boot-log-forward.service` runs `hatos-otel-collector --forward-boot-log` after
the network and collector start. It sends every older boot log in order, in
chunks of 500 records, as OTLP logs with `service.name` `hatos-boot-log`, and
records the last accepted sequence in `forwarded-boot-sequence`. The newest
log, which belongs to the running boot, is not sent. A failed run leaves the
marker unchanged, and the unit retries every 60 seconds. The receiver must
accept duplicates, because a crash between an accepted send and the marker
update sends that log again.

`HATOS_OTLP_ENDPOINT` (an `https://` URL without credentials), `HATOS_OTLP_CA`
and `HATOS_OTLP_HEADERS` (a `Authorization: Basic …` line) set the receiver for
an installer or data-volume image built by `scripts/build-x86-cosmic.sh`.
`scripts/write-x86-otlp-config.sh` writes the header from a SOPS-held token
without printing it. The build refuses these variables with
`HATOS_PUBLIC_RELEASE=1`, because the headers file would ship a credential.
Verification status: the forwarder is covered by unit tests, the staging
checks and `just smoke-x86-boot-log` (a forced reset in QEMU). On the mini PC
(2026-12-20) the previous boot's 13 records reached the receiver after a forced
power cycle; see [docs/x86-mini-pc.md](x86-mini-pc.md). The header is a Basic
credential for a per-machine service account. Searching the receiver needs its
tailnet route, because the LAN ingest route accepts POSTs only.

## SSH VM diagnostics

When guest telemetry is enabled, `hatos-sshd` records a channel trace with
`ssh.spawn`, `ssh.child` and `ssh.drain` spans and `hatos.ssh.spawn` and
`hatos.ssh.channel` latency histograms. The `kind` metric attribute identifies
PTY or non-PTY sessions. Journal records mark child start, spawn and exit
using a per-process identifier. They omit the command, arguments and I/O.
A missing completion record can help identify a stalled stage, but the log
alone does not identify the root cause. Spans longer than 60 seconds and
telemetry dropped during an outage are not retained.
The SSH server also checks child status every 100 ms while awaiting exit, so
an already-exited child can be reaped if its exit notification is missed. This
emits a `reaped_retry` journal record when telemetry is enabled. This is a
fallback for the SSH server; the underlying notification behavior and
other applications remain under investigation in #382.

For an isolated QEMU SSH run, start the temporary host relay with an HTTPS OTLP
receiver base URL and a sender authorization header in the environment. The
example uses a SOPS-encrypted environment file whose
`HATOS_OTEL_UPSTREAM_AUTHORIZATION` value is the complete header value.
The relay listens on loopback, keeps its generated private keys in `/dev/shm`,
and prints the public CA and temporary guest header paths. It forwards only OTLP
logs, metrics and traces. The relay requires the temporary guest header and does
not follow upstream redirects.

```sh
sops exec-env "$HOME/secrets/telemetry.env" \
  'python3 scripts/otel-qemu-relay.py --upstream https://receiver.example.test/api/default'
```

Leave the relay running, then use the printed `CA` path in another terminal.
The test repacks its disposable initramfs with that public certificate and
passes a fresh clock seed and collector endpoint to the guest. The temporary
relay credential is included in a private memory-backed initramfs. The upstream
authorization header and relay private keys stay on the host.

```sh
HATOS_TEST_OTEL_CA=/path/printed/by/relay/ca.pem \
HATOS_TEST_OTEL_HEADERS=/path/printed/by/relay/headers \
HATOS_OTEL_ENDPOINT=https://10.0.2.2:18445 \
HATOS_INSTANCE=qemu-ssh-observe \
python3 scripts/smoke-rust-ssh.py --target qemu --binary-round-trips 15
```

The relay writes signal names, status codes and byte counts to its standard
output. Stop a manually started relay after testing. Its certificates are
temporary, and batches still in the guest when QEMU exits can be lost. The guest
journal collector also forwards ordinary service logs, so use this only for test
data that is appropriate for the receiver.

For ongoing development, run the relay as a user service. It publishes stable
CA and header paths in the user runtime directory. Configure the service with
`RuntimeMaxSec=1d` and `Restart=always` so it renews the two-day certificate.
After a relay restart, stop the smoke run and launch a fresh one so it
repackages the new CA and guest credential.
Put the following nonsecret
settings in `$XDG_CONFIG_HOME/hatos/otel-qemu.conf` (or `~/.config/hatos/otel-qemu.conf`):

```text
ENDPOINT=https://10.0.2.2:18445
CA=/run/user/1000/hatos-qemu-otel/ca.pem
HEADERS=/run/user/1000/hatos-qemu-otel/headers
```

Use the current user's actual runtime paths for `CA` and `HEADERS`. The SSH QEMU smoke reads
this configuration in every worktree. Environment variables override the file,
and `HATOS_OTEL=off` disables it. If the configured relay CA or headers are unavailable,
the test reports an error. Keep the sender authorization in a secret manager and
pass it to the relay process only. Other VM launchers use their documented
collector provisioning; this SSH test configuration does not alter them.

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
