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
the Firefox binary, `glxtest`, `libxul.so` and the loader copy, plus the data files in DATA_FILES). It
writes them to `--required-out`, and the launcher refuses to start when one is missing.

Only the standard library is used. ELF parsing reads the program headers and the dynamic
section; it does not run anything in the payload.
"""
import argparse
from pathlib import Path
import struct
import sys
from xml.parsers import expat


ROOTS = (
    "firefox-esr/firefox-esr",
    "firefox-esr/glxtest",
    "firefox-esr/libxul.so",
    "firefox-esr/ld-musl-x86_64.so.1",
)
# share/icu/78.3/icudt78l.dat is ICU's data file. The launcher points ICU_DATA at its directory
# (issue #487); without it Firefox aborts during JavaScript start-up.
#
# The fontconfig file is HATOS's own (config/firefox/hatos-fonts.conf, T079). The DejaVu faces are
# the ones the generic families map to, so the launcher needs them at run time.
FONTCONFIG_FILE = "etc/fonts/hatos-fonts.conf"
PAYLOAD_TOKEN = "@PAYLOAD@"  # The template's placeholder for the package root (the launcher fills it).
FONTCONFIG_DIR = "etc/fonts"
FONT_FILES = (
    "share/fonts/dejavu/DejaVuSans.ttf",
    "share/fonts/dejavu/DejaVuSerif.ttf",
    "share/fonts/dejavu/DejaVuSansMono.ttf",
)
# Each generic family must map to the family of the same DejaVu face (T079, FR-007).
GENERIC_FAMILIES = {"sans-serif": "DejaVu Sans", "serif": "DejaVu Serif", "monospace": "DejaVu Sans Mono"}
DATA_FILES = (FONTCONFIG_FILE, "share/icu/78.3/icudt78l.dat") + FONT_FILES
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


class Node:
    """One fontconfig element: its name, attributes, child elements and direct text."""

    def __init__(self, tag, attributes):
        self.tag = tag
        self.attributes = attributes
        self.children = []
        self.text = ""

    def walk(self):
        yield self
        for child in self.children:
            yield from child.walk()

    def child(self, tag):
        return next((node for node in self.children if node.tag == tag), None)


def parse_fontconfig(data):
    """Return the root element of a fontconfig file, without XML namespaces.

    Fontconfig reads its files without namespace handling, and the Alpine snippets use an undeclared
    xsi:nil attribute that a namespace-aware parser refuses. This parser accepts what fontconfig accepts.
    """
    stack = []
    root = []
    parser = expat.ParserCreate()

    def start(tag, attributes):
        node = Node(tag, attributes)
        if stack:
            stack[-1].children.append(node)
        else:
            root.append(node)
        stack.append(node)

    def end(_tag):
        stack.pop()

    def text(content):
        if stack:
            stack[-1].text += content

    parser.StartElementHandler = start
    parser.EndElementHandler = end
    parser.CharacterDataHandler = text
    parser.Parse(data, True)
    if not root:
        raise expat.ExpatError("no root element")
    return root[0]


def check_fontconfig(payload):
    """Refuse fontconfig files that reach outside the package, or a generic family that is unmapped (T079).

    The package carries the template etc/fonts/hatos-fonts.conf. The launcher writes a copy in which
    every "@PAYLOAD@" is the package root, and fontconfig reads that copy (no FONTCONFIG_SYSROOT). So in
    the template, a path that starts with "@PAYLOAD@/" must stay inside the package, and a <dir> must be
    a directory there. Any other absolute path, or a "~" path, is refused in every file the package
    carries. A relative <dir> depends on the working directory, so it is refused. A relative <include>
    is taken from its own file's directory and must stay inside the package. A <cachedir> must be
    relative to the user's cache (prefix "xdg"), and an <include> may use prefix "xdg" for the user's own
    configuration. The template must map each generic family to its face.
    """
    config = payload / FONTCONFIG_FILE
    if not config.is_file():
        raise PayloadError(f"{FONTCONFIG_FILE} is missing from the payload")
    files = [config] + sorted((payload / FONTCONFIG_DIR / "conf.d").glob("*.conf"))
    package = payload.resolve()
    for path in files:
        relative = path.relative_to(payload).as_posix()
        try:
            root = parse_fontconfig(path.read_bytes())
        except expat.ExpatError as error:
            raise PayloadError(f"{relative}: not a fontconfig file ({error})") from error
        for element in root.walk():
            if element.tag not in ("dir", "include", "cachedir"):
                continue
            prefix = element.attributes.get("prefix")
            text = (element.text or "").strip()
            shown = f"<{element.tag}>{text}</{element.tag}>"
            if element.tag == "cachedir":
                if prefix != "xdg" or not text or text.startswith("/") or ".." in text.split("/"):
                    raise PayloadError(f"{relative}: {shown} is not a directory under the user's cache")
                continue
            if prefix == "xdg" and element.tag == "include":
                continue  # The user's own configuration (Alpine's 50-user.conf), as stock fontconfig reads it.
            if prefix is not None:
                raise PayloadError(f"{relative}: {shown} reads outside the package")
            if path == config and text.startswith(PAYLOAD_TOKEN + "/"):
                target = (payload / text[len(PAYLOAD_TOKEN) + 1:]).resolve()
                if not target.is_relative_to(package):
                    raise PayloadError(f"{relative}: {shown} leaves the package")
                if element.tag == "dir" and not target.is_dir():
                    raise PayloadError(f"{relative}: {shown} is not a directory in the package")
                continue
            if PAYLOAD_TOKEN in text or not text or text.startswith(("/", "~")):
                raise PayloadError(f"{relative}: {shown} reads outside the package")
            if element.tag == "dir":
                raise PayloadError(f"{relative}: {shown} depends on the working directory")
            if not (path.parent / text).resolve().is_relative_to(package):
                raise PayloadError(f"{relative}: {shown} leaves the package")
    mapped = {}
    for alias in parse_fontconfig(config.read_bytes()).walk():
        if alias.tag != "alias":
            continue
        family = alias.child("family")
        prefer = alias.child("prefer")
        face = prefer.child("family") if prefer else None
        if family and face and family.text.strip() not in mapped:
            mapped[family.text.strip()] = face.text.strip()
    for generic, face in GENERIC_FAMILIES.items():
        if mapped.get(generic) != face:
            raise PayloadError(
                f"{FONTCONFIG_FILE} does not map {generic} to {face} (it maps it to {mapped.get(generic)})")
    for font in FONT_FILES:
        if not (payload / font).is_file():
            raise PayloadError(f"{font} is missing from the payload")


def check_payload(payload, lock, licences, roots=ROOTS, data_files=DATA_FILES):
    """Return the sorted payload paths the launcher must find. Raise PayloadError on failure."""
    elves, names = payload_elves(payload)
    check_libraries(elves, names)
    check_licences(lock, licences)
    check_licence_files(payload, lock)
    check_fontconfig(payload)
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
