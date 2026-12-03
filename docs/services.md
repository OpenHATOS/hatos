# System services and targets

[Wiki home](README.md) · [Architecture](architecture.md) · [Creating crates](creating-crates.md)

## Ownership

`hatos-init` is the Rust system manager and remains PID 1. It mounts the core
kernel filesystems, loads unit definitions, activates a boot target, reaps
children, and supervises system services. It has no compositor, Slint, app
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
| `network.service` | One-shot static IPv4 configuration; remains active after success |
| `sshd.service` | Ready-notifying Rust SSH daemon; requires successful network configuration |
| `compositor.service` | Ready-notifying Wayland session; conflicts with the text console |
| `console.service` | Text-console session; conflicts with the compositor |
| `multi-user.target` | Network and SSH, without a local UI |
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
```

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
/bin/hatosctl logs compositor.service --follow
```

Entries appear in collection order with a Unix timestamp in seconds and
milliseconds, unit name, service leader PID, and stream (`stdout`, `stderr`,
or `manager`). Output from a child that inherits a service's streams shares
the unit and leader PID. Manager records include process starts, exits, and
spawn failures. Follow mode (`-f`) prints retained history and then polls for
new entries. Press Ctrl+C to stop following from an interactive shell.

The journal keeps the newest 4,096 entries across all services in RAM for the
current boot and retains up to 1,024 input bytes per message. It marks longer
lines as truncated and replaces invalid UTF-8. A slow reader can lose entries
as they expire. Service writes can block when their output buffers fill.
Ordering between stdout and stderr reflects collection order. Capture ends
with a bounded drain when the service leader exits.

Services with `console = true` keep their terminal streams. Their lifecycle
events still appear in the journal. Kernel messages, early PID 1 boot errors,
interactive terminal output, and diagnostics sent directly to a device remain
on their existing paths. The compositor also mirrors its diagnostics to the
serial port for the QEMU input tests.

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
that process group and reaps adopted children. This cleans up compositor-owned
apps on restart. Process groups are not cgroup containment: descendants that
create a new session/group can escape this cleanup. SSH PTY sessions create new
sessions; closing their daemon also closes PTY masters, but arbitrary detached
processes are not guaranteed to be contained.

The private Unix datagram endpoint for service control and the journal is
`/run/hatos-init/control.sock`, beneath a mode-0700 directory. It handles bounded
requests without blocking the supervisor on a client read. All current guest
processes run as root; neither the control endpoint nor readiness notifications
provide isolation between those processes.

Not implemented: cgroups, privilege separation, socket/timer activation,
configuration reload, install/enable symlinks, watchdogs, resource limits, mount
units, or orderly whole-system shutdown. Core mounts remain bootstrap operations.
These can be added when an actual service needs them.

## Verification

`just smoke-services` uses an isolated graphical-capable QEMU and real SSH to
check dependency readiness, graphics restart and old-launcher cleanup, target
switches, SSH continuity across graphics changes, explicit SSH stop/start,
unknown-unit rejection, and journal filtering and live follow across a restart. Logs are `build/services-smoke.log` and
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
