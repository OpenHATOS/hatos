# Troubleshooting

[Wiki home](README.md) · [Setup](getting-started.md) · [Testing](testing.md)

## Start with the failing layer

| Symptom | First checks |
| --- | --- |
| Cargo cannot cross-link | Rust target, ARM64 linker, native dependency configuration |
| Linux build lacks a requested feature | Resolved `.config` and Kconfig dependencies |
| Guest never reaches a prompt | `build/qemu-smoke.log` and initramfs packaging |
| Blank GUI | Wayland smoke log, framebuffer DTB, kernel console/display drivers |
| GUI renders but cannot type | USB enumeration, evdev, console keyboard mode, Wayland seat |
| Gauge unavailable | Source interface, mount, driver, sampling state |
| New executable missing | Generated manifest source and whether the VM was restarted |

## Missing compiler, target, or dependency

Run on the host:

```sh
rustc --version
rustup target list --installed
aarch64-linux-gnu-gcc --version
```

The repository toolchain must include `aarch64-unknown-linux-musl`. A cross-build
that asks pkg-config for host libraries is not solved by pointing it at arbitrary
x86-64 packages. Use target-built libraries or appropriate crate features.
[Development workflow](development.md) explains the host/guest boundary.

If `--locked` rejects an intentional dependency edit, run the appropriate Cargo
command without `--locked` to update Cargo.lock, review the diff, and commit it.
Do not delete the lockfile as a routine repair.

## Linux source or configuration problems

Initialize the pinned submodule:

```sh
git submodule update --init --recursive
git -C linux status --short
```

Edit `config/qemu-pi3.config`, not only the generated `.config`. A requested
symbol can be removed when prerequisites are missing. For example, the thermal
driver depends on thermal/device-tree support, and full tmpfs depends on shared
memory support. See [kernel build](kernel-build.md).

An interrupted compiler can leave incomplete generated objects. First confirm
that no build is still running. Rebuild; if object/archive corruption persists,
remove or move aside only the generated `build/linux-qemu` tree and build again.
Do not delete `linux/` or your source changes to repair generated output.

## GUI will not open

Check that the host has a graphical session and QEMU supports GTK:

```sh
qemu-system-aarch64 -display help
```

If GTK cannot use the current host backend, try `GDK_BACKEND=x11 just gui`.
For a server without a display, use `just smoke-wayland` to exercise the guest
renderer without opening a host window.

A second GUI launch can conflict with `build/qemu-gui.pid`. Close the existing
window first. If a PID file appears stale, inspect the recorded process and
its command line before terminating anything; PIDs can be reused. The project
uses daemonized QEMU, so the launching shell's exit does not mean the VM stopped.

## Blank framebuffer or compositor restart loop

Run `just smoke-wayland` and inspect `build/wayland-smoke.log`. Useful milestones:

```text
Run /init as init process
HATOS init PID 1 starting /bin/hatos-compositor
WAYLAND COMPOSITOR READY: /run/hatos/wayland-0
WAYLAND FRAME PRESENTED: xdg-shell wl_shm 1024x768
```

If init runs but the compositor cannot initialize the event backend, check
`CONFIG_EPOLL=y` and `CONFIG_UNIX=y`. If the framebuffer is missing, check
`FB_SIMPLE`, `FB_DEVICE`, the generated display DTB, and matching QEMU dimensions.
The graphical recipe must use `build/qemu-pi3-display.dtb`, not just the
unmodified upstream board DTB.

Compositor failure causes PID 1 to restart the session, up to five starts per
60 seconds; inspect `/bin/hatosctl status compositor.service` and use `start`
after fixing a failure or reaching the limit. A regular app failure
returns to the launcher if necessary.
Repeated compositor startup messages indicate that loop, not a stable boot.
An ordinary app exit is handled inside the compositor and should not restart
other applications.
Look for the first error before the repeated messages. Protocol errors often
mean dimensions/format, pool bounds, or configure acknowledgment do not match
[the Wayland contract](gui-wayland.md).

## Keyboard does not work

