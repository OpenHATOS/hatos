# System updates

## x86-64 VM OTA

Run `just smoke-x86-ota` for an end-to-end signed update in the Linux-backed
x86-64 UEFI VM. Pass `--accel tcg` if KVM is unavailable. The smoke provisions a
new GPT image and a loopback HTTPS repository with disposable TLS and release
signing keys. It uses `hatosctl update check`, `fetch`, `trial`, `confirm`, and
`rollback` from the guest. The build and run prerequisites are in the
[VM testing guide](testing.md#x86-64-linux-vm).

The `x86_64` release layout is `uefi-ab`. Its channel is
`/channels/demo/x86_64/uefi-ab.json` and its immutable release objects are under
`/releases/x86_64/uefi-ab/`. The signed bundle covers the two FAT boot banks and
the root image. The VM attaches the OTA disk as its first virtio-blk device.
Its GPT entries are the fixed selector ESP, bank A and B ESPs, a redundant boot
state partition, root A and B, and writable shared data, in that order.
The selector uses the sibling partitions on its own GPT disk. Each update
stages the inactive bank and root. The boot state consumes a trial before
starting it. Linux PID 1 arms the QEMU i6300esb watchdog before mounting the
trial root. Confirmation writes the durable state before disarming the watchdog.
A missing trial EFI image falls back to the confirmed pair at the selector.

The default HTTPS origin is `https://updates.openhatos.org`. An operator can
write a single HTTPS origin without a path to `/etc/local/update/origin`.
An optional PEM CA in `/etc/local/update/ca.pem` supplies the TLS trust for this
configured origin. Release signature verification still uses the provisioned
release trust. The VM smoke configures its own origin and CA.

This layout targets the pinned Linux guest with OVMF, Q35, virtio-blk, and the
emulated watchdog. Native Rust x86-64 storage, physical PC acceptance, and a
public x86-64 channel are tracked in [#372](https://github.com/OpenHATOS/hatos/issues/372).

The KVM smoke downloaded and verified a 112 MB signed release, read back the
unchanged A bank and staged B bank, and booted the new root from B. QEMU
reported a watchdog reset for the first trial, and the selector returned to A.
The second trial confirmed generation 1 and kept B across reboot. Explicit
rollback returned to A while retaining shared data and the generation floor.

## Pi 3 B system updates

The default SD layout has one system root. The opt-in `ab1` layout adds
a second system slot and uses the same shared data layout. Signed network
staging and boot rollback are tracked in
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

## Provision and update a Pi 3 B

The standard image still uses a single system root. Use a spare card and set
`HATOS_PI_BOOT_DIR` to the five Pi boot assets described in
[storage](storage.md#the-ab-ab1-layout). Set `HATOS_UPDATE_KEY` to the publisher's
Ed25519 public key, then build and verify the new card.

```sh
HATOS_PI_LAYOUT=ab1 HATOS_SD_IMAGE=build/hatos-sd-ab1.img just sd-image-pi
HATOS_SD_IMAGE=build/hatos-sd-ab1.img just sd-flash-plan DEVICE
HATOS_SD_IMAGE=build/hatos-sd-ab1.img just sd-flash DEVICE TOKEN
just sd-verify DEVICE build/hatos-sd-ab1.img
```

Use the approved whole-disk link under `/dev/disk/by-id/` for `DEVICE` and the
plan's `TOKEN`. On a first flash, supply the approved initial fingerprint as
described in [Plan, flash and verify](storage.md#plan-flash-and-verify). Flash
and verify need raw device access. Flash also needs permission to refresh
the partition table. Keep the old card for recovery. Provision the
device's [persistent SSH credentials](networking-ssh.md#rust-ssh-server-and-keys)
before staging a public release. To migrate an existing installation, follow
the [data restore procedure](storage.md#restore-existing-data-onto-an-ab-card).

Connect wired Ethernet and confirm the Pi has a DHCP address, gateway and DNS
server in `/proc/net/ip`. The Pi needs an accurate UTC clock for HTTPS
certificate checks and channel expiry. For the bench, set the clock from the
trusted operator's current time with `date -u -s @UNIX_SECONDS`, or use the
existing `hatos.clock_unix=SECONDS` boot argument with a fresh timestamp.
A Pi 3 B without a configured time source needs its clock set after a cold
boot.

```sh
hatosctl update status
hatosctl update check
hatosctl update fetch
hatosctl update trial
# Reconnect to the trial and check the root mount and required services.
hatosctl update status
hatosctl update confirm
```

`check` verifies the signed demo channel on `updates.openhatos.org` and prints
its release and generation. `fetch` downloads to a temporary file on `/data`,
checks the encoded bundle length and digest, and verifies the signed manifest
and decoded image before staging. It retries interrupted downloads up to three
attempts. Within a fetch, a strong ETag and matching HTTP range allow it to
resume. Allow free data space for the encoded bundle. The installer flushes and
checks the on-card bytes before recording the staged digest.

`trial` reboots once into the candidate. `confirm` requires the network,
SSH and persistent storage services to be active, along with other units
desired by the active target. Fallback after a failed trial returns to the
last confirmed slot. After a successful trial, `hatosctl update rollback`
returns to the previous confirmed release while that slot is still intact.
The record of the highest confirmed generation survives explicit rollback.
The OTA client requires a release above that floor. A newly provisioned card
with no recorded release generation starts at generation zero.

To stage a signed file over SSH, use `hatosctl update stage FILE` after copying
it to the Pi, or `hatosctl update stage -` with the bundle on standard input.
For serial recovery see [storage](storage.md#the-ab-ab1-layout) and the
[U-Boot Ethernet recovery procedure](uboot-network.md).

## Publish a demo release

Build a minimized ext4 system-slot image containing its matching `/boot/Image`.
Use `HATOS_PUBLIC_RELEASE=1` for the Rust build that supplies both artifacts.
This profile omits SSH host and authorized keys and telemetry credentials.
Inspect the root and boot archive before signing. Keep the publisher's
private key on the signing machine and provision its public key on bench cards.
The board firmware and FAT partition are delivered during provisioning.

```sh
hatos-image release build --root-image ROOT.ext4 --kernel Image \
  --key SIGNER.key --out release.hrel --version VERSION --generation GENERATION
hatos-image release channel --bundle release.hrel --key SIGNER.key \
  --out ab1.json --expires-unix UNIX_SECONDS
```

The second command prints the immutable object path. In the `hatos-updates`
bucket, publish the bundle under that path without its leading slash and verify
its public size, SHA-256 and byte-range response. Publish `ab1.json` to
`channels/demo/rpi3b/ab1.json` last. Set `Cache-Control: no-store` for the channel
and an immutable cache policy for release objects. With Wrangler authenticated
for the R2 account, run `bash scripts/publish-pi3-update.sh release.hrel ab1.json`
to perform the upload and public verification in that order. A replacement release uses
a higher generation and a new object key. The JSON envelope stores the exact
signed JSON payload as a string. Its signature covers a fixed context for the
demo channel, `rpi3b` and `ab1`, followed by the payload. The payload binds the
version, generation, encoded length and SHA-256, and expiration.

## Firmware bank updates on ab2

The experimental `ab2` layout uses p1 for a recovery bootstrap, p2 and p3 for
the two FAT32 firmware banks, and p5 and p6 for the paired system roots. The
shared data partition is p7. The FAT banks contain the Pi firmware, its
configuration, the device tree and overlays, and the `hatos-boot` selector
as `kernel8.img`. Updating the recovery bootstrap itself requires reimaging
the card. This includes the first `bootcode.bin` loaded by the Pi 3 boot ROM.

Provision `ab2` on a spare card. Set `HATOS_PI_BOOT_DIR` and the demo
or managed verification key as for `ab1`.

```sh
export HATOS_SD_IMAGE=build/hatos-sd-ab2.img
HATOS_PI_LAYOUT=ab2 just sd-image-pi
just sd-flash-plan DEVICE
just sd-flash DEVICE TOKEN
just sd-verify DEVICE "$HATOS_SD_IMAGE"
```

Use a fresh image path for each provisioning build. Keep the old card and
transfer shared data over SSH. See [the ab2 card layout](storage.md#the-ab2-layout).

A signed `ab2` bundle contains one ext4 root image and two full FAT images.
The updater verifies all three digests, writes the root and the matching FAT
image to the inactive pair, and reads both back before recording that a trial
is available. The bootstrap records trial consumption before resetting into
the trial's firmware bank. The bank selector clears the firmware routing
field so a watchdog or software reset returns to the bootstrap. If the
firmware hangs before that step, recovery requires a full power cycle.

Build release roots with the matching `/boot/Image` and the public release
profile. Extract the two 64 MiB FAT banks from the provisioning image used
for that release. Keep the bootstrap off the release bundle. Write the
signed channel with the same signing key as the bundle.

```sh
hatos-image extract --image RELEASE.img --part 2 --out bank-a.fat
hatos-image extract --image RELEASE.img --part 3 --out bank-b.fat
hatos-image release build --root-image ROOT.ext4 --kernel Image \
  --boot-a bank-a.fat --boot-b bank-b.fat --key SIGNER.key \
  --out release.hrel --version VERSION --generation GENERATION
hatos-image release channel --bundle release.hrel --key SIGNER.key \
  --out ab2.json --expires-unix UNIX_SECONDS
bash scripts/publish-pi3-update.sh release.hrel ab2.json
```

The publisher writes the release under `releases/rpi3b/ab2/` and verifies it
before moving `channels/demo/rpi3b/ab2.json`. The guest selects its channel
from the running layout. Stage, trial and confirm use the commands above.

If the trial fails before SSH starts and the Pi does not return to the
confirmed pair, remove and restore its power. The bootstrap reads the
consumed trial from the card and selects the last confirmed pair. If it
cannot start, use the original spare card or reimage with a verified image.

Host tests cover paired staging and interruption during a firmware write.
The guarded flash self-test passed in an isolated Linux VM using loop-backed
cards. It verified full `ab2` readback and rejected a card with a damaged
extended partition record. `just smoke-ab2` checks both logical roots and
the warm reset decision in QEMU. A full HATOS QEMU guest also
staged a signed release to B. Independent card readback matched both signed
digests and the original hashes of the two confirmed A partitions. The
guest then armed B. The bootstrap recorded trial consumption before
selecting B and selected A on its next run without confirmation.

In a separate QEMU run with the guest watchdog simulated, the staged B
root booted read-only. Confirmation persisted B and disarmed the watchdog.
An explicit rollback then restored A and kept generation 1 as the minimum
accepted release generation. The bootstrap selected firmware bank A.

In the interrupted run, the guest stopped after writing the signed FAT
bank and before saving the final staging state. Readback found the original
confirmed bank and root intact and no staged trial. The guest then booted
the confirmed root.

On December 9, 2026, the Pi 3 B Rev 1.2 bench card was provisioned in
place through U-Boot TFTP. The bootloader read back each programmed
range and sampled the erased ranges before rebooting. The Pi firmware
selected bank A, and HATOS mounted its paired root. The generation 1
bench bundle used on the Pi and in QEMU had SHA-256
`c4466e04f1c1b5ee52f3df896de76561cc56ae074daa997a6844cdfcabf1ea4d`.

On the physical Pi, a power cut after the updater invalidated the inactive
FAT header left the confirmed A pair bootable. After power returned, the
inactive header still read as zero and no trial was staged. The Pi then
staged the healthy bundle, booted bank B and its paired root under the
120-second watchdog, confirmed it, and stayed on B after reboot. Explicit
rollback restored A. A generation 2 bundle with no `kernel8.img` in bank B
staged successfully, but the candidate selector did not start. Removing
and restoring power selected A and the update status reported a failed B
trial. These hardware runs used signed bundles stored on the card.

The [public `ab2` demo channel](https://updates.openhatos.org/channels/demo/rpi3b/ab2.json)
first published generation 9, `pi3-ab2-demo-9`. The release publisher
verified the full SHA-256 and HTTP range support before publishing the
signed channel pointer. Provision the demo release verification key on
the card before running `hatosctl update check` and `hatosctl update fetch`.
The Pi 3 B bench verified the signed public channel and the complete
101,356,518-byte bundle over wired Ethernet.

For release qualification, stage the same signed bundle in QEMU and on
the Pi and record the bundle SHA-256 in both runs. Check the candidate FAT
bank and root against the signed digests. The FAT check covers the bank's
`start.elf`, `fixup.dat`, configuration, device tree and overlays, and
`kernel8.img` selector. The root check includes the system kernel at
`/boot/Image`. Replacing the p1 bootstrap, including its ROM-loaded
`bootcode.bin`, requires qualifying and reflashing a provisioning image.

On the Pi, record the UART output and update status for a healthy trial,
confirmation and explicit rollback. Repeat with a signed bench release
whose selector fails to start. After removing and restoring power, check
that the previous bank and root boot. Cut power during a firmware bank
write and verify that the confirmed pair still boots.
See [#192](https://github.com/OpenHATOS/hatos/issues/192) and
[#318](https://github.com/OpenHATOS/hatos/issues/318).

## Manage release signing keys

Keep the offline root key and delegated release signing key on a controlled
signing machine. Transfer the slot image and matching kernel from the build
machine to the signer. Transfer only the signed bundle, channel and trust
policy to the publisher. Give the publisher a bucket-scoped R2 credential.

Use `hatos-image release keygen` on the signing machine to generate separate
root and release keypairs. Sign the initial delegation with the offline root.
Use an epoch of 1 on a new deployment, and set expiration to UTC seconds.

```sh
hatos-image release trust-policy --key root.key --release-key release.pub \
  --epoch 1 --expires-unix UNIX_SECONDS --out trust.json
```

For a new managed card, set `HATOS_UPDATE_ROOT_KEY` to the offline root's
public key when building the `ab1` image. The image builder writes it to
`/etc/local/update/root.pub` when creating or resetting p4. Leave
`HATOS_UPDATE_KEY` unset. On existing managed devices, verify the provisioned
root key through a trusted local provisioning path. Install the signed
policy with `hatosctl update trust trust.json`. Both system slots should
support managed trust before deployment. Managed cards use the delegated
key for both network and local staging.

Set the current UTC clock before installing or using a trust policy. On a
Pi without a real-time clock or time synchronization, set UTC on each boot
from the trusted operator's clock. Do this within the watchdog window before
confirming a trial, or supply a fresh `hatos.clock_unix` boot argument.

To rotate, issue a policy with the new release public key and increment its
epoch. Send the policy over the operator's authenticated connection and apply
it to the managed devices before switching their release channel to the new
signer. To suspend staging, trial and confirmation, issue a higher-epoch
policy with `--revoke` in place of `--release-key`. Restore service with
another higher-epoch delegation. Renew expiring policies before their expiration.

The device saves the policy on shared storage. Release generation continues
to increase across rotations. A stage started under a previous key must be
restaged if the key rotates before trial or confirmation. Replacing the
offline root itself uses trusted provisioning. Keep a verified copy of the
latest policy when restoring shared data. When migrating a development card,
remove its legacy `trusted.pub` after the offline root has been provisioned
and verified.

## Boot and storage design

On the Pi 3 B, `hatos-boot` and the board firmware live on the FAT boot
partition. The selector loads `/boot/Image` from the selected system slot
and passes the slot to the initramfs. PID 1 maps A and B to p2 and p3, so a
signed slot image can boot from either partition regardless of its ext4
label.

Two independently validated boot records live outside the system slots.
Each update writes the inactive copy and verifies it. The selector consumes a
trial attempt before entering its kernel. If it cannot record the attempt,
it selects the confirmed slot. If neither record is usable, use the serial
console for recovery. The updater writes through bounded inactive-slot
device nodes.

Raspberry Pi firmware's `tryboot` can select an alternate configuration
once, with the default returning after reset. The Pi 3 B still needs a way
to reset itself if the trial stalls before userspace. The EEPROM bootloader
watchdog option applies to newer Pi models. The physical probe verified
that U-Boot can hand off to a kernel with the BCM2837 watchdog still armed.
The kernel must take over the short hardware timeout early
and enforce a finite confirmation window. [Pi tryboot](https://www.raspberrypi.com/documentation/computers/raspberry-pi.html#tryboot) · [Pi watchdog settings](https://www.raspberrypi.com/documentation/computers/config_txt.html#kernel_watchdog_timeout) · [U-Boot Pi support](https://docs.u-boot.org/en/latest/board/broadcom/raspberrypi.html)

Start with a separately provisioned card and retain the existing card as
recovery media. The `ab1` MBR layout uses p1 for the boot selector, p2 and
p3 for two equal system slots, and p4 for shared ext4 data. The second system
slot takes the place of the dedicated swap partition. Measure memory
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

## Release format and installer

The [`hatos-release`](../crates/hatos-release) crate shares the signed bundle
format and boot state between `hatosctl update` and `hatos-image release`.
Host tests exercise updates through temporary-file and in-memory devices.
The QEMU tests below use the real Rust kernel and `hatos-boot`.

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
hatosctl update check
hatosctl update fetch
hatosctl update stage [FILE|-]
hatosctl update trial
hatosctl update confirm
hatosctl update rollback
```

`keygen` writes a hex seed (`NAME.key`, mode 0600, never overwritten) and the
hex public key (`NAME.pub`). The device reads the public key from
`/etc/local/update/trusted.pub`; provisioning that file is part of initial image creation or data reset. `build` writes `OUT.partial` and renames it, so an interrupted build
leaves no release under its final name.

`stage` order: verify the header and signature; for a named file, read the whole
bundle once and check length and digest before any device is touched; take the
lock (`/run/hatos-update.lock`, an exclusively created file holding the
owner PID, with a separate acquisition lock); choose the slot that is neither the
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
(`hatos_trial_left=0`, running slot equal to `hatos_trial_slot`), requires positive service readiness, saves the confirmed
slot and only then writes `V` to `/dev/watchdog`. `rollback` from the confirmed
slot requires a recorded previous confirmed slot and valid ext4 magic; from an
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

`just sd-flash-selftest` exercised both card layouts on disposable Linux loop
devices in a KVM guest. The `ab1` run completed a guarded flash and full
readback, compared both raw boot records, and refused the card after both
boot records were damaged.

Torn-write note: a first torn boot-environment test cut the write 5000 bytes
in and still found a valid copy, because every changed byte (CRC, generation
and the variables) lay in the first 100 bytes and the rest was zeros in both
copies. Only a tear inside the header (the test uses 3 bytes) is a faithful
torn write; a tear in the zero tail is indistinguishable from a complete one.

### Limits

- A stdin stage checks the decoded body while writing the inactive slot. It
  publishes the staged digest only after full verification and readback.
- The update lock lives under `/run` and clears on reboot. During a fetch,
  HTTP retries use a temporary file on the data partition to resume an
  interrupted response.
- Bootloader and FAT updates use card provisioning or serial recovery.
  The operator applies offline-root policies over a trusted connection.
- Shared user data persists across both slots. A system rollback requires
  application data to remain compatible with the older release.

## Kernel interfaces for the update tooling

The Rust kernel provides these interfaces for `hatosctl` (track K of #93).
`just smoke-rust-update-nodes` tests them in QEMU. The physical Pi bench
verified the watchdog handoff, disarm, and reset.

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

On December 7, 2026, a spare card passed full readback and booted slot A on
the physical Pi 3 B. The Pi verified the generation 5 channel and staged
the release from public R2. With a fixed two-minute body timeout, the client
received 42,139,261 of 94,655,035 bytes in one attempt and needed range
retries. The size-based timeout let the Pi download, verify and stage the
whole release without retrying. Fetch and staging took about 15 minutes on
that bench, including verification and SD card readback.

The Pi booted generation 5 in slot B with the watchdog armed. Confirmation
disarmed it. The Pi rebooted into the confirmed slot, rolled back to A
on request, retained the pinned SSH identity and shared data marker, and
refused to fetch generation 5 again because the generation floor persisted.
An intentionally hanging trial reset into A. A cut during staging left no
staged digest. A cut after staging preserved that digest. A cut after the
selector consumed the trial returned to A before loading the slot B kernel.
On December 8, a healthy slot B trial refused confirmation after the operator
stopped the required `storage.service`. The watchdog remained armed with about
94 seconds left. A relay power cut then returned to confirmed slot A with
the staged digest, pinned SSH identity, and shared data intact. See [#190](https://github.com/OpenHATOS/hatos/issues/190).

- Use host fixtures for interrupted transfers, corrupt or wrong-board bundles,
  torn boot records, confirmation with a failed required service, and rollback
  state transitions. Use QEMU to verify the selected kernel and mounted root,
  the inactive-slot write guard, and fallback after a failed trial.
- On the Pi 3 B, start with a provisioned spare `ab1` card. Use the pinned SSH
  host key throughout the bench run. Place a marker in persistent storage
  before updating. Fetch the public signed release, boot the candidate, and
  record the active watchdog window. Confirm the release, check the watchdog
  disarmed, and verify the confirmed slot after a new boot. Roll back on demand
  and check that the SSH identity, persistent marker and generation floor
  survive.
- Stage a signed bench release that hangs before PID 1. Capture serial output
  showing the selector consume the trial and arm the watchdog. Leave power on
  until the board resets. Reconnect over SSH and verify the old slot is
  confirmed and the new slot is reported as a failed trial.
- Cut power during the inactive-slot write, after staging finishes, during
  the boot selector's consumed trial, and after a healthy trial reaches SSH
  but before confirmation. After each restart, verify the old confirmed slot
  and shared data. Record whether the staged digest was cleared or preserved
  at the cut point, along with the serial trace and elapsed times.

## Tested in QEMU: update, rejection and fallback

`just smoke-ab-update-fixture` builds a disposable card with a disposable key
and QEMU-only boot placeholders. `just smoke-ab-update` can also use a prepared
card image. The smoke runs the real kernel from slot A of an `ab1` card
through `hatos-boot`. It checks that `hatosctl update status` reports slot A
as running and confirmed, that a truncated bundle and a bundle with a
corrupted signature are rejected, and that a signed release streamed over SSH
is written to slot B (the on-card bytes equal the signed image). `update
trial` then loads slot B; QEMU resets the machine when the selector arms the
watchdog, and the card falls back to slot A with the trial reported as failed.

A separate QEMU run used the Pi provisioning image, seeded UTC from the
test host, resolved `updates.openhatos.org` through the guest DHCP resolver,
and downloaded and staged the signed release `pi3-demo-2` from R2.
A host readback of all 195,895,296 bytes written to slot B matched the
release's signed decoded-image SHA-256.

A later QEMU run booted the updated bench image and fetched
`pi3-demo-5` from the public R2 channel. The selector consumed the slot B
trial, armed the watchdog and returned to slot A after the reset. A host
readback of all 165,969,920 release bytes in slot B matched the signed
image.

Limits found while testing:

- The installer writes every byte of the slot image. Build releases from a
  minimized ext4 image (`resize2fs -M`); the smoke test's release is 194 MB. A
  4 GiB image with free space took more than 30 minutes through the emulated
  SD controller.
- The guest needs about 70 s to start sshd and about a minute more for the
  first SSH handshake in QEMU.
- QEMU resets as soon as the selector arms the watchdog, which lets the
  smoke test verify fallback. A separate QEMU run booted the same signed
  generation 8 slot directly and reached PID 1 and storage readiness.
  Use the physical Pi for the healthy trial and watchdog window. The
  results are in [Acceptance checks](#acceptance-checks).
