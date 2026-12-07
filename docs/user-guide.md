# Using HATOS

[Wiki home](README.md) · Prerequisite: [Getting started](getting-started.md)

## The graphical console

Launch with `just gui` on the host. The initial screen is Applications: a
vertically scrollable two-column grid of named icons. Click Console for shell
commands, System Monitor for gauges, or another app. A running app resumes its
existing process. Super/Windows returns to the launcher without closing it;
the Apps button does the same. See [launcher and app lifecycle](launcher.md).

Mouse and tablet input supports motion, left click, and wheel scrolling.
Keyboard input uses a basic US layout. Open **Accessibility** in the Launcher
header (or press **F2**) to switch between Dark, Light, High Contrast Dark, and
High Contrast Light themes, scale UI text up to **200%**, or enable reduced
motion. Use **Ctrl+Alt+=**, **Ctrl+Alt+-**, and **Ctrl+Alt+0** to zoom the
display in/out/reset (`1.0x`–`4.0x`). Open Console to start a local Brush
session on a guest PTY. Type directly at the prompt. The Apps button returns to the launcher.

```sh
cd /tmp
pwd
ls -la /bin
printf '%s\n' "two words" alpha | sort
```

Arrow keys edit commands and recall session history. Tab completes commands and
paths, Ctrl+C interrupts a foreground command, and Ctrl+D at an empty prompt
exits the shell. Press Enter to start a new session after it exits. Returning
to Applications keeps the current session, working directory, and history.

The terminal displays 96×36 monochrome cells. Scrollback, clipboard access,
and mouse reporting are unavailable. Some full-screen programs require more
terminal features than Console provides. See [networking and SSH](networking-ssh.md)
for the bundled Brush and uutils versions.

## System Monitor gauges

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

## Files search

Open Files and enter a directory such as `/bin`. Leave Search empty and press
Enter to browse that directory. Enter a fuzzy filename or path query such as
`htosshll` in Search and press Enter to search recursively using the same FFF
engine as the `fff` command. Search requires a directory below `/`. The app
shows up to sixteen matches, relative to the selected directory.

## Files and persistence

With the SD root and working storage, files under `/home`, `/var`,
`/usr/local`, and `/etc/local` live on the journaled data partition. Your
shell uses `/root`, which resolves to `/home/root`. Rebuilding the boot and
root partitions preserves the data partition. The Linux QEMU persistence
smoke exercises this with an abrupt VM stop, a guest reboot, and a clean
poweroff.

The regular initramfs VM still starts with temporary guest files. `/run`
and `/tmp` are runtime storage. Guest paths are separate from the host
checkout.

If the launcher reports **Storage unavailable**, open Console and run
`hatosctl status storage.service`. The session stays available and
`/tmp` remains writable. `hatosctl restart storage.service` retries the
mounts. Files written while persistent storage is unavailable should be
copied to a persistent directory after it recovers.

To add a lasting application, change the repository and rebuild it using the
[crate tutorial](creating-crates.md), rather than trying to install it through
the guest console.

Related: [commands](commands.md) · [telemetry](telemetry.md) · [troubleshooting](troubleshooting.md)

## Manage system services

Run `/bin/hatosctl status` in the Console or SSH shell to inspect PID 1 units.
Graphics and SSH are independent services. Restarting graphics closes its apps;
use Super to switch apps without losing state. See [services and targets](services.md).

The clock displays `--:--:--` when guest uptime is unavailable or its first token is malformed. Valid fractional seconds are truncated; zero displays `00:00:00`.
