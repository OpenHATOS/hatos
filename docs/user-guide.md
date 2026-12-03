# Using HATOS

[Wiki home](README.md) · Prerequisite: [Getting started](getting-started.md)

## The graphical console

Launch with `just gui` on the host. The initial screen is Applications: a
vertically scrollable two-column grid of named icons. Click Console for shell
commands, System Monitor for gauges, or another app. A running app resumes its
existing process. Super/Windows returns to the launcher without closing it;
the Apps button does the same. See [launcher and app lifecycle](launcher.md).

Mouse/tablet input supports motion, left click, and wheel scrolling. Keyboard
input uses a basic US layout. In Console, the top row shows measurements, the
main area shows output, and the bottom field accepts a command on Enter.

Try these **guest** commands, one line at a time:

```text
help
uname
pid
ls /bin
cat /proc/uptime
echo hello from HATOS
```

`pid` reports the shell process that executes that submission, not the PID of
the GUI or of init. PID 1 is always `hatos-init` in the normal boot workflow.

The console retains the last ten transcript lines. There is no scrollback UI,
command history, completion, clipboard integration, quoting, redirection,
pipeline support, or job control. It is a command console, not a terminal
emulator running a POSIX shell.

Each graphical submission starts a new `/bin/hatos-shell --command` process.
Consequently, `cd /somewhere` does not change the next submission's directory.
Use absolute paths such as `ls /proc` and `/bin/hatos-hello` for predictable
results. All arguments are split on whitespace; quote characters are not parsed
as shell syntax. See [command semantics](commands.md).

Commands run synchronously. A slow command blocks that app's input and gauges until it finishes; the separate
compositor can still return to the launcher with Super. Run only short commands while exploring this proof of concept.

## The four gauges

| Gauge | How to interpret it |
| --- | --- |
| SoC temperature | Emulated Pi sensor; normally near 25 °C, not the host CPU temperature |
| CPU usage | Guest-wide utilization from successive kernel CPU-time samples |
| RAM usage | Memory not considered available by the guest kernel |
| Runtime filesystem | Allocated space in the guest's 64 MiB `/run` tmpfs |

Gauges refresh once per second while that app is visible and its event loop is
free. Hidden rendering/sampling pauses, but app state remains intact. CPU measurement
needs a fresh pair of samples at startup or after returning to that app. A missing source shows `Unavailable`; an empty
bar in that state does not mean a genuine zero reading. Temperature uses a
0–100 °C display scale. The bars are measurements, not alarm thresholds or
thermal-management controls.

The runtime filesystem is RAM-backed. Its usage overlaps RAM usage and must
not be added to it. There is no emulated persistent disk. Details and formulas
are in [telemetry](telemetry.md).

## Headless console

Use `just run` to build and start the serial shell, or `just boot` for an
existing image. In this mode, `cd` persists within the interactive shell.
`exit` ends that shell, after which PID 1 starts a fresh one. It does not shut
down the VM. Use QEMU's **Ctrl+A, then X** to stop a headless VM.

The shell's startup banner still says “First userspace process”; its numeric
PID is the shell's actual PID. The architecture has since split out a separate
PID 1. See [boot architecture](architecture.md).

## Stopping and restarting

Close the QEMU GUI window to stop the graphical VM. If QEMU grabs input,
**Ctrl+Alt+G** releases the grab. The shell advertises `reboot` and `poweroff`,
but they are only enabled when the shell itself is PID 1; that is not the
normal HATOS configuration. They do not currently stop a normal GUI or
headless session. There is no graceful system-wide shutdown command yet.

If an app exits, its process and cached surface are removed. A foreground app
exit returns to the launcher; the next click starts that app afresh. Launcher
exit causes it to restart. If the compositor exits, PID 1 restarts the graphical
session; ordinary session cleanup stops its owned app processes.

## Files and persistence

Everything inside the current VM is temporary. `/bin` and `/init` come from the
embedded image. `/proc`, `/sys`, and `/dev` are kernel interfaces; `/run` is a
bounded temporary filesystem. Stopping the VM loses guest changes, and the
next boot starts again from the built image. Guest paths are not shared with
the host checkout.

To add a lasting application, change the repository and rebuild it using the
[crate tutorial](creating-crates.md), rather than trying to install it through
the guest console.

Related: [commands](commands.md) · [telemetry](telemetry.md) · [troubleshooting](troubleshooting.md)

## Manage system services

Run `/bin/hatosctl status` in the Console or SSH shell to inspect PID 1 units.
Graphics and SSH are independent services. Restarting graphics closes its apps;
use Super to switch apps without losing state. See [services and targets](services.md).

The clock displays `--:--:--` when guest uptime is unavailable or its first token is malformed. Valid fractional seconds are truncated; zero displays `00:00:00`.
