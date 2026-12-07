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

The current layout has a single system root. See the [Pi 3 B system update
design](system-updates.md) for network staging and rollback.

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
it. When the Rust kernel receives `hatos.root=`, it leaves `/data` for
the selected system to mount. If the initramfs cannot mount or validate the
root, it opens a recovery console on
the serial port. If storage setup fails after the handoff, the requested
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
filesystem rejects that lock (for example, NFS lock emulation).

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

`just sd-flash-selftest` runs the unprivileged `hatos-image` card tests. They
exercise fingerprint and token decisions, image writes and readback with regular
files, and record handling. They do not exercise real block-device ioctls or the
complete privileged flash CLI path. `just check` already includes these tests.
