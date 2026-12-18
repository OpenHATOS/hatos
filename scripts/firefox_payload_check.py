#!/usr/bin/env python3
"""Gate the Firefox payload before it is packaged (specs/001-firefox-on-hatos, T045, research R14).

Two rules must hold for the payload tree:

1. Every ELF file names its interpreter and each DT_NEEDED library, and the payload holds a file
   that satisfies each one (by file name or DT_SONAME). A payload that needs a library it does
   not contain would fail on the guest, so it is refused.
2. Every package in `packages.lock` has a licence record in the licence file, with the same
   version and SPDX expression (FR-026, data-model.md Supporting file set).
3. Every package in `packages.lock` has its licence file in the payload, at
   share/licenses/firefox-packages/NAME-VERSION.txt (T097). The build copies these from
   config/licenses/firefox/, which scripts/firefox_licences.py writes.

The check also computes the files the launcher needs at run time (the closure of DT_NEEDED from
the Firefox binary, `libxul.so` and the loader copy, plus the data files in DATA_FILES). It
writes them to `--required-out`, and the launcher refuses to start when one is missing.

Only the standard library is used. ELF parsing reads the program headers and the dynamic
section; it does not run anything in the payload.
"""
import argparse
from pathlib import Path
import struct
import sys


ROOTS = ("firefox-esr/firefox-esr", "firefox-esr/libxul.so", "firefox-esr/ld-musl-x86_64.so.1")
# share/icu/78.3/icudt78l.dat is ICU's data file. The launcher points ICU_DATA at its directory
# (issue #487); without it Firefox aborts during JavaScript start-up.
DATA_FILES = ("etc/fonts/fonts.conf", "share/icu/78.3/icudt78l.dat")
# The per-package licence files, one for each locked package (T097).
LICENCE_DIR = "share/licenses/firefox-packages"
PT_LOAD, PT_DYNAMIC, PT_INTERP = 1, 2, 3
DT_NULL, DT_NEEDED, DT_STRTAB, DT_SONAME = 0, 1, 5, 14


class PayloadError(Exception):
    """The payload fails the gate. The message names the file and what is missing."""


class Elf:
    """The fields of an ELF64 little-endian file that the gate reads."""

    def __init__(self, relative, data):
        self.relative = relative
        self.needed = []
        self.soname = None
        self.interpreter = None
        if data[:4] != b"\x7fELF" or data[4:6] != b"\x02\x01":
            raise PayloadError(f"{relative}: expected a little-endian ELF64 file")
        phoff = struct.unpack_from("<Q", data, 32)[0]
        phentsize, phnum = struct.unpack_from("<HH", data, 54)
        if phentsize != 56 or phoff + phentsize * phnum > len(data):
            raise PayloadError(f"{relative}: invalid program headers")
        segments = [struct.unpack_from("<IIQQQQQQ", data, phoff + 56 * index)
                    for index in range(phnum)]
        loads = [(vaddr, offset, size) for kind, _, offset, vaddr, _, size, _, _ in segments
                 if kind == PT_LOAD]
        for kind, _, offset, _, _, size, _, _ in segments:
            if kind == PT_INTERP:
                self.interpreter = self._bytes(data, offset, size).rstrip(b"\0").decode()
        dynamic = [(offset, size) for kind, _, offset, _, _, size, _, _ in segments
                   if kind == PT_DYNAMIC]
        if not dynamic:
            return
        offset, size = dynamic[0]
        entries = []
        for position in range(offset, offset + size - 15, 16):
            tag, value = struct.unpack_from("<qQ", data, position)
            if tag == DT_NULL:
                break
            entries.append((tag, value))
        strtab = next((value for tag, value in entries if tag == DT_STRTAB), None)
        names = [value for tag, value in entries if tag in (DT_NEEDED, DT_SONAME)]
        if names and strtab is None:
            raise PayloadError(f"{relative}: dynamic section has no string table")
        for tag, value in entries:
            if tag == DT_NEEDED:
                self.needed.append(self._string(data, loads, strtab, value, relative))
            elif tag == DT_SONAME:
                self.soname = self._string(data, loads, strtab, value, relative)

    @staticmethod
    def _bytes(data, offset, size):
        if offset + size > len(data):
            raise PayloadError("ELF segment lies outside the file")
        return data[offset:offset + size]

    @staticmethod
    def _string(data, loads, strtab, value, relative):
        address = strtab + value
        for vaddr, offset, size in loads:
            if vaddr <= address < vaddr + size:
                start = offset + (address - vaddr)
                end = data.find(b"\0", start, offset + size)
                if end < 0:
                    break
                return data[start:end].decode()
        raise PayloadError(f"{relative}: dynamic string lies outside a loadable segment")


