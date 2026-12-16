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

The A/B `ab1` layout (`build --layout ab1`) replaces p2 and p3 with two 4 GiB
ext4 slots labelled `hatos-root-a` and `hatos-root-b`, has no swap, and keeps
p1 and the 29 GiB end of p4. Two redundant 16 KiB `hatos-boot` environment
copies are written below p1 at byte offsets `0x20000` and `0x80000`
(`src/boot_env.rs`, tested byte for byte against
`kernel/crates/hatos-boot/src/env.rs`). See [docs/storage.md](../../docs/storage.md).

Every partition starts on a 1 MiB boundary from LBA 2048, every LBA and sector
count fits a `u32`, and the 29 GiB end lets the table fit a retail 32 GB card.

## Host requirements

`e2fsprogs` **1.47.x** (`mke2fs`, `debugfs`, `e2fsck`, `tune2fs`) and
`dosfstools` (`fsck.fat`, used by tests). `hatos-image` runs `-V` on `mke2fs`,
`debugfs` and `e2fsck` and refuses any other version with a message naming the
requirement, at every entry point that formats or checks a filesystem (`build`,
`make_ext4`, `fsck` and `fsck --check`), before it changes anything.

## Commands

```text
hatos-image build --image P --rootfs-list P --data-layout P --boot NAME=PATH... [--reset] [--data-label L]
      [--layout single|ab1 [--slot-kernel P] [--update-key P | --update-root-key P]]
hatos-image build-volume --out P (--rootfs-list P | --data-layout P) [--installed-volume system-a|system-b|data] [--data-seed P]
hatos-image fsck --image P [--check | --rollback]
hatos-image extract --image P --part N --out F
hatos-image probe --image P [--p1-only]
hatos-image lock --image P --hold-seconds N
hatos-image corrupt-for-test --image P --part 4 {--error-state|--tear-superblock|--grow-blocks|--debugfs-script F}
```

`build-volume` writes one standalone ext4 image. The x86 installer uses
`--installed-volume system-a` or `system-b` with a root list for a 1 GiB
system slot, and `--installed-volume data` with the data layout for 8 GiB.
Only the installed data volume accepts `--data-seed P`. Paths in this
`gen_init_cpio` list are relative to `/var/lib/hatos/etc-local` on that
volume. The installer uses it for machine-specific files, not release data.
Layout directories keep their declared permissions. Seed files cannot replace them.
Without `--installed-volume` the root and data sizes remain 512 and 256 MiB.

Options are read in one pass, each option with its value, so a value that looks
like an option (`--out --part`) is the value. Path operands are OS strings and
need not be UTF-8; an option without its value is a usage error.

These are the commands of this first version. The `just` recipes that call them
(`sd-image`, `sd-reset`, `sd-fsck`) and the card writer (`flash`) are separate,
later tasks; run the binary with `cargo run --locked -p hatos-image -- ...`.

- `build --layout ab1` needs `--slot-kernel P` (stored as `/boot/Image` in both
  slots; the root list may not name it) and `kernel8.img` (`hatos-boot.img`)
  and `generation` among the `--boot` inputs. `--update-key P` (at most 4 KiB)
  is stored in p4 at `var/lib/hatos/etc-local/update/trusted.pub` (the guest's
  `/etc/local/update/trusted.pub`) when p4 is created. A create or reset writes
  the initial environment pair; an update keeps a valid pair and restores the
  initial one only if neither copy is valid. An image with the other layout is
  refused (`just sd-reset` rebuilds it). The card commands detect the layout
  from the image, print it in `flash-plan`, and store it in the card record;
  `verify-card` refuses an image whose layout differs from the record and, for
  `ab1`, requires one valid environment copy (`--full` compares every byte).
