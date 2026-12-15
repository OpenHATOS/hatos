#!/usr/bin/env python3
"""Plan where the Firefox payload goes in a throwaway COSMIC image (specs/001-firefox-on-hatos, T015).

Used only by scripts/stage-x86-cosmic.py when the throwaway switch is set. The throwaway
image is a measurement aid (research R1): it is never shipped and never a Hat Rack package.

The guest path of every payload file is the path it had in Alpine's package, which
config/firefox/packages.lock records as the SRC field: `file usr/bin/firefox-esr ...` is
installed at /usr/bin/firefox-esr, and `file bin/busybox ...` at /bin/busybox. Links are
payload copies of their target; a link record's SRC is the guest path and its DEST the copy.

Line grammar (packages.lock, written by scripts/firefox_lock.py):
    file SRC DEST PACKAGE MODE RUNTIME
    link SRC DEST PACKAGE TARGET RUNTIME

Two records can share one SRC. The lock lists the xkeyboard-config files once under the
directory they are installed in and once under the name that reaches them through a symlink
(usr/share/X11/xkb). Those are one Alpine file, so they are de-duplicated, not refused.
"""
from __future__ import annotations

from pathlib import Path, PurePosixPath
from typing import Iterable, NamedTuple


class OverlayError(ValueError):
    """A lock record or payload path cannot be placed in the guest."""


class Item(NamedTuple):
    guest: str  # Absolute guest path.
    source: Path  # The payload file that holds the bytes.
    origin: str  # The lock SRC, which names the Alpine file.


class Plan(NamedTuple):
    to_add: list[tuple[str, Path]]
    base_kept: list[str]  # The base provides this guest path, or a path under a base symlink.
    duplicates: list[str]  # The same Alpine file listed twice in the lock.


def _safe_relative(dest: str) -> PurePosixPath:
    path = PurePosixPath(dest)
    if path.is_absolute() or not path.parts or ".." in path.parts:
        raise OverlayError(f"payload path {dest!r} is not a relative path inside the payload")
    return path


def _absolute_source(src: str) -> str:
    path = PurePosixPath(src)
    if path.is_absolute() or not path.parts or ".." in path.parts:
        raise OverlayError(f"lock source {src!r} is not a relative package path")
    return "/" + path.as_posix()


def overlay_items(lock_text: str, payload: Path) -> list[Item]:
    """Return one item for every file and link record, in lock order.

    Raises OverlayError for a malformed record or a payload file that is missing.
    """
    items: list[Item] = []
    for number, line in enumerate(lock_text.splitlines(), start=1):
        fields = line.split()
        if not fields or fields[0].startswith("#") or fields[0] not in ("file", "link"):
            continue
        if len(fields) != 6:
            raise OverlayError(f"line {number}: a {fields[0]} record has 6 fields, found {len(fields)}")
        src, dest = fields[1], fields[2]
        source = payload / _safe_relative(dest)
        if not source.is_file():
            raise OverlayError(f"line {number}: payload file {dest} is missing")
        items.append(Item(_absolute_source(src), source, src))
    return items


def overlay_plan(items: Iterable[Item], base_paths: set[str], base_symlinks: set[str]) -> Plan:
    """Split the overlay into files to add, paths the base keeps and duplicate records.

    The base wins on a collision, so a Firefox library never replaces a base library. A path
    under a base symlink is kept too. Two records for one guest path are one file when they
    name the same Alpine source; otherwise they are a planning error.
    """
    to_add: list[tuple[str, Path]] = []
    base_kept: list[str] = []
    duplicates: list[str] = []
    claimed: dict[str, str] = {}
    for item in items:
        under_symlink = any(str(parent) in base_symlinks for parent in PurePosixPath(item.guest).parents)
        if item.guest in base_paths or item.guest in base_symlinks or under_symlink:
            base_kept.append(item.guest)
            continue
        if item.guest in claimed:
            if claimed[item.guest] != item.origin:
                raise OverlayError(f"two Alpine files map to {item.guest}")
            duplicates.append(item.guest)
            continue
        claimed[item.guest] = item.origin
        to_add.append((item.guest, item.source))
    return Plan(to_add, base_kept, duplicates)
