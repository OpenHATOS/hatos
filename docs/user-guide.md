# Using HATOS

[Wiki home](README.md) · Prerequisite: [Getting started](getting-started.md)

## The graphical console

Launch with `just gui` on the host. HATOS opens one fullscreen Slint application
inside a QEMU window. The top row shows guest measurements; the main area shows
command output; the bottom field accepts a command when you press Enter.
Keyboard input uses a basic US layout. Pointer interaction is not implemented
inside the guest UI; the host window still has QEMU's own menus and controls.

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

Commands run synchronously. A slow command blocks UI input and gauge refreshes
until it finishes. Run only short commands while exploring this proof of concept.

## The four gauges

| Gauge | How to interpret it |
| --- | --- |
| SoC temperature | Emulated Pi sensor; normally near 25 °C, not the host CPU temperature |
| CPU usage | Guest-wide utilization from successive kernel CPU-time samples |
| RAM usage | Memory not considered available by the guest kernel |
| Runtime filesystem | Allocated space in the guest's 16 MiB `/run` tmpfs |

Gauges refresh once per second when the UI event loop is free. CPU measurement
needs an initial pair of samples. A missing source shows `Unavailable`; an empty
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

If the GUI client exits, the compositor exits and PID 1 restarts the graphical
session after about a second. This clears its transcript and other process
state; this behavior is a development supervisor, not session persistence.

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