- `build` creates the image, updates it, or with `--reset` rebuilds it. The boot
  inputs must include `generation=PATH` (the selected kernel's generation file,
  stored as p1's `generation`). The root list is `gen_init_cpio` syntax and may
  not put anything below `/home`, `/var`, `/usr/local`, `/etc/local`, `/data` or
  `/tmp`. p4 is created from `config/data-layout`, which is parsed with the
  same rules as `hatos-mount` (absolute paths only; no top-level name that
  starts with `.hatos-layout`, where the guest keeps its marker). A test runs
  each manifest through both parsers. `--data-label` defaults to
  `hatos-data`; a smoke that needs a volume the mounter cannot find uses another.
  A label over 16 bytes (the ext4 limit, which `mke2fs` would silently
  truncate) is refused before the image is opened.
- `fsck` repairs p4 (see below). `--check` only checks; `--rollback` restores the
  kept original.
- `extract` copies one partition to a plain file (a bounded, sparse copy), for
  smokes and for `e2fsck`. It checks the partition against the image's length
  first, then opens the output without truncating, and refuses an output that is
  the image itself (the same inode through any name, hard link or symlink) or
  not a regular file, before it truncates or writes anything. Exclusive range
  extraction (`extract_range`, used by `fsck` and `corrupt-for-test`) stages a
  mode `0600` file (`extract-XXXXXX`) under an exclusive `F_OFD_SETLK` write
  lock inside a private (`0700`) temporary directory
  (`.hatos-extract-<scope-hash>-<pid>-XXXXXX`, where `<scope-hash>` is a
  16-hex-char domain-separated SHA-256 tag over the operation kind and raw
  basename bytes) in the destination's parent directory on the same filesystem,
  verifies bounds and copies the range first, and publishes with
  namespace-atomic no-clobber semantics (`renameat2` `RENAME_NOREPLACE` or
  hard-link fallback, without `fsync`, so namespace-atomic rather than
  power-loss durable) only after the copy succeeds. Normal error cleanup removes
  only the private staging directory and never unlinks the final output path;
  before staging (after bounds and destination checks pass), it reclaims stale
  canonical directories for that scope (see `Known limits`); this assumes a
  trusted parent directory and a filesystem supporting private subdirectories
  plus `RENAME_NOREPLACE` or hard links. `fsck` staging files are created
  exclusively (an existing name or planted link is an error).
- `probe` prints p4's label, block count, state, feature masks and journal mask,
  and p1's `generation`. `--p1-only` prints only `generation=<id>` and succeeds
  when p4 cannot be probed (for example after a torn superblock).
- `lock` holds the image lock for a number of seconds (a diagnostic for the lock
  smoke).
- `corrupt-for-test` damages a fixture; it refuses any path outside
  `build/fixtures/`, and a p4 under 2048 bytes (the superblock edits reach byte
  2047). A `--debugfs-script` is never passed to `debugfs` as written:
  1. **Parse.** Every line is parsed **before** p4 is copied into one of the
     allowed commands below, with its argument count and syntax; any other
     line refuses the script, naming the line, with the image unchanged.
     Blank lines and `#` comments in column 1 are dropped. Quotes,
     backslashes, NUL and whitespace other than space and tab are refused
     (other bytes, such as an ASCII escape in a file name, are allowed, as
     they are for the ownership pass). A word over 1,024 bytes or a command
     over 4,096 bytes is refused. The ownership pass applies the same limit:
     a list or layout path over 1,024 bytes (counting its leading `/`) is an
     input error, not a failed `debugfs` run.
     - `jo [-c]`, `jw [-b LIST] [-r LIST] [-c] [FILE]` (options first, each
       once; `LIST` is numbers and ranges such as `12,14-16`; `FILE` exactly
       when `-b` is given; `-b` or `-r` required) and `jc`, as one session per
       script: `jw` and `jc` only after `jo`, the journal closed by the end of
       the script, and no second `jo`;
     - `sif FILE FIELD VALUE`, where `FIELD` is one that `stat` shows (`mode`,
       `uid`, `gid`, `links_count`, `flags`, `generation`) and `VALUE` a
       decimal, `0x` hex or `0` octal number;
     - `stat FILE`;
     - `ea_rm FILE ATTR...`.
  2. **Precondition.** A script with `jo` is refused unless p4 is clean (one
     that needs recovery or records errors is refused) and its journal
     superblock's `s_start` is 0 (read through
     `hatos-fsprobe`). On such a journal `debugfs` prints `Journal needs
     recovery, will not add csums.` on stdout only, exits 0 and goes on.
  3. **Normalized run.** `debugfs -w -f -` reads (on stdin) a script rebuilt
     from the parsed commands: no comments, no blank lines, single spaces. So
     a comment longer than the 8,191-byte chunk in which `debugfs` reads lines
     cannot run its tail as a command. The run fails on a nonzero exit, any
     `debugfs` stderr line except the version banner, or an allowed command's
     `Usage:` line on stdout.
  4. **Postconditions**, on the edited copy, before anything is written back:
     a `stat` of every `sif` target shows the last value the script set for
     that field of that **inode** (`/` and `<2>` name one inode, so the later
     write wins for both; `debugfs` silently ignores, for example,
     `sif <0> uid 9`). Each target's inode is taken from a `stat` that runs
     just before its `sif` in the same run, and the final check reads the
     inode by number, so a later edit that changes what the path names (for
     example a parent directory's mode) does not move the check;
     and `logdump` lists exactly one more committed transaction per `jw`
     without `-c` than before, with `csum_v3` in the journal mask after
     `jo -c`. Any mismatch writes nothing back.

  The ownership pass and the verification `stat` script are generated by the
  same parser's rules (a debug assertion and a test, including a file name with
  an ASCII escape). Both reach `debugfs` on its stdin, never through a script
  file, so concurrent builds share nothing. A symlink target is compared whole
  (only the quotes `debugfs` prints around it are removed), so a target that
  contains a quote verifies. The working copy of p4 is staged exclusively under
  the same private `extract_range` staging rules (`.hatos-extract-<scope-hash>-<pid>-XXXXXX`,
  reclaimed on subsequent `corrupt-for-test` runs for that image scope).

