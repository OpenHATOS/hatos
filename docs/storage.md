# SD storage

The QEMU launch recipes use the sparse image `build/hatos-sd.img`. Set
`HATOS_SD_IMAGE` to use a different file. The host image builder requires
Linux and e2fsprogs 1.47.x.

| Partition | Format | Use |
| --- | --- | --- |
| 1 | FAT32 | Kernel and boot files |
| 2 | Journaled ext4 | Read-only system root |
| 3 | Linux swap | Virtual memory |
| 4 | Journaled ext4 | Persistent data at `/data` |

HATOS bind-mounts `/home`, `/var`, `/usr/local` and `/etc/local` from
`/data`. Image updates preserve partition 4. `just sd-reset` discards it.

The default layout has a single system root. The A/B `ab1` layout (below)
has two system slots and no swap; it is a tested image and flash layout, and
the network update flow that uses it is still planned. See the [Pi 3 B system
update design](system-updates.md).

## Build and boot

```sh
just sd-image-rust
just boot
just sd-image-linux
just boot-linux
```

Power off the guest with `hatosctl poweroff` before switching kernels. Both
kernels use the same image and data layout. Each image update records the
matching kernel build generation. If `just boot` or `just boot-linux` reports a
generation mismatch, rebuild the image for the kernel you want to run.
`just run` and `just gui` build and boot in one command. Set
`HATOS_KERNEL=linux` to select the Linux fallback.

The embedded minimal initramfs mounts the SD root and transfers control to
it. Before switching roots, HATOS PID 1 checks that the boot-critical
executables are static ELF64 files for its own architecture (AArch64 or
x86-64). When the Rust kernel receives `hatos.root=`, it leaves `/data` for
the selected system to mount. If the initramfs cannot mount or validate the
root, it opens a recovery console. In Pi QEMU, graphical boots use the display
and USB keyboard. Headless boots use serial. The Rust kernel also mirrors graphical
recovery output to serial. If storage setup fails after the handoff, the requested
session starts with a storage warning and without persistent data.
The SD root and the recovery archive both include `/bin/sync`. It flushes
writes on the guest’s mounted filesystems.

## Check and repair

Stop the guest before running an offline data filesystem check. Use
`just sd-fsck-check` to inspect the data partition and `just sd-fsck` to
repair it. The repair checks a copy and saves the preceding image so
`just sd-fsck-rollback` can restore it. A later image build or `just sd-reset`
retires any finished `.pre-fsck` backup (including readable read-only backups,
without changing their permissions) to a unique retired file (preserving its
bytes and mode) so `just sd-fsck-rollback` cannot undo the newer build, while a
subsequent `just sd-fsck` creates a new rollable backup; `just sd-fsck-rollback`
still requires a writable `.pre-fsck`. Host tests verify read-only `.pre-fsck`
retirement on local Linux ext4; the fallback requires exclusive `flock(2)` on a
read-only descriptor and fails safely without modifying the image if the
filesystem rejects that lock.

### Read-only backups on NFS

Use local ext4 for builds that need to retire a read-only `.pre-fsck`.
On Linux 7.3.6 with NFSv4.2 over TCP and `local_lock=none`, the shared
OFD read lock succeeded but exclusive `flock` on the read-only descriptor
returned `EBADF`. The builder stops before changing the image or backup.
Rollback still requires a writable backup.

In a disposable VM, two independent opens of a writable sibling correctly
serialized competing retirees. Keeping the shared OFD lock on the backup
also excluded a writer. However, the same mount rejected
`renameat2(RENAME_NOREPLACE)` with `EINVAL` even with an absent destination.
The production code keeps the original locking and atomic no-overwrite
rename requirements. The sibling lock exists only in the test. This result
covers one Linux client and server, without cross-client qualification.

