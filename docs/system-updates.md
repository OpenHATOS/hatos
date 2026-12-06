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

## Release format and installer (track C, host-tested)

This section describes what is implemented in the
[`hatos-release`](../crates/hatos-release) crate, `hatosctl update` and
`hatos-image release`, and what the tests cover. The kernel pieces it needs
(writable inactive slot nodes, `/dev/hatos-bootenv`, `/dev/watchdog`, the
`hatos.root=` command line) are another track; **nothing here has run against
real devices, QEMU or a Pi 3 B yet.** The host tests use in-memory and
temporary-file devices only.

### Bundle format

One file, streamable over SSH stdin:

| Part | Bytes | Content |
| --- | --- | --- |
| magic | 9 | `HATOSREL1` |
| manifest length | 4 | little-endian `u32`, 1 to 65536 |
| manifest | n | JSON, the exact bytes that are signed |
| signature | 64 | ed25519 over the manifest bytes (verified with `verify_strict`) |
| body | | the ext4 slot image |

Manifest fields: `board` (`rpi3b`), `layout` (`ab1`), `version`, `generation`,
`slot_image_len`, `slot_image_sha256` (hex), `min_slot_size`, `kernel_sha256`
(hex) and `encoding` (`raw`, the default, or `sparse1`). `sparse1` bodies are a
chunk stream, `0x01 u32le len, bytes` for data and `0x02 u64le len` for a run
of zeros; `hatos-image release build` writes it by default (`--raw` disables
it). The length and digest always describe the decoded image. The signature is
checked before the manifest is parsed. Wrong board or layout, an unknown
encoding, a bad length, trailing bytes, a truncated stream or a digest
mismatch reject the release.

### Commands

```text
hatos-image release keygen [--out-dir build/update-keys] [--name update]
hatos-image release build --root-image ROOT.ext4 --kernel Image \
    --key build/update-keys/update.key --out release.hrel --version 0.2.0 \
    [--generation N] [--min-slot-size BYTES] [--raw]

hatosctl update status
hatosctl update stage [FILE|-]
hatosctl update trial
hatosctl update confirm
hatosctl update rollback
```

`keygen` writes a hex seed (`NAME.key`, mode 0600, never overwritten) and the
hex public key (`NAME.pub`). The device reads the public key from
`/etc/local/update/trusted.pub`; provisioning that file from
`build/update-keys/` in the image builder is track I's job and is **not done
yet**. `build` writes `OUT.partial` and renames it, so an interrupted build
leaves no release under its final name.

`stage` order: verify the header and signature; for a named file, read the whole
bundle once and check length and digest before any device is touched; take the
lock (`/data/.hatos-update.lock`, an exclusive lock file holding the owner PID; the Rust kernel has no `flock`, and a lock whose owner is gone is taken over); choose the slot that is neither the
running nor the confirmed slot (refused if an unconfirmed trial is running);
check `slot size >= max(min_slot_size, slot_image_len)`; clear
`hatos_trial_slot`, `hatos_trial_left` and `hatos_staged_digest` in the boot
environment and save it; zero the slot's first 4 KiB (the ext4 superblock);
stream the rest in 64 KiB writes, each of which must complete in full (a short
write is an error, not retried); check the stream digest; only then write the
first 4 KiB; flush; read the slot back and compare SHA-256; record
`hatos_staged_digest`. At any failure the confirmed slot has not been opened
for writing and the target slot has no ext4 magic. Stdin (`-` or no argument)
cannot be read twice, so its digest is checked after the slot data is written
and before the head block makes the slot look valid.

`trial` needs a staged digest, the confirmed slot running and an ext4 magic in
the target; it sets `hatos_trial_slot` and `hatos_trial_left=1` and asks PID 1
to reboot. `confirm` works only from the consumed trial slot
(`hatos_trial_left=0`, running slot equal to `hatos_trial_slot`), refuses when
the service manager reports any unit in the `failed` state, saves the confirmed
slot and only then writes `V` to `/dev/watchdog`. `rollback` from the confirmed
slot makes the other slot confirmed if it holds an ext4 magic; from an
unconfirmed trial it abandons the trial and keeps the confirmed slot; then it
reboots. `status` prints the running, confirmed, trial and staged slots and the
last trial result (`ok:<slot>`, `failed:<slot>`, `rolledback:<slot>`). A trial
that was consumed but fell back is shown as failed and recorded as
`failed:<slot>` by the next `stage` or `trial`.

