# Pi 3 B system updates

The current SD layout boots a single system root. Host rebuilds preserve its
data partition. Network staging and boot rollback are tracked in
[#93](https://github.com/kerryhatcher/hatos/issues/93).

In an experimental QEMU image, U-Boot saved trial consumption to a
redundant MMC environment before resetting and booting the confirmed
ext4 slot. Both root slots mounted read-only in the Rust kernel, with
the shared ext4 data mounted by userspace. The local QEMU build reset
as soon as U-Boot armed the watchdog.

On a physical Pi 3 B Rev 1.2, a single-slot probe booted HATOS from ext4
through U-Boot 2026.10. U-Boot armed the BCM2837 watchdog for nine seconds
and called `booti` on an ARM64 image that looped at entry. The next
U-Boot banner appeared 12.26 seconds after arming, including firmware
startup. HATOS then booted from the same ext4 slot and reached its console.
Physical tests of two-slot selection and the kernel's watchdog takeover
for a healthy trial are still pending.

For manual boot-file recovery and provisioning on the bench, see the
[U-Boot Ethernet procedure](uboot-network.md).

## Tested so far: the A/B card image

`HATOS_PI_LAYOUT=ab1 just sd-image-pi` builds the planned card layout (p1 boot
with `hatos-boot` as `kernel8.img`, two ext4 slots, data, no swap, redundant
boot environment below p1; see [storage](storage.md#the-ab-ab1-layout)), and
the guarded flasher plans, writes, verifies and fingerprints it. `just
smoke-ab1` boots such an image in QEMU through `hatos-boot` with a test kernel
in both slots: autoboot loads confirmed slot A, a serial-staged trial loads slot
B and consumes the trial, and the unconfirmed reset returns to slot A. Not
tested: the HATOS kernel in the slots, a physical `ab1` card, and everything in
the flow below (signed bundles, `hatosctl update`, watchdog takeover and
confirmation).

## Proposed update flow

HATOS would keep two complete releases on the SD card. Each release pairs the
kernel, its embedded boot archive, and a read-only ext4 root. The previous
release stays bootable after a successful update, as in Fedora Silverblue.
HATOS would also give an unconfirmed release one boot attempt so that a
headless Pi can recover after a reset. [rpm-ostree administrator handbook](https://coreos.github.io/rpm-ostree/administrator-handbook/)

1. An operator sends a signed, board-specific release over the existing SSH
   connection. The Pi verifies the signed manifest, target layout, lengths
   and digest. The installer invalidates the inactive slot before writing to
   it. It flushes the writes and verifies the on-card bytes before marking the
   slot ready. An interrupted transfer leaves the current release bootable.
2. The operator requests a trial reboot. The boot selector records that it
   has consumed the trial before entering the candidate kernel. It arms
   the hardware watchdog before handing off. A load error falls back
   immediately, and an unconfirmed reset falls back on the next boot.
3. The operator reconnects over SSH, checks the running release and requested
   services, and confirms it within a bounded trial window. Confirmation
   makes it the default. The preceding confirmed release remains available
   for explicit rollback until its slot is reused for another update.

Expose status, staging, trial reboot, confirmation and rollback through
`hatosctl`. Status should identify the running, confirmed and staged releases
and the last trial result. Serialize writers and reject confirmation from the
wrong slot or from a boot with degraded required services.

## Boot and storage design

Evaluate a stable second-stage loader such as U-Boot on the Pi 3 B. Keep it
and the board firmware on the FAT boot partition outside regular releases.
Have the loader read the kernel from the selected system slot and pass the
matching root device to the initramfs. Use two independently validated boot
state records outside the update slots. A torn write must leave an older
valid record, and a failure to record the attempt must boot the confirmed
slot. If neither record is usable, enter serial recovery. Keep whole-disk
write access out of the updater and use exclusive, bounded writes to the
inactive slot.

Raspberry Pi firmware's `tryboot` can select an alternate configuration
once, with the default returning after reset. The Pi 3 B still needs a way
to reset itself if the trial stalls before userspace. The EEPROM bootloader
watchdog option applies to newer Pi models. The physical probe verified
that U-Boot can hand off to a kernel with the BCM2837 watchdog still armed.
The kernel must take over the short hardware timeout early
and enforce a finite confirmation window. [Pi tryboot](https://www.raspberrypi.com/documentation/computers/raspberry-pi.html#tryboot) · [Pi watchdog settings](https://www.raspberrypi.com/documentation/computers/config_txt.html#kernel_watchdog_timeout) · [U-Boot Pi support](https://docs.u-boot.org/en/latest/board/broadcom/raspberrypi.html)

Start with a separately provisioned card and retain the existing card as
recovery media. A plausible MBR trial layout uses p1 for the boot selector,
p2 and p3 for two equal system slots, and p4 for the existing ext4 data
layout. This repurposes the dedicated swap partition. Measure memory
behavior and choose the production swap layout before replacing any
existing card. Preserve `/home`, `/var`, `/usr/local` and `/etc/local` on
the shared data partition. Either release must be able to open the shared
data, so keep data migrations compatible with rollback. OS rollback does
not restore user files or service state to an earlier point in time.

Release signing keys belong on the publishing side, and verification keys
must be provisioned independently of the downloaded release. Keep SSH host
identity and authorized keys on the device, using
[`/etc/local/ssh`](networking-ssh.md#rust-ssh-server-and-keys). Published
images must omit build-host SSH credentials and telemetry private keys.

## Kernel interfaces for the update tooling

The Rust kernel provides these interfaces for `hatosctl` (track K of #93).
They are tested in QEMU by `just smoke-rust-update-nodes`; the real watchdog
countdown and reset are not yet tested on hardware.

| Node | Access | Contract |
| --- | --- | --- |
| `/dev/watchdog` | root | Read: `armed=<0\|1> remaining_ms=<N>\n`. Write any bytes: keep alive and restart the confirmation window. Write `V` or `V\n`: disarm (confirm). Unarmed boots: always `armed=0`, writes are no-ops. |
| `/dev/mmcblk0p2`, `p3` | root | Open `O_WRONLY` or `O_RDWR` only for the slot that is not running and not mounted; otherwise `EBUSY`. One writer at a time. Writes stay inside the partition; a crossing write fails with `ENOSPC` and writes nothing. `write` completes in full or fails. `fsync` flushes the card. |
| `/dev/mmcblk0p1`, `p4`, `/dev/mmcblk0` | root | Read only; write opens fail with `EACCES`. |
| `/dev/hatos-bootenv` | root | 32768 bytes: offset `0..16384` is env copy 0 (card `0x20000`), `16384..32768` is copy 1 (card `0x80000`). Read, write, `lseek`, `fsync`. |

The running slot comes from `hatos.root=LABEL=hatos-root-<a|b>` on the kernel
command line. The confirmation window comes from `hatos.confirm_window=SECS`
(default 120, maximum 600).

## Acceptance checks

- On QEMU, exercise valid updates, an interrupted transfer, a corrupt or
  wrong-board bundle, mounted-slot refusal, torn boot records, failed root
  handoff, successful confirmation, and explicit rollback. Check both the
  running kernel and the actual root mount, as well as data survival.
- On the Pi 3 B, use a spare SD card or verify a full image of the existing
  card before reflashing it. Intentionally hang a trial kernel before it
  reaches PID 1. Observe the watchdog reset and reconnect
  to the previous release over SSH. Repeat with power cut before and after
  the trial record is written, then confirm a healthy release and roll
  back on demand. Record observed timings and serial output.