To reproduce [#181](https://github.com/OpenHATOS/hatos/issues/181), use a
non-root account and a writable test directory on an existing NFSv4.2
mount with server-side locking. Run `just test-image-nfs DIR` from the
repository root, substituting that directory for `DIR`. The test creates
a unique temporary subdirectory, uses small regular files and checks the
production refusal, competing locks, rollback and no-overwrite rename.
It expects the Linux refusal behavior. A different result needs review
before claiming support on that mount.

## Prepare a Pi 3 B image

Set `HATOS_PI_BOOT_DIR` to a directory containing `bootcode.bin`,
`start.elf`, `fixup.dat`, `bcm2710-rpi-3-b.dtb` and
`overlays/disable-bt.dtbo`, then run `just sd-image-pi`. The default
`HATOS_PI_KERNEL8=hatos` packages the Rust kernel for direct firmware boot.
`HATOS_PI_KERNEL8=uartboot` packages the UART chainloader and builds a
generation-matched `build/rust-kernel/Image-sdroot` for `just deploy-pi3-sdroot`.
The upload requires a Pi 3 B booting the uartboot card.

For a card already running the U-Boot prototype, see [Ethernet boot-file
transfers](uboot-network.md).

### The A/B `ab1` layout

`HATOS_PI_LAYOUT=ab1 just sd-image-pi` builds an A/B card image instead of the
single-slot one. The default stays `single`. `ab1` boots through `hatos-boot`
(the Rust second-stage loader, `kernel8.img` on the FAT partition) rather than
loading the HATOS kernel directly.

| Partition | Format | Label | Use |
| --- | --- | --- | --- |
| 1 | FAT32, 256 MiB, from sector 2048 | `HATOS-BOOT` | Pi firmware, `hatos-boot.img` as `kernel8.img`, `config.txt`, `generation` |
| 2 | Journaled ext4, 4 GiB | `hatos-root-a` | Slot A: read-only root and `/boot/Image` |
| 3 | Journaled ext4, 4 GiB | `hatos-root-b` | Slot B: the same root manifest and kernel |
| 4 | Journaled ext4, to 29 GiB | `hatos-data` | Persistent data, as in the single layout |

There is no swap partition in `ab1`. Both slots are built from the same root
list and the same kernel (`/boot/Image`, the `build/rust-kernel/Image` of the
selected kernel build), so a fresh card boots either slot. Only the labels,
volume UUIDs and timestamps differ.

The boot state is two redundant 16 KiB `hatos-boot` environment copies in the
raw sectors below p1, at byte offsets `0x20000` and `0x80000`. `hatos-image`
writes both with generation 1: `hatos_confirmed_slot=a`, `hatos_trial_left=0`,
no trial slot, `hatos_autoboot=1` and
`hatos_bootargs_extra=hatos.target=graphical.target`. The blocks are byte
identical to what `kernel/crates/hatos-boot/src/env.rs` encodes (the
`hatos-image` tests compile that file and compare). A create or reset writes
the pair. An update (see below) leaves a valid pair alone, because the guest
changes it, and rewrites the initial pair only when no valid copy remains.

```sh
HATOS_PI_BOOT_DIR=/path/to/firmware HATOS_PI_LAYOUT=ab1 \
  HATOS_SD_IMAGE=build/hatos-sd-ab1.img just sd-image-pi
```

The recipe builds the Rust kernel and `hatos-boot` (`just build-boot`), stages
the boot files with `scripts/install-pi3-sd.py --variant hatos-boot`, and
calls `hatos-image build --layout ab1 --slot-kernel ...`. Use a separate
`HATOS_SD_IMAGE`: an existing single-layout image is refused (`just sd-reset`
would rebuild it and erase its data). `HATOS_PI_KERNEL8=uartboot` cannot be
combined with `ab1`. The update verification key is the file named by
`HATOS_UPDATE_KEY`, or `build/update-keys/update.pub` when it exists; the
builder stores it in the data partition at `var/lib/hatos/etc-local/update/trusted.pub`,
which the guest sees as `/etc/local/update/trusted.pub`, and the build prints a
notice when there is none. The root partitions cannot hold that path because
`/etc/local` is a data-backed mount point. The key is written on a create or
reset only, so an existing card keeps the key it has.

The `hatos-image build` command takes the same switches directly:
`--layout ab1 --slot-kernel PATH [--update-key PATH | --update-root-key PATH]`, with `kernel8.img` and
`generation` among the `--boot` inputs.

### Provision a new A/B card

1. Build the image as above, with `HATOS_PI_LAYOUT=ab1`.
2. Run `just sd-flash-plan "$device"` with the owner-approved
   `HATOS_CARD_INITIAL_FINGERPRINT` of the blank or old card. The plan prints
   `Image layout: ab1`, then the token.
3. Run `just sd-flash "$device" "$token"` and `just sd-verify "$device" build/hatos-sd-ab1.img`.
   Verification checks the four partitions, `fsck` on copies of p1-p4, the
   boot generation and that at least one environment copy is valid and names
   slot `a` or `b` as confirmed. `verify-card --full` also compares every byte
   from sector 1 to the end of p4, including both environment copies; use it
   before the first boot.
4. The card record stores the layout. A card flashed with `ab1` is verified
   only against an `ab1` image, and an old record without a layout means
   `single`.

The flash guards are the same as for the single layout: by-id path, token,
fingerprint, size and serial checks, and no mounts or swap. A flash replaces
the environment pair, so it also resets the confirmed slot to `a`.

### Restore existing data onto an A/B card

A flash writes the whole range up to the end of p4 and never preserves p4, and
the layouts put p4 at different offsets (the `ab1` p4 starts after two 4 GiB
slots and has no swap before it). There is no in-place conversion of a
single-layout card, and a byte copy of the old data partition into the new p4
has not been tried. The expected route, which no card has run yet, is file level:

1. Before reflashing, copy `/home`, `/var`, `/usr/local` and `/etc/local` off
   the running card over SSH (this includes `/etc/local/ssh`, the SSH host
   identity and authorized keys).
2. Provision the `ab1` card, boot it, and copy the files back over SSH. Keep
   the new card's provisioned `/etc/local/update` verification files when
   restoring `/etc/local`.

What is tested is the other direction of preservation: rebuilding an `ab1`
image file keeps its p4 and its valid environment pair, as the single layout
keeps its p4 (host tests in `crates/hatos-image`).

### Serial recovery with `hatos-boot`

The loader waits two seconds for a key on the UART (115200 baud, GPIO 14/15).
Any key stops autoboot and opens `hatos-boot>`. From there:

- `printenv` shows the boot state. `setenv hatos_confirmed_slot b` then
  `saveenv` makes slot B the default; `saveenv` writes the inactive copy.
- `boot` boots the confirmed slot (or a staged trial). `mmc part` and
  `ext4load mmc 0:2 0x200000 /boot/Image` check a slot.
- If neither environment copy is valid, `hatos-boot` stays at the prompt with
  default values. Set `hatos_confirmed_slot`, `hatos_autoboot` and
  `bootdelay`, then `saveenv`.
- `loadhbt` receives an `HBT1` image over the UART to start a kernel without
  the card, as the existing bench recipes do.

`just smoke-ab1` checks this in QEMU with a tiny test kernel in both slots
(see [testing](testing.md)). A spare `ab1` card has passed full readback for
the Pi 3 B bench. See the [hardware acceptance checks](system-updates.md#acceptance-checks).

### Plan, flash and verify

Use the whole-disk link under `/dev/disk/by-id/`. On the first flash of a new or
replacement card, set `HATOS_CARD_INITIAL_FINGERPRINT` to the owner-approved
fingerprint. The syntax is `size=N,sector=N,parts=N,p1=vfat:LABEL:XXXX-XXXX`.
Later flashes of that same card omit `HATOS_CARD_INITIAL_FINGERPRINT` and match
the recorded fingerprint instead.

Because a USB card reader's `/dev/disk/by-id/<reader>` name is shared by every
card inserted into that reader, putting a new or replacement card in the same
reader finds the previous card's record at
`${XDG_STATE_HOME:-$HOME/.local/state}/hatos/cards/<by-id>.toml`. Before flashing
a replacement card, retire the stale record (back it up or remove it) and supply
the new card's owner-approved `HATOS_CARD_INITIAL_FINGERPRINT`, or pass
`--state-dir` to `hatos-image` to keep a separate state directory:

```sh
rm -f "${XDG_STATE_HOME:-$HOME/.local/state}/hatos/cards/$(basename "$device").toml"
export HATOS_CARD_INITIAL_FINGERPRINT='size=...,sector=512,parts=...'
just sd-flash-plan "$device"
```

If an earlier `sudo` run left `<by-id>.toml` owned by `root` with mode `0600`,
`just sd-flash-plan` fails with `Permission denied` and names that file; fix its
ownership (`sudo chown "$USER" ...`) or remove the stale record before retrying.

```sh
just sd-flash-plan "$device"
just sd-flash "$device" "$token"
just sd-verify "$device"
```

Use the token printed by the plan for the current disk attachment. If a reader
exposes no serial value, the plan can proceed using the card fingerprint and
disk sequence. A mounted card or active swap prevents the plan from issuing
a token. The owner must release every mount and swap user before running the
plan again. Preserve
`HATOS_CARD_INITIAL_FINGERPRINT` for both first-flash commands if the owner
runs them with `sudo`. Hardware writes and partition refresh require root or
equivalent privileges.

The write replaces the first 29 GiB of the card, zeroes sparse image holes,
and writes a new MBR disk identifier. It checks the boot generation,
filesystem labels and identifiers, and runs `fsck.vfat -n` and `e2fsck -fn`
on bounded copies from the same device descriptor. After successful
verification it stores the fingerprint under
`${XDG_STATE_HOME:-$HOME/.local/state}/hatos/cards/`. Under `sudo` it uses
the invoking user's default state directory. The `hatos-image` card commands
accept `--state-dir` to select another location explicitly.

`just sd-verify "$device" "$image"` uses the specified source image. The
CLI's `verify-card --full` also checks the written bytes against the image
and accounts for the new disk identifier. Use the full comparison before
booting the card because normal guest writes change the data partition.

If the first flash stopped after writing and before creating a fingerprint
record, keep the card attached and unmounted. Use the original image and token
to resume at readback:

```sh
cargo build --locked --release -p hatos-image
sudo "${CARGO_TARGET_DIR:-target}/release/hatos-image" recover-card \
  --device "$device" --image "$image" --token "$token"
```

Recovery opens the card exclusively for reading. It compares the entire
written range, allowing the generated MBR disk identifier, and checks the
filesystems before recording the fingerprint. This can take several minutes.
If the card already has a record, use `verify-card`.

After the owner moves a verified card into the Pi, run
`python3 scripts/pi3-sdroot-check.py --hdmi` for a direct firmware boot, or
`python3 scripts/pi3-sdroot-check.py --uartboot` for the chainloader variant.
The script uses the flashed generation record to check both boots, verifies
the mounts and swap over SSH, and checks a file written with `fsync` before reboot.
It powers off through the guest and waits for the clean serial teardown
message. The HDMI capture is optional. The SSH readiness probe allows up to
25 seconds per attempt within its two-minute deadline.

The physical Pi 3 B booted the guarded SD image directly from firmware with
the Rust kernel. The HDMI launcher appeared, and SSH confirmed a read-only
ext4 root on `mmcblk0p2`, active swap on `mmcblk0p3`, and the writable data
partition and its four binds on `mmcblk0p4`. All four fsynced test files
survived a guest reboot, and UART reported clean storage teardown. The Linux
fallback was verified in QEMU.

`just sd-flash-selftest` is the advisory CI test. It requires `sudo` and uses
only disposable loop devices backed by files under `build/fixtures/`. It
flashes and fully verifies a single-layout image, then an `ab1` image: the
plan names the layout, the raw environment copies on the card equal the
image's, verifying an `ab1` card against a single-layout image is refused, and
a card with both environment copies destroyed fails verification. The `ab1`
part has not run locally (it needs `sudo`); the host tests cover the same
checks against image files.
