# A/B system updates for the Pi 3 B (issue #93)

Status: design for implementation. Fixes the interfaces between the three
implementation tracks so they can be built in parallel. Everything here is
planned until `docs/system-updates.md` says it was tested.

## Fixed contract (already implemented in `kernel/crates/hatos-boot`)

- Selector: `hatos-boot` is `kernel8.img` on the FAT boot partition.
- MBR layout of an A/B card: p1 FAT32 boot (label `HATOSBOOT`), p2 slot A ext4
  (label `hatos-root-a`), p3 slot B ext4 (label `hatos-root-b`), p4 ext4 data
  (label `hatos-data`, same offset/role as today's p4). No swap partition.
  p1 starts at sector 2048. Raw state lives below p1.
- Boot state: two redundant 16 KiB U-Boot-style environment copies at byte
  offsets `0x20000` and `0x80000` (`mmc_env.rs`, IEEE CRC32, generation counter,
  write only to the inactive copy, flush). Keys: `hatos_confirmed_slot` (`a|b`),
  `hatos_trial_slot` (`a|b`), `hatos_trial_left` (`0|1`). Extra keys written by
  the installer: `hatos_staged_digest` (hex SHA-256 of the staged slot image),
  `hatos_last_trial` (`ok|failed|none` plus slot).
- Each slot holds `/boot/Image` (kernel with embedded boot archive) and the
  read-only root. `hatos-boot` passes `hatos.root=LABEL=hatos-root-<slot>`.
- Trial boot: selector consumes `hatos_trial_left` (saves env) *before* handoff
  and arms the BCM2837 watchdog for 9 s. An unconfirmed reset therefore boots
  the confirmed slot.

## Kernel (track K)

1. Watchdog takeover. At kernel init, if the BCM2837 watchdog is running
   (armed by the selector), re-arm it to a finite *confirmation window*
   (default 120 s, from `hatos.confirm_window=SECS` on the command line, max 600) and keep
   it fed from the kernel timer tick until the window ends. If the window
   ends, stop feeding (hardware reset follows). If the watchdog is not running
   (confirmed boot), do nothing.
2. `/dev/watchdog` (root only): write any byte = keep alive and extend the
   window; write `V` = disarm (the confirm path); `hatosctl` is the only
   expected user. Read returns `armed=<0|1> remaining_ms=<N>\n`.
3. Writable slot nodes: `/dev/mmcblk0p2` and `/dev/mmcblk0p3` may be opened
   `O_WRONLY|O_RDWR` by euid 0 only when that partition is not the mounted
   root slot (refuse with `EBUSY`; the running slot is whichever the kernel
   mounted as root) and never for p1/p4/the whole disk. Writes are bounded to
   the partition; `fsync` flushes SDHOST. `write(2)` of large buffers must
   complete or return an error: no silent short writes (see the dd finding in #93).
4. `/dev/hatos-bootenv` (root only): a 2-region node exposing exactly the two
   env copies for read and write (copy 0 at offset 0..16384 maps to `0x20000`,
   copy 1 at 16384..32768 maps to `0x80000`). No other raw SD access.
5. `/proc/cmdline` carries `hatos.root=LABEL=hatos-root-<a|b>`; the running
   slot is derived from it.

## Release format and installer (track C)

- Bundle (one file, streamed over SSH stdin): header magic `HATOSREL1`,
  length-prefixed JSON manifest, ed25519 signature over the manifest bytes,
  then the raw ext4 slot image (zero blocks may be sparse-coded as runs).
  Manifest: `board` (`rpi3b`), `layout` (`ab1`), `version`, `generation`,
  `slot_image_len`, `slot_image_sha256`, `min_slot_size`, `kernel_sha256`.
- `/etc/local/update/trusted.pub` (device) holds the ed25519 verification key;
  the image builder provisions it from `build/update-keys/` (dev key, private
  half never in the image). A release without a valid signature, with the
  wrong board/layout, a length mismatch or a digest mismatch is rejected before
  any slot write.
- `hatosctl update status` (running/confirmed/trial/staged slot, last result),
  `update stage [FILE|-]` (verify manifest first, then write the *inactive*
  slot in a bounded loop, `fsync`, read back and compare SHA-256, then record
  `hatos_staged_digest`; the old confirmed slot is never touched; invalidate
  the inactive slot's ext4 magic before writing so a torn write cannot boot),
  `update trial` (set trial slot, `trial_left=1`, reboot), `update confirm`
  (only from the trial slot after required services are up: set confirmed slot,
  clear trial, disarm `/dev/watchdog`), `update rollback` (set confirmed to the
  other valid slot, reboot). One writer at a time (lock file on the data
  partition). Refuse `confirm` from the wrong slot or with a failed required unit.
- Host side: `hatos-image release build --root-image ... --kernel ... --key KEY
  --out FILE` creates and signs a bundle; `hatos-image release keygen`.

## Image and flasher (track I)

- `hatos-image` gains an `ab1` layout: MBR as above, FAT boot with firmware +
  `hatos-boot.img` as `kernel8.img` + `config.txt`, two identical slot ext4
  images built from the same root manifest, `/boot/Image` in each, a data
  partition, and an initial redundant env (`confirmed=a`, no trial) written to
  both raw copies. `just sd-image-pi` gains an `HATOS_PI_LAYOUT=ab1` switch (default
  stays the single-slot layout until the physical bench passes).
- The guarded flasher, fingerprinting, card record and `verify-card` learn the
  new layout (partition labels, sizes, raw env copies); data-preserving updates
  keep working for p4. No whole-disk write access in the guest.
- Docs: provisioning a card, restoring data, serial recovery (`hatos-boot>`
  `loadhbt`), `docs/storage.md`, `docs/system-updates.md`, README limits.

## Verification matrix (all three tracks feed it)

QEMU `raspi3b`: both slots boot, valid update, interrupted transfer, corrupt
and truncated bundle, wrong board, bad signature, mounted-slot refusal, torn env
copy, failed root handoff, confirm, explicit rollback, SSH identity and data
persistence. Physical spare card: both slots boot, a deliberately hanging
trial kernel resets and returns to the confirmed slot over SSH, power cut
before and after the trial record. Record timings and transcripts in the worklog.