`probe` and `extract` open the image read-only and take no lock; `build`,
`fsck` (including `--check`), `lock` and `corrupt-for-test` lock.

## Safety rules

- **One lock.** Every command that writes or repairs takes an `F_OFD_SETLK`
  write lock over the whole file in one atomic call. `build` takes it before it
  builds anything, so a held lock or a refused table costs no `mke2fs` run and
  comes before any input error. Inputs and lists, including every boot file
  name and source, are validated before p4 is probed, so a p4 warning or refusal never precedes an input error. A boot
  name must be a relative `/` path of components that the FAT writer (`fatfs` 0.3.6) accepts: at most 255 bytes of
  ASCII letters, digits and ``$%'-_@~`!(){}. +,;=[]^#&``, or characters U+0080..U+FFFF. No name can be both a file and
  (compared without case) a directory, and each source must be a regular file that the builder can open. For an
  update, `build` probes p4 before it builds any slot image, so a p4 refusal
  costs no `mke2fs` run either. A new image is built under a private exclusive
  name beside it (`.<image>.new-<pid>-XXXXXX`, where `<pid>` is a canonical
  positive signed `pid_t` without leading zeros and `XXXXXX` is six ASCII
  alphanumeric characters), locked through the descriptor that
  created it, and published with `link(2)` only when it is complete, then the
  private name is removed and the directory synced. If removing the private
  name or syncing fails after the link, the error says the image is published
  (a new build then updates it) and which of the two failed. No other builder can find
  (or lock) a half-built or empty file at the public path; a build that fails
  removes only its own private file; and if another builder published an image
  meanwhile, the link fails, nothing is replaced, and the build reports
  `created meanwhile`. Both create and update/reset flows clean abandoned
  `.<image>.new-<pid>-XXXXXX` files in the resolved image's directory once the
  build holds its own lock (the image lock on updates/resets, after resolving
  symlinks and checking for pending `sd-fsck` links and before refusing
  remaining extra hard links; or the new private file's lock on creates,
  including cleaning standalone names beside a dangling symlink while
  preserving the symlink itself). Assuming a trusted parent directory, cleanup
  only touches regular files matching that exact canonical name whose owning
  process is dead and owned by the current effective UID: standalone files
  (`nlink == 1`, not the locked inode) are unlinked only after acquiring an
  exclusive `F_OFD_SETLK` write lock and re-verifying `lstat`/`fstat` under the
  lock, and on existing-image builds any canonical dead-PID private link equal
  to the already-locked public image inode (left by a crash between `link` and
  private `unlink`) is re-verified under the held image lock and unlinked
  before refusing unrelated extra hard links. Active builders, legacy
  `.<image>.new-XXXXXX` or unrecognized names, non-regular files, symlinks,
  unrelated hard-linked aliases, and `.hatos-extract-*` directories (reclaimed
  scoped to extraction operations, not `build`) are
  left untouched. An existing empty image is a truncated one and is refused
  without `--reset`. Under the lock, `build` (with or without
  `--reset`) refuses while an interrupted `fsck` publication is pending
  (a `<image>.pre-fsck.new-<pid>` link): the next `fsck` would promote that
  pre-repair image and a rollback would restore it over the new build. Run
  `just sd-fsck` or `just sd-fsck-rollback` first; the retained image is kept.
  When no publication is pending, before the first irreversible image mutation
  (after preflight, input validation, p4 probe, and staged slot/data
  preparation succeed) on an update, `--reset`, or fresh publication over an
  abandoned backup, `build` durably retires any finished `<image>.pre-fsck`
  under its own `ImageLock` (with `O_NOFOLLOW`, regular-file and non-alias
  checks, and—for fresh creates—pinning the canonical parent directory checked
  at preflight, publishing through that same checked canonical target, refusing
  if a parent symlink retargets mid-build, and returning `AlreadyExists`
  immediately if a competitor or dangling symlink is seen before or inside the
  backup lock) by flushing the locked backup file (`fsync`) and calling atomic
  `renameat2` `RENAME_NOREPLACE` + `fsync_dir` to a unique
  `<image>.pre-fsck.retired-<pid>-<6hex>` (or bounded
  hidden `.hatos-retired-<16hex>-<pid>-<6hex>` when the primary name would
  exceed `NAME_MAX`). If the host lacks `renameat2` `RENAME_NOREPLACE`,
  retirement fails closed before publishing or mutating the target image (no
  unsafe `link`/`unlink` fallback). When `.pre-fsck` is writable it takes an
  exclusive `F_OFD_SETLK` write lock; if opening read-write fails with
  `PermissionDenied`, `build`/`--reset` falls back (without changing file
  permissions) to `O_RDONLY` (`O_NOFOLLOW | O_NONBLOCK`) with a shared
  `F_OFD_SETLK` read lock (conflicting with `F_WRLCK` writers/rollbacks) plus a
  non-blocking exclusive `flock(2)` (serializing concurrent read-only retirees),
  preserving the backup's mode and bytes. Host tests verify this fallback on
  local Linux ext4; it requires exclusive `flock(2)` on an `O_RDONLY` descriptor
  and fails safely without mutating the image or backup if the filesystem
  rejects that lock. The [Linux NFSv4.2 test](../../docs/storage.md#read-only-backups-on-nfs)
  reproduced `EBADF` and also found that the mount refused the required
  no-overwrite rename. A separate lock alone cannot enable retirement.
  An unreadable `.pre-fsck`
  (such as mode `0000`) is still refused with a path-specific
  `PermissionDenied` error without mutating the image.
  An active `.pre-fsck` path returning `ENAMETOOLONG` is treated as
  absent (with parent `fsync_dir`) only when the `.pre-fsck` basename itself
  exceeds `NAME_MAX` (255 bytes; image basename >= 247 bytes), while path-level
  `ENAMETOOLONG` propagates as an error; `ENOENT` is likewise treated as absent
  and still syncs the parent directory before writing so any prior retirement is
  durable on retry.
  On fresh create, a competing publication appearing after the final absent
  check can still leave the abandoned backup retired while preserving both the
  competing image and the retired backup bytes. Non-regular, aliased, or locked
  `.pre-fsck` paths are refused without mutating the image (and `fsck
  --rollback` reuses the same `O_NOFOLLOW` regular-file, read-write lock, and
  non-image-alias checks under the lock), failed preflight/prep leaves
  `.pre-fsck` intact and rollable, prior backup bytes are preserved, and
  unrelated paths are never clobbered.
  The link is named after the image file itself, so a symlink operand is
  resolved to its target first, and an existing image with more than one hard
  link is refused (from another name its links cannot be found). Updating an
  existing image therefore needs read permission on the image's directory; a
  directory that cannot be listed is refused with its name. `EAGAIN`/`EACCES` means a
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
  image is opened once (it must be a regular file no longer than its slot) and
  the write loop copies at most that validated length from the open handle, so a
  file replaced or grown afterwards cannot cross into the next partition. A
  file that shrinks below its validated length is an error (checked before the
  slot is punched and again after the copy), never a short slot written as
  success. The root list, data layout and `generation` boot input are checked
  too. A failed create leaves no image behind.
- **The identity check.** Before an update, p4 is probed through
  `hatos-fsprobe`: ext4 magic, a valid superblock checksum, the expected label,
  block size 4096, `blocks × 4096` no larger than p4, features within the shared
  format plus `recover` and **including `metadata_csum`** (without it the
  superblock checksum cannot be verified, so an unchecked volume is refused), and a journal incompat mask within the replay policy
  (any subset of `revoke` `0x1` and `csum_v3` `0x10`) without the journal
  compat feature `checksum` `0x1` (v1 commit checksums are not replayed). A foreign or oversized
  volume refuses naming `just sd-reset`; a bad checksum refuses naming
  `just sd-fsck`. A primary superblock without the ext4 magic may be damaged
  rather than foreign, so that refusal names `just sd-fsck` (which can use a
  backup superblock) before `just sd-reset`. A volume that needs recovery or records errors is reported
  (`HATOS warning: ...`) and the update proceeds.
- **The ext4 format is pinned.** `config/mke2fs.conf` is passed through
  `MKE2FS_CONFIG`, so `/etc/mke2fs.conf` is never read; the feature list comes
  from `config/ext4-features.conf`. The exact masks are compat `0x0C`, incompat
  `0x242`, ro_compat `0x46B`, and a fresh journal incompat of `0x0`. Ownership
  and modes of every entry are set with `debugfs` (the staged files belong to
  the host user) and then verified with `debugfs stat`.

## `fsck`: repair on a staged clone, published atomically

`fsck` refuses an image path that is a symbolic link (`link(2)` and
`rename(2)` would act on the link, not the image); give the image file itself.
It never writes the original inode. Under the image lock it clones the whole
image to `<image>.fsck-<pid>` (`FICLONE`, else a sparse copy; mode `0600` while
staged, then the image's permission bits by an explicit `chmod` before
publication, so the umask cannot narrow them), copies p4's range
to a plain file `<image>.fsck-<pid>.p4`, runs `e2fsck -f -y -j /dev/null` on that file (so no
offset or geometry can reach outside p4; `-p` is not used because preen mode
does not fall back to a backup superblock), writes every 64 KiB block back into
the clone, verifies it (a fresh `e2fsck -f -n -j /dev/null` exits 0; the MBR and p1–p3 are
byte-identical; p4 probes `Clean`), then publishes. `-j /dev/null` keeps the
checker off host devices: a p4 that names an external journal would make
`e2fsck` search the host's block devices for it (by UUID, then by device
number) and open the match read-write; with `/dev/null` it exits 12 and
nothing is published. An internal journal and backup-superblock recovery do
not use `-j` and work as before. The steps are:

