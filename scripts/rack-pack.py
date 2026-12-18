#!/usr/bin/env python3
"""Build one deterministic Hat Rack v1 package from an application payload."""
import argparse
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import struct
import tarfile

from rack_format import (
    DECODED_LIMIT, MANIFEST_LIMIT, MAX_PAYLOAD_ENTRIES, PACKAGE_GZIP_LIMIT,
    check_provenance,
)
from rack_output import atomic_output


TARGET = "x86_64-unknown-linux-musl"
ID = re.compile(r"[a-z][a-z0-9]*(?:-[a-z0-9]+)*")
VERSION = re.compile(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}"
                     r"(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?")
# HATOS: `+` is allowed, for upstream names such as libstdc++.so.6 (research R14).
COMPONENT = re.compile(r"[A-Za-z0-9._+-]{1,100}")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def valid_id(value):
    return len(value) <= 64 and ID.fullmatch(value) is not None


def check_executable(path):
    with path.open("rb") as file:
        header = file.read(64)
        require(len(header) == 64 and header[:7] == b"\x7fELF\x02\x01\x01",
                f"{path}: expected a little-endian ELF64 executable")
        kind, machine, version = struct.unpack_from("<HHI", header, 16)
        require(kind in (2, 3) and machine == 62 and version == 1,
                f"{path}: expected an x86-64 ELF executable")
        offset = struct.unpack_from("<Q", header, 32)[0]
        entry_size, count = struct.unpack_from("<HH", header, 54)
        require(entry_size == 56 and 0 < count <= 1024, f"{path}: invalid program headers")
        length = os.fstat(file.fileno()).st_size
        require(64 <= offset and offset + entry_size * count <= length,
                f"{path}: program headers outside the file")
        file.seek(offset)
        headers = list(struct.iter_unpack("<IIQQQQQQ", file.read(entry_size * count)))
        require(any(kind == 1 and flags & 1 for kind, flags, *_ in headers),
                f"{path}: missing executable loadable segment")
        for kind, _, start, _, _, size, _, _ in headers:
            require(kind != 3, f"{path}: an external ELF interpreter is required")
            if kind == 2:
                require(start + size <= length and size % 16 == 0,
                        f"{path}: invalid dynamic segment")
                file.seek(start)
                for _ in range(size // 16):
                    tag, _ = struct.unpack("<QQ", file.read(16))
                    if tag == 0:
                        break
                    require(tag != 1, f"{path}: an external shared library is required")


def package_files(root):
    records = {}
    total = 1024
    for directory, directories, entries in os.walk(root):
        for name in directories + entries:
            path = Path(directory, name)
            relative = path.relative_to(root)
            require(len(relative.as_posix()) <= 240 and
                    all(COMPONENT.fullmatch(part) for part in relative.parts),
                    f"invalid payload path: {relative}")
            require(not path.is_symlink(), f"symbolic links are unsupported: {relative}")
            if name in directories:
                continue
            mode = path.stat().st_mode
            require(stat.S_ISREG(mode), f"expected regular file: {relative}")
            require(not mode & 0o7000, f"reserved mode bits: {relative}")
            size = path.stat().st_size
            total += 512 + ((size + 511) // 512) * 512
            require(len(records) < MAX_PAYLOAD_ENTRIES, "payload exceeds format limits")
            require(total <= DECODED_LIMIT, "decoded archive exceeds 768 MiB")
            with path.open("rb") as source:
                sha = hashlib.file_digest(source, "sha256").hexdigest()
            records[relative.as_posix()] = {
                "path": relative.as_posix(), "size": size, "sha256": sha,
                "mode": "0755" if mode & 0o111 else "0644",
            }
    return dict(sorted(records.items())), total


def add(archive, name, size, mode, source):
    info = tarfile.TarInfo(name)
    info.size = size
    info.mode = mode
    archive.addfile(info, source)


def origin_fields(args):
    """HATOS: the third-party origin named on the command line, or None for first-party.

    `origin.built` is the upstream build date (Unix seconds, Alpine's APK build date). It is
    provenance, so the same inputs still give the same bytes.
    """
    if args.third_party is None:
        return None
    name, version, source = args.third_party
    origin = {"kind": "third-party", "name": name, "version": version, "source": source}
    if args.third_party_built is not None:
        origin["built"] = args.third_party_built
    return origin


def build(args):
    require(valid_id(args.id), "invalid package ID")
    prerelease = args.version.partition("-")[2].split(".")
    require(VERSION.fullmatch(args.version) is not None and
            all(not (x.isdigit() and len(x) > 1 and x.startswith("0")) for x in prerelease),
            "version must be SemVer without build metadata")
    require(0 <= args.revision <= 2**32 - 1 and
            0 <= args.base_min <= args.base_max <= 2**32 - 1, "invalid revision or base API range")
    require(args.source_revision.isprintable() and 0 < len(args.source_revision.encode()) <= 256,
            "invalid source revision")
    require(bool(args.licenses.strip()), "expected an SPDX license expression")
    require(args.payload.is_dir() and not args.payload.is_symlink(), "expected a payload directory")
    require(not args.output.resolve().is_relative_to(args.payload.resolve()),
            "the output must be outside the payload directory")

    files, total = package_files(args.payload)
    for path in args.license_file:
        require(path in files, f"licence file is not in the payload: {path}")
    origin = origin_fields(args)
    require(origin is None or args.license_file, "third-party package needs a licence file")
    require(args.third_party_built is None or args.third_party is not None,
            "build date needs a third-party origin")
    require(args.third_party_built is None or 0 < args.third_party_built <= 253_402_300_799,
            "origin build date is out of range")
    cli = [{"name": name, "executable": path} for name, path in args.cli]
    names = {entry["name"] for entry in cli}
    require(len(cli) <= 32 and len(names) == len(cli) and
            all(valid_id(name) and name != "rack" for name in names), "invalid CLI entries")
    wayland = None
    if args.wayland:
        name, executable = args.wayland
        require(name.isprintable() and 0 < len(name.encode()) <= 128, "invalid Wayland display name")
        wayland = {"name": name, "executable": executable}
    require(cli or wayland, "at least one entry point is required")
    for executable in {entry["executable"] for entry in cli + ([wayland] if wayland else [])}:
        require(executable in files and files[executable]["mode"] == "0755",
                f"entry point is not an executable payload file: {executable}")
        check_executable(args.payload / executable)

    manifest = {
        "schema_version": 1, "id": args.id, "version": args.version,
        "revision": args.revision, "target": TARGET,
        "base_api": {"min": args.base_min, "max": args.base_max},
        "files": list(files.values()), "entry_points": {"cli": cli, "wayland": wayland},
        "licenses": args.licenses, "source_revision": args.source_revision,
    }
    if args.data_schema is not None:
        require(1 <= args.data_schema <= 2**32 - 1, "invalid app data schema")
        manifest["data_schema"] = args.data_schema
    if origin is not None:
        manifest["origin"] = origin
    if args.license_file:
        manifest["license_files"] = list(args.license_file)
    check_provenance(manifest, files)
    contents = (json.dumps(manifest, ensure_ascii=False, separators=(",", ":")) + "\n").encode()
    require(len(contents) <= MANIFEST_LIMIT, "manifest exceeds 1 MiB")
    total += 512 + ((len(contents) + 511) // 512) * 512
    require(((total + 10239) // 10240) * 10240 <= DECODED_LIMIT,
            "decoded archive exceeds 768 MiB")
    with atomic_output(args.output) as temporary:
        temporary.touch(mode=0o600, exist_ok=False)
        with temporary.open("wb") as output:
            with gzip.GzipFile(filename="", mode="wb", fileobj=output, mtime=0,
                               compresslevel=6) as compressed:
                with tarfile.open(mode="w|", fileobj=compressed, format=tarfile.USTAR_FORMAT) as archive:
                    add(archive, "manifest.json", len(contents), 0o644, io.BytesIO(contents))
                    for path, info in files.items():
                        with (args.payload / path).open("rb") as source:
                            add(archive, f"payload/{path}", info["size"], int(info["mode"], 8), source)
            require(output.tell() <= PACKAGE_GZIP_LIMIT, "compressed archive exceeds 256 MiB")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--id", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--revision", type=int, default=0)
    parser.add_argument("--base-min", type=int, required=True)
    parser.add_argument("--data-schema", type=int, help="App data schema written by this release")
    parser.add_argument("--base-max", type=int, required=True)
    parser.add_argument("--licenses", required=True)
    parser.add_argument("--source-revision", required=True)
    parser.add_argument("--cli", nargs=2, action="append", default=[], metavar=("NAME", "PATH"))
    parser.add_argument("--wayland", nargs=2, metavar=("DISPLAY_NAME", "PATH"))
    parser.add_argument("--third-party", nargs=3, metavar=("NAME", "VERSION", "SOURCE"),
                        help="upstream of a third-party package; needs --license-file")
    parser.add_argument("--third-party-built", type=int, metavar="UNIX",
                        help="build date of the upstream package, Unix seconds (origin.built)")
    parser.add_argument("--license-file", action="append", default=[], metavar="PATH",
                        help="payload file that carries the licence record (repeatable)")
    parser.add_argument("--payload", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        build(args)
    except (OSError, ValueError, tarfile.TarError) as error:
        parser.exit(1, f"rack-pack: {error}\n")


if __name__ == "__main__":
    main()
