# hatos-image

Host-only builder for the HATOS SD image, `build/hatos-sd.img`: a raw, sparse,
exactly 32 GiB image with an MBR and four partitions. It is excluded from guest
builds (`scripts/build-qemu.sh` passes `--exclude hatos-image`). It shells out
to the host's `e2fsprogs`, so the tools below are required, and it uses Linux
file-lock and sparse-file calls, so it runs on Linux hosts only.

| Partition | Type | Label | Size |
| --- | --- | --- | --- |
| p1 | FAT32 (0x0C) | `HATOS-BOOT` | 256 MiB |
| p2 | ext4 (0x83) | `hatos-root` | 8 GiB |
| p3 | swap (0x82) | `hatos-swap` | 1 GiB |
| p4 | ext4 (0x83) | `hatos-data` | ends exactly at 29 GiB (60,817,408 sectors) |

Every partition starts on a 1 MiB boundary from LBA 2048, every LBA and sector
count fits a `u32`, and the 29 GiB end lets the table fit a retail 32 GB card.

## Host requirements

`e2fsprogs` **1.47.x** (`mke2fs`, `debugfs`, `e2fsck`, `tune2fs`) and
`dosfstools` (`fsck.fat`, used by tests). `hatos-image` runs `mke2fs -V` and
refuses any other version with a message naming the requirement.

## Commands

```text
hatos-image build --image P --rootfs-list P --data-layout P --boot NAME=PATH... [--reset] [--data-label L]
hatos-image fsck --image P [--check | --rollback]
hatos-image extract --image P --part N --out F
hatos-image probe --image P [--p1-only]
hatos-image lock --image P --hold-seconds N
hatos-image corrupt-for-test --image P --part 4 {--error-state|--tear-superblock|--grow-blocks|--debugfs-script F}
```

These are the commands of this first version. The `just` recipes that call them
(`sd-image`, `sd-reset`, `sd-fsck`) and the card writer (`flash`) are separate,
later tasks; run the binary with `cargo run --locked -p hatos-image -- ...`.

