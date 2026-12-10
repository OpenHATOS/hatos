#!/usr/bin/env python3
"""Reorder an initramfs manifest so every directory precedes its contents.

The Linux initramfs unpacker does not create missing parent directories, so an
entry such as `dir /usr/share` listed before `dir /usr` is silently lost, along
with everything under it. Directories are emitted first in path order (parents
sort before children); all other entries keep their relative order.
"""
import sys


def ordered(lines):
    directories, others = [], []
    for line in lines:
        fields = line.split()
        if not fields or line.lstrip().startswith("#"):
            continue
        (directories if fields[0] == "dir" else others).append(line.rstrip("\n"))
    directories.sort(key=lambda line: line.split()[1])
    return directories + others


def main():
    source, destination = sys.argv[1:3]
    with open(source) as handle:
        result = ordered(handle.readlines())
    with open(destination, "w") as handle:
        handle.write("\n".join(result) + "\n")


if __name__ == "__main__":
    main()