Wait for the USB device to enumerate; the GUI may appear first. The smoke log
should include `QEMU USB Keyboard`. Check the QEMU `-device usb-kbd` option and
kernel USB DWC2, HID, and evdev configuration. The compositor must be able to
read `/dev/input/event*`.

Click the QEMU window to focus it. The keyboard uses a basic US mapping. International keys, touch, relative mouse devices, and
non-left buttons are outside the current contract. For launcher clicks, verify
`-device usb-tablet` and `QEMU USB Tablet` enumeration as well as the keyboard. If input is grabbed, Ctrl+Alt+G releases
it to the host.

## Command behaves differently from Fedora

HATOS does not ship Bash or coreutils. Its shell splits arguments on whitespace;
it does not parse quotes, pipes, redirection, or flags like the Fedora commands
you may expect. Use the [guest command reference](commands.md).

A graphical `cd` does not persist because the next command starts a fresh shell
process. `exit` is not a VM shutdown command. `reboot` and `poweroff` are refused
by a shell that is not PID 1. Close QEMU to stop the VM.

A long command blocks that app's event loop and pauses its gauges; Super still
returns to the launcher through the independent compositor. The current
console has no general cancellation/job-control mechanism. Return to the launcher to use another app, or restart the VM if needed.
General cancellation still requires asynchronous execution support.

## Gauges are unavailable or surprising

See [telemetry](telemetry.md) for formulas and units.

- Temperature: check `/sys/class/thermal`, zone types, and the BCM2835 thermal
  driver. A fixed value near 25 °C is expected in QEMU.
- CPU: allow two valid samples. It measures guest time, not host utilization.
- RAM: requires `MemTotal` and `MemAvailable`; reserved guest memory explains
  why the denominator is less than the QEMU allocation.
- Runtime filesystem: requires full SHMEM/TMPFS support and PID 1's 64 MiB
  `/run` mount. An unlinked open Wayland buffer still consumes filesystem blocks.

The graphical console can inspect interfaces with `ls /sys/class/thermal`,
`cat /proc/meminfo`, and `cat /proc/mounts`. There is no `df` utility in the
default image; the filesystem gauge uses the kernel API directly.

## An edit has no effect

`just boot` and `just boot-gui` do not rebuild. `just build` does not update an
already-running VM. Rebuild, close the old VM, and launch the new artifacts.
A new binary also needs an entry in the source manifest heredoc; see
[creating crates](creating-crates.md).

## Launcher navigation or state problems

If Super activates Fedora instead of HATOS, grab QEMU input or click the Apps
control. Launcher scrolling uses the guest USB tablet wheel; inspect
`just smoke-launcher` output to separate host grabs from guest input bugs.

A running tile resumes its existing process. Notes should keep its text across
switching; it does not survive app exit or VM shutdown. Inspect `APP START`,
`APP FOCUS`, `APP RESUME`, and `APP EXIT` diagnostics in
`build/launcher-smoke.log`. Repeated starts for the same app during a resume
sequence indicate a lifecycle failure. The compositor's status file is
`/run/hatos/running`, and the catalog is in `hatos-apps`.

## Reporting a problem

Include the commit, host environment, exact recipe, first relevant error,
resolved configuration when relevant, and the matching smoke log. For UI issues,
include the framebuffer screenshot and reproduction steps. Distinguish native
host tests from guest execution; avoid interpreting one as the other.

## SSH connection failures

Use a VM started after the network-enabled build. Confirm localhost port 2222 is
free before booting; change `HATOS_SSH_PORT` for both boot and client if needed.
`build/ssh/known_hosts` must match the host key embedded in the running image.
After key regeneration, rebuild and restart the VM. Do not disable host-key
verification to hide a mismatch. See [networking and SSH](networking-ssh.md).

## Service startup and targets

Inspect `/bin/hatosctl status` over SSH or the serial console. `waiting for
dependencies` means a required unit has not reached active state. Check that
unit first. A start-limit failure needs an explicit `start` or `restart` after
addressing its cause. Invalid unit files or failed core mounts produce a fatal
PID 1 boot diagnostic and prevent partial startup. Rebuild/restart after editing
`config/units/`; there is no live configuration reload. See [services](services.md).