1. `fsync(clone)`
2. `link(image, <image>.pre-fsck.new-<pid>)`, then `fsync` of the directory
   (commit point A: the original is durably reachable under a second name)
3. `rename(clone, image)` (the one atomic step), then `fsync` of the directory
   (commit point B: the path names the verified clone)
4. `rename(<image>.pre-fsck.new-<pid>, <image>.pre-fsck)`, then `fsync` of the
   directory (commit point C: the rollback is in place)

An existing `<image>.pre-fsck` is never removed before the new one is complete.
What a crash leaves, by commit point: before B the image path names the original
inode, unchanged (the staged link names the same inode and the next run removes
it); after B and before C the image path names the repaired clone and the
original is reachable as `<image>.pre-fsck.new-<pid>`, which the next `fsck`
(not `--check`) or `--rollback` renames over `.pre-fsck`; after C the original is
`<image>.pre-fsck`. Because the directory is synced after the link and after
the image rename, a host power loss cannot leave the original without a name.
A directory `fsync` that fails after a rename has already changed what is in
place, so its error says what: the repaired image is published and the original
is at `.pre-fsck.new-<pid>` (rollback pending), both are in place, or the image
was restored by `--rollback`; and that durability is uncertain.
The next run removes stale staging files (exactly `<image>.fsck-<pid>` and
`<image>.fsck-<pid>.p4` of a process that is gone, with names compared as bytes
and the pid spelled as the tool writes it, without leading zeros, from 1 to
2147483647 (a positive `pid_t`), plus stale canonical
`.hatos-extract-<scope-hash>-<pid>-XXXXXX` extraction staging directories for
that image's `fsck` scope; any other name is left alone, and a pending link
must have the same canonical pid) and its own pid's leftovers (each is
locked first and stays locked until it is unlinked; a leftover another open file
description holds is an error and is never removed) and finishes an interrupted publication. A leftover
`.pre-fsck.new-*` link is treated as abandoned whatever pid its name carries:
while a publication runs, its process holds the lock of the image path (the
original inode before B, the clone after B), so a run that holds the image lock
knows no publication is active. Before it renames such a link over
`.pre-fsck`, it syncs the directory, so an image rename whose sync failed is
durable before the older rollback is replaced. A run removes its own staging
files before it releases the lock of the inode the image path names (the
published clone, or the restored `.pre-fsck`), so another call cannot reuse
those names first.
There is no state file and no resume. An `e2fsck` exit of 4 or more publishes
nothing. `--check` runs the same clone and `e2fsck -f -n` and publishes nothing;
it never links, renames or unlinks the image, `.pre-fsck` or a staged link, and
reports `interrupted sd-fsck publication pending; run just sd-fsck or just
sd-fsck-rollback` when one is waiting. `--rollback` finishes an interrupted
publication, then renames `<image>.pre-fsck` back over the image under both
locks (and refuses when there is none).