### Boot environment codec

`hatos_release::env` reimplements `kernel/crates/hatos-boot/src/env.rs`
(U-Boot CRC32 blocks, generation counter, 48 entries, 32/192 byte limits) and
`bootenv` reimplements `mmc_env.rs` over `/dev/hatos-bootenv` (copy 0 at 0, copy
1 at 16384; write only the inactive copy, flush, read back). The crate's
`tests/env_compat.rs` compiles the kernel's own `env.rs` and checks that
encodings are byte-identical, that each decoder reads the other's blocks and
that redundant-copy arbitration (including the `0xff` to `0x00` wrap and a torn
copy) agrees, plus a golden CRC vector computed with zlib.

### Tested so far (host only)

Unit and integration tests cover: valid raw and sparse bundles, truncated
bundles at every stage, bad magic, oversized manifest, bad signature, wrong
board, wrong layout, unknown encoding, invalid fields, length and digest
mismatch, trailing data, malformed sparse chunks; oversized image; refusal to
write the running or confirmed slot; interrupted stage (cut transfer and device
failure) leaving the old slot untouched and no staged digest; short-write
rejection; torn and doubly corrupt boot-environment copies; confirm from the
wrong slot or with a failed unit; trial without a staged release; rollback;
lock contention; the `hatosctl` commands against temporary files and a fake
service-manager socket.

Torn-write note: a first torn boot-environment test cut the write 5000 bytes
in and still found a valid copy, because every changed byte (CRC, generation
and the variables) lay in the first 100 bytes and the rest was zeros in both
copies. Only a tear inside the header (the test uses 3 bytes) is a faithful
torn write; a tear in the zero tail is indistinguishable from a complete one.

### Limits

- Slot size comes from seeking to the end of the device node; the kernel track
  must support that (otherwise `stage` fails with an I/O error, not a write).
- The required-unit check treats any `failed` unit as blocking; it does not yet
  read a list of required units from a unit file.
- A stdin stage cannot reject a bad digest before the slot is overwritten; the
  slot stays invalid in that case, so the previous release still boots.
- The lock file lives on the data partition, so staging fails when `/data` is
  not mounted.
- The dev signing key is protected only by its file mode. There is no
  revocation.
- `stage` refuses a release whose signed `generation` is lower than the one
  recorded for the confirmed slot (`hatos_release_gen_a` and
  `hatos_release_gen_b` in the boot environment); an equal generation is
  accepted. A card provisioned before this check has no recorded generation,
  so its first release is not compared. An explicit `rollback` to the other
  slot is not a downgrade check.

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

## Tested in QEMU: update, rejection and fallback

`just smoke-ab-update` runs the real kernel from slot A of an `ab1` card
through `hatos-boot`. It checks that `hatosctl update status` reports slot A
as running and confirmed, that a truncated bundle and a bundle with a
corrupted signature are rejected, and that a signed release streamed over SSH
is written to slot B (the on-card bytes equal the signed image). `update
trial` then loads slot B; QEMU resets the machine when the selector arms the
watchdog, and the card falls back to slot A with the trial reported as failed.

Limits found while testing:

- The installer writes every byte of the slot image. Build releases from a
  minimized ext4 image (`resize2fs -M`); the smoke test's release is 194 MB. A
  4 GiB image with free space took more than 30 minutes through the emulated
  SD controller.
- The guest needs about 70 s to start sshd and about a minute more for the
  first SSH handshake in QEMU.
- The healthy-trial path (a slot B kernel that runs, `update confirm`, and the
  real watchdog window) is not testable in QEMU and is still untested on
  hardware.