def payload_elves(payload):
    """Parse every ELF file under `payload`. Symbolic links are refused."""
    elves = {}
    names = set()
    for path in sorted(payload.rglob("*")):
        relative = path.relative_to(payload).as_posix()
        if path.is_symlink():
            raise PayloadError(f"{relative}: symbolic links are not carried in a Hat Rack package")
        if not path.is_file():
            continue
        names.add(path.name)
        with path.open("rb") as file:
            magic = file.read(4)
        if magic == b"\x7fELF":
            elves[relative] = Elf(relative, path.read_bytes())
    return elves, names


def read_licence_records(path):
    records = {}
    for number, line in enumerate(path.read_text().splitlines(), 1):
        text = line.strip()
        if not text or text.startswith("#"):
            continue
        fields = text.split(None, 2)
        if len(fields) != 3:
            raise PayloadError(f"{path}:{number}: expected NAME VERSION SPDX-EXPRESSION")
        records[(fields[0], fields[1])] = fields[2]
    return records


def lock_packages(lock):
    packages = []
    for line in lock.read_text().splitlines():
        if line.startswith("package "):
            _, name, version, _url, _digest, licence = line.split(None, 5)
            packages.append((name, version, licence))
    return packages


def check_licences(lock, licences):
    records = read_licence_records(licences)
    for name, version, licence in lock_packages(lock):
        recorded = records.get((name, version))
        if recorded is None:
            raise PayloadError(f"no licence record for {name} {version} in {licences.name}")
        if recorded != licence:
            raise PayloadError(
                f"licence record for {name} {version} says '{recorded}', packages.lock says '{licence}'")


def check_licence_files(payload, lock):
    """Refuse a payload that lacks the licence file of a locked package (T097)."""
    for name, version, _licence in lock_packages(lock):
        relative = f"{LICENCE_DIR}/{name}-{version}.txt"
        if not (payload / relative).is_file():
            raise PayloadError(f"no licence file for {name} {version} at {relative}")


def check_libraries(elves, names):
    provided_sonames = {elf.soname for elf in elves.values() if elf.soname}
    available = names | provided_sonames
    for relative, elf in elves.items():
        for library in elf.needed:
            if library not in available:
                raise PayloadError(
                    f"{relative} needs {library}, which the payload does not contain")
        if elf.interpreter and Path(elf.interpreter).name not in available:
            raise PayloadError(
                f"{relative} needs the interpreter {elf.interpreter}, which the payload does not contain")


def runtime_closure(elves, roots):
    """Payload paths the roots need at run time, following DT_NEEDED by name."""
    by_name = {}
    for relative, elf in elves.items():
        by_name.setdefault(Path(relative).name, []).append(relative)
        if elf.soname:
            by_name.setdefault(elf.soname, []).append(relative)
    required = set()
    pending = list(roots)
    while pending:
        relative = pending.pop()
        if relative in required:
            continue
        required.add(relative)
        for library in elves[relative].needed:
            pending.extend(by_name.get(library, []))
    return required


def check_payload(payload, lock, licences, roots=ROOTS, data_files=DATA_FILES):
    """Return the sorted payload paths the launcher must find. Raise PayloadError on failure."""
    elves, names = payload_elves(payload)
    check_libraries(elves, names)
    check_licences(lock, licences)
    check_licence_files(payload, lock)
    for root in roots:
        if root not in elves:
            raise PayloadError(f"{root} is missing from the payload")
    required = runtime_closure(elves, roots)
    for data in data_files:
        if not (payload / data).is_file():
            raise PayloadError(f"{data} is missing from the payload")
        required.add(data)
    return sorted(required)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--payload", type=Path, required=True)
    parser.add_argument("--lock", type=Path, required=True)
    parser.add_argument("--licences", type=Path, required=True)
    parser.add_argument("--required-out", type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        required = check_payload(args.payload, args.lock, args.licences)
    except (OSError, ValueError, struct.error, UnicodeDecodeError, PayloadError) as error:
        print(f"firefox payload check: {error}", file=sys.stderr)
        return 1
    args.required_out.write_text("".join(f"{path}\n" for path in required))
    print(f"firefox payload check: {len(required)} files needed at run time; "
          f"licence records match {args.lock.name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