A repair needs free space for the clone's used blocks when the host filesystem
cannot reflink. On a filesystem that rejects `SEEK_DATA`/`SEEK_HOLE`, sparse
copies and comparisons fall back to reading the range densely, up to the end
of the source; a range past the end reads as a hole.

## Tests

```sh
cargo nextest run --locked -p hatos-fsprobe -p hatos-image
```

Fixtures are small images under `build/fixtures/hatos-image-tests/` (never
`/tmp`, never a block device); they call the real `mke2fs`, `debugfs`, `e2fsck`
and `fsck.fat`. The checker and the publication operations are injected, so the
tests record the order of `fsync`/`link`/`rename`, fail any of them, and
simulate a crash after each step. Each test directory is created fresh (never a
leftover of an earlier run). The test that checks the pinned `mke2fs` profile
against a competing `MKE2FS_CONFIG` runs itself again as a child process with
that environment, so no test changes its own environment.

## Known limits

- Boot inputs may be nested paths such as `overlays/vc4-kms-v3d.dtbo` (relative,
  no empty, `.` or `..` component). `fatfs` 0.3.6 writes the `.` and `..`
  entries of a created directory as long-name entries that dosfstools rejects,
  so `write_fat32` rewrites them as plain short entries after unmounting (and
  points `..` of a first-level directory at cluster 0); the result is checked
  with `fsck.fat -n` in the tests. The recognizer matches only the exact
  four-entry pattern `fatfs` writes, and only at the first cluster of a real
  subdirectory (found by walking the directory entries from the root); file
  payload clusters are never scanned or rewritten. A volume too small for
  FAT32 (`fatfs` lays it out as FAT12/16) is left as `fatfs` wrote it.
