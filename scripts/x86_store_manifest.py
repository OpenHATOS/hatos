#!/usr/bin/env python3
"""Write a gen_init_cpio-style list for a Hat Rack store tree placed on the installed data volume.

usage: x86_store_manifest.py STORE_DIR OUTPUT_LIST

STORE_DIR is a prepared store (objects, generations, share, active.json, ...) whose final path
on the installed system is /var/lib/hatos/rack. Every path in the list is relative to the data
volume root, owner 0:0, with the mode the prepared tree carries. This is the list that
`hatos-image build-volume --data-extra` copies into hatos-data.
"""
import os
import stat
import sys

DATA_PATH = "var/lib/hatos/rack"


def check_text(value: str, what: str) -> None:
    if any(ch.isspace() for ch in value) or not value:
        raise ValueError(f"{what} {value!r} cannot be written to a list entry")


def manifest(root: str) -> str:
    root = os.path.realpath(root)
    if not os.path.isdir(root):
        raise ValueError(f"{root}: not a directory")
    lines: list[str] = []

    def visit(path: str, relative: str) -> None:
        info = os.lstat(path)
        if stat.S_ISDIR(info.st_mode):
            check_text(relative, "path")
            lines.append(f"dir /{relative} {stat.S_IMODE(info.st_mode):o} 0 0")
            for name in sorted(os.listdir(path)):
                visit(os.path.join(path, name), f"{relative}/{name}")
        elif stat.S_ISLNK(info.st_mode):
            target = os.readlink(path)
            check_text(relative, "path")
            check_text(target, "link target")
            lines.append(f"slink /{relative} {target} 777 0 0")
        elif stat.S_ISREG(info.st_mode):
            check_text(relative, "path")
            check_text(path, "source path")
            lines.append(f"file /{relative} {path} {stat.S_IMODE(info.st_mode):o} 0 0")
        else:
            raise ValueError(f"{path}: unsupported file type")

    visit(root, DATA_PATH)
    return "\n".join(lines) + "\n"


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(f"usage: {argv[0]} STORE_DIR OUTPUT_LIST", file=sys.stderr)
        return 2
    try:
        text = manifest(argv[1])
    except ValueError as error:
        print(f"x86_store_manifest: {error}", file=sys.stderr)
        return 1
    with open(argv[2], "w", encoding="utf-8") as output:
        output.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
