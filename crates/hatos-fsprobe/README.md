# hatos-fsprobe

Dependency-free, C-free probes for the three filesystem formats on a HATOS SD
card. One implementation serves the host image builder (`hatos-image`) and,
later, the guest mounter (`hatos-mount`), so both agree on what a HATOS volume
is. It has no dependencies and builds for the host and for
`aarch64-unknown-linux-musl` (`just check-no-c` includes it).

## API

| Item | Reads |
| --- | --- |
| `crc32c(seed, bytes)` | CRC-32C. `crc32c(0, b"123456789") == 0xE306_9283`; ext4's `ext4_chksum(~0, ..)` is `!crc32c(0, ..)` |
| `Ext4Super::parse(&[u8; 1024])` | Label, UUID, block count and size, `s_state`, compat/incompat/ro_compat masks, geometry, and `checksum_ok` (the `metadata_csum` checksum) |
| `ext4_journal_incompat(dev, &sb)` | The journal superblock's incompat mask, following inode 8's first extent; verifies the journal checksum when `csum_v2`/`csum_v3` is set |
| `ext4_journal_super(dev, &sb)` | The same journal superblock as a `Jbd2Super`: compat mask (`0x1` is the v1 `checksum` feature), incompat mask and `s_start` |
| `fat_label(&[u8; 512])` | FAT32 boot-sector label |
| `swap_label(&[u8; 4096])` | Swap header label (`SWAPSPACE2`, version 1) |
| `seal_superblock`, `seal_journal_superblock` | Recompute a checksum after editing a superblock (used by tools and tests) |

`ProbeError` names the failed check (`Io`, `BadSignature`, `Checksum`,
`Corrupt`, `Unsupported`). A superblock whose checksum fails still parses; it is
reported through `checksum_ok` so a caller can tell a torn superblock from a
foreign volume.

## Tests

```sh
cargo nextest run --locked -p hatos-fsprobe
```

The fixtures call the host's `mke2fs`, `tune2fs`, `mkfs.fat` and `mkswap`
(packages `e2fsprogs`, `dosfstools`, `util-linux`) and live under
`build/fsprobe-tests/`.
