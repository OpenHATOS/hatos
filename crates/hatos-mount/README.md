# hatos-mount

Label-aware fstab mounter for HATOS. `hatos-mount [FSTAB]` applies an fstab in
order: it resolves `LABEL=` specs from on-disk superblocks (through
`hatos-fsprobe`), checks every ext4 volume before mounting it, mounts block
filesystems, bind mounts and `tmpfs`, enables swap, and keeps the `/data`
directory layout current. It is a C-free static guest crate (`just
check-no-c`) and runs unchanged on the Rust kernel and on the Linux fallback.

**Status:** the crate, its tests and the shipped `config/fstab` exist and are
tested on the host against fake platforms and real `mke2fs` volumes. Nothing in
the initramfs or the root image runs it yet, so no boot behaviour changes; the
boot wiring comes with the later SD-root tasks.

## Usage

```text
hatos-mount [FSTAB]
```

- `FSTAB` defaults to `/etc/fstab`. A second operand is refused with the usage
  text and exit status 2 before anything is mounted. A missing **default** fstab prints
  `HATOS mount: /etc/fstab not found; nothing to mount` and exits 0 (initramfs
  boots have none); a missing **explicit** path exits 1.
- The data layout is read from `/usr/share/hatos/data-layout` when that file
  exists. A manifest that exists but cannot be read or parsed is logged and
  makes the exit status 1; the layout step for `/data` then fails, so the binds
  below `/data` are skipped (their sources are not created) while `/data`
  itself, `/tmp` and swap still run.
- Exit status is 1 when any required entry failed, a layout step failed, or the
  mount table could not be inspected; otherwise 0. Everything is logged as
  `HATOS mount: ...` lines on stdout.

## fstab

Four to six blank/tab separated fields; `#` comments and blank lines are
ignored. Options: `defaults`/`rw` (nothing), `ro`, `noatime`, `nosuid`, `nodev`,
`noexec`, `bind` (the matching `MS_*` flags), `nofail`; any other option is
passed to `mount(2)` as filesystem data (`mode=1777,size=256m`). `LABEL=x` and
`/dev/...` are block specs; `tmpfs` and directory sources are used literally;
swap entries have target `none`, and every other entry needs an absolute
mount point. A `bind` entry also needs an absolute source (a relative one
would be created below the working directory). See `config/fstab` for the
shipped file.

Each entry is classified, then compared with what is already mounted at its
target:

| Entry | Existing mount matches when |
| --- | --- |
| block filesystem | same type and `major:minor` as the resolved device, and the mount's root is `/` (a bind of a subtree of that device conflicts) |
| `tmpfs` | type `tmpfs` and every data option is among the mount's super options (`size=256m` equals `size=262144k`); a `mode=` Linux leaves out of mountinfo is its default `1777`, and a `size=` it leaves out is half of RAM in pages |
| `bind` | same backing device as the source path and the mount root equals the source's path within that filesystem |
| swap | the resolved device is listed in `/proc/swaps` |

For block, tmpfs and bind mounts the per-mount flags `ro`, `nosuid`, `nodev`,
`noexec` and `noatime` must also equal the mount's. A difference is reported as
`HATOS mount: {target} has ... expected ...` (or `... differing mount flags
(...)`), is a failure, and is **never** fixed by an automatic remount. A
`nofail` entry that conflicts (a foreign mount at the optional `/boot`) is
logged as `HATOS mount: {target} skipped: ...` instead; what is mounted there
stays. An entry whose own device is gone (its label is missing) is that
entry's failure too (`nofail` applies); only an unreadable shared mount table
stops the run (`ApplyReport::inspection_error`, exit 1). So does an unreadable
`/proc/swaps` when a swap entry is checked, even for a `nofail` swap entry: the
entries after it (the shipped `/tmp` comes before swap) are not attempted.
`tmpfs` `mode=` values compare as octal numbers (`01777` equals `1777`).
Linux prints a tmpfs `size=` only when its page count differs from the default,
half of `totalram_pages` (`mm/shmem.c`). When mountinfo has no `size=`, a
requested size matches only if, rounded up to whole pages, it equals half of
`MemTotal` from `/proc/meminfo` in pages (`sysconf(_SC_PAGESIZE)`); if
`MemTotal` cannot be read, it is a conflict.

The mount table and `/proc/swaps` are read as bytes, so a mount point or swap
path that is not UTF-8 does not stop the run. Fields of mountinfo and `/proc/swaps` are split only on space and
tab, the separators Linux escapes in paths, so a raw `\r` or other control byte
stays part of its path. A target or bind source is looked up by its resolved path (the
kernel mounts on the directory a symlink names); a path that does not exist
yet is looked up as written. Mounts hidden under another mount at the same
mount point, mounts hidden by a sibling (same parent) mounted later on one of
their ancestor directories (the kernel does not reparent the earlier mount),
and everything below them, are ignored, using the mount and parent IDs of each
mountinfo line.

## Superblock check

`LABEL=` lookup opens each `/sys/class/block/*/partition` candidate's `/dev`
node non-blocking and reads it only when the opened node is a block device,
so a FIFO or regular file at a device path is skipped without waiting.

Before every ext4 `mount(2)` the mounter reads the primary superblock from the
block node (read-only; allowed on both kernels; opened non-blocking and
refused unless it is a block device, so a FIFO source fails its entry without
hanging the run) and refuses, with a
`HATOS mount: {label}: ...` message, when:

- the ext4 magic is missing;
- the `metadata_csum` checksum does not match (`run just sd-fsck`);
- the label differs from the `LABEL=` spec;
- `s_blocks_count × block size` is larger than the partition (size from
  the `/sys/class/block/NAME/size` whose `dev` equals the `st_rdev`
  `major:minor` of the opened node, so neither the node's file name nor
  `/sys/dev/block` matters);
