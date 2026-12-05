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
it. If it cannot mount or validate the root, it opens a recovery console on
the serial port. If storage setup fails after the handoff, the requested
session starts with a storage warning and without persistent data.
The SD root and the recovery archive both include `/bin/sync`. It flushes
writes on the guest’s mounted filesystems.

## Check and repair

Stop the guest before running an offline data filesystem check. Use
`just sd-fsck-check` to inspect the data partition and `just sd-fsck` to
repair it. The repair checks a copy and saves the preceding image so
`just sd-fsck-rollback` can restore it.

## Prepare a Pi 3 B image

Set `HATOS_PI_BOOT_DIR` to a directory containing `bootcode.bin`,
`start.elf`, `fixup.dat`, `bcm2710-rpi-3-b.dtb` and
`overlays/disable-bt.dtbo`, then run `just sd-image-pi`. The default
`HATOS_PI_KERNEL8=hatos` packages the Rust kernel for direct firmware boot.
`HATOS_PI_KERNEL8=uartboot` packages the UART chainloader and builds a
generation-matched `build/rust-kernel/Image-sdroot` for `just deploy-pi3-sdroot`.
The upload requires a Pi 3 B booting the uartboot card. The image recipe
prepares an image file. Guarded card flashing and physical SD-root
verification are pending.