- A killed build leaves its canonical `.<image>.new-<pid>-XXXXXX` file (sparse,
  or still hard-linked to the published image if killed between `link` and
  private `unlink`) beside the image, and the next create/update/reset build
  removes or reclaims it automatically under the dead-PID, ownership,
  lock/inode, and `F_OFD_SETLK` checks above; legacy `.<image>.new-XXXXXX`,
  unrecognized, foreign, or unrelated aliased leftovers are left untouched for
  manual cleanup.
- A killed exclusive range extraction (`extract_range`, `fsck`, or
  `corrupt-for-test`) leaves its canonical
  `.hatos-extract-<scope-hash>-<pid>-XXXXXX` staging directory beside the output,
  and the next extraction for the same scope reclaims it automatically once the
  owning PID is dead, the directory is private (`0700`) and owned by the
  current effective UID on the same device, and its sole `extract-XXXXXX`
  regular file (`nlink == 1`, no group/other bits) is unlocked under
  `F_OFD_SETLK` (the child is inspected and unlinked relative to the verified
  stage directory fd, and the stage directory pathname is revalidated against
  its verified inode before `rmdir`). If the kernel reuses that PID for another
  live process,
  cleanup is conservatively skipped until that PID exits (no lock-probing
  fallback overrides a live PID). Legacy `.hatos-extract-XXXXXX` directories,
  other scopes, symlinks, non-private directories or child files, extra hard
  links, and directories with unexpected contents are left untouched for manual
  cleanup.