- the features are outside the shared HATOS format plus `recover`, or
  `metadata_csum`/`extents`/`filetype`/`has_journal` are missing (a volume
  without a journal is refused);
- the block size is not 4096, or the journal superblock (inode 8) cannot be
  read or has incompat features outside the replay policy (any subset of
  `revoke` `0x1` and `csum_v3` `0x10`, the same policy `hatos-image` applies),
  or sets the journal compat feature `checksum` `0x1` (v1 commit checksums,
  which the replay does not implement);
- `ERROR_FS` is set in `s_state` (`errors recorded; run just sd-fsck`). A
  read-only mount skips this refusal only.

`needs_recovery` is allowed: the kernel replays the journal at mount. The
feature masks mirror `hatos-image`'s `probe.rs`; change them together.

## Dependent entries

When a **required** (not `nofail`) entry fails, later entries whose source path
lies below its target are skipped
(`HATOS mount: {target} skipped: {failed} unavailable`, transitively), and the
independent entries still run. With the shipped fstab a failed `/data` skips the
four binds but still mounts `/tmp` and enables swap; the exit status is 1. A
`nofail` failure only logs `HATOS mount: {target} skipped: {error}` (this is how
the Rust kernel's `ENODEV` for vfat is handled). A failed data layout step
makes `/data` unavailable in the same way: the binds below it are skipped
(their sources are never created by `mkdir`), and `/tmp` and swap still run.
When every entry was already
correct the run logs `HATOS mount: nothing to do`.

## Data layout

`config/data-layout` (`version N`, then `dir PATH MODE` lines, parents first;
parsed again here because `hatos-image` is host-only). Right after the entry
for `/data` is mounted or matched, and before the binds run, `ensure_layout`
creates every missing directory with its mode, never changes an existing one,
and writes `/data/.hatos-layout` (`version N`) only when the version grows. The
marker must be a regular file (a link is refused, never followed) and is
replaced atomically (a uniquely named temporary file in `/data`, synced,
renamed; mode 0600, as only `hatos-mount` reads it), so an interrupted write
keeps the old version and concurrent runs never share a temporary file. A
marker over 4096 bytes is refused, not read in part. A directory whose mode
cannot be set after creation is removed again, so a retry recreates it with
its mode. The manifest may not name `/.hatos-layout` or any other top-level
name starting with `.hatos-layout` (the marker, its lock and temporary files). It is opened non-blocking, so a FIFO in its place
is refused instead of hanging. The whole read, compare, write and rename runs
under an exclusive `flock(2)` on `/data/.hatos-layout.lock` (a regular file,
opened without following links), so a run holding an older version can never
rename over a newer one; a run that finds a version at least as new under the
lock drops its write, and a marker that cannot be read under the lock stops
the step. The lock file stays in place.
If the kernel has no `flock(2)` (`ENOSYS`; the Rust kernel for now, until a
later plan adds it), the mounter logs `HATOS mount: flock unsupported;
publishing the layout marker without a lock` and runs the same read, compare,
write and rename without the lock; `storage.service` is the only writer by
design. Any other `flock(2)` error still fails the layout step. A crash can leave a
`.hatos-layout.tmp.*` file behind; it is harmless and never reused. The layout parser returns
`ParseError` like the fstab parser. It
logs `HATOS mount: data layout v{N} ({k} directories created)`. A layout change
bumps the version and only adds directories.

## Library layout

| Module | Contents |
| --- | --- |
| `label` | `read_label`, `resolve_spec` (scans `/sys/class/block/*/partition`) |
| `check` | `check_ext4`, `check_ext4_rw`, `Refusal` |
| `layout` | `parse_layout`, `ensure_layout`, `LayoutFs` |
| `platform` | `LinuxPlatform`: mountinfo, swaps and `MemTotal` parsing, `mount(2)`, `umount2(2)`, `swapon(2)`, `sysconf(3)` (the only `unsafe`, each in an `#[expect(unsafe_code)]` item) |
| lib | `parse`, `Entry`, `matches`, `apply`, `run`, the `Platform` trait |

## Tests

```text
cargo nextest run --locked -p hatos-mount
```

`apply` and `matches` run against an in-memory `Platform` that mimics the
kernel's mountinfo bookkeeping, so a second run of the shipped fstab is checked
to make no mount, swapon or mkdir calls. The superblock tests use real
`mke2fs` volumes (shared HATOS format) and `debugfs -w`; they need
`e2fsprogs` 1.47.x on the host and write fixtures under
`build/fixtures/hatos-mount-tests/`. The syscall boundary is tested through
`mount_plan`/`mount_entry` with a recording and a flag-modelling `MountSys`.

## Limits

- Only a read-only/read-write ext4 check exists; vfat and swap are not
  validated beyond their labels.
- Every ordinary mount passes `ro`, `nosuid`, `nodev`, `noexec` and `noatime`
  to `mount(2)`. A bind inherits the source mount's flags, so each new bind is
  followed by one `MS_BIND|MS_REMOUNT` call that sets exactly the requested
  flags. Linux keeps the inherited atime mode on a remount that names none, so
  that call always names one (`MS_NOATIME` as requested, else `MS_RELATIME`),
  which clears the `noatime` inherited from `/data`; when that call fails the
  new bind is unmounted again. This remount applies to a mount this run just
  made, never to one found during inspection. The Rust kernel has no bind or
  remount support yet; these paths are verified on a model of the flag
  bookkeeping, not on a booted kernel.
- `UUID=` specs are not supported.
