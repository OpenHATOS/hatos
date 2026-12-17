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

## SD image, recovery console, and storage warnings

If the host reports a generation mismatch, build the image for the kernel you
intend to boot with `just sd-image-rust` or `just sd-image-linux`. If the image
is in use, stop the guest before retrying. If the image changed while locking,
let the other writer finish and retry. Image updates preserve partition 4. A
layout mismatch may require backing up the data and recreating the image with
`just sd-reset`, which erases the data partition.

`starting recovery` means PID 1 is still in the boot initramfs. Read the preceding
reason for a missing root or failed preflight. Preflight names the missing or
invalid boot-critical file or service. On headless Pi QEMU boots use serial.
Graphical boots select `console=tty1` on either kernel. At the `hatos>` prompt,
type `help` with the virtual USB keyboard. Use `/bin/hatosctl poweroff` to exit.

On the Rust kernel, the last `console=` argument selects the input device.
The direct Pi SD staging recipe lists serial last. With `tty1` last and a USB
boot keyboard detected at startup, the embedded archive mirrors output to the
1024×768 RGB565 framebuffer and serial. Only the USB keyboard supplies input
during graphical recovery. With no keyboard detected at startup, input and
output stay on serial. Selection is fixed until the root switch or reboot.
The recovery console supports printable US ASCII, Shift, Backspace, Ctrl-U
(clear line), and Enter, with up to 255 input bytes per line. A successful root
switch ends framebuffer recovery and clears buffered input before the desktop
takes over. External initrds and post-switch rescue shells retain serial I/O.

If the guest reached the SD root but the launcher shows a storage warning,
run `hatosctl logs storage.service` in the guest. A pending journal normally
replays on boot. Recorded filesystem errors and superblock checksum mismatches
require an offline repair. Shut down the guest, then run `just sd-fsck-check`
to inspect p4 or `just sd-fsck` to repair it. `just sd-fsck-rollback` restores the
image saved by the previous repair unless a later build or `just sd-reset`
retired it. The Rust kernel skips the optional FAT
mount at `/boot`. See [SD storage](storage.md).

## GUI will not open

Check that the host has a graphical session and QEMU supports GTK:

```sh
qemu-system-aarch64 -display help
```

If GTK cannot use the current host backend, try `GDK_BACKEND=x11 just gui`.
For a server without a display, use `just smoke-wayland` to exercise the guest
renderer without opening a host window.

Run `just gui` to build and replace this checkout’s GUI VM. The restart script
checks that the process listed in `build/qemu-gui.pid` is QEMU and has that
file open. It tries `hatosctl poweroff` over SSH first. If the verified VM
remains up, the script sends SIGTERM and waits up to ten seconds for QEMU to
exit. If the PID-file lock or SSH port still conflicts, check for another
QEMU instance using the file or port.

## Dark blue screen with the HATOS hat: kernel panic

A screen titled `HATOS kernel panic` under the hat logo is a Rust kernel panic.
The text below the title is the panic record (`msg=`, `loc=`, `build=`, `bt=`);
the same record is on serial and, on x86-64 with a panic target, in the
OpenObserve stream `hatos_events`. Copy the record into a file and run
`python3 scripts/hatos_symbolize.py RECORD build/rust-kernel/Image.sym` (AArch64)
to turn the `bt=` addresses into function names. See
[observability](observability.md).

## Blank framebuffer or compositor restart loop

Run `just smoke-wayland` and inspect `build/wayland-smoke.log`. Useful milestones:

```text
Run /init as init process
HATOS init PID 1 starting /bin/hatos-compositor
WAYLAND COMPOSITOR READY: /run/user/0/wayland-0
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

Graphical Console and SSH run Brush with uutils coreutils. The serial
diagnostic interpreter has its own small command set. See the
[command reference](commands.md).

Use Ctrl+C in Console to interrupt a foreground command. If the shell exits,
press Enter to open a new terminal session. Closing the QEMU window stops the
VM.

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
already-running VM. Run `just gui` to build and replace the GUI in one step.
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
`$XDG_RUNTIME_DIR/running` (`/run/user/0/running`), and the catalog is in `hatos-apps`.

## Physical SD flash refused

- A fingerprint mismatch means an on-disk identifier or device property
  differs from the approved one. Check the by-id link and the physical card
  before retrying. An initial fingerprint cannot override a saved record; if you
  inserted a replacement card into a reader that already has a record at
  `${XDG_STATE_HOME:-$HOME/.local/state}/hatos/cards/<by-id>.toml`, retire
  (back up or delete) that stale `<by-id>.toml` file and set
  `HATOS_CARD_INITIAL_FINGERPRINT` for the new card's first flash.
- A permission error on `cards/<by-id>.toml` (naming the record path) usually
  means an earlier `sudo` flash left the record owned by `root` (`0600`). Run
  `sudo chown "$USER" <path>` (or remove the stale record) before running
  `just sd-flash-plan` again.
- A busy device lists visible mount points or swap areas. The owner releases
  them and runs `just sd-flash-plan` again for a fresh token.
- A permission error means the owner needs an account that can open the
  card and refresh its partition table. Use the command printed by the
  refusal. Preserve any first-flash fingerprint environment setting.
- A source image without Pi firmware or with a mismatched boot generation
  needs `just sd-image-pi`. If the data filesystem has a pending journal,
  boot it and shut it down cleanly. A recorded filesystem error requires
  repair before writing the image to a card.
- A failed write or readback preserves the previous fingerprint record.
  Keep the card connected and inspect the error before attempting another
  flash. If the first flash reached 100% and stopped before recording the
  fingerprint, use `recover-card` with the original image and token to check
  the written bytes and verify the filesystems before recording the card.

See the [storage guide](storage.md) for staged firmware and bench checks.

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

Inspect `/bin/hatosctl status` over SSH or the serial console. Read recent service
output with `/bin/hatosctl logs UNIT`. `waiting for
dependencies` means a required unit has not reached active state. Check that
unit first. A start-limit failure needs an explicit `start` or `restart` after
addressing its cause. Invalid unit files or failed core mounts produce a fatal
PID 1 boot diagnostic and prevent partial startup. Rebuild/restart after editing
`config/units/`; there is no live configuration reload. See [services](services.md).


## Exported OTLP telemetry is missing

In the guest, run `/bin/hatosctl status otel-collector.service` and
`/bin/hatosctl logs otel-collector.service`. Check the local OTLP socket, guest
clock, receiver URL and connectivity, and the provisioned CA and header files.
Verify built-in telemetry at the receiver using the guest instance name. For
app payloads without `host.name`, query by application service name or remove
the instance filter. See
[guest OTLP collector setup](telemetry.md#guest-otlp-collector).

## Forwarded syslog is missing

Check `systemctl --user status hatos-logd.service` and
`journalctl --user -u hatos-logd.service` on the host. The guest boot command
must enable forwarding and supply its TLS identity. Use
`/bin/hatosctl logs hatos-init` for setup and lifecycle messages in the guest.
Runtime connection failures and shutdown forwarding timeouts appear on PID 1's
console. Check host and guest time if certificate validity checks fail.
