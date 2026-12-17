#!/usr/bin/env python3
"""Stamp a HATOS kernel image with its build ID.

Both Rust kernels hold a 24-byte slot (`kernel_core::obs::buildid`): the
16-byte magic `HATOS_BUILD_ID_1`, then 8 ID bytes that are zero in a fresh
build. `stamp` sets those 8 bytes to the first 8 bytes of the SHA-256 of the
file with the ID bytes zeroed, so the ID depends only on the image and stamping
twice gives the same ID. Panic records carry the ID as `build=<16 hex digits>`.

Usage:
    kernel_build_id.py stamp FILE [--id-file PATH]   # patch FILE, print the ID
    kernel_build_id.py read FILE                     # print the ID in FILE

Stamp the ELF before `objcopy -O binary` (AArch64) so the ELF symbol file and
the Image agree; stamp the `.efi` itself on x86-64. Stamp before any signing
step (for example Secure Boot): stamping changes the file, so it would break
a signature made earlier.
"""
from __future__ import annotations

import argparse
import hashlib
from pathlib import Path
import sys

MAGIC = b"HATOS_BUILD_ID_1"
ID_LEN = 8


def find_slot(data: bytes) -> int:
    """Offset of the ID bytes in `data`; the magic must occur exactly once."""
    count = data.count(MAGIC)
    if count != 1:
        raise ValueError(f"expected exactly one build-ID slot, found {count}")
    return data.index(MAGIC) + len(MAGIC)


def read(data: bytes) -> str | None:
    """The build ID held in `data` as hex, or None when there is no single slot."""
    try:
        at = find_slot(data)
    except ValueError:
        return None
    return data[at:at + ID_LEN].hex()


def stamp(path: Path) -> str:
    """Write the build ID into the slot of the file at `path` and return it as hex."""
    data = bytearray(path.read_bytes())
    at = find_slot(data)
    data[at:at + ID_LEN] = bytes(ID_LEN)
    build_id = hashlib.sha256(data).digest()[:ID_LEN]
    data[at:at + ID_LEN] = build_id
    path.write_bytes(data)
    return build_id.hex()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    stamp_cmd = commands.add_parser("stamp", help="write the build ID into FILE")
    stamp_cmd.add_argument("file", type=Path)
    stamp_cmd.add_argument("--id-file", type=Path, help="also write the ID to this file")
    read_cmd = commands.add_parser("read", help="print the build ID in FILE")
    read_cmd.add_argument("file", type=Path)
    args = parser.parse_args(argv)
    try:
        if args.command == "stamp":
            build_id = stamp(args.file)
            if args.id_file:
                args.id_file.write_text(build_id + "\n")
        else:
            build_id = read(args.file.read_bytes())
            if build_id is None:
                raise ValueError(f"{args.file}: no single build-ID slot")
    except (OSError, ValueError) as error:
        print(f"kernel_build_id: {error}", file=sys.stderr)
        return 1
    print(build_id)
    return 0


if __name__ == "__main__":
    sys.exit(main())