- `build` creates the image, updates it, or with `--reset` rebuilds it. The boot
  inputs must include `generation=PATH` (the selected kernel's generation file,
  stored as p1's `generation`). The root list is `gen_init_cpio` syntax and may
  not put anything below `/home`, `/var`, `/usr/local`, `/etc/local`, `/data` or
  `/tmp`. p4 is created from `config/data-layout`. `--data-label` defaults to
  `hatos-data`; a smoke that needs a volume the mounter cannot find uses another.
- `fsck` repairs p4 (see below). `--check` only checks; `--rollback` restores the
  kept original.
- `extract` copies one partition to a plain file (a bounded, sparse copy), for
  smokes and for `e2fsck`.
- `probe` prints p4's label, block count, state, feature masks and journal mask,
  and p1's `generation`. `--p1-only` prints only `generation=<id>` and succeeds
  when p4 cannot be probed (for example after a torn superblock).
- `lock` holds the image lock for a number of seconds (a diagnostic for the lock
  smoke).
- `corrupt-for-test` damages a fixture; it refuses any path outside
  `build/fixtures/`.

`probe` and `extract` open the image read-only and take no lock; `build`,
`fsck` (including `--check`), `lock` and `corrupt-for-test` lock.

## Safety rules

- **One lock.** Every command that writes or repairs takes an `F_OFD_SETLK`
  write lock over the whole file in one atomic call. `EAGAIN`/`EACCES` means a
  running VM (QEMU's raw-file locks conflict in both directions) or another
  `hatos-image`: `HATOS image <path> is in use by a running VM or another
  hatos-image; stop it first`. After locking, the path must still name the
  locked inode; if a concurrent repair published a new image it reopens once,
  then refuses with `changed while locking; retry`.
- **Updates never write p4.** An existing image whose MBR matches and whose
  length is exactly 32 GiB gets p1–p3 rewritten (each range punched, then the
  nonzero 64 KiB blocks copied). The write loop is never handed p4. Anything
  else is refused with a message naming `just sd-reset`, which erases `/home`,
  `/var`, `/usr/local` and `/etc/local`.
- **Every input is validated before the first write:** each prepared partition
  image against its slot, the root list and data layout, and the `generation`
  boot input. A failed create leaves no image behind.
- **The identity check.** Before an update, p4 is probed through
  `hatos-fsprobe`: ext4 magic, a valid superblock checksum, the expected label,
  block size 4096, `blocks × 4096` no larger than p4, features within the shared
  format plus `recover`, and a journal incompat mask within the replay policy
  (any subset of `revoke` `0x1` and `csum_v3` `0x10`). A foreign or oversized
  volume refuses naming `just sd-reset`; a bad checksum refuses naming
  `just sd-fsck`. A volume that needs recovery or records errors is reported
  (`HATOS warning: ...`) and the update proceeds.
- **The ext4 format is pinned.** `config/mke2fs.conf` is passed through
  `MKE2FS_CONFIG`, so `/etc/mke2fs.conf` is never read; the feature list comes
  from `config/ext4-features.conf`. The exact masks are compat `0x0C`, incompat
  `0x242`, ro_compat `0x46B`, and a fresh journal incompat of `0x0`. Ownership
  and modes of every entry are set with `debugfs` (the staged files belong to
  the host user) and then verified with `debugfs stat`.

## `fsck`: repair on a staged clone, published atomically

`fsck` never writes the original inode. Under the image lock it clones the whole
image to `<image>.fsck-<pid>` (`FICLONE`, else a sparse copy), copies p4's range
to a plain file `<image>.fsck-<pid>.p4`, runs `e2fsck -f -y` on that file (so no
offset or geometry can reach outside p4; `-p` is not used because preen mode
does not fall back to a backup superblock), writes every 64 KiB block back into
the clone, verifies it (a fresh `e2fsck -f -n` exits 0; the MBR and p1–p3 are
byte-identical; p4 probes `Clean`), then publishes:

1. `fsync(clone)`
2. `link(image, <image>.pre-fsck.new-<pid>)`
3. `rename(clone, image)` (the one atomic step)
4. `rename(<image>.pre-fsck.new-<pid>, <image>.pre-fsck)`
5. `fsync` of the directory

An existing `<image>.pre-fsck` is never removed before the new one is complete.
A crash at any step leaves the original image at its path unchanged; the next
run removes stale staging files of dead processes and finishes an interrupted
publication (a staged link whose inode differs from the image is the pre-repair
image and replaces `.pre-fsck`; one that is the image's own inode is removed).
There is no state file and no resume. An `e2fsck` exit of 4 or more publishes
nothing. `--check` runs the same clone and `e2fsck -f -n` and publishes nothing;
it never links, renames or unlinks the image, `.pre-fsck` or a staged link, and
reports `interrupted sd-fsck publication pending; run just sd-fsck or just
sd-fsck-rollback` when one is waiting. `--rollback` finishes an interrupted
publication, then renames `<image>.pre-fsck` back over the image under both
locks (and refuses when there is none).

A repair needs free space for the clone's used blocks when the host filesystem
cannot reflink.

## Tests

```sh
cargo nextest run --locked -p hatos-fsprobe -p hatos-image
```

Fixtures are small images under `build/fixtures/hatos-image-tests/` (never
`/tmp`, never a block device); they call the real `mke2fs`, `debugfs`, `e2fsck`
and `fsck.fat`. The checker and the publication operations are injected, so the
tests record the order of `fsync`/`link`/`rename`, fail any of them, and
simulate a crash after each step.

## Known limits

- Boot inputs are plain file names in the FAT root. `fatfs` 0.3 writes the `.`
  and `..` entries of a created subdirectory with long-name entries in front
  that dosfstools rejects, so `write_fat32` refuses names with `/` for now.
- Only the host tools above are used; the Pi firmware files and the card writer
  arrive with later tasks.
