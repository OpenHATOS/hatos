# System services and targets

[Wiki home](README.md) · [Architecture](architecture.md) · [Creating crates](creating-crates.md)

## Ownership

`hatos-init` is the Rust system manager and remains PID 1. It mounts the core
kernel filesystems, loads unit definitions, activates a boot target, reaps
children, and supervises system services. It has no compositor, Iced, app
catalog, or display/input dependency. GUI policy lives in
[`config/units`](../config/units/) and the separate compositor crate.

The compositor owns the graphical session and its launcher/app children. PID 1
manages that session as one service; individual app focus and cached state still
belong to the compositor. The text-console entry point is `hatos-console`, which
restores VT text/keyboard modes and replaces itself with `hatos-shell`.

This uses systemd's service/target pattern, with a deliberately small HATOS
implementation. The files are TOML, not systemd-compatible unit files. There is
no systemd, D-Bus, or shell-script service wrapper in the guest.

## Packaged units

| Unit | Role / requirements |
| --- | --- |
| `clock.service` | Restore offline time after storage settles and periodically save it |
| `storage.service` | One-shot fstab mounts and swap activation |
| `network.service` | One-shot static IPv4 configuration; remains active after success |
| `sshd.service` | Ready-notifying Rust SSH daemon; requires successful network configuration |
| `compositor.service` | Ready-notifying Wayland session; conflicts with the text console |
| `console.service` | Text-console session; conflicts with the compositor |
| `otel-collector.service` | Ready-notifying [guest OTLP collector](telemetry.md#guest-otlp-collector), enabled by an HTTPS receiver URL |
| `multi-user.target` | Storage, clock, network, SSH and the OTLP collector |
| `graphical.target` | Multi-user services plus compositor |
| `console.target` | Multi-user services plus text console |

Targets have no process: they group requirements and become active when those
requirements are active. Graphics does not require networking, so its service
can run while network startup is pending; `graphical.target` reports reached
only after the whole group is ready.

The explicit boot argument is `hatos.target=graphical.target`,
`hatos.target=console.target`, or `hatos.target=multi-user.target`. The launch recipes select explicit targets. For compatibility,
`hatos.gui=1` selects `graphical.target`; absent that flag, the default
is `console.target`. An explicit target takes precedence. The standard
[host commands](commands.md) keep working.

## SD root handoff and recovery

PID 1 accepts `hatos.root=LABEL=hatos-root` or a `/dev/...` block path. It
waits up to ten seconds for the device and mounts the ext4 root read-only at
`/sysroot`. Before switching, it checks the boot directories, fstab, service
definitions, and executable files required by the requested target and the
console. Boot-critical symlinks in the image point to relative paths within the
root.

PID 1 moves `/dev`, `/proc`, `/sys`, and `/run` into the new root, then
calls `pivot_root`. If a step fails before the pivot, PID 1 reverses completed
moves, unmounts the new root, and activates `console.target` from the
initramfs. If rollback or manager startup fails, PID 1 supervises a shell
directly using the saved or inherited console descriptors. A full test
initramfs carries `/etc/hatos/full-system`, so the regular test recipes still
start the requested target when `hatos.root=` is absent.

After a successful pivot, PID 1 detaches the old initramfs and re-executes
`/sbin/init --switched-root`. The second stage reuses the virtual mounts and
imports the early boot record into the service journal. If exec fails, the
original PID 1 continues in place on the new root.

`just smoke-linux-root-handoff` exercises this path with the Linux fallback and
a disposable SD image. The normal boot recipes still load the full initramfs.

### Persistent mounts and degraded sessions

`storage.service` runs `hatos-mount` after the boot target is selected. On
the SD root it mounts `/data`, binds the persistent directories, and starts
swap. The full test initramfs has no fstab, so the service exits successfully
without mounting anything. The minimal recovery unit set contains only the
local console.

The compositor, console, and SSH server wait for storage to finish or
exhaust its retries. If storage fails, the session starts with the read-only
root and temporary files under `/tmp`. The multi-user target reports its
unmet storage dependency, and PID 1 publishes the failure in
`/run/hatos/degraded`. The launcher displays the storage status. Use
`hatosctl status storage.service` to inspect it and
`hatosctl restart storage.service` to retry. The record clears after a
successful retry.

On an SD-root reboot or poweroff, PID 1 stops the services and reaps
remaining guest processes. It deactivates swap, removes the data binds and
other storage mounts, and syncs before asking the kernel to reboot or power
off. It records the userspace teardown result before the shutdown-complete
journal entry and keeps the shutdown moving if an individual operation fails.

### Offline wall time

The Pi 3 B has no onboard real-time clock. PID 1 can seed the guest from
`hatos.clock_unix=SECONDS` before services start. Once storage settles,
`clock.service` reads `/data/var/lib/hatos/clock-unix` and advances
`CLOCK_REALTIME` to the later of the seed and the saved second if behind. The
console, graphical session and SSH server wait for this attempt. PID 1
times out startup after 15 seconds and releases session ordering once
the timed-out process exits. Use `hatosctl restart clock.service` to
retry after a timeout. Earlier
boot records and journal forwarding can still use the initial clock.

On the first SD boot, supply an accurate boot seed. Without
a seed or checkpoint the Rust kernel reports time since boot as seconds
since the Unix epoch. The service adds monotonic elapsed time since
initialization to the later of the seed and checkpoint. Manual UTC
changes affect only the running boot. Without either source the service
leaves the checkpoint absent. It saves newer whole seconds at startup
and every five minutes using a synced temporary file and rename. It accepts
dates from 2020 through 2099 UTC. It ignores malformed records, logs I/O
errors and retries on the next interval. Without persistent storage the
guest keeps its initial clock. Recovery does not start this service.

A hard stop can lose progress since the last successful save. The Pi
cannot count time while off. A restored or replaced card can move the
floor backward, and an incorrect future seed can move it forward. Verify
UTC independently before relying on certificate dates or update expiry.
There is no network synchronization. To correct a bad future checkpoint,
stop `clock.service`, remove the checkpoint, correct the boot seed on
the boot volume and reboot.

## Manage services inside HATOS

Run these in the Console app, a serial shell, or an [SSH session](networking-ssh.md):

```text
/bin/hatosctl status
/bin/hatosctl status sshd.service
/bin/hatosctl restart compositor.service
/bin/hatosctl stop compositor.service
/bin/hatosctl start compositor.service
/bin/hatosctl isolate multi-user.target
/bin/hatosctl isolate graphical.target
/bin/hatosctl update status
```

`hatosctl update` manages A/B releases through device nodes and, for `confirm`,
`trial` and `rollback`, PID 1; see [system updates](system-updates.md).

The client reports state, PID, successful start count, desired activation, and
an explanation. Operations acknowledge that a change is queued; use `status`
to observe completion. States are `inactive`, `starting`, `active`, `stopping`,
and `failed`. A target's status can briefly lag a service change by an event-loop pass.

Restarting or stopping graphics terminates its apps and discards their RAM-only
state. Use Super for ordinary app switching. SSH stays available during graphics
changes. Stopping/restarting `sshd.service` disconnects its clients; perform that
from the serial console if you need continuous control. Stopping
`network.service` also stops units requiring it, including SSH. Start the target
again to restore the complete group.

`start` pulls in a unit's requirements. `stop` disables that unit and its required
dependents, without automatically stopping unrelated requirements. `restart`
stops and starts the named unit; it also pulls its requirements back in.
`isolate` starts a target's requirement closure and stops units outside it.
Conflicting sessions are stopped before a replacement starts. Isolating to
`multi-user.target` leaves a running machine without graphics or a local shell;
SSH is the administration path.

## Read the service journal

Run these commands in the guest, over SSH or from the text console.

```sh
/bin/hatosctl logs
/bin/hatosctl logs sshd.service
/bin/hatosctl logs hatos-init
/bin/hatosctl logs -n 20
/bin/hatosctl logs sshd.service --grep 'READY' -n 5
/bin/hatosctl logs --stream stderr --since 10m
/bin/hatosctl logs compositor.service -i --grep 'error|panic' --follow
/bin/hatosctl logs --since 1733212345 --until 1733212400.500
```

Entries appear in collection order with a Unix timestamp in seconds and
milliseconds, unit name, service leader PID, and stream (`stdout`, `stderr`,
or `manager`). Output from a child that inherits a service's streams shares
the unit and leader PID. Manager records include process starts, exits, and
spawn failures. The synthetic `hatos-init` unit records guest boot and shutdown
events. Follow mode (`-f`) prints retained history and then polls for
new entries. Press Ctrl+C to stop following from an interactive shell.

Options combine with a unit and with `--follow` (`-f`):

- `-n N` or `--lines N` shows the newest N matching retained entries. With
  follow, `-n 0` starts after the journal position in the first, unit-validating
  reply and prints subsequent entries, including entries added while following starts.
- `--grep PATTERN` matches the raw message only, before display escaping or the
  truncation suffix. Matching is unanchored and uses [Rust regex syntax](https://docs.rs/regex/),
  which does not support backreferences or look-around. `-i` or `--ignore-case`
  enables Unicode-aware case-insensitive matching and requires `--grep`.
- `--stream LIST` selects comma-separated `stdout`, `stderr`, or `manager`.
- `--since TIME` and `--until TIME` select inclusive millisecond bounds. TIME
  is `now`, absolute Unix seconds with up to three fractional digits, or one
  relative duration such as `5m`, `-5m`, `2h`, or `1d`. An integer alone is
  absolute; compound durations are unsupported. Relative times resolve once at
  startup and do not slide while following. Relative times before the Unix epoch
  clamp to zero.

With `--until --follow`, the client stops after the deadline has passed and a
subsequent request catches up. A guest clock step can make that happen early or
late. Times use the guest wall clock, which normally starts near the epoch unless
forwarding seeds it. Copying absolute timestamps from this journal is useful even
without a seeded clock; clock steps can change timestamp order, but each entry is
still checked. Filters other than unit are client-side. History scans read the
retained journal in pages of eight and can take about 25 seconds for 4,096
entries, including when `-n` limits the output. `-n 0 --follow` skips the
history scan after its first reply. Entries that expire during a scan cause a warning.

The journal keeps the newest 4,096 entries across all services in RAM for the
current boot and retains up to 1,024 input bytes per message. It marks longer
lines as truncated and replaces invalid UTF-8. A slow reader can lose entries
as they expire. Service writes can block when their output buffers fill.
Ordering between stdout and stderr reflects collection order. Capture ends
with a bounded drain when the service leader exits.

### Boot log on disk (#588)

Once `storage.service` has mounted `hatos-data`, PID 1 writes every journal
record to `/data/var/log/hatos/boot-<sequence>-<unix-ms>.log` and syncs the file
after each record. The six-digit sequence is one past the newest existing log, so
boot order does not depend on the clock. Init prints `HATOS boot log: <path>` on
the console when the file opens. Records retained in RAM from before the mount
are written first.

Each line holds six tab-separated fields: time in milliseconds, unit, pid,
stream, truncated flag and message. Backslash, newline, carriage return and tab
are escaped as `\\`, `\n`, `\r` and `\t`. The newest four boot logs are kept, so
the previous boot's file survives the current boot. Pruning never removes the
current boot's file.

A write error stops the disk log and is reported on the console; the RAM journal
continues. On a switched-root shutdown, PID 1 writes what is pending and closes
the file before it releases `/data`, so records made after that point stay in
RAM only. Kernel messages and console output that does not pass through a
service's capture are not in this file.

Services with `console = true` keep their terminal streams. Their lifecycle
events still appear in the journal. Kernel messages, early PID 1 boot errors,
interactive terminal output, and diagnostics sent directly to a device remain
on their existing paths. The compositor also mirrors its diagnostics to the
serial port for the QEMU input tests.

## Forward the journal to Kudzu

Install the collector on the QEMU host, then start a guest with forwarding enabled.

```sh
just journal-install
just run-forwarding
# For the graphical guest
just gui-forwarding
```

The collector's state and archive directories must be real directories owned by
the collector's effective UID with group and other write bits clear (for example,
`0700`, `0750`, or `0755`). Startup rejects symlinks and non-directories at
either path, reports invalid directories before opening SQLite, and does not
automatically `chmod` or `chown` existing directories. It creates missing state
and archive directories (and any missing ancestors created along the state path)
with mode `0700` subject to `umask`. Configure both paths beneath trusted
ancestors; existing ancestor directories are trusted and left unvalidated.
Archive staging uses exclusively created random temporary files in the archive
directory.

`hatos-logd.service` runs under the current user's systemd manager. By default
it listens on `127.0.0.1:6514`. QEMU user networking exposes that host address
to the guest as `10.0.2.2`. To also accept authenticated mutual-TLS logs from a
physical board on the LAN (such as a Raspberry Pi 3 B), set `HATOS_LOGD_BIND`
and `HATOS_LOGD_EXTRA_IPS` when installing:

```sh
HATOS_LOGD_BIND=0.0.0.0:6514 HATOS_LOGD_EXTRA_IPS=192.168.1.199 just journal-install
```

### Forward logs to OpenObserve

When `~/.config/hatos-openobserve/credentials.env` exists (`just telemetry-install`),
`hatos-logd` also posts every committed batch to the local OpenObserve stream
`hatos_logs` (`POST /api/default/hatos_logs/_json`, search with `type=logs`). SQLite and
the archives stay the durable store. A background thread behind a bounded queue (256
batches) does the posting; when OpenObserve is down or slow the batch is dropped, one
line is logged per failure streak, and ingestion is never delayed. Fields: `_timestamp`
(receive time, microseconds, because guest clocks can be wrong), `guest_timestamp`,
`host_name`, `unit`, `pid`, `kind`, `message`, `sequence`. Set
`HATOS_LOGD_OPENOBSERVE=off` to disable; `HATOS_OTEL_UPSTREAM`, `HATOS_OTEL_ORG` and
`HATOS_OTEL_CREDENTIALS` override the target. The startup line says
`OpenObserve log forwarding on|off`. Limits: dropped batches are not retried or replayed;
a record re-sent after a reconnect (SQLite ignores the duplicate) is forwarded again; the
MCP `search_logs` tool reads this stream. Verified with a probe record on the host, queried
through MCP; no guest (QEMU or Pi) has forwarded through it yet.

That writes a `hatos-logd.service.d/listen.conf` systemd drop-in and adds the
extra IP(s) to `server.pem`'s Subject Alternative Name list while keeping
`127.0.0.1`, `10.0.2.2`, and strict mutual-TLS client certificate verification.
The guest sends RFC 5424 syslog messages over RFC 5425 TLS (`rustls` with the
pure-Rust `rustls-rustcrypto` provider, so the guest compiles no C; tested with
the P-256 development certificates) with
octet-counted framing. Both peers authenticate with certificates issued by a
dedicated development CA. The guest checks the collector certificate against the
configured IP address. Each boot uses a hostname of `hatos-` followed by 32
lowercase hexadecimal digits and has its own syslog sequence numbers. The collector
deduplicates on `(host, sequenceId)` while entries remain in SQLite. A hostname
with a 36-character UUID-form suffix is stored without a sequence and is not
deduplicated; this changes the collector's previous recognition of that form.
The collector accepts only ASCII digits in PRI and sequenceId; it still tolerates
a leading zero in PRI. A non-numeric sequenceId is stored without a sequence.
Only sequenceId values from 1 through 2147483647 are used for deduplication;
out-of-range values are stored without a sequence.
[RFC 5424](https://www.rfc-editor.org/rfc/rfc5424.html) ·
[RFC 5425](https://www.rfc-editor.org/rfc/rfc5425.html)

The installer creates development credentials under
`${XDG_CONFIG_HOME:-$HOME/.config}/hatos-logd/tls`. Forwarding-enabled launch
commands pass the CA and guest identity in a private supplementary initramfs and
seed the guest clock from the host for TLS validation. The normal boot commands
leave forwarding disabled. To opt in using an existing image, run
`HATOS_JOURNAL_FORWARD=10.0.2.2:6514 just boot` or use `boot-gui`.
For another receiver, set `HATOS_JOURNAL_FORWARD` to its IP and port and
`HATOS_JOURNAL_TLS_DIR` to the directory containing `ca.pem`, `client.pem`, and
`client.key`. The guest kernel options are `hatos.journal_forward=IP:PORT` and
`hatos.clock_unix=SECONDS`. A deployment with an accurate RTC can use its
existing clock.

The forwarder retries from the guest's retained journal when the receiver becomes
unreachable, reading a retried page again at the same cursor. A long outage or
burst can evict entries from the 4,096-entry ring before delivery. Kudzu commits
received frames before completing the TLS close. A timeout between frames is an
RFC 5425 §4.4 idle closure and is acknowledged with `close_notify`. A timeout
inside a frame closes without `close_notify`, so the forwarder resends the page;
collector deduplication drops frames already stored from that page.
Other syslog receivers may use different storage semantics. An abrupt VM exit
can lose entries still in the guest.

### Verify ingestion on the host

On Kudzu, start an installed collector with
`systemctl --user start hatos-logd.service`. Check the service and query SQLite
to confirm that it has received guest records.

```sh
systemctl --user is-active hatos-logd.service
state="${XDG_STATE_HOME:-$HOME/.local/state}/hatos-logd"
sqlite3 -readonly -header -column "$state/recent.sqlite3" <<'SQL'
SELECT count(*) AS entries,
       count(DISTINCT host) AS boots,
       datetime(max(received_at), 'unixepoch', 'localtime') AS last_received_local
FROM logs;

SELECT host AS boot_id, timestamp AS guest_utc, message
FROM logs
WHERE unit = 'hatos-init'
ORDER BY id DESC
LIMIT 20;
SQL
```

The row count covers records still in SQLite. The last receipt time uses the
host clock, and the lifecycle rows show the guest clock. Match startup and
shutdown records by boot ID. An active service status only confirms that the
collector is running.

On December 2, 2026, Kudzu's ingestion check found 38 SQLite entries across two
QEMU boots. The console boot included a graceful shutdown, and the graphical
boot included 21 compositor entries. No gzip archives had been created at that
check. On December 3, 2026, a physical Raspberry Pi 3 B booting the experimental
Rust kernel over copper Ethernet forwarded 20 boot and service records over
mutual TLS to `192.168.1.199:6514`, verified in `recent.sqlite3` and `logs_fts`.

For agent-assisted operation, see the [HATOS collector skill](../.agents/skills/hatos-collector/SKILL.md).

### Search and retention on the host

```sh
state="${XDG_STATE_HOME:-$HOME/.local/state}/hatos-logd"
sqlite3 -readonly "$state/recent.sqlite3" "
  SELECT logs.timestamp, logs.unit, logs.message
  FROM logs JOIN logs_fts ON logs.id = logs_fts.rowid
  WHERE logs_fts MATCH 'shutdown'
  ORDER BY logs.id DESC;"
journalctl --user -u hatos-logd.service
```

Recent entries are searchable in SQLite FTS5 for up to seven days from host
receipt, with a target of 50,000 rows. The collector runs retention at startup
and about once per minute, so a burst can temporarily exceed that count. It
writes older rows to gzip-compressed JSON Lines under `$state/archives/` before
removing them from SQLite and its search index. Archive files expire after 30
days or when the archive directory exceeds 256 MiB. Each row includes the
original syslog frame as `wire_hex`. Use `gzip -dc` to read an archive.
SQLite and archives live outside the guest and survive VM restarts.

### Shut down the guest

Run `/bin/hatosctl poweroff` from the guest console or over SSH. PID 1 records the
request, stops supervised services, records completion, and allows up to eight
seconds for the enabled forwarder to send the remaining entries before invoking
Linux poweroff. SSH disconnects during service shutdown. Closing QEMU directly
or replacing a graphical VM from the host skips this guest shutdown path.

## OpenTelemetry store on Kudzu (OpenObserve)

Kudzu runs [OpenObserve](https://openobserve.ai) (AGPL-3.0, host-only dev tool, never
shipped in a guest image) in a pinned rootless Podman container
(`hatos-openobserve.service`, a quadlet) and `hatos-otel-gateway.service`, the
mutual-TLS front end that guests send OTLP/HTTP to. Both are systemd user units
that start with the user manager (the installer enables lingering).

```sh
just journal-install    # once: creates the development CA and certificates
just telemetry-install  # builds the gateway, writes credentials, starts both services
HATOS_OTEL_BIND=0.0.0.0:4318 just telemetry-install  # also listen on the LAN, for a Pi
just smoke-telemetry    # posts a span through the gateway and finds it in OpenObserve
```

- The OpenObserve UI and API listen on `127.0.0.1:5080` only. The first
  `just telemetry-install` pulls the image, which can take a few minutes.
- Credentials live in `~/.config/hatos-openobserve/credentials.env` (mode 0600,
  created once with a random password) and are used only by OpenObserve and the
  gateway; guests never see them. Data is under `~/.local/state/hatos-openobserve`
  with 14-day retention; OpenObserve's own usage reporting is off.
- `just telemetry-install` also imports `config/openobserve/dashboards/*.json`
  (replacing dashboards of the same title). Launch recipes pass the telemetry
  arguments to guests unless `HATOS_OTEL=off`; `HATOS_INSTANCE=name` overrides the
  instance name (see [telemetry](telemetry.md#opentelemetry-export-to-kudzu)).
- `just telemetry-install` also installs `hatos-mcp.service`, the read-only agent endpoint on
  `127.0.0.1:5090` (see [telemetry](telemetry.md#mcp-endpoint-for-ai-agents)).
- The gateway uses the collector's certificates from `~/.config/hatos-logd/tls`,
  so a guest needs the same client certificate as for journal forwarding.
- Operate with `systemctl --user status hatos-openobserve.service hatos-otel-gateway.service`
  and `journalctl --user -u hatos-otel-gateway.service`. See
  [telemetry](telemetry.md#opentelemetry-export-to-kudzu) for what is recorded.

## Add a service

Package a Rust executable using the [crate tutorial](creating-crates.md), then
create `config/units/example.service`:

```toml
description = "Example Rust network service"
requires = ["network.service"]
after = ["network.service"]

[service]
exec = ["/bin/example", "--listen", "0.0.0.0:1234"]
kind = "notify"
restart = "on-failure"
restart_ms = 1000
timeout_start_ms = 30000
console = false
```

Add `example.service` to the `requires` list of the appropriate target. The build
automatically embeds all files from `config/units/` into `/etc/hatos/units/`.
A running manager loads configuration at boot; rebuild/restart the VM after edits.

| Field | Meaning |
| --- | --- |
| `description` | Required human-readable description |
| `requires` | Pull in dependencies; wait for them to be active; stop when they lose activation |
| `after` | Ordering only; does not pull in a unit; waits for a requested unit to become active or fail |
| `conflicts` | Mutually exclusive activation; requesting one stops the other and its required dependents |
| `service.exec` | Absolute executable plus literal arguments; no shell expansion |
| `service.kind` | `simple` (default): active after exec; `oneshot`: active after successful exit; `notify`: explicit readiness |
| `service.restart` | `no` (default), `on-failure`, or `always`; `always` is invalid for one-shots |
| `service.restart_ms` | Positive restart delay; default 1000 ms |
| `service.timeout_start_ms` | Positive readiness/completion deadline; default 30000 ms |
| `service.console` | Inherit manager stdin, stdout, and stderr when true. The default uses `/dev/null` for stdin and the journal for stdout and stderr |

A target file contains only common fields, without `[service]`. HATOS's
`requires` is stronger than systemd's `Requires=` alone: it also waits for
activation and continuously tracks availability. Use `after` for ordering a
unit that is not itself required. Failed requirements leave dependents waiting;
status distinguishes that from their own process failing.

For `notify`, depend on `hatos-service` and call `hatos_service::ready()?` after
binding sockets and completing initialization. The manager supplies
`HATOS_NOTIFY_SOCKET`; the helper sends `READY=1`. It does nothing when the program
runs outside a managed service. SSH notifies after binding port 22; the compositor
after creating its protocol/display endpoints and starting the launcher. This
does not promise that the launcher has presented its first frame.

## Failure and termination policy

The manager validates every unit before starting any: malformed TOML, unknown
fields, missing references, dependency cycles, invalid commands, and inconsistent
service sections are errors. Core mount or configuration failure logs a fatal
error and keeps PID 1 alive without attempting partial service startup.

Persistent daemons currently use `restart = "always"`; network configuration uses
`on-failure`. Automatic retries wait one second by default. Five start attempts
within 60 seconds trigger a failed state; an explicit `start` or `restart` resets
that limit. A one-shot success remains active without a process. Startup timeout
terminates the process and follows its restart policy.

Each service starts in its own process group. Stops send SIGTERM and escalate to
SIGKILL after two seconds. When a leader exits, PID 1 kills remaining members of
that process group and reaps adopted children. Process groups do not contain
detached sessions; arbitrary detached processes are not guaranteed to be
terminated. Reliable descendant cleanup requires per-service containment.

The private Unix datagram endpoint for service control and the journal is
`/run/hatos-init/control.sock`, beneath a mode-0700 directory. It handles bounded
requests without blocking the supervisor on a client read. All current guest
processes run as root; neither the control endpoint nor readiness notifications
provide isolation between those processes.

Not implemented: cgroups, privilege separation, socket/timer activation,
configuration reload, install/enable symlinks, service health watchdogs,
resource limits, or mount units. Core mounts remain bootstrap operations.
These can be added when an actual service needs them.

## Verification

`just smoke-services` uses an isolated graphical-capable QEMU and real SSH to
check dependency readiness, graphics restart and old-launcher cleanup, target
switches, SSH continuity across graphics changes, explicit SSH stop/start,
unknown-unit rejection, and journal filtering and live follow across a restart.
Logs are `build/services-smoke.log` and
`build/services-smoke-session.txt`. Rust tests cover dependency validation,
target selection, conflicts, readiness, restart policy, and start limits.
See [testing](testing.md) and [troubleshooting](troubleshooting.md).

Implementation: [manager](../crates/hatos-init/src/services.rs),
[process boundary](../crates/hatos-init/src/process.rs),
[unit schema](../crates/hatos-service/src/unit.rs),
[control client](../crates/hatosctl/src/main.rs).

Pattern references: [systemd services](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html),
[unit dependencies](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html),
[targets](https://www.freedesktop.org/software/systemd/man/latest/systemd.target.html).

### hatosctl size

With Rust 1.100.0, the locked `aarch64-unknown-linux-musl` release build and
`aarch64-linux-gnu-strip`, the full guest build previously produced a
1,577,256-byte `hatosctl`; the isolated default-feature build was 1,446,184
bytes. Building `hatosctl` separately with the complete Unicode features but
without `regex` performance features produces 1,184,040 bytes, a 393,216-byte
(24.9%) reduction from the full guest build. The 800,000-byte target is a
working target, not a build limit. The Unicode tables and regex parser still
have a material size cost; matching may be slower without the performance
features. Separate Cargo invocations prevent `hatos-ff-search` and other guest
packages from re-enabling those features through feature unification. Both
kernel build paths check the isolated feature graph before packaging.

With `hatosctl update` (ed25519, SHA-256 and the release code from
`hatos-release`), a plain `cargo build --release --locked --target
aarch64-unknown-linux-musl -p hatosctl` produced a 1,249,640-byte binary
(strip enabled by the release profile). That build did not use the isolated
no-performance-feature graph described above, so it is not directly comparable
to the 1,184,040-byte figure.
