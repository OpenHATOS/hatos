# Testing and verification

[Wiki home](README.md) · [Development workflow](development.md)

## x86-64 Rust Ethernet

Run `just smoke-x86-rust-net` with QEMU user networking, OVMF, mtools,
`mkfs.fat` and the `x86_64-unknown-uefi` and `x86_64-unknown-linux-musl`
Rust targets. To run just one transport, set `HATOS_X86_SMOKE_NET=igb` or
`HATOS_X86_SMOKE_NET=virtio` for `just smoke-x86-rust-uefi`. The fixture
checks two successive edge-triggered DNS replies, short `recvmsg` buffers,
zero-length reads, and directional socket shutdown. The guest must
report DHCP, ICMP, DNS and HTTP success and finish the normal UEFI smoke.
See [the hardware limits](x86-mini-pc.md#igc-i225-v-driver).

## x86-64 SSH remote command (#597, #602)

`just smoke-x86-ssh` builds the COSMIC VM with the data volume (`HATOS_X86_RUST_DATA=1`,
`HATOS_COSMIC_ROOT`, default `build/cosmic-payload-pinned`) and boots it in QEMU with KVM,
user-mode networking and the guest's SSH port forwarded to `127.0.0.1:2230`. When init
starts `hatos-sshd`, it waits 25 seconds, runs `uname -a` over SSH with the build's
key (`build/x86-linux/ssh/id_ed25519`, no agent), and then pipes a 512 KiB binary payload
over SSH stdin into `sum -s`. It passes when `uname -a` prints `HATOS-kernel` and the
stdin checksum matches. Artifacts: `build/ssh-smoke/run-<random>/` with the serial log.
Needs QEMU with KVM, OVMF, `mkfs.fat` and mtools.
Limit: it passes in QEMU, so it does not reproduce the mini PC crash, where `brush` panics
on every remote command ([#597](https://github.com/OpenHATOS/hatos/issues/597)). It covers
the QEMU path against regressions only.

## x86-64 boot log across a reset (#588)

`just smoke-x86-boot-log` builds the stock Rust desktop with the data volume
(`HATOS_X86_RUST_DATA=1`) and boots it in QEMU (TCG) on a fresh data disk. It waits for
init to print `HATOS boot log: <path>`, lets the log record for 20 seconds, forces a reset
through QMP, then boots again on the same disk. Both boot logs are read back with
`debugfs`. It passes when the first boot's log, named on its console, still exists with
records, and the second boot wrote its own log. Artifacts: `build/boot-log/run-<pid>/`
with `summary.json` and the serial logs. Needs QEMU, `mkfs.fat`, mtools and `debugfs`.
Limit: QEMU runs with `-no-reboot`, so the QMP reset ends the VM at once. The test shows
that records synced before the reset are on the volume. It does not simulate losing
unsynced writes from a power cut. See [services](services.md#boot-log-on-disk-588).

## x86-64 refused-request log

Run `just smoke-x86-rust-syscall-log`, which sets `HATOS_X86_SMOKE_SYSCALL_LOG=1`.
The smoke boots the static musl fixture `tests/x86-k8-gap-log.rs` with
`hatos.syscall-log=1` on the kernel command line. The fixture makes three calls to an
unimplemented system call, one `open` of a missing path and one unknown `prctl` option. It also
makes two refused process calls (K20): a forked child's `execve` of a missing path, logged as
`kind=process name=59:load`, and a `clone` with no stack, logged as `kind=process name=56:address`.
The smoke requires one serial line for the system call, the count line `count=3` written
at exit, one line for the path, one for the option and one for each refused process call, then
parses the log with `scripts/firefox_gaps.py`. The fixture is not run on the Linux fallback kernel, which has
no such option. The format and limits are in [kernel-build.md](kernel-build.md#refused-request-log-contract-k8).

## Firefox throwaway probe and gap run

`just firefox-gaps` boots the THROWAWAY image from `just build-firefox-throwaway` on the Rust
kernel with `hatos.syscall-log=1`. It waits for the probe's end line `FIREFOX PROBE END`, and it
stops early at the first kernel exception line (`HATOS x86 kernel: exception vector=`). The probe
itself runs Firefox headless for 60 seconds. The runner's default timeout is 600 seconds.
This is a manual measurement, not a CI check: it needs KVM, OVMF, the payload and the COSMIC
payload. The Linux relocation (`just firefox-relocate-linux`) is also manual. The Python tests for
the stage planner, the gap runner and the relocation driver are `tests/test_firefox_*.py`, run by
`just check-python`. `just firefox-lock-check` makes network requests, so it is not in `just check`; its unit tests mock HTTP and run in `just check-python`. The results are in [firefox](firefox.md#what-was-tested-and-where).

## x86-64 ABI comparison

Run `just smoke-x86-abi` for the [Linux and Rust release comparison](x86-linux-abi.md).
It builds an isolated Linux reference under `build/x86-abi/` and records both
serial logs and machine-readable results. Use `just check-python` to check the
reviewed baseline and result parser without booting the VMs.

## Firefox guest smoke (T061)

`just smoke-x86-firefox` builds the Firefox package and the smoke image, then boots the COSMIC VM on
the Rust kernel with a data volume and a VirtIO NIC. The guest imports the signed catalog, installs
Firefox with `rack`, starts it headless and loads a page that the host serves on the loopback interface
(the guest reaches it at `10.0.2.2`). The smoke passes only when the base has no Firefox file (FR-028),
the page and its script are each requested once or more, Firefox is alive after 60 seconds, the probe
ends with status 0 and the serial log has no kernel exception line. It is a manual check: it needs KVM,
OVMF and the COSMIC payload. The probe waits up to `--timeout` seconds, 3600 by default. On
2026-12-18 the import, install and verify took 1500 to 2300 guest seconds at host load 20 to 40 on
a 16-core host, for both `0f3874d` and the current tree. Install and verify together made about
311,000 small reads and writes (156,160 for the install alone, [#572](https://github.com/OpenHATOS/hatos/issues/572)).
Since 2026-12-19 the package is read and written in 1 MiB chunks. The run `…20261219T020108Z`
(host load 18 to 35) took 104 s for import, 891 s for install and 397 s for verify, so the chunk
size alone did not shorten the install. The VirtIO driver then moved one 512-byte sector per request; since 2026-12-19 it moves runs of up to 64 KiB ([#512](https://github.com/OpenHATOS/hatos/issues/512)). See
[Install and verify I/O](firefox.md#install-and-verify-io-572). The probe prints `FIREFOX SMOKE TIME <step> t=<epoch seconds>` for start,
import, install, list, verify and sync, so the step durations can be read from `serial.log`.
The test servers are not QEMU `guestfwd` forwards (T082). A `guestfwd` forward served the first guest connection and lost every later one (#555), so the guest connects to `10.0.2.2:<port>`, and the harness's servers listen on that port on the host's loopback: 8080 for the pages, 8443 and 8444 for the two HTTPS servers. The harness runs in a new user and network namespace whose only interface is loopback (`unshare -rn`), so the outside is not reachable from QEMU. QEMU runs with `restrict=off`, because `restrict=on` refuses the host. The `--net-capture` option writes the guest NIC's frames to `guest-net.pcap` in the VM directory, for diagnosis. See [firefox](firefox.md#third-session-of-2026-12-19-the-gateway-the-namespace-and-the-tls-pass).

Outputs go to `build/firefox/smoke/`. The page check still fails at that load. On 2026-12-19, after the
batched VirtIO I/O, the default run `firefox-esr-153.8.0-r0-cosmic-smoke-20261219T050852Z` passed import,
install, start, the 60 s alive check and the page request (at +60.3 s after Firefox started), but
the script request never arrived within the 60 s window, so the smoke failed. Clean-profile
runs had the page at +48 to +53 s and the script at +54 to +66 s. See
[firefox.md](firefox.md#start-up-request-queue-512).

Diagnostic options for [#512](https://github.com/OpenHATOS/hatos/issues/512). They are for
measurement only, and the default run uses none of them. Each one that changes the data volume needs
`--reuse-volume` to skip the install:

- `--reuse-volume DATA_EXT4` copies a kept data volume (sparse) and writes the harness inputs onto it.
  It removes each input before writing it, because debugfs exits 0 even when a write fails. The probe
  then skips the import and install (`/data/smoke-skip-install.txt`) and clears the Firefox profile
  and the Gecko log directory.
- `--moz-log MODULES` (for example `nsHttp:5,DocLoader:4`) writes the module list to
  `/data/smoke-moz-log.txt`. Gecko then logs one file per process to `/data/firefox-moz-log/` on the
  data volume. The probe prints `FIREFOX SMOKE LOG SAMPLE t=<epoch> file=<name> bytes=<size>` once a
  second, so the log can be placed in time. Gecko's log has no timestamps in this build. The volume is
  kept on pass when this option is set.
- `--user-js FILE` writes `/data/smoke-user.js`, which the probe installs as the test profile's `user.js`.
- `/data/smoke-io-bench.txt`, placed on the data volume by hand (the harness has no flag for it), makes
  the probe read 64 MiB of the catalog at 4 KiB and at 1 MiB and print `FIREFOX SMOKE IO BENCH`.

The probe runs as a minimal guest, so busybox applets without a link in the base are called as
`/bin/busybox <applet>`.
Its unit tests are `tests/test_smoke_x86_firefox.py`, run by `just check-python`; they cover the marker
and request parsing, the base archive reader, the checks, the page server and the argument checks, and
they do not start QEMU. The status and the blockers are in [firefox](firefox.md#guest-smoke-t061).

## Firefox lifecycle smoke (T091, T095)

`just smoke-x86-firefox-lifecycle` runs the lifecycle in the COSMIC VM on the Rust kernel in two boots:
install A, start, update to B, start, roll back to A, start, then (boot 2, on a second base image)
start, remove. It checks the base archives and images, the Rack store across the base update, each
Rack step's version, each start, the profile, the page requests and the kernel log. The two runs on
2026-12-18 took 636 s and 913 s (both timed out in boot 1), and it is a manual check. Its unit tests are
`tests/test_smoke_x86_firefox_lifecycle.py`, run by `just check-python`; they cover the plan, the marker
parser, every check, the archive walk, the update fixture and the `rack-pack.py` arguments, and do not
start QEMU. It passed in one run on 2026-12-19 (22 of 22 checks). See [firefox](firefox.md#lifecycle-smoke-t091-t095).

## x86-64 Linux VM

Install the normal build dependencies, the Rust target
`x86_64-unknown-linux-musl`, QEMU x86-64, OVMF, `sfdisk`, `readelf`,
`mkfs.fat`, and mtools. The runner expects `OVMF_CODE.fd` and
`OVMF_VARS.fd` in `/usr/share/edk2/ovmf`. Set `OVMF_DIR` to the directory
that provides the matching pair on your host.

`just run-x86-linux` opens the desktop in GTK and prints the loopback SSH
command. Pass `--disk /path/to/storage.raw` to keep one guest disk across
invocations. The runner initializes this path only if it is absent. It
reuses the root and data already on an existing disk; use a new image to test
a rebuilt root filesystem. The runner creates a fresh OVMF variables file
and EFI boot disk on each launch.

`just smoke-x86-linux` runs headlessly with KVM and a disposable disk. Pass
`--accel tcg` on a host without KVM. The smoke uses SSH to check the native
architecture, read-only root, writable data, console target and clean
shutdown. It opens Notes with virtual USB pointer input, sends USB keyboard
input and checks rendered output. It boots again to verify data persistence.
Serial logs and screenshots are saved under `build/x86-linux/`.

## Raspberry Pi 3 B VM and hardware

The ordinary `just boot` and `just boot-linux` commands use the minimal
initramfs embedded in each kernel. Initramfs-only smoke tests pass a full
external archive to QEMU. The Rust test archive is
`build/rust-kernel/initramfs.cpio` and the Linux test archive is
`build/linux-qemu/initramfs-test.cpio`. Use `HATOS_SD_IMAGE` to point the
normal launch recipes at a disposable image when testing SD root changes.
`just smoke-sd-launch` does this automatically. It boots Rust, switches to
Linux, verifies that Rust refuses a mismatched build generation, and switches
back to Rust. It checks swap, clean poweroff, and files retained across the
image updates.

`just smoke-ab1` builds an A/B (`ab1`) card image with the real `hatos-image
build --layout ab1` and boots it in QEMU `raspi3b` through `hatos-boot`
(`just build-boot`). Both slots hold the 130-byte test kernel of
`smoke-boot`, so it tests the image, the initial boot environment and the
selector, not the HATOS kernel. It checks the initial environment (generation
1) and autoboot of slot A, then a serial-staged trial of slot B, the consumed
trial and the rollback to slot A. It does not use `sudo`.

`just smoke-image-lock` checks that QEMU and the image builder refuse a
conflicting lock and that the fixture's SHA-256 stays unchanged. It tests
writable and snapshot drives. The QEMU CI job fetches the pinned Linux
revision and retries through the stable maintainer's GitHub mirror if
kernel.org fails.

Run `just smoke-sdroot-faults` and
`HATOS_KERNEL=linux just smoke-sdroot-faults` to test the same storage faults
on both kernels. The smoke checks console and SSH access with p4 absent after
a recorded filesystem error, a torn ext4 superblock, and a volume that
claims to exceed its partition. It repairs the first two cases with
`sd-fsck` and checks that the original data survives. For the oversized
volume it resets the disposable image and checks the new filesystem. The
smoke reads the guest mount table to verify that its `/tmp` still uses tmpfs.

Run `just smoke-sdroot-degraded-gui` and
`HATOS_KERNEL=linux just smoke-sdroot-degraded-gui` to test the graphical
target with a recorded p4 error. The test checks the launcher warning and
uses SSH to verify that p4 is absent from the mount table. QEMU USB keyboard
input opens the graphical Console and requests a clean guest poweroff.

Run `just smoke-sdroot-preflight` and
`HATOS_KERNEL=linux just smoke-sdroot-preflight` to boot disposable images
with a missing `/sbin/init`, a malformed console unit, or a truncated
`hatos-console` executable. The launcher checks the image generation as
usual. Each boot must report the failed preflight, run `/bin/sync` and answer from the
initramfs recovery console, and power off without switching root. Both kernels
also boot with serial disabled in three cases, with no drive, no root selector,
or a root missing `/sbin/init`. The Rust test checks the rendered `hatos>`
prompt in a QEMU framebuffer dump. Both tests require guest shutdown after
typing `/bin/hatosctl poweroff` with the virtual USB keyboard.

The host preflight tests accept a synthetic ELF64 header for the running
architecture and reject an otherwise valid header for the other supported
architecture. The SD-root smoke tests exercise the AArch64 boot path in QEMU.

`just smoke-sdroot-interchange` writes two files while booted under
Linux. The host builds two committed journal transactions and revokes one
of their writes. The smoke verifies that rebuilding for Rust preserved the
pending journal byte for byte, then checks the resulting contents after
Rust boots and replays it. A second Linux boot creates and removes a
directory, fsyncs a file, and stops without a shutdown. The smoke reports
whether Linux had checkpointed that file and verifies it from Rust after the
handoff. The pinned fallback currently omits the dirty writeback timing
controls, so the live case uses its configured writeback behavior. The reverse handoff starts a disposable Rust guest with checkpoint deferral enabled, writes a file with `fsync`, and
stops QEMU. The smoke checks that a committed transaction remains in the
log and that the file's directory entry has not reached its home block.
After rebuilding for Linux, it verifies both earlier files and the recovered
file. Both kernels finish with a clean data filesystem check.

## Choose the right evidence

After [building the live installer](x86-mini-pc.md#live-installer),
`just smoke-x86-installer` uses two disposable QEMU NVMe disks. It checks
wrong-target refusal, cancellation, isolation of the other disk, the GPT
and filesystem labels, then boots the registered HATOS entry with the
installer detached. It boots slot A and then switches the GPT active
attribute to B while the VM is off. Both boots must mount the requested
ext4 root and data and render the COSMIC greeter without a NIC. After
each boot the test checks a copy of the data partition with `e2fsck` and
verifies that `/home/cosmic` belongs to UID 1001. Logs and screenshots
stay in `build/x86-installer/proof.*`.

`HATOS_X86_SMOKE_GOP_DISPLAY=1920x1080 just smoke-x86-rust-uefi` selects
the physical display path under OVMF. The guest checks DRM geometry and
page-flip events. QEMU checks the final scanout dimensions and both color
bars, and reports three copy times. Use `HATOS_X86_SMOKE_VIRTIO_GPU=1`
instead for the 640x480 VirtIO GPU path.

The x86-64 UEFI smoke checks hard links, relative symlink targets, directory
descriptors, file and directory masks, fork inheritance and nanosecond
timestamp updates on MemFs. `just smoke-x86-rust-nvme` repeats the file
operations on a disposable ext4 data volume in QEMU. Exit codes 201–208
identify the filesystem step that failed in `tests/x86-uefi-init.rs`, and
PTY failures (exit code `10` / `0xa`) print a `HATOS x86 pty fail:` line with
the failing stage and its `errno`, return value, or child wait status to the
serial log.

`just smoke-x86-rust-uefi` uses a disposable EFI disk and an embedded
static musl `/init`. After the page-table switch, the serial log must show
a nonzero `HATOS x86 kernel: ACPI RSDP=` address from OVMF. This verifies
the handoff only. A pass requires the guest to verify PID 1, check
that the first byte of an anonymous mapping is zero, verify both ends of a 20 MiB mapping, write to that byte
and read it back, check heap shrink and regrowth and vectored pipe writes, verify poll timeouts and hangup, check signal masks and SIGPIPE disposition, reset the disposition of every catchable signal, mount procfs, read the default console command line, exercise
read-only sysfs and writable devtmpfs and tmpfs, exercise the serial console and null device, check fbdev mode information and mapped pixel writes, verify keyboard device discovery, idle reads, and QMP keyboard and pointer delivery, verify a Unix98 PTY
round trip and hangup, check path and descriptor metadata and runtime directory permissions, verify pathname Unix datagram delivery and
peer addresses, verify directory iteration and descriptor-relative lookup and monotonic and realtime clock queries, check PID 1 can reap an empty child list, check Unix stream pair transfer and peer close, exercise pathname listen/connect/accept, cross-process peer credentials, queued file descriptors and close-on-exec, and queue cleanup, verify packed epoll events and one-shot rearming, check random bytes and error returns, verify file unlink preserves open descriptors, check relative and absolute timer waits, verify RAM file creation, truncation, positioned I/O on unlinked files, append and rename, exercise pipe direction and EOF, verify stdout redirection and descriptor lifetime, run a vfork child with its own working directory and reap its exit status by process group, execute a static child ELF with arguments and environment, verify close-on-exec, parent resumption before child exit, cooperative scheduling, and child ownership, and print a
result to serial, and exit successfully. Each
run keeps its own serial log under `build/x86-rust-kernel/`.

`just smoke-x86-rust-desktop` verifies the stock graphical target under the
x86-64 Rust kernel. It requires a visible launcher frame, opens Notes using the
QEMU mouse, and verifies typed characters change the editor pixels. It keeps
the serial log and three QEMU screenshots in its artifact directory.

The x86 Rust kernel serial exception report includes the current PID and, for a
page fault, the faulting virtual address alongside the instruction address.
The x86 UEFI fixture checks that a child can run while its parent sleeps. It
also checks that an outer edge-triggered epoll watch wakes again after the
inner epoll queue is drained and receives a new event. The SIGCHLD fixture
installs a process-wide handler from a worker thread and checks child-exit
notification after the worker exits. It checks that `uname` returns the HATOS
system name, release, version and the `x86_64` machine name, and that a null
buffer fails with `EFAULT`.

| Change | Required evidence to consider |
| --- | --- |
| Rust parser or library logic | Format, Clippy, focused tests, workspace checks |
| New guest executable | ARM64 cross-build, packaging, execution in QEMU |
| PID 1 or kernel configuration | Headless boot plus relevant graphical check |
| Wayland or UI behavior | Wayland and launcher smoke tests, screenshot review |
| Telemetry | Parser/error tests and live guest readings |
| Guest OTLP collector | `cargo nextest run -p hatos-otel -p hatos-otel-collector --locked` covers Unix socket forwarding for all three signals, OTLP journal encoding, and authenticated HTTPS transport. For a guest canary, provision a [receiver and trust configuration](telemetry.md#guest-otlp-collector) and query for all three signals by instance. |
| Legacy OpenTelemetry gateway and MCP | `cargo nextest run -p hatos-otel-gateway -p hatos-mcp`, `just smoke-telemetry` and `just smoke-mcp` (need `just telemetry-install`) |
| Cargo dependency change (`Cargo.toml` or `Cargo.lock`, including `kernel/`) or Python script change | `just snyk` (needs `snyk auth`), `just check` |
| Documentation only | Source/command review, working local links, valid examples |

A host unit test does not establish ARM64 boot compatibility. A kernel log that
reaches `/init` does not establish that the GUI rendered or accepted input.
Use the smallest set of checks that establishes the behavior you changed.

Run `just smoke-rust-mounts` for the live Rust mount namespace. It packages an
AArch64 fixture in a separate test initramfs and starts QEMU without a drive.
The fixture verifies permission checks, tmpfs, bind, moves, read-only and noexec
remounts, busy unmount, lazy detach, and the dot-to-dot root pivot. It requires
the disposable guest marker before making any mount changes. The serial log
is saved in `build/rust-mount-smoke.log`.

`just smoke-ab-update-fixture` builds a disposable headless `ab1` card and
signing key and runs signed staging, invalid-bundle rejection and fallback
under the real Rust kernel in QEMU. QEMU supplies the DTB directly. The card's
placeholder firmware is for this fixture only. The advisory QEMU workflow runs
this recipe, `just smoke-ab1`, and the update-node smoke below.

Run `just smoke-rust-update-nodes` for the A/B update kernel nodes. It boots
the slim kernel on a synthetic MBR card (p1 FAT, p2 and p3 root slots, p4 data)
with `hatos.root=LABEL=hatos-root-a hatos.wdt_sim=1 hatos.confirm_window=30`
and runs an AArch64 fixture (`tests/rust-update-nodes.rs`). It checks the
simulated confirmation window (countdown, keep-alive, expiry, `V` disarm),
`-EBUSY` for the running slot, `-EACCES` for p1, p4, the whole disk and
non-root users, a 300 KiB single `write(2)` to the inactive slot with read-back,
`fsync`, bounds (`-ENOSPC`, no bytes written) and exclusivity of the writer,
and the `/dev/hatos-bootenv` mapping onto `0x20000` and `0x80000` with the
neighbouring bytes unchanged. QEMU cannot exercise the real watchdog countdown,
so the hardware takeover is covered only by host unit tests until a bench run.
The same fixture checks that `recvmsg` returns the IPv4 datagram sender and
address length used by the guest's DNS resolver.

The serial log is saved in `build/rust-update-nodes-smoke.log`.

Run `just smoke-rust-ext4-ro` to exercise the Rust ext4 reader against a
HATOS image built by `hatos-image`. The guest mounts the root partition
read-only, checks directory search and file read permissions, executes
through a symlink, and reads a 3 MiB file after lazy detach. It also
verifies that the partition remains claimed until the last open file
closes. A second fixture has a dirty journal, one orphan inode, and a wrong
data label. It verifies that PID 1 switches to the SD root, reads the replayed
marker, reports the recovered inode in the free count, and keeps the console
available after storage fails. A final boot selects a partition that fails
root preflight and checks that it starts the recovery console. The serial logs are
`build/rust-ext4-smoke.log`, `build/rust-sd-readonly-handoff.log`, and
`build/rust-sd-readonly-recovery.log`.

### COSMIC data image and musl linking

Run `just check-python` for the image manifest and VM networking tests.
Build the [data image](kernel-build.md#cargo-in-the-cosmic-data-vm) with
the tested Alpine payload and boot with `--network`. In COSMIC Terminal,
check the session path, resolver, CA bundle and linker inputs.

```sh
echo "$PATH"
/bin/busybox cat /etc/resolv.conf /.cargo/config.toml
/bin/busybox ls -l /etc/ssl/certs/ca-certificates.crt /usr/lib/Scrt1.o /usr/lib/crti.o /usr/lib/crtn.o /usr/lib/libc.so /usr/lib/libgcc_s.so
```

An instrumented KVM boot with an 8 GiB ext4 data disk and 6 GiB RAM
reported `nameserver 10.0.2.3`, read the CA bundle and linker inputs,
and ran a dynamic Rust hello-world program. The host built that program
using the Cargo alias with the library directory redirected to a copy of
the guest files. A UID 1001 session probe recorded `/home/cosmic/.cargo/bin`
first in the environment passed to the D-Bus launcher. The ordinary image
reached the greeter. These checks do not establish public HTTPS access,
interactive Terminal behavior or an in-guest Cargo build.

### COSMIC desktop smoke test

Follow the [COSMIC VM build and launch instructions](kernel-build.md#cosmic-login-and-editor-vm).
Use a disposable persistent data disk so that the test can create files and
change desktop preferences. Use the same EFI image and disk for the restart.

1. Sign in as `cosmic`. Confirm the panel, dock, and App Library appear.
   Check the serial log for the native x86 UEFI entry, HATOS PID 1, and
   `HATOS COSMIC authenticated session uid=1001`.
2. Open COSMIC Terminal from the App Library. Run `/bin/busybox stty size`
   before and after maximizing the window and confirm the size changes.
   Run `/bin/busybox sleep 120 &`, `jobs`, and `fg`. Interrupt the foreground
   job with Ctrl+C and confirm the shell accepts another command. Open a
   second tab with Ctrl+Shift+T and run `echo second terminal tab` there.
3. Run `notify-send qualification` and confirm that the popup appears and
   the notification remains visible in the notification center after the
   popup closes. Use the Workspaces menu to move between two workspaces.
4. Open COSMIC Settings and change the panel position. Confirm it moves in
   the current session. Press Super+Escape to lock the screen and unlock
   it using the guest password. Sign out and back in to check that the
   greeter returns and the saved panel position is applied again.
5. Open a disposable file from COSMIC Files in Text Editor and save a known
   line of text. Restart the same VM and compare the saved bytes. Record
   the image hash, the serial log, and screenshots of the checks.

For the app workflows and results on one pinned image, see the
[combined COSMIC VM qualification](kernel-build.md#cosmic-vm-qualification).

## Test classes and conventions

Put tests in `positive`, `negative`, or `robustness` modules inside the existing
`#[cfg(test)] mod tests`. The class describes what is checked; property-based
inputs, fuzzing, boundary values, and fault injection are techniques used within
those classes. Disable proptest failure persistence to avoid reading or writing
seed files in the checkout, and include boundary-adjacent values in generators.

| Class (module) | Also called | Checks | Example in this plan |
| --- | --- | --- | --- |
| `positive` | happy-path testing | Valid input and normal conditions produce the specified result. | `hatosctl status` against a fake PID 1 prints the documented line format. |
| `negative` | error-path or "unhappy path" testing | Invalid input or conditions are rejected or fail in the specified way. | `shm` pool of size 0 gives the protocol error "invalid pool size". |
| `robustness` | robustness testing | The code survives, and stays correct, under input or conditions it was not written around. | A client disconnects mid-command and the child process is killed. |

When a case fits two classes, use `negative` for input invalid by specification
and `robustness` when the specification is silent and the test pins survival or
cleanup. Name tests for their scenario and expectation; name property tests for
the property. Assert observable outcomes, including for ignored inputs.

Write characterization tests against current behavior first. Record suspected
production defects and fix each in its own test-first `fix:` commit. Correct a
mistaken plan expectation instead of changing production to match it.

Keep tests hermetic: no root, `/run`, `/dev/fb0`, QEMU, or network except
loopback on port 0. Use temporary directories for fixed paths; do not mutate the
process environment. Allowed host process fixtures are `/bin/sleep`, `/bin/true`,
`/bin/false`, and `/bin/sh`. Aim for each test to finish within about 3 seconds.

Filter classes with `cargo nextest run negative` or `cargo nextest run robustness`.
Cargo's `cargo test negative` and `cargo test robustness` also filter by name,
but are not supported runners for this suite: shared process state and child
reaping can interfere between tests. Nextest isolates each test in a process.

## Workspace checks

```sh
just check
```

`just check` runs `just check-userspace`, `just check-kernel`,
`just check-licenses`, `just check-python`, and `just check-adr`. The last
runs `adrs doctor` (warnings are errors) and fails if `docs/adr/README.md`
differs from `just adr-toc` output. The Rust checks are:
formatting, Clippy on all workspace targets with warnings denied (host userspace,
host `kernel-core`, and bare-metal `aarch64-unknown-none-softfloat`), workspace
tests with `cargo-nextest`, doctests separately with `cargo test --doc`
(excluding the vendored `hatos-russh`, whose upstream doc examples need fixtures
and dev-dependencies that are not vendored), `kernel-core` host unit tests, and
rustdoc with warnings denied, and dependency licence checks. Install
`cargo-nextest` and `cargo-deny` before running `just check`.
Each nextest test runs in its own process, isolating process reaping and other
process-global state. The Iced UI harness creates a shell per app and advances
its clock explicitly. Run its self-tests
with `cargo nextest run -p hatos-ui harness::`; they render a 1024×768 RGB565
frame and exercise generic launcher, app, input, and rendering scenarios using temporary fixture files. The idle Console fixture has fewer than 500 pixels brighter than #a0a0a0 (177 observed); its parity threshold is 100, while other modes require 500. This is a host
test, not a substitute for the QEMU GUI smoke test. Tests taking more than two minutes are terminated. Both
workspaces use their committed lockfiles, and generated API pages are under
`target/doc/` and `kernel/target/aarch64-unknown-none-softfloat/doc/`.

Run `just check-licenses` alone to check the root and kernel workspaces and both
standalone tool workspaces, enabling the ESP32-S3 `firmware` feature. All checks
use committed lockfiles. The gate permits the GPLv2 family and the permissive
and weak-copyleft licences in [deny.toml](../deny.toml); it excludes the GPLv3
family by owner policy. Private (`publish = false`) HATOS crates are exempt, so
all new HATOS crates must set `publish = false`. A publishable GPL-3.0-only
fixture must be rejected and a GPL-2.0-only fixture must pass.

Run `just audit` to run `cargo-audit` against the RustSec advisory database for
`Cargo.lock`, `kernel/Cargo.lock`, and `bootcode/Cargo.lock` (checks for
security advisories and yanked crates, complementing `cargo-deny` licence
checks). The non-required `Cargo Audit` GitHub Actions workflow
(`.github/workflows/cargo-audit.yml`) runs the same checks on pull requests,
pushes to `main`, and weekly schedules. Transitive `unmaintained` and
`unsound` advisories (`chrono`, `paste`, `rustybuzz`, `ttf-parser`, `lru`)
remain warning-only in `cargo-audit` output while upstream UI/graphics crates
pin them.

Run `just lint-workflows` to run `zizmor --offline .github/workflows/` against
the GitHub Actions workflows. The non-required `Zizmor` workflow
(`.github/workflows/zizmor.yml`) runs the same check on pull requests and pushes
to `main`. The pinned global CLI install (`npm install --global snyk@1.1309.1`)
in `.github/workflows/snyk.yml` carries an inline `zizmor: ignore[adhoc-packages]`
comment because the global npm CLI has no repository lockfile.

Pull requests also run the non-required `Dependency Review` workflow
(`.github/workflows/dependency-review.yml`) using `actions/dependency-review-action`,
failing PRs that introduce moderate-or-higher known vulnerabilities or dependency
licences outside the [`deny.toml`](../deny.toml) allow-list.

The non-required `OSV-Scanner` workflow (`.github/workflows/osv-scanner.yml`)
scans `Cargo.lock` files and Python requirements on pull requests (diff-scoped,
fork-safe) and on `main` / weekly schedules (uploading SARIF to Code Scanning),
complementing `cargo-audit`, `cargo-deny`, and Snyk.

The `Scorecard supply-chain security` workflow (`.github/workflows/scorecard.yml`)
runs OpenSSF Scorecard on `main`, `branch_protection_rule` changes, weekly
schedules, and `workflow_dispatch`, publishing SARIF results to GitHub Code
Scanning and updating the OpenSSF Scorecard badge.

The non-required `Grype` workflow (`.github/workflows/grype.yml`) scans the
repository filesystem on pull requests, pushes to `main`, weekly schedules, and
`workflow_dispatch` with `anchore/scan-action` (MIT-licensed, SHA-pinned) and
uploads SARIF results to GitHub Code Scanning.

The non-required `SBOM` workflow (`.github/workflows/sbom.yml`) generates an
SPDX JSON SBOM with Syft (`anchore/sbom-action`) on pull requests, pushes to
`main`, weekly schedules, and `workflow_dispatch`, uploads it as a 14-day
workflow artifact, and scans it with Grype. `.github/workflows/imager-release.yml`
also generates an SPDX SBOM alongside packaged Linux release artifacts.

Linux (`ubuntu-latest`) GitHub Actions jobs also run StepSecurity Harden-Runner
(`step-security/harden-runner`, Apache-2.0, free for public repositories) in
`egress-policy: audit` mode as their first step to log outbound network egress
before any future transition to `block` mode with an allow-list.

Imager release builds (`.github/workflows/imager-release.yml`) publish SLSA
build provenance attestations for Linux, macOS, and Windows artifacts via
`actions/attest-build-provenance` (MIT-licensed, keyless OIDC). Verify any
downloaded release artifact with:

```sh
gh attestation verify <artifact-file> --repo OpenHATOS/hatos
```

GitHub secret scanning (`secret_scanning: enabled`) and push protection
(`secret_scanning_push_protection: enabled`) are enabled in `OpenHATOS/hatos`
repository settings (verified `2026-12-08`, free for public repositories; no
workflow required).

The non-required `Gitleaks` workflow (`.github/workflows/gitleaks.yml`) runs
MIT-licensed `gitleaks` (`v8.30.1`, SHA256-verified) on pull-request commit
ranges (`pull_request`) and full git history (`push` to `main`, weekly
schedule, and `workflow_dispatch`). Known non-secret fixtures are allowlisted
with rationale in [`.gitleaks.toml`](../.gitleaks.toml) (`crates/hatos-russh/`
upstream test keys, `docs/superpowers/plans/2026-12-04-rust-kernel-storage-1-blockdev-vfs.md`
`hatos.disposable_vm=1` cmdline token, and generated `build/`/`target/`
directories). Run `just secrets` locally when `gitleaks` is installed.

The non-required `TruffleHog` workflow (`.github/workflows/trufflehog.yml`) runs
`trufflehog` (`v3.100.1`, SHA256-verified CLI binary under a maintainer-approved
CI-only AGPL-3.0 tool exception — not linked into or shipped with HATOS) with
`--results=verified --fail --no-update` on PR commit ranges (`pull_request`) and
full git history (`push` to `main`, weekly schedule, and `workflow_dispatch`).

Automated dependency and GitHub Actions updates are managed by Renovate
(`renovate.json`: `config:recommended`, 3-day `minimumReleaseAge`, squash
auto-merge for `minor`, `patch`, `pin`, and `digest` updates) alongside GitHub
Dependabot security updates (`dependabot_security_updates: enabled`, verified
`2026-12-08`).

Run `just miri` (requires `rustup toolchain install nightly` with the `miri`
component) to run Miri undefined-behavior checks on host-testable crates
(`hatos-pe`, `hatos-apps`, `hatos-xdg`, and `kernel-core --lib`). The
non-required `Miri` workflow (`.github/workflows/miri.yml`) runs `just miri` on
pull requests, pushes to `main`, weekly schedules, and `workflow_dispatch`.
Excluded from Miri:
- Bare-metal firmware/kernel targets (`hatos-kernel`, `hatos-boot`,
  `hatos-uartboot`, `bootcode/`, `tools/`) which target `aarch64-unknown-none-softfloat`
  or embedded hardware.
- Userspace crates whose unit tests invoke C FFI (`rusqlite`/`statvfs`), raw
  Linux syscalls (`memfd_create`), Unix sockets, or external processes
  (`hatos-compositor`, `hatos-console`, `hatos-ff`, `hatos-ff-search`,
  `hatos-fsprobe`, `hatos-git`, `hatos-graphics`, `hatos-image`,
  `hatos-imager-*`, `hatos-init`, `hatos-logd`, `hatos-mcp`, `hatos-mount`,
  `hatos-net`, `hatos-otel*`, `hatos-release`, `hatos-rg`, `hatos-russh`,
  `hatos-service`, `hatos-shell`, `hatos-sshd`, `hatos-syslog`,
  `hatos-telemetry`, `hatos-ui`, `hatos-win32`, `hatos-winsrv`, `hatosctl`).
- `kernel-core` tests that spawn external `dtc`/`mke2fs`/`debugfs` binaries
  (`dtb::tests::`, `ext2::tests::`, `tests/ext4.rs`) or scan multi-megabyte
  synthetic disk images (`fat32::tests::`, `jbd2::tests::`).

Run `just geiger` (requires `cargo-geiger` `0.14.0`, installable via
`cargo binstall --no-confirm cargo-geiger@0.14.0`) to run `scripts/cargo-geiger.py`
and print per-crate `unsafe` usage counts across all 33 userspace crates and all
4 kernel crates (`aarch64-unknown-none-softfloat` for bare-metal kernel crates,
plus `x86_64-unknown-uefi` with `--features x86-uefi` for `hatos-kernel-x86`).
The non-required `Cargo Geiger` workflow (`.github/workflows/cargo-geiger.yml`)
publishes this Markdown table to `$GITHUB_STEP_SUMMARY` (scanning PR-changed
userspace crates or `hatos-init` plus all kernel targets on `pull_request`, and
all 37 crates / both `hatos-kernel` targets on `push` to `main`, weekly schedule, and `workflow_dispatch`).
Measured baseline (`2026-12-08`, `Functions / Expressions / Impls / Traits / Methods` used/total):
- Kernel crates (expected `unsafe` for MMIO, inline AArch64/x86-64 assembly, page tables,
  and boot): `hatos-kernel` AArch64 (`0/8 / 702/973 / 6/7 / 0/0 / 3/5`),
  `hatos-kernel-x86` x86-64 UEFI (`8/8 / 271/973 / 1/7 / 0/0 / 2/5`), `hatos-boot`
  (`0/0 / 151/151 / 2/2 / 0/0 / 3/3`), `hatos-uartboot` (`0/0 / 19/19 / 0/0 / 0/0 / 0/0`),
  `kernel-core` (`0/0 / 0/0 / 0/0 / 0/0 / 0/0`).
- Userspace crates: 18 of 33 crates report `0/0` across all metrics (including
  `hatos-pe` and `hatos-winsrv` with `#![forbid(unsafe_code)]`); the remaining 15
  crates have bounded `unsafe` primarily for Linux/Win32 ABI shims and syscalls
  (`hatos-win32` `13/13 / 1029/1029`, `hatos-ff-search` `10/10 / 685/685 / 10/10 / 0/0 / 1/1`,
  `hatos-init` `0/0 / 76/76`, `hatos-sshd` `0/0 / 36/36`, `hatos-image` `0/0 / 34/39`,
  `hatos-net` `0/0 / 29/29`, `hatos-ui` `0/0 / 16/16`, `hatos-mount` `0/0 / 11/11`,
  `hatos-compositor` `0/0 / 9/9`, `hatos-shell` `0/0 / 8/8`, `hatos-console` `0/0 / 4/4`,
  `hatos-telemetry` `0/0 / 4/4`, `hatos-graphics` `0/0 / 2/2`, `hatos-russh` `0/0 / 2/2`,
  `hatos-rg` `0/0 / 1/1` — 15 crates with non-zero counts, 18 with `0/0`).

Run `just semgrep` (uses `uvx --from semgrep==1.188.0`, LGPL-2.1, no account
required) to scan tracked Rust, Python, and GitHub Actions files with Semgrep
Community Edition (`p/rust`, `p/python`, `p/github-actions`, `--metrics=off`).
The non-required `Semgrep` workflow (`.github/workflows/semgrep.yml`) runs this
scan on pull requests, pushes to `main`, weekly schedules, and
`workflow_dispatch`. `.semgrepignore` skips generated/submodule trees (`build/`,
`target/`, `kernel/target/`, `bootcode/target/`, `linux/`), and five noisy
Rust audit rules are excluded (`rust.lang.security.unsafe-usage.unsafe-usage`,
which is tracked by `cargo-geiger` and workspace `unsafe_code`/`undocumented_unsafe_blocks`
lints, plus `temp-dir`, `args`, `args-os`, and `current-exe` across CLI/test
binaries). Four intentional Python smoke/bench findings are suppressed inline
with `# nosemgrep` rationale (`scripts/deploy-pi3.py`, `scripts/smoke-ab-update.py`,
`scripts/smoke-rust-ssh.py`).

The OTLP HTTPS client has two inline Aikido SAST suppressions for reading the
CA bundle and optional headers. The production collector passes a fixed
directory, and neither the receiver URL nor an OTLP request controls the
file paths.

Run `just vet` (requires `cargo-vet`) to verify the userspace workspace
dependency graph against `supply-chain/` (`config.toml`, `audits.toml`,
`imports.lock`) using `cargo vet --locked`. The non-required `Cargo Vet`
workflow (`.github/workflows/cargo-vet.yml`) runs this check on pull requests,
pushes to `main`, weekly schedules, and `workflow_dispatch`. Trusted audit
sets are imported from `google` and `mozilla`; existing unaudited crates are
tracked in `supply-chain/config.toml` `exemptions` (baseline: 51 fully audited,
590 exempted on `2026-12-15`). Merged dependency upgrades that skip this step
make the workflow fail on `main`; on 2026-12-15, 11 such upgrades moved their
existing exemptions to the new versions ([#436](https://github.com/OpenHATOS/hatos/issues/436)). Under this report-only baseline policy, new or
upgraded dependencies must be covered by trusted imports, audited in
`supply-chain/audits.toml`, or explicitly exempted during review.
The guest OTLP HTTP client adds Hyper’s `want` and `try-lock` dependencies.
Both are tracked as version-specific exemptions.

The `Renovate cargo-vet exemptions` workflow
(`.github/workflows/renovate-vet.yml`) keeps Renovate pull requests passing
this check. On a pull request that Renovate opened from a `renovate/` branch,
it runs `cargo vet --locked`. If that fails, it runs `cargo vet regenerate
exemptions` and pushes the `supply-chain/` change to the branch. It pushes
with a GitHub App token, because a push made with `GITHUB_TOKEN` does not
start the required checks. The app needs only Contents read and write on this
repository; its ID and private key are the `VET_APP_ID` and
`VET_APP_PRIVATE_KEY` repository secrets. The commit author
`supply-chain-bot@openhatos.invalid` is listed in `gitIgnoredAuthors` in
`renovate.json`, so Renovate keeps rebasing the branch. Exemptions added this
way are not audits: review them with the upgrade.

The lockfile uses `p521` 0.14.1 and its required `ecdsa` 0.17.1 patch
for [RUSTSEC-2026-0662](https://rustsec.org/advisories/RUSTSEC-2026-0662.html).
The configured audit sources do not cover these patch releases, so the
existing exemptions move to those exact versions.

Run `just fuzz` (or `just fuzz <seconds>`, requires `nightly` toolchain and
`cargo-fuzz`) to fuzz-test the standalone `fuzz/` crate (`hatos-fuzz`) across
seven targets, six of them untrusted-input parsers: `pe_parse` (`hatos-pe` PE32+ & unwind
metadata), `fsprobe_parse` (`hatos-fsprobe` ext4 superblock, swap header, and
CRC32C), `syslog_frame` (`hatos-syslog` RFC 5425 octet-counted framing),
`service_ipc` (`hatos-service` control `Request` JSON and TOML `Unit` parsing),
`kernel_elf_cpio` (`kernel-core` ELF64 and CPIO initramfs parsers), and
`firefox_gap_line` (`hatos-gap-line`, the Firefox gap-list serial line; see
[firefox](firefox.md#gap-list)), and `vmspace_regions` (`kernel-core`'s address-space region
map, driven by random reserve, map, `MAP_FIXED`, unmap and protect calls and checked against its
invariants). The non-required `Fuzz` workflow (`.github/workflows/fuzz.yml`) runs `just fuzz 10`
on pull requests and `main` pushes, and `just fuzz 60` on weekly schedules and
`workflow_dispatch`.

Telemetry tests use temporary fake proc and thermal files to exercise sampling,
malformed inputs, counter resets, CPU idle equality, filesystem counter guard boundaries,
temperature clamping, and bounded CPU and memory properties. The filesystem gauge samples the temporary directory's host
filesystem; this does not verify a guest RAM-backed mount.

Catalog tests check every app’s metadata and lookup, plus rejection of invalid
launch IDs. These host tests do not establish that an app launches in QEMU.

PID 1 host tests exercise real control datagrams, malformed and oversized requests,
per-poll limits, boot-target parsing, process guards, command responses, dependency
ordering, failure and restart handling, random service-graph operations, and
process-group cleanup. A small injected poll limit verifies the queue boundary;
the real 16-request limit is exercised when the host accepts a 17-message backlog.
The process-group test waits for a shell/child handshake and treats a Linux
zombie as terminated while the host reaps it. These host tests do not establish
guest boot or service behavior in QEMU.
Clock seeding, poweroff, reboot, and forwarding options are tested through injected seams; no test sets the clock or powers off the host. Journal entries still record wall-clock time, but no assertion depends on it.
Manager tests cover shutdown and reboot request idempotence, request refusal, status and journal access during shutdown, and completion after both synthetic service exits; out-of-range process IDs prevent group signalling in the exit fixture.

The `hatosctl` tests exercise command parsing, status rendering, `play` source/Annex-B/HTTP streaming, fake control-server
replies, timeouts, and client socket cleanup in temporary directories. The client
removes a stale socket at its PID-derived path before binding; other entry types are preserved and reported.
Run `cargo nextest run --locked -p hatosctl` separately to test its own feature
set without workspace feature unification. Journal filter tests cover Unicode
classes, word boundaries, case folding, and unsupported look-around. To inspect
the guest build's feature graph, run:

```sh
cargo tree --locked -p hatosctl --target aarch64-unknown-linux-musl -e normal,build,features -i regex -i regex-automata
```

The isolated graph should contain the Unicode features and no `perf`, hybrid,
DFA, or bounded-backtracking acceleration features. Both guest build scripts
reject those acceleration features before building `hatosctl` separately; the
isolated tests exercise the Unicode behavior. The Rust SSH smoke also checks
guest journal grep, Unicode classes, and invalid
patterns; the Linux services smoke checks grep and follow behavior.

Network host tests cover interface-name validation, ioctl argument encoding,
missing-interface failures, and TCP/UDP probes using loopback fixtures with a
five-second deadline. The
address ioctl may return either permission denied or missing device, depending
on the caller’s capabilities. These tests do not configure a guest network.

Shell host tests run the actual binary with temporary files and bounded process
deadlines. They cover command output, error exits, interactive recovery, whitespace
parsing, long input, and EOF. They do not establish guest boot behavior.

Syslog host tests cover framing boundaries, round trips, and configuration errors
using PEM placeholders without certificate material; TLS handshakes are covered
by `just smoke-forwarding` only.
Collector host tests cover RFC 5424 parsing, field limits, deduplication for a
recognized host and sequence, and batch atomicity: one invalid frame rolls back
the entire batch and its full-text index entries.

UI host tests read distinct files through injected run and proc directories,
check missing-file defaults and serial retry after an injected open failure, and
capture complete Notes and Telemetry markers in memory. The Iced harness uses
a temporary Files root and `/bin/sh` for Console round trips and Files browsing
scenarios. Parity search completion is controlled, so those scenarios do not
exercise the background search worker. Guest defaults are
`/run/user/0` (with `/run/hatos` for system-wide markers such as `degraded`), `/proc`, `/`, `/bin/brush`, and `/dev/ttyAMA0`; the UART is opened
for each marker and an open failure drops that marker silently. Host tests do
not establish guest boot or UART behavior. `just smoke-wayland` checks guest
Telemetry and `just smoke-launcher` checks guest Notes callbacks on Linux QEMU.

For a focused iteration:

```sh
cargo nextest run --locked -p hatos-ff
cargo nextest run --locked -p hatos-ui
cargo nextest run --locked -p hatos-compositor
cargo nextest run --locked -p hatos-apps
cargo nextest run --locked -p hatos-init
cargo nextest run --locked -p hatos-net
cargo nextest run --locked -p hatosctl
cargo nextest run --locked -p hatos-sshd
cargo nextest run --locked -p hatos-service
cargo nextest run --locked -p hatos-telemetry
cargo nextest run --locked -p hatos-shell
cargo nextest run --locked -p hatos-syslog
cargo nextest run --locked -p hatos-logd
cargo nextest run --locked -p hatos-fsprobe -p hatos-image
cargo nextest run --locked -p hatos-mount
cargo fmt --check
```

`hatos-fsprobe` and `hatos-image` need the host tools `e2fsprogs` 1.47.x
(`mke2fs`, `debugfs`, `e2fsck`, `tune2fs`), `dosfstools` (`mkfs.fat`,
`fsck.fat`) and `mkswap`; `hatos-mount` needs `mke2fs` and `debugfs`. The optional
[NFSv4.2 regression](storage.md#read-only-backups-on-nfs) runs separately
with `just test-image-nfs DIR` on a writable network mount. The default
fixtures live under `build/fixtures/` (`hatos-mount` uses
`build/fixtures/hatos-mount-tests/`), never `/tmp` and never a block device. `hatos-image`'s repair tests inject the checker
and the publication operations to record their order and to fail or "crash" at
each step; `fsck_default_repairs_a_torn_primary_with_an_outstanding_journal`
runs the real `e2fsck -f -y` over a journaled directory edit (a rename in
`/home`) and checks the name after the repair; the acceptance test starts from a
zeroed directory block and verifies the written-back clone with the real
`e2fsck -fn`. The boot-partition test runs `fsck.fat -n` on a volume with
nested `overlays/` paths. Fixture damage (`corrupt-for-test`) binds its
`build/fixtures/` check to the locked file and refuses hard-link aliases. Its
`--debugfs-script` tests run the real `debugfs`: a script with `jo` on a p4
needing recovery is refused, a comment longer than `debugfs`'s 8,191-byte read
chunk runs nothing, and a silently ignored `sif` is caught by the `stat` check
before p4 is written back. The checksum rejection test flips a bit in the
fixture’s existing ext4 superblock byte. This guarantees the checksum is
invalidated regardless of the fixture timestamp.

`hatos-logd` host unit tests cover startup directory validation in `Store::open`:
missing state and archive directories (including newly created state ancestors)
are created with mode `0700` subject to `umask`; existing `0700`, `0750`, and
`0755` directories are accepted without `chmod` or `chown`; symlinks (including
with a trailing slash or dangling), non-directories, group/other-writable modes,
and injected foreign owner UIDs are rejected before opening SQLite while leaving
existing contents untouched; and existing ancestor directories are treated as
trusted and left unvalidated.

Run `just coverage` to generate `build/sonar/lcov.info`; it requires
`cargo-nextest`, `cargo-llvm-cov`, and `llvm-tools-preview`. Coverage excludes
doctests. Network integration tests retain `LLVM_PROFILE_FILE` when clearing
subprocess environments so instrumented `hgit` executions are counted. Focused
regression tests also cover rejected revisions and tags, unsafe remote trees,
HTTP error responses, and `hatosctl` command-line diagnostics. SonarCloud
keeps Python scripts in its analysis but excludes them from coverage: the QEMU
smoke scripts exercise a guest and do not produce Python unit-test coverage.
Use `cargo llvm-cov report --summary-only` after the recipe to inspect
the summary.

On `coverage-tests`, the 2026-12-03 LCOV source-line measurement after
forwarding profiles and adding regression tests was 2,742/3,093 (88.65%) for
`hatos-git` and 1,068/1,091 (97.89%) for `hatosctl`. Before the profile fix,
the existing LCOV report measured 1,907/3,046 (62.61%) and 1,054/1,091
(96.61%), respectively. These counts include instrumented test code inside
source files and are not SonarCloud new-code gate results.

Use `cargo fmt` to apply formatting. Do not weaken workspace lints to make a
new crate pass; isolate and justify the specific low-level exceptions it needs.

<a id="coverage-by-crate-measured-2026-12-03-new-code-tests"></a>

## Coverage by crate, measured 2026-12-03

A `just coverage` run on main before merge commit `9b584e1`, followed by
`cargo llvm-cov report --summary-only`, measured **84.52%** overall host line
coverage. The per-file counts include
instrumented host test-support files, exclude doctests and QEMU smoke checks,
and are not SonarCloud's new-code coverage figure.

| File | Lines | Missed | Covered |
| --- | ---: | ---: | ---: |
| `hatos-apps/src/lib.rs` | 45 | 0 | 100.00% |
| `hatos-compositor/src/console.rs` | 14 | 14 | 0.00% |
| `hatos-compositor/src/framebuffer.rs` | 10 | 10 | 0.00% |
| `hatos-compositor/src/input.rs` | 146 | 26 | 82.19% |
| `hatos-compositor/src/lib.rs` | 498 | 37 | 92.57% |
| `hatos-compositor/src/main.rs` | 114 | 114 | 0.00% |
| `hatos-compositor/src/output.rs` | 198 | 3 | 98.48% |
| `hatos-compositor/src/testing.rs` | 1246 | 36 | 97.11% |
| `hatos-console/src/main.rs` | 22 | 22 | 0.00% |
| `hatos-fff/src/lib.rs` | 60 | 17 | 71.67% |
| `hatos-fff/src/main.rs` | 36 | 2 | 94.44% |
| `hatos-graphics/src/lib.rs` | 128 | 6 | 95.31% |
| `hatos-init/src/control.rs` | 226 | 5 | 97.79% |
| `hatos-init/src/forward.rs` | 306 | 86 | 71.90% |
| `hatos-init/src/journal.rs` | 132 | 2 | 98.48% |
| `hatos-init/src/main.rs` | 343 | 96 | 72.01% |
| `hatos-init/src/process.rs` | 138 | 30 | 78.26% |
| `hatos-init/src/services.rs` | 1008 | 19 | 98.12% |
| `hatos-logd/src/main.rs` | 287 | 60 | 79.09% |
| `hatos-logd/src/store.rs` | 821 | 12 | 98.54% |
| `hatos-net/src/interface.rs` | 111 | 24 | 78.38% |
| `hatos-net/src/main.rs` | 58 | 32 | 44.83% |
| `hatos-service/src/lib.rs` | 109 | 3 | 97.25% |
| `hatos-service/src/unit.rs` | 297 | 4 | 98.65% |
| `hatos-shell/src/main.rs` | 92 | 27 | 70.65% |
| `hatos-sshd/src/keys.rs` | 123 | 1 | 99.19% |
| `hatos-sshd/src/main.rs` | 13 | 13 | 0.00% |
| `hatos-sshd/src/process.rs` | 198 | 15 | 92.42% |
| `hatos-sshd/src/pty.rs` | 145 | 21 | 85.52% |
| `hatos-sshd/src/server.rs` | 563 | 44 | 92.18% |
| `hatos-sshd/src/testing.rs` | 74 | 1 | 98.65% |
| `hatos-syslog/src/lib.rs` | 222 | 12 | 94.59% |
| `hatos-telemetry/src/lib.rs` | 323 | 7 | 97.83% |
| `hatos-ui/src/apps.rs` | 179 | 64 | 64.25% |
| `hatos-ui/src/display.rs` | 102 | 9 | 91.18% |
| `hatos-ui/src/files.rs` | 129 | 49 | 62.02% |
| `hatos-ui/src/main.rs` | 143 | 143 | 0.00% |
| `hatos-ui/src/terminal.rs` | 421 | 152 | 63.90% |
| `hatos-ui/src/wayland.rs` | 556 | 303 | 45.50% |
| `hatosctl/src/main.rs` | 342 | 24 | 92.98% |
| `TOTAL` | 9978 | 1545 | 84.52% |

## Host coverage and guest smoke gaps

The following ranges refer to current sources; host decision or wrapper tests do
not cover the surrounding runtime integration. Guest scenarios describe what the
scripts exercise, not every error branch in the range.

| Path or scenario | Host evidence | Guest evidence or gap |
| --- | --- | --- |
| `hatos-logd/src/main.rs:81-93,110-148` TLS stream setup, `run`, accept loop and maintenance timer | Framing, batching, acknowledgement decisions, arguments and maintenance logic are tested separately. | `just smoke-forwarding` exercises startup, handshake, valid delivery and recovery from an initial connection failure. The 60-second periodic maintenance firing is a gap. |
| `hatos-logd/src/main.rs:41-93` acknowledgement after a stall inside a frame (D3) | Scripted partial-frame timeout pins the no-acknowledgement decision and prior-frame commit. | Gap: no smoke scripts the stall; guest page loss under the shipped timeouts is inferred. |
| `hatos-logd/src/store.rs:146-174` deduplication of a committed and resent page | A regression inserts the same formatted frame twice and checks it is stored once. | Gap: no smoke forces a resend after a commit. |
| `hatos-init/src/forward.rs:24-74,100-125` forwarding thread, random boot ID, send and TLS session | Formatting, cursor, retry and expiry decisions use injected seams. | `just smoke-forwarding` covers ordinary delivery and initial-connection recovery. |
| `hatos-init/src/main.rs:143-184` mounts, `control::bind`, `/proc/cmdline`, 50 ms loop and fatal-error park | Boot option, clock, forwarding and shutdown decisions have injected host tests. | `just smoke-services` exercises normal startup and service lifecycle; the fatal-error park loop is a gap. |
| `hatos-syslog/src/lib.rs:46-89` TLS configuration and mutual authentication; `hatos-init/src/forward.rs:100-125` and `hatos-logd/src/main.rs:81-93` handshake | Configuration errors and framing are tested without certificates. | `just smoke-forwarding` exercises the handshake and mutual authentication. T1 rejected committed private keys, so there are no host handshake tests. |
| `hatos-ui/src/terminal.rs:34-41,51-101,148-152` `Session::start` and PTY lifecycle | In-memory I/O and a recording child test direct-child kill and wait calls. | `just smoke-launcher` covers Console startup and I/O; real-child reap and PTY session drop/reap are gaps. D6 characterizes that background descendants can survive, depending on job group and SIGHUP disposition. |
| `hatos-ui/src/files.rs:59-110` `install`, timer and worker | Browse decisions and result formatting are tested. | `just smoke-launcher` exercises Files browsing and search. |
| `hatos-ui/src/apps.rs` runtime reads, launcher status and process state | Socket request, parsing and formatting helpers are tested. | `just smoke-launcher` exercises app launching and switching. |
| `hatos-ui/src/wayland.rs:54-82,378-459,461-519` registry binding, event-loop I/O and `install`; `hatos-ui/src/display.rs:4-17` `graphics_mode` | Input, frame and damage decisions are tested independently. | `just smoke-launcher` exercises the graphical session. |
| `hatos-fff/src/lib.rs:19-36` external FFF engine call (pre-merge main) | Wrapper rejection and CLI error paths were tested; the merged vendored search engine also has host unit tests. | `just smoke-ssh` exercises successful CLI search; `just smoke-launcher` exercises Files search. |
| `hatos-init/src/journal.rs:106,118` error and exhaustion of the four-read ordinary or 64-read final budget | LCOV reports these two lines uncovered; normal capture and paging are tested. The `limit == 0` panic at line 60 is an untested branch even though the line is covered. | `just smoke-services` exercises ordinary journal queries and follow; these error and boundary cases are gaps. |

D4 was characterized: an invalid frame rolls back the whole batch. D6 was
characterized without changing teardown. D2 rejects a frame with an invalid PRI.
An invalid `sequenceId`, including a signed or out-of-range value, leaves the
record stored without a deduplication sequence. Leading zeros are tolerated in
both PRI and an all-digit, in-range `sequenceId`, which is normalized to its
numeric value. T1 rejected committed TLS keys and F1 closed host tests of the
external FFF engine. These rulings limit what the host measurements establish.

## Coverage by crate, measured 2026-12-03

The table shows the per-file line counts from `just coverage` followed by
`cargo llvm-cov report --summary-only` on the host. It includes instrumented
host test-support files, excludes doctests, and does not measure QEMU smoke
checks. Overall line coverage is 83.00%; this is not SonarCloud's new-code
coverage figure.

| File | Lines | Missed | Covered |
| --- | ---: | ---: | ---: |
| `hatos-apps/src/lib.rs` | 45 | 0 | 100.00% |
| `hatos-compositor/src/console.rs` | 14 | 14 | 0.00% |
| `hatos-compositor/src/framebuffer.rs` | 10 | 10 | 0.00% |
| `hatos-compositor/src/input.rs` | 146 | 26 | 82.19% |
| `hatos-compositor/src/lib.rs` | 478 | 37 | 92.26% |
| `hatos-compositor/src/main.rs` | 114 | 114 | 0.00% |
| `hatos-compositor/src/output.rs` | 180 | 3 | 98.33% |
| `hatos-compositor/src/testing.rs` | 1242 | 36 | 97.10% |
| `hatos-console/src/main.rs` | 22 | 22 | 0.00% |
| `hatos-graphics/src/lib.rs` | 128 | 6 | 95.31% |
| `hatos-init/src/control.rs` | 224 | 5 | 97.77% |
| `hatos-init/src/main.rs` | 106 | 64 | 39.62% |
| `hatos-init/src/process.rs` | 58 | 7 | 87.93% |
| `hatos-init/src/services.rs` | 783 | 18 | 97.70% |
| `hatos-net/src/interface.rs` | 111 | 24 | 78.38% |
| `hatos-net/src/main.rs` | 58 | 32 | 44.83% |
| `hatos-service/src/lib.rs` | 66 | 3 | 95.45% |
| `hatos-service/src/unit.rs` | 297 | 4 | 98.65% |
| `hatos-shell/src/main.rs` | 92 | 27 | 70.65% |
| `hatos-sshd/src/keys.rs` | 123 | 1 | 99.19% |
| `hatos-sshd/src/main.rs` | 13 | 13 | 0.00% |
| `hatos-sshd/src/process.rs` | 198 | 15 | 92.42% |
| `hatos-sshd/src/pty.rs` | 145 | 21 | 85.52% |
| `hatos-sshd/src/server.rs` | 563 | 44 | 92.18% |
| `hatos-sshd/src/testing.rs` | 69 | 1 | 98.55% |
| `hatos-telemetry/src/lib.rs` | 323 | 7 | 97.83% |
| `hatos-ui/src/apps.rs` | 211 | 75 | 64.45% |
| `hatos-ui/src/display.rs` | 60 | 9 | 85.00% |
| `hatos-ui/src/main.rs` | 155 | 155 | 0.00% |
| `hatos-ui/src/wayland.rs` | 362 | 316 | 12.71% |
| `hatosctl/src/main.rs` | 197 | 12 | 93.91% |
| `TOTAL` | 6593 | 1121 | 83.00% |

## Mutation testing: known gaps, 2026-12-03

`cargo-mutants` 27.1.0 was run separately for each crate using nextest,
a 30-second per-mutant timeout and a 180-second build timeout. These are
non-gating results; package-scoped runs do not exercise tests in dependent
crates. The added positive test covers the 128-unit and 96-character validation
boundaries that initially survived. The remaining survivors are listed below;
survival indicates a gap in these runs, not necessarily a production defect.

The compositor pixel oracle now computes overlap independently from occupied pixels and includes edge-contact and one-pixel-overlap cases. The mutation results below predate those cases.

**hatos-graphics:** 15 missed, 46 caught, 2 unviable.

- `crates/hatos-graphics/src/lib.rs:9:33: replace * with +`
- `crates/hatos-graphics/src/lib.rs:9:33: replace * with /`
- `crates/hatos-graphics/src/lib.rs:10:39: replace * with +`
- `crates/hatos-graphics/src/lib.rs:10:39: replace * with /`
- `crates/hatos-graphics/src/lib.rs:29:23: replace || with && in Rect::clip`
- `crates/hatos-graphics/src/lib.rs:59:9: replace Rect::intersects -> bool with true`
- `crates/hatos-graphics/src/lib.rs:59:9: replace Rect::intersects -> bool with false`
- `crates/hatos-graphics/src/lib.rs:61:13: replace && with || in Rect::intersects`
- `crates/hatos-graphics/src/lib.rs:59:16: replace < with == in Rect::intersects`
- `crates/hatos-graphics/src/lib.rs:59:16: replace < with <= in Rect::intersects`
- `crates/hatos-graphics/src/lib.rs:60:24: replace < with == in Rect::intersects`
- `crates/hatos-graphics/src/lib.rs:60:24: replace < with <= in Rect::intersects`
- `crates/hatos-graphics/src/lib.rs:61:23: replace < with <= in Rect::intersects`
- `crates/hatos-graphics/src/lib.rs:62:24: replace < with <= in Rect::intersects`
- `crates/hatos-graphics/src/lib.rs:90:25: replace != with == in wait_for_input`

**hatos-telemetry:** 6 missed, 78 caught, 5 unviable after the CPU and filesystem boundary tests.

- `crates/hatos-telemetry/src/lib.rs:139:30: replace / with % in Sampler::sample`
- `crates/hatos-telemetry/src/lib.rs:139:30: replace / with * in Sampler::sample`
- `crates/hatos-telemetry/src/lib.rs:154:26: replace / with % in Sampler::sample`
- `crates/hatos-telemetry/src/lib.rs:154:26: replace / with * in Sampler::sample`
- `crates/hatos-telemetry/src/lib.rs:180:29: replace / with * in Sampler::temperature`
- `crates/hatos-telemetry/src/lib.rs:214:39: replace * with / in filesystem_counters`

**hatos-apps:** no survivors (2 caught, 1 unviable).

**hatos-service:** 1 missed, 33 caught, 2 unviable.

- `crates/hatos-service/src/lib.rs:13:5: replace ready -> io::Result<()> with Ok(())`

## QEMU smoke on GitHub Actions

The `qemu-smoke` job runs on a GitHub-hosted `ubuntu-24.04-arm` runner with
QEMU software emulation. It runs the SSH, services, hgit and Wayland smoke
recipes separately; launcher and forwarding are non-blocking steps. It runs on
pushes to `main`, pull requests and manual dispatch. The workflow is advisory,
not a required check. The job summary records the outcomes, cache-hit hints, and KVM availability. The kernel cache stores object files only, excluding the initramfs and linked outputs that embed the disposable SSH host key. Failure diagnostics are retained for seven days. The tests
exercise QEMU, not physical Raspberry Pi hardware. The forwarding step creates
ephemeral development certificates and starts its own collector without a user
systemd service.

The `rack-x86-smoke` job runs on `ubuntu-24.04` with OVMF and the musl and
UEFI targets installed for the repository's pinned Rust toolchain. It runs
`just smoke-rack-x86-native --full-disk --base-fallback` and retains available
guest serial logs for seven days on failure.

On 2026-12-03, [cold](https://github.com/kerryhatcher/hatos/actions/runs/47205247827/attempts/1)
and [warm](https://github.com/kerryhatcher/hatos/actions/runs/47205247827/attempts/2)
attempts of commit `e97a361` passed all six smokes. Times below are GitHub step
wall times, including each recipe's build; forwarding includes certificate and
collector setup. Total is the job wall time, including checkout, setup and cache
handling. The warm attempt restored both Cargo and kernel caches, but still
rebuilt coreutils and kernel objects. Results vary with runner and network load.

| Step | Cold | Warm |
| --- | ---: | ---: |
| SSH | 8m 37s | 5m 07s |
| Services | 17s | 17s |
| hgit | 17s | 16s |
| Wayland | 26s | 26s |
| Launcher (advisory) | 25s | 24s |
| Forwarding (advisory) | 31s | 19s |
| **Total job** | **12m 53s** | **9m 23s** |

A later [run](https://github.com/kerryhatcher/hatos/actions/runs/47210225717)
of commit `6274a75` used a warm Cargo cache and a cold kernel-object cache. Its
SSH, services, hgit, Wayland, launcher, and forwarding steps took 5m 14s, 17s,
17s, 26s, 26s, and 21s respectively; the total job took 9m 29s. Inspection
found the generated `usr/initramfs_data.cpio`, `usr/initramfs_data.o`,
`vmlinux.o`, and linked kernel images under `build/linux-qemu`; these are
excluded from the object-only cache. A second [run](https://github.com/kerryhatcher/hatos/actions/runs/47212151068)
of commit `f62074c` restored both caches and passed all six smokes, with the
summary table confirmed in the job log. The respective step times were 5m 02s,
17s, 15s, 26s, 25s, and 20s; the total job took 8m 58s.

`/dev/kvm` was absent on all four runners. QEMU uses software emulation regardless
of device availability. The Linux submodule checkout was shallow and resolved
the pinned v7.3.7 commit from kernel.org in both attempts.

## Headless guest smoke test

```sh
just smoke          # default Rust kernel (scripts/smoke-rust-kernel.py)
just smoke-linux    # upstream Linux fallback (scripts/smoke-qemu.py)
```

With the default `HATOS_KERNEL=rust`, `just smoke` builds `build/rust-kernel/Image`,
runs `just smoke-rust-enosys`
([scripts/smoke-rust-enosys.py](../scripts/smoke-rust-enosys.py) using a
3-entry disposable `-initrd` with [tests/rust-unimplemented-syscall.rs](../tests/rust-unimplemented-syscall.rs)
as `/init` to verify 1,000 repeated unimplemented syscalls return `ENOSYS`
without per-call UART log lines), and then runs
[scripts/smoke-rust-kernel.py](../scripts/smoke-rust-kernel.py) in headless
QEMU. Pass `HATOS_KERNEL=linux just smoke` (or `just smoke-linux`) to run
[scripts/smoke-qemu.py](../scripts/smoke-qemu.py) against the Linux submodule
instead. Both check startup evidence, kernel output, four CPU entries, and
memory information, and terminate their own emulator in cleanup.

The shell is a child of PID 1. The `PID 1` startup evidence in the log belongs
to init; do not interpret the shell's own PID command as proof it is init.

## Wayland, input, and telemetry smoke test

```sh
just smoke-wayland
```

[scripts/smoke-wayland.py](../scripts/smoke-wayland.py) builds first, then:

1. Starts a separate QEMU with the display disabled on the host, but with the
   emulated framebuffer and USB keyboard present.
2. Opens a private QMP connection and waits for the compositor to present a frame.
3. Waits for USB keyboard enumeration.
4. Launches Console with Enter using a virtual key press.
5. Checks a persistent working directory, Ctrl+C interruption, a uutils
   pipeline, and the PTY device through the virtual keyboard.
6. Captures Console and checks it did not sample telemetry.
7. Opens System Monitor, verifies all four telemetry values on a later update,
   and captures the monitor.
8. Stops its QEMU process and removes its QMP socket.

Artifacts:

| Path | Content |
| --- | --- |
| `build/wayland-smoke.log` | Kernel and guest diagnostics |
| `build/wayland-smoke.ppm` | Console framebuffer capture |
| `build/wayland-monitor-smoke.ppm` | System Monitor framebuffer capture |
| `build/wayland-smoke.qmp` | Temporary socket; normally removed on exit |

The test leaves an independent interactive GUI VM alone. Do not run two copies
of the same smoke test concurrently: their artifact/socket names are fixed.
The `just` wrappers also rebuild shared artifacts, so serialize build/test
operations that write to the same output tree.

For diagnostics with existing, known-current artifacts, you can run the Python
scripts directly to skip rebuilding. Do not use that shortcut as proof that
new source changes were compiled.

## Launcher and retained app state

```sh
just smoke-launcher
```

[scripts/smoke-launcher.py](../scripts/smoke-launcher.py) starts its own QEMU and
waits for keyboard and tablet enumeration. It clicks Console and submits a
command, starts Notes and types text, returns with Super, and starts Monitor.
It confirms hidden Notes receives no Monitor keystrokes. Then it scrolls the
launcher to Files and performs a fuzzy search. It resumes Notes and compares
the editor pixels with the prior capture, tolerating the blinking caret. It also opens Clock and About and checks
the on-screen Apps control. Each catalog app must have exactly one start and a
distinct PID.

Logs are in `build/launcher-smoke.log`; the temporary QMP socket is
`build/launcher-smoke.qmp`. Framebuffer captures are named `build/launcher-*.ppm`,
including `initial`, `scrolled`, `files-listing`, `files-search`,
`notes-before`, `notes-resumed`, `clock`, `about`, and `final`. The test VM
is cleaned up independently of the interactive GUI.
The launcher test uses known tile positions for the current layout; update those
positions deliberately when changing geometry, and verify the actual screenshots.

The Iced launcher also passed `just smoke-pi3-gui` on the physical Pi 3 B
after a UART deployment of the matching kernel and initramfs. The Flint
capture showed the launcher at 1920×1080 with the compositor active.

## Slint UI baseline

Run `just ui-baseline` to build the Linux QEMU image, exercise the launcher,
and save current metrics to `build/qemu-ui-current.json`. Run `just ui-compare`
to save the same metrics and compare each app with the pre-migration
`docs/baselines/qemu-ui-slint.json`. The script uses these paths directly.
Each QEMU run emits one metrics sample to the parent process. The comparison
requires mint and light-text pixel counts within 0.6–1.6 times the baseline
and latency fails only when it exceeds both 1.5 times the baseline and the
baseline plus 250 ms. Each value is the median of three independent QEMU runs.
Baseline pixel counts cover the full frame; the Rust GUI smoke checks retain
their four-pixel sampling grid. Latencies measure
QMP input to the compositor's serial focus marker, not display presentation;
the launcher cold start measures QEMU launch to its first focus marker. QEMU
host scheduling and changing clock or monitor text can affect the results.
The Rust kernel currently reports tablet transfer errors with this click-driven
sequence, so these recipes use the Linux fallback. The baseline is specific to
that QEMU setup and is not a physical Pi measurement.

`docs/baselines/hatos-ui-coverage-slint.txt` records host line and region
coverage from `cargo llvm-cov nextest -p hatos-ui --summary-only`.

## Visual verification

Open `build/wayland-smoke.ppm` in an image viewer. If ImageMagick is installed,
convert it on the host:

```sh
magick build/wayland-smoke.ppm build/wayland-smoke.png
```

Inspect all four gauge labels and units, zero-anchored fills, unavailable states,
command output, text clipping, input focus, and footer placement. A screenshot
with many colors proves only that pixels exist, not that the layout is correct.
For a new interactive behavior, exercise it in `just gui` as well.

## Rust kernel checks (default)

```sh
just check-kernel
just smoke               # or: just smoke-rust-kernel (includes smoke-rust-enosys, smoke-rust-pselect6, smoke-rust-epoll-et, smoke-rust-siglongjmp, smoke-rust-sigframe and smoke-rust-file-mmap)
just smoke-rust-enosys   # 1000x unimplemented syscall ENOSYS + zero UART spam
just smoke-rust-pselect6 # AArch64 pselect6 / select validation, fd sets, timeout writeback, atomic sigmask/EINTR
just smoke-rust-epoll-et # AArch64 edge-triggered epoll eventfd and async child-exit wakeups
just smoke-rust-siglongjmp # AArch64 stateless rt_sigreturn (>64 distinct siglongjmp frames + misaligned frame rejection)
just smoke-rust-sigframe # AArch64 Linux signal frame, FP/NEON restore, forged frame rejection
just smoke-gui           # or: just smoke-rust-gui
just smoke-hid           # or: just smoke-rust-hid
just smoke-ssh           # or: just smoke-rust-ssh
just smoke-posix-utilities # diffutils (diff/cmp), coreutils, and Brush builtins via PID 1 fixture
just smoke-audio         # or: just smoke-rust-audio
just smoke-storage       # or: just smoke-rust-storage
just smoke-video         # or: just smoke-rust-video
just smoke-uartboot
```

`just check-kernel` formats, lints (`kernel-core` on the host and the full
`kernel/` workspace for `aarch64-unknown-none-softfloat`), runs `kernel-core`
host unit tests (ABI struct sizes, `pselect6` bitsets/timeout/sigmask state machine, CPIO, DTB including `/chosen/linux,initrd-*`,
ELF64, frame allocator, ring buffer, and in-memory VFS), and builds kernel
rustdoc with warnings denied.

`just smoke-rust-enosys` packs [tests/rust-unimplemented-syscall.rs](../tests/rust-unimplemented-syscall.rs)
into a 3-entry disposable `-initrd` (`/dev`, `/dev/console`, `/init`) and runs
[scripts/smoke-rust-enosys.py](../scripts/smoke-rust-enosys.py) against
`build/rust-kernel/Image`, verifying 1,000 repeated calls to an unimplemented
syscall (`nr=9999`) return `ENOSYS` with zero `syscall: unimplemented` UART log
lines; its log is saved to `build/rust-enosys-smoke.log`.
`just smoke-rust-pselect6` packs [tests/rust-pselect6.rs](../tests/rust-pselect6.rs)
into a 3-entry disposable `-initrd` and runs
[scripts/smoke-rust-pselect6.py](../scripts/smoke-rust-pselect6.py) against
`build/rust-kernel/Image-slim`, verifying `pselect6`/`select` validation,
high/closed FDs, timeout remaining writeback, and atomic temporary signal-mask
`EINTR` delivery/restoration; its log is saved to `build/rust-pselect6-smoke.log`.
`just smoke-rust-epoll-et` packs [tests/rust-epoll-et.rs](../tests/rust-epoll-et.rs)
into a 3-entry disposable `-initrd` and runs
[scripts/smoke-rust-epoll-et.py](../scripts/smoke-rust-epoll-et.py) against
`build/rust-kernel/Image-slim`, verifying that an edge-triggered `eventfd`
watch reports every write while the counter stays readable and that a SIGCHLD
handler wakes an async child waiter for two successive children; its log is
saved to `build/rust-epoll-et-smoke.log`.
`just smoke-rust-siglongjmp` packs [tests/rust-siglongjmp.rs](../tests/rust-siglongjmp.rs)
into a 3-entry disposable `-initrd` and runs
[scripts/smoke-rust-siglongjmp.py](../scripts/smoke-rust-siglongjmp.py) against
`build/rust-kernel/Image-slim`, verifying 80 distinct `siglongjmp` signal
recoveries without `rt_sigreturn`, subsequent normal `rt_sigreturn` delivery,
and `SIGSEGV` rejection of a misaligned `rt_sigreturn`; its log
is saved to `build/rust-siglongjmp-smoke.log`.
`just smoke-rust-sigframe` packs [tests/rust-sigframe.rs](../tests/rust-sigframe.rs)
the same way and runs
[scripts/smoke-rust-sigframe.py](../scripts/smoke-rust-sigframe.py) against
`build/rust-kernel/Image-slim`, verifying the
[AArch64 signal frame](kernel-build.md#aarch64-signal-frame-140): FP/NEON restore after a
handler overwrites every register, the musl `siginfo_t`/`ucontext_t` layout and edits to it,
return through the kernel trampoline, and `SIGSEGV` for forged frames and for an unusable
signal stack; its log is saved to
`build/rust-sigframe-smoke.log`.

`just smoke-posix-utilities` compiles the static guest PID 1 fixture
[tests/rust-posix-utilities-init.rs](../tests/rust-posix-utilities-init.rs),
replaces `/init` in a disposable initramfs derived from `build/initramfs.list`,
and runs [scripts/smoke-posix-utilities.py](../scripts/smoke-posix-utilities.py)
against `build/rust-kernel/Image` to verify `diffutils` (`diff`, `cmp`,
`diffutils.txt`), `coreutils --list`, and Brush builtins. The recipe saves its log to
`build/posix-utilities-smoke.log`.

`just smoke-rust-kernel` runs `just smoke-rust-enosys`, `just smoke-rust-pselect6`, `just smoke-rust-epoll-et`, `just smoke-rust-siglongjmp`, `just smoke-rust-sigframe`, and `just smoke-rust-file-mmap` first and then runs
[scripts/smoke-rust-kernel.py](../scripts/smoke-rust-kernel.py) with the full
HATOS initramfs, verifying Milestone 1 on QEMU `raspi3b`: unmodified `/init`
(`hatos-init` PID 1) activating `console.target`, spawning `hatos-console` →
`hatos-shell`, interactive serial commands (`pid`, `uname`, `cpuinfo`, `meminfo`),
four online CPUs (`processor\t: 0..3`), and `/bin/hatosctl status` communicating
with PID 1 over `/run/hatos-init/control.sock`. Logs are saved to
`build/rust-kernel-smoke.log`.

`just smoke-uartboot` verifies the [hatos-uartboot](../kernel/crates/hatos-uartboot)
chainloader, CRC32 upload of `build/rust-kernel/Image-slim`, external DTB
initrd loading, and an 80-byte serial burst check inside QEMU. On a physical
Raspberry Pi 3 B with `uartboot.img` staged on SD and connected through the
XIAO RP2040 bridge, `just smoke-pi3` runs the same verification on real silicon.

`just smoke-rust-ssh` runs [scripts/smoke-rust-ssh.py](../scripts/smoke-rust-ssh.py)
against QEMU (`--target qemu` over USB CDC-Ethernet `-device usb-net`) and
`just smoke-pi3-ssh` runs the same script against a live Raspberry Pi 3 B
(`--target pi3`) to validate green `multi-user.target`/`console.target`, pinned
Ed25519 key-only OpenSSH, exit codes, PTY vs non-PTY `/proc/self/stat`
`tty_nr`, interactive PTY `cd`, pipelines, 128 KiB non-PTY binary stdin/stdout
SHA-256 round-trips, 3 concurrent SSH sessions, rejected user/key auth, and
outbound TCP/UDP round trips.

To check for the non-PTY send stall from #38, run repeated transfers on one
boot. Each download uses closed stdin and checks the full digest and exit
status. Successful reads, writes, `sendto`/`sendmsg`, and socket accepts record
readiness activity for edge-triggered `epoll` watches even when readiness stays
asserted; an `eventfd` write wakes a watcher again while the counter remains
readable. Pipe and socket reads and writes likewise rearm readiness while the
buffer still holds data or space, and an exhausted pipe polls as readable as
well as hung up, matching Linux so edge-triggered consumers observe EOF. CPU 0
keeps executing while idle instead
of entering `wfi`: under QEMU TCG the virtual clock advances only while a vCPU
runs, so with every core halted the armed tick never fires and the poll-only
USB and network paths have no other wake source.

```sh
just build-rust-kernel
python3 scripts/smoke-rust-ssh.py --target qemu --binary-round-trips 15
```

For SSH lifecycle spans, latency metrics and journal export during this test, see
[SSH VM diagnostics](telemetry.md#ssh-vm-diagnostics).


`just smoke-rust-gui` runs [scripts/smoke-rust-gui.py](../scripts/smoke-rust-gui.py)
against QEMU (`--target qemu`), booting `graphical.target`, asserting `/dev/fb0`
and Wayland compositor/launcher readiness markers, and verifying a QEMU
`screendump` PPM contains the rendered HATOS Iced launcher palette.
`just smoke-pi3-gui` runs the same script against a live Raspberry Pi 3 B
(`--target pi3 --boards`), verifying active `graphical.target`,
`compositor.service`, `sshd.service`, `/dev/fb0`, `/run/user/0/wayland-0` (mode `0700` runtime dir), and
capturing the physical HDMI output through the Flint capture card (`bench.sh hdmi`)
and bench webcam (`bench.sh boards`).

`just smoke-rust-hid` runs [scripts/smoke-rust-hid.py](../scripts/smoke-rust-hid.py)
against QEMU (`--target qemu`) with `-device usb-kbd`, verifying DWC2 USB
keyboard enumeration, `/dev/input/event{0,1,2}` `evdev` discovery (boot keyboard,
boot pointer, and isolated generic HID/gamepad queues), `Enter` launching
Console, `Super` returning to the launcher, and framebuffer pixel diff.
`just smoke-pi3-hid` runs the same script against a live Raspberry Pi 3 B
(`--target pi3`), verifying `/dev/input/event{0,1}`, ESP32-S3 hotplug
re-enumeration (`STATUS usb=configured`), mouse clicks on Console and System
Monitor, keyboard typing (`uname -sr`), `Super` return, `/run/user/0/running`
state over SSH, and Flint HDMI frame diffs.

`just smoke-rust-audio` runs [scripts/smoke-rust-audio.py](../scripts/smoke-rust-audio.py)
against QEMU (`--target qemu`), verifying `/proc/audio` readiness and PCM writes
to `/dev/audio`. `just smoke-pi3-audio` runs the same script against a live
Raspberry Pi 3 B (`--target pi3`), verifying `/proc/audio` hardware PWM/DMA
state (`gpio40=4`, `gpio41=4`, `hw_ready=true`), recording a Logitech C920
microphone baseline, streaming a real-time 48 kHz 1000 Hz stereo tone to
`/dev/audio` (asserting `>= +8 dB` RMS rise, dominant `1000 Hz`, and real-time
pacing), and verifying clean return to baseline silence once playback stops.

`just smoke-rust-storage` runs [scripts/smoke-rust-storage.py](../scripts/smoke-rust-storage.py)
against QEMU (`--target qemu`) with a 128 MiB MBR virtual SD card. It needs
`mke2fs` to create a journaled ext4 partition and checks that SDHOST refuses
it, falls back to FAT32, and leaves all ext4 bytes intact. It also verifies
that nested directories, VFAT long filenames, and a 16 KiB multi-cluster
file survive a fresh QEMU boot, and checks the FAT32 partition with
`fsck.vfat -n` when available.
Additional fixture boots verify a writable legacy ext2 partition with
`e2fsck -fn` and a four-partition HATOS image. The HATOS fixture checks
the block device types, sysfs attributes, root label, partition-end
short read, write refusal, and absence of a legacy mount.
The ext2 tests in `just check-kernel` also use `mke2fs`, `debugfs`, and
`e2fsck` from e2fsprogs to validate conversion and mutations of a real HTree
directory (including double-indirect HTree directories), refusal of invalid
records, holes, overlong names, nonempty directories with non-UTF-8 or
duplicate dot names, cross-parent directory moves and empty-directory
replacements (verifying `..`, parent link counts, HTree preservation, and
`EINVAL`/`ENOTEMPTY`/`ENOTDIR`/`EISDIR`/`EMLINK`/`EROFS`/`EIO` refusals),
double- and triple-indirect files across 1 KiB and 4 KiB images (existing
`debugfs` files, sparse writes, remount, progressive truncation, and deletion),
and `EFBIG`/`ENOSPC` capacity failures (covering `create`, `mkdir`, `symlink`,
`create_fifo`, `link`, partial indirect-block allocations, and in-place
`rename` replacements while verifying preserved HTree flags, metadata, and
directory contents). The QEMU storage smoke populates an indexed ext2
directory, changes entries, performs cross-parent directory renames (including
replacement and refusal checks), and writes/deletes double- and
triple-indirect files through the guest, then checks the resulting partition
with `e2fsck -fn`.
`just smoke-pi3-storage` runs the same script against a live Raspberry Pi 3 B
(`--target pi3 --reboot`), writing a timestamped token and 32 KiB binary blob to
`/data/smoke/`, triggering a real BCM2835 watchdog reboot + netboot redeploy,
and verifying both files survive intact.

`just smoke-linux-sd` attaches a disposable HATOS image with QEMU
snapshot writes. It checks that `mmcblk0` belongs to SDHOST and that
`hatos-mount` can mount the two journaled ext4 volumes and FAT32 by
label, write to the data volume, and activate the swap partition. The
test enters the guest over SSH and records Linux serial output in
`build/linux-sd-smoke.log`.

`just smoke-linux-root-handoff` boots the Linux fallback with
`hatos.root=LABEL=hatos-root` and checks that PID 1 re-executes from the
read-only ext4 root. It checks the selected mount in `/proc/1/mountinfo`,
the root image's generation marker, and the one-time import of the
stage-1 journal record. A second boot selects the ext4 data partition as
root to verify preflight rollback and activation of the recovery console.
The serial logs are `build/linux-root-handoff.log` and
`build/linux-root-recovery.log`.

`just smoke-rust-sd` boots the Rust kernel from the read-only ext4 SD root.
It supplies the minimal boot archive and uses a disposable writable QEMU
image. Without network time the first boot saves the seed 1800000000. The next boot supplies an older seed (1600000000),
then the third omits the seed. Each must report `OFFLINE CLOCK` with
realtime at or above the saved second and within ten minutes of it.
The fixture creates and syncs files under
all four persistent paths. The fixture checks sparse writes, truncate,
rename over an open file, symlinks, and directory permissions. The smoke
kills QEMU, checks that the data partition needs recovery, rebuilds the
image, and verifies that the files survived. It requests a guest reboot and
poweroff, checks that each leaves the data partition clean, and runs
`hatos-image fsck --check`. UART logs are `build/rust-sd-write.log`,
`build/rust-sd-rebuilt.log`, and `build/rust-sd-restarted.log`. A boot with
a mismatched data label checks that the requested graphical launcher
displays the storage warning. A boot without `hatos.root=` checks that the
serial recovery console responds even when the requested target is graphical.
Those logs are `build/rust-sd-degraded.log` and
`build/rust-sd-boot-recovery.log`.

`just smoke-sdroot-ssh` builds a headless Rust SD image in a disposable fixture.
It provisions an alternate login key under `/etc/local/ssh` over SSH, powers off
and rebuilds the root, then uses the provisioned key with strict host-key
checking. It checks that SSH rejects the image's embedded login key after the
rebuild. Serial logs on failure go under `build/fixtures/sd-launch-*-failure/`.

`just smoke-rust-swap` uses a disposable QEMU SD snapshot. It writes a
recognizable value on every page of a mapping larger than available RAM,
checks nonzero swap usage, moves the mapping, and verifies those values.
It checks that swapoff reports `ENOMEM` under pressure. It then releases
most of the mapping, verifies fork and copy-on-write in the surviving
window, and checks that successful swapoff restores the parent's data.
The UART transcript is `build/rust-sd-swap.log`.

`just smoke-rust-file-mmap` boots the slim AArch64 Rust kernel with
`tests/rust-file-mmap.rs` and verifies regular-file `MAP_PRIVATE` mappings:
multi-page snapshots, partial-page zero padding, private write isolation,
`fork()` copy-on-write preservation, `SIGBUS` (both default termination and
registered `SA_SIGINFO` handler with faulting `si_addr`) on whole pages past
EOF, private `/proc/self/maps` reporting across past-EOF pages, `mremap` growth
refusal (`ENOMEM`), non-zero page offsets, `MAP_FIXED_NOREPLACE` (`EEXIST`),
atomic `MAP_FIXED` replacement, `PROT_EXEC` and `mprotect(..., PROT_EXEC)`
I-cache maintenance, `close` + `unlink` + recreate survival, and ABI error
checks (`eventfd`/`epoll` `ENODEV`, `O_WRONLY` `EACCES`, `off_t` `EOVERFLOW`,
and `MAP_SHARED_VALIDATE` `EOPNOTSUPP`). `just smoke-rust-kernel` also runs
`hgit init`, `add`, `status`, `commit`, and `restore` directly on the AArch64
Rust kernel.

`just smoke-linux-sd-persistence` writes and syncs a marker in each
persistent directory. It sends SIGKILL to its QEMU process, checks that
ext4 requires recovery, rebuilds the boot and root partitions, and checks
all four markers after a fresh boot. It requests a guest reboot, checks
the markers again, then requests guest poweroff. Both shutdowns must
report clean teardown and leave the data partition clean. The smoke
checks the final image with `e2fsck -fn` through `hatos-image fsck --check`.
A separate
fixture has a mismatched data label. Its GUI reaches the launcher and reports the failure while
SSH can still write to `/tmp`.

`just smoke-pi3-wifi` runs [scripts/smoke-rust-wifi.py](../scripts/smoke-rust-wifi.py)
under `sops exec-env "$HOME/secrets/secrets.env"` against a live Raspberry Pi 3 B,
verifying CYW43438 `0xa9a6` readiness, active 2.4 GHz `escan` AP discovery,
WPA2-PSK association (`psk_keyed=true`) via `/dev/wifi` without logging
credentials, `wlan0` DHCPv4 lease acquisition, 5-packet ICMP ping, and a live
OpenSSH command executed directly over the `wlan0` Wi-Fi IPv4 address.

The physical Pi video smoke test serves the two selected media files over HTTP
on the specified peer address using a per-run random URL capability. Use only a
trusted isolated network: HTTP does not encrypt the capability or media.

`just smoke-rust-video` runs [scripts/smoke-rust-video.py](../scripts/smoke-rust-video.py)
against QEMU (`--target qemu`), confirming `VCHIQ`/`MMAL` cleanly degrade on
QEMU's stub mailbox (`/proc/vchiq` `ready=false`, `/proc/video` `ready=false`,
no `/dev/video0`). `just smoke-pi3-video` runs the same script against a live
Raspberry Pi 3 B (`--target pi3`), demuxing a 1080p H.264 MP4 clip to Annex-B
H.264 + 48 kHz s16le stereo PCM, streaming both over HTTP to `hatosctl play`,
and verifying animated 1080p hardware decode + pixel-exact HDMI overlay teardown
via Flint captures (`bench.sh hdmi`), audible non-static room audio via the C920
microphone (`bench.sh audio` RMS delta and zero-crossing rate), and zero MMAL
errors in `/proc/video`.

## Snyk dependency and code scan

```sh
npm install --global snyk@1.1309.1   # the version CI pins; install once per machine
snyk auth      # once per machine; CI uses the SNYK_TOKEN secret instead
just snyk
```

`just snyk` runs `scripts/snyk-scan.sh`, which writes its reports to `build/snyk/`:

1. `scripts/snyk-cargo-sbom.py` writes `hatos-cargo.cdx.json`, a CycloneDX 1.5
   SBOM. It covers two workspaces with separate lockfiles: the userspace
   `Cargo.toml` and the bare-metal `kernel/Cargo.toml`. For each one it lists the
   crates.io packages that Cargo resolves for the three build targets:
   `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-musl`, and
   `aarch64-unknown-none-softfloat`. Snyk has no Cargo support in `snyk test`,
   so the SBOM is the input. HATOS path crates inside this repository (for
   example `crates/hatos-fsprobe`) are first-party and left out. A git source or
   a path dependency outside the repository stops the script rather than
   passing unscanned.
2. `snyk sbom test` writes `sbom-test.json`. Snyk's CLI help lists SBOM testing
   as an Enterprise-plan feature. The account that set this up ran it, but a
   CI authorization error for this command means the plan needs checking.
3. `snyk code test .` writes `code.sarif`. This covers Python under `scripts/`
   and `tools/`. Snyk Code's Rust support is Enterprise early access, so Rust
   sources are covered by Clippy and SonarCloud instead.
4. `scripts/snyk-gate.py` fails the run on an open-source finding at high or
   critical severity, or on an `error`-level Snyk Code finding, unless
   `config/snyk/accepted-risks.json` accepts it. Each accepted risk needs a
   reason and an `expires` date. The gate also fails on an expired entry or on
   an entry that no longer matches a finding, so stale exceptions are removed.

The `snyk sbom test` step ignores `.snyk` policy files, so exceptions are kept
in the reviewed JSON file instead. The `SNYK-RUST-NAGA-7251687` (`naga`) entry was
removed because `wgpu` and `naga` are excluded from the compiled build graph and
Snyk SBOM across all three shipped targets (`scripts/snyk-cargo-sbom.py`
intersects `cargo metadata` with `cargo tree --edges normal,build`). The
remaining accepted risk is one `python/XSS` false positive in
`scripts/smoke-hgit.py` (expires 2027-03-06).

The `snyk` job in `.github/workflows/snyk.yml` runs `just snyk` on pushes to
`main` and on pull requests from this repository. It needs the repository secret
`SNYK_TOKEN` and is skipped on forks, which cannot read secrets. It uploads the
`build/snyk/` reports as the `snyk-reports` artifact. The scan is not part of
`just check`, because `just check` runs on forks too. The gate logic is covered
by `tests/test_snyk_gate.py` and `tests/test_snyk_cargo_sbom.py`, which
`just check-python` runs.

## Before committing

```sh
git diff --check
git -C linux status --short
git status --short
```

The Linux checkout should be clean unless a kernel source change was intentional.
Keep generated artifacts out of the commit. Update relevant wiki pages and
README, then commit on the current branch as described in [development workflow](development.md).

For failures, use [troubleshooting](troubleshooting.md).

## Linux 7.3.7 AArch64 ABI reference

`just abi-reference` regenerates [docs/baselines/linux-7.3.7-arm64-abi.json](baselines/linux-7.3.7-arm64-abi.json) from the pinned `linux/` submodule (`v7.3.7`), out-of-tree `allnoconfig` against [config/qemu-pi3.config](../config/qemu-pi3.config), exported arm64 UAPI headers, and [config/linux-abi-support.json](../config/linux-abi-support.json); `just abi-reference-check` verifies byte-for-byte reproducibility (override `linux/` with `HATOS_LINUX_SRC` in worktrees). `just check-python` runs the fixture-only ABI unit tests in [tests/test_linux_abi_reference.py](../tests/test_linux_abi_reference.py). See the [Linux ABI reference](linux-abi-reference.md) for status definitions, QEMU vs Pi 3 B applicability, and Linux version-bump delta review instructions.

## C-free guest check

`just check-no-c` runs `cargo check` for the guest target with the target C
compiler replaced by `/bin/false`, for the guest packages that have been made
C-free. Any build script that compiles C fails the check. All guest packages are in the list. It also builds the crates.io guest tools (`brush-shell`, `coreutils`, `diffutils`) the same way; their versions and applets live in `scripts/guest-tools.sh`, shared with `build-qemu.sh`. musl libc itself is the one accepted C dependency. `just check-python` includes host/fixture checks in `tests/test_posix_utilities.py` verifying the [POSIX utilities inventory](posix-utilities.md) and guest manifest wiring, and `just smoke-posix-utilities` exercises `diff`, `cmp`, `coreutils --list`, and Brush builtins in Rust-kernel QEMU.

`crates/hatos-git` has host tests that compare `hgit` with the real `git` command (`cargo test -p hatos-git`). `crates/hatos-rg` and `crates/hatos-ff` also have host tests
(`cargo test -p hatos-rg -p hatos-ff`) that run the `hrg` and `hff` binaries against
a temporary tree, and `crates/hatos-ff-search` carries 262 inline unit tests. `crates/hatos-russh` carries
236, including tests that compare its pure Rust ciphers with `ring` byte for byte
(`ring` is a dev-dependency only).

## Network and SSH

`just smoke-ssh` boots an isolated VM on an ephemeral host port and uses the host
OpenSSH client against the guest Rust server. It checks pinned host identity,
authorized and rejected keys/users, remote command failure status, PTY allocation,
interactive directory state, exact exit status, quoting, redirects, pipelines
with uutils applets, `hff` fuzzy search and invalid-directory handling, `hrg` content
search, file listing, version and no-match exit status, concurrent
connections, and outbound TCP/UDP echo
round trips to controlled host fixtures. It saves `build/ssh-smoke.log` and
`build/ssh-smoke-session.txt`, then stops only its own VM. See
[networking and SSH](networking-ssh.md).

## System-manager lifecycle

The SSH and hgit smoke checks share QEMU, SSH and readiness setup in
`scripts/smoke_common.py`. These entry points disable Python bytecode writes for
their shared import. `just smoke-hgit` boots the Linux fallback guest and runs hgit restore (including executable mode on the guest memory filesystem), rm, mv, tag, `commit --amend`, `diff HEAD~1`, `show`, and `clone`/`remote add`/`fetch` against a host `git http-backend` reached at `http://10.0.2.2:PORT` (plain HTTP only; guest HTTPS is untested). The executable-mode check compares `stat -c %a` with 755, because Brush's `test -x` uses `access()`, which the Rust kernel does not check. Local `hgit` index commands (`status`, `commit`, `restore`) now also run on the AArch64 Rust kernel via regular-file `MAP_PRIVATE` `mmap` (verified in `just smoke-rust-kernel` and `just smoke-rust-file-mmap`); `just smoke-hgit` exercises the full HTTP `clone`/`fetch` and Linux-fallback baseline, and `fchmod` is covered by kernel-core host tests.

`just smoke-services` boots an isolated graphical-capable guest and controls PID 1
through real SSH and the serial shell. It proves network-before-SSH readiness,
GUI restart with old-launcher cleanup, target switching, SSH continuity across GUI
changes, persistent stop and explicit start of SSH, invalid-unit rejection,
and filtered journal queries and live follow across a compositor restart.
Artifacts: `build/services-smoke.log` and `build/services-smoke-session.txt`.
Rust tests also cover unit parsing and validation, shipped service graph and executable
consistency, readiness datagrams, control JSON, restart policy, and rate limits.
Property tests exercise arbitrary TOML, generated service field round trips, unknown
field rejection, and dependency graphs without persistent seeds. Directory permission
coverage is skipped when the test process can bypass file permissions. See [services and targets](services.md).

## Forwarded service journal

Run `just journal-install` to provision the development certificates and collector,
then `just smoke-forwarding`. The smoke test uses its own collector port and
temporary SQLite database. It starts the collector after the guest's first failed
send, checks mutual TLS with an independent client, verifies boot and graceful
shutdown records with a shared boot identity, waits for QEMU to power off, and
checks SQLite FTS and gzip archive rotation. Diagnostic logs are
`build/forwarding-qemu.log` and `build/forwarding-collector.log`.

`just smoke-forwarding-sdroot` uses the same TLS and archive checks with a
disposable image booted through `just boot-linux`. The collector must receive
the initramfs preflight entry before each boot event. Clean storage teardown
must arrive before the corresponding reboot and shutdown completion events.
The reboot must create a distinct boot identity. Diagnostic logs use the
`build/forwarding-sdroot-` prefix.

Forwarder host tests cover message formatting, UTF-8 clipping, sequence wrapping, journal cursor and expiry decisions, and the shutdown wait using an injected clock; the forwarding smokes exercise the send path and TLS session with ordinary entries. The largest-frame host test does not show collector ingestion.

Host syslog tests check the production boot hostname formatter with fixed identifiers.
The collector deduplication regression uses that production formatter and inserts
the same frame twice; it also checks that the UUID-form hostname is not deduplicated.
Collector tests also pin both sequenceId endpoints and tolerance of a leading zero in PRI.
Signed PRI and sequenceId regression tests exercise rejection and NULL storage.
SequenceId range regressions verify NULL storage for 0 and 2147483648.
Collector retention, archive format, pruning, and crash-recovery tests use an injected clock and explicitly dated archive fixtures.

Input tests wait for the compositor to report opening the keyboard event device,
not merely the kernel USB enumeration message. This avoids injecting the first
launcher action before input discovery has completed on a busy host.

The UI host tests cover launcher datagrams, running-file parsing, directory listings, uptime formatting, keyboard translation (including independently held left and right Shift and Ctrl keys), frame readiness, timer deadlines, damage clipping, activation, and pointer decisions. Console tests cover key sequences and modifiers, the bounded input queue, poll timeout, and screen text and cursor snapshots without a host PTY. Scripted Console session tests cover reads, publication before input writes, back-pressure, errors, and direct-child teardown without a host PTY. Descendants of the Console shell can survive a session restart: drop signals only the direct child, and survival depends on job group and SIGHUP disposition. The launcher smoke provides guest evidence for Console startup and I/O; The recording child verifies the kill and wait calls, but real-child reaping and PTY session drop and reap remain untested. Run them with `cargo nextest run --locked -p hatos-ui`.

The production SSH configuration is built by a shared constructor. Unsupported SSH subsystem requests receive a channel failure. The SSH listener passes an explicit shell path to connections while the guest selects `/bin/brush`. The SSH server host tests exercise key lifecycle and authorization, PTY EOF, kernel-reported initial and resized dimensions, and size bounds, and shell command construction, including removal of the readiness notification socket, through the authorization loader without reading host keys. Loopback SSH tests bind port 0 and use a temporary shell, generated keys and the production authentication policy to exercise authentication, exec, PTY sessions, request limits, forwarding rejection, child cleanup, and 10 MB of output. The server uses a shared channel-open reply decision for admission; server-side tests check that unauthenticated sessions are refused before registration with the expected SSH reason code and description. The loopback client cannot send an open before authentication, so the rejection forwarding itself is not exercised end to end.

Nextest terminates `hatos-sshd` tests exceeding three seconds, except the 10 MB output test, which has a ten-second deadline.

The compositor host suite uses the same global registration as the guest and paired Unix streams and temporary shared-memory files to exercise positive Wayland protocol flows, presentation, focus, and input without a framebuffer or QEMU.

The compositor host tests check that invalid shared-memory pools, buffers, and session requests return protocol errors without terminating a healthy client on the same display.
They also exercise hostile damage, truncated pool files, server-observed disconnects with pending callbacks and fresh survivor frames, ignored frame requests without a window, and bidirectional keyboard and pointer isolation for clients sharing an app ID.

The compositor rejects presentation damage rectangles outside the display bounds.

Compositor session supervision accepts an injected runtime directory and application spawner for host tests; the guest resolves `XDG_RUNTIME_DIR` (defaulting to `/run/user/0`, mode `0700`) and uses its normal UI spawner.

Launched UI applications do not inherit `HATOS_NOTIFY_SOCKET`, the service readiness notification socket.

The compositor rejects unknown Wayland clients and failed application spawns without ending the session; session I/O failures remain fatal.

The compositor processes at most 32 launch requests per loop iteration.

Host compositor tests cover input focus and bounds, pixel presentation, launch requests, and application reaping with isolated session fixtures.

Client admission uses peer credentials and disconnects clients that do not belong to a supervised application.

Unknown client connections are shut down immediately before backend cleanup.

Host tests assert session rejection diagnostics for isolated invalid requests, spawn failures, and unknown clients.

The collector host tests cover argument parsing, batch and tail ingestion, and acknowledgement decisions using in-memory framing and decision fixtures without certificates and a temporary database. `just smoke-forwarding` checks the ordinary TLS handshake. The collector’s 60-second periodic maintenance firing is untested; the accept loop and TLS stream setup are not covered by these host tests.

The collector host test shows its acknowledgement decision for a timeout inside a frame. Loss of a page under the shipped client 2-second and server 5-second timeouts is an inference that no test shows.

Files host tests cover browse decisions, search-result formatting, and the root rejection through the wrapper. Host parity tests exercise shell polling with controlled search completions. The real search worker is exercised by the Linux QEMU `just smoke-launcher` test.

The `hatos-ff` host tests cover successful search ranking, wrapper directory rejections, exit reporting, and CLI usage and error exits. The vendored `hatos-ff-search` engine also has host unit tests. `just smoke-ssh` and `just smoke-launcher` exercise search in the guest.

The UI harness runs a controlled `/bin/sh -i` fixture. The Console restart tests wait for the shell prompt under a wall-clock deadline while advancing virtual timers in fixed steps. Files parity tests hold and complete search requests deterministically. The harness mirrors activation and renderer damage semantics; its Notes serial marker comes from the guest shell effect.

The generic UI parity suite probes RGB565 layout, including launcher tiles,
scrollbar, gauge bars, fields, divider, terminal cursor, and panel edges. It
checks both signs of a two-pixel frame translation, visible sides of clipped
tiles, and the complete selected tile after keyboard scrolling; clicking that
highlight must launch the expected app. Deterministic gauge scenarios cover
partial, empty, full and unavailable readings. Solid colors remain exact;
title glyphs and gauge and scrollbar transitions tolerate antialiasing. The probes cover the
initial viewport and the selected scrolled tile, not every scroll position.
The test-only PPM encoder writes to a stream opened by its fixture.
Run `just ui-snapshots` to write optional P6 PPM images under
`build/ui-snapshots/iced/` for visual comparison. Generated images are not
committed.

The Iced surface can be tested separately with `cargo nextest run -p hatos-ui render::`. It covers RGB565 channel order, first-frame and incremental damage, and unchanged frames.

The Iced surface selects softbuffer’s KMS backend at compile time, keeping the guest Wayland client on its Rust backend. Check the joint static guest link with `cargo build --locked --release --target aarch64-unknown-linux-musl -p hatos-ui -p hatos-compositor`. The headless surface does not open a KMS device.

The Iced state transitions can be tested with `cargo nextest run -p hatos-ui ui::state`. Tests cover launcher selection and navigation, note edit byte counts, role mapping, and browse effects. Launching, file searches, and serial output run as shell effects.

Run `cargo nextest run -p hatos-ui ui::view` to render all seven Iced roles headlessly and check the existing layout probes, launcher selection, Files clipping, and idle Notes damage. The scrollbar probe accepts antialiasing at the thumb edge and still checks the solid regions of the thumb and track.

Run `cargo nextest run --locked -p hatos-ui -E 'test(input::) | test(terminal::)'` to check US-layout evdev translation, Wayland pointer events, VT byte sequences, and arrow-key capture by the focused Iced Files field.

The host Wayland integration test connects the Iced launcher to the real compositor over a socket pair. It checks the initial shared RGB565 frame and a keyboard-driven launch. Run it with `cargo nextest run --locked -p hatos-ui wayland::tests::launcher_presents`.

The shell tests exercise cut and paste in Notes and Files, including selection and cutting queued in the same frame. A Files harness test completes a search while hidden and checks that the updated pixels appear on reactivation.
