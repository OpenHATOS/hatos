#!/usr/bin/env python3
"""Pack a Linux initramfs manifest (build/initramfs.list) into a reproducible newc CPIO archive."""
import os
import stat
import sys
from pathlib import Path


PAGE = 4096


def align4(buf: bytearray) -> None:
    rem = len(buf) % 4
    if rem:
        buf.extend(b"\0" * (4 - rem))


def write_entry(
    out: bytearray,
    ino: int,
    name: str,
    mode: int,
    uid: int,
    gid: int,
    data: bytes = b"",
    rdev_major: int = 0,
    rdev_minor: int = 0,
) -> None:
    rel = name.lstrip("/")
    name_bytes = rel.encode("utf-8") + b"\0"
    nlink = 2 if stat.S_ISDIR(mode) else 1
    header = (
        f"070701"
        f"{ino:08x}{mode:08x}{uid:08x}{gid:08x}"
        f"{nlink:08x}{0:08x}{len(data):08x}"
        f"{0:08x}{0:08x}{rdev_major:08x}{rdev_minor:08x}"
        f"{len(name_bytes):08x}{0:08x}"
    ).encode("ascii")
    if len(data) >= PAGE:
        # Start the data on a page boundary so the x86-64 kernel can map the
        # file's pages in place. Zero words between entries are padding.
        start = len(out) + len(header) + len(name_bytes)
        start += -start % 4
        out.extend(b"\0" * (-start % PAGE))
    out.extend(header)
    out.extend(name_bytes)
    align4(out)
    out.extend(data)
    align4(out)


def main() -> int:
    if len(sys.argv) != 3:
        print(f"usage: {sys.argv[0]} <initramfs.list> <output.cpio>", file=sys.stderr)
        return 2
    manifest = Path(sys.argv[1])
    output = Path(sys.argv[2])
    out = bytearray()
    ino = 1

    for raw_line in manifest.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        kind = parts[0]
        if kind == "dir":
            _, path, mode_s, uid_s, gid_s = parts
            mode = stat.S_IFDIR | int(mode_s, 8)
            write_entry(out, ino, path, mode, int(uid_s), int(gid_s))
        elif kind == "file":
            _, path, src, mode_s, uid_s, gid_s = parts
            mode = stat.S_IFREG | int(mode_s, 8)
            data = Path(src).read_bytes()
            write_entry(out, ino, path, mode, int(uid_s), int(gid_s), data=data)
        elif kind == "slink":
            _, path, target, mode_s, uid_s, gid_s = parts
            mode = stat.S_IFLNK | int(mode_s, 8)
            write_entry(
                out,
                ino,
                path,
                mode,
                int(uid_s),
                int(gid_s),
                data=target.encode("utf-8"),
            )
        elif kind == "nod":
            _, path, mode_s, uid_s, gid_s, dev_type, major_s, minor_s = parts
            file_type = stat.S_IFCHR if dev_type == "c" else stat.S_IFBLK
            mode = file_type | int(mode_s, 8)
            write_entry(
                out,
                ino,
                path,
                mode,
                int(uid_s),
                int(gid_s),
                rdev_major=int(major_s),
                rdev_minor=int(minor_s),
            )
        else:
            raise ValueError(f"unsupported initramfs manifest entry: {line}")
        ino += 1

    write_entry(out, 0, "TRAILER!!!", 0, 0, 0)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_bytes(out)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