- Retired `.pre-fsck` backups (`<image>.pre-fsck.retired-<pid>-<6hex>` or the
  bounded `.hatos-retired-<16hex>-<pid>-<6hex>` fallback) are preserved
  on disk for manual recovery or cleanup and are never clobbered or
  auto-deleted. Pre-upgrade (legacy) `.pre-fsck` backups have no retroactive
  proof tying them to a pre-upgrade build and remain rollable until a
  subsequent `build` or `--reset` retires them.
- Only the host tools above are used; the Pi firmware files and the card writer
  arrive with later tasks.

## Physical SD cards

`flash-plan` inspects a whole removable device through its by-id path and
prints a token only when the fingerprint matches and the device is unused.
Reader serial numbers are optional descriptive metadata.
`flash` repeats these checks through its exclusive read/write descriptor,
writes the Pi image, verifies it, and publishes the fingerprint record.
`verify-card` checks the fingerprint, generation, and filesystems on a
released card. Add `--full` to compare the written range with the source
image byte for byte, allowing the recorded MBR disk identifier.
`recover-card` resumes readback after an interrupted first flash when the card
is still attached and unmounted. It requires the original plan token and source
image. It opens the card exclusively for reading and saves the fingerprint
after a full byte comparison and filesystem checks.

Use the repo's [storage guide](../../docs/storage.md) for `just` recipes,
record locations, and first-flash fingerprint syntax.


After building a minimized signed release, use `hatos-image release channel
--bundle FILE --key KEY --out ab1.json --expires-unix SECONDS` to sign its
demo-channel pointer. It prints the immutable object path to publish before
uploading the channel. See [the update publishing procedure](../../docs/system-updates.md#publish-a-demo-release).
For the [installed x86-64 release](../../docs/x86-mini-pc.md#publish-an-nvme-release),
pass `--x86-installed` to both `release build` and `release channel`. The
default Pi signer rejects an NVMe bundle and vice versa.

Use `--update-root-key P` when provisioning a managed card. It installs the offline root at `/etc/local/update/root.pub` on p4. Use `hatos-image release trust-policy` on the offline signing machine to
delegate or revoke a release key. See [release signing key management](../../docs/system-updates.md#manage-release-signing-keys).
