#!/usr/bin/env python3
"""Assemble and sign a Hat Rack v1 offline catalog from package archives."""
import argparse
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile

from rack_output import output_directory


MIB = 1024 * 1024
TARGET = "x86_64-unknown-linux-musl"
RELEASE_FIELDS = ("id", "version", "revision", "target", "base_api")
SIGNATURE_PREFIX = b"HATOS-RACK-CATALOG\0"
ED25519_SPKI_HEADER = bytes.fromhex("302a300506032b6570032100")


def read_package(path):
    with path.open("rb") as source:
        size = os.fstat(source.fileno()).st_size
        if not 0 < size <= 64 * MIB:
            raise ValueError(f"{path}: invalid package size")
        digest = hashlib.file_digest(source, "sha256").hexdigest()
        source.seek(0)
        with gzip.GzipFile(fileobj=source) as decoded:
            header = decoded.read(512)
            entry = tarfile.TarInfo.frombuf(header, "ascii", "strict")
            if (header[257:265] != b"ustar\x0000" or entry.name != "manifest.json"
                    or entry.type not in (tarfile.REGTYPE, tarfile.AREGTYPE)
                    or not 0 < entry.size <= 256 * 1024):
                raise ValueError(f"{path}: expected bounded ustar manifest.json as the first entry")
            manifest_data = decoded.read(entry.size)
            if len(manifest_data) != entry.size:
                raise ValueError(f"{path}: incomplete manifest.json")
            manifest = json.loads(manifest_data.decode("utf-8"), object_pairs_hook=unique_fields)
    if manifest["schema_version"] != 1 or manifest["target"] != TARGET:
        raise ValueError(f"{path}: unsupported manifest version or target")
    release = {**{field: manifest[field] for field in RELEASE_FIELDS}, "sha256": digest, "size": size}
    if "data_schema" in manifest:
        schema = manifest["data_schema"]
        if type(schema) is not int or not 1 <= schema <= 2**32 - 1:
            raise ValueError(f"{path}: invalid app data schema")
        release["data_schema"] = schema
    return release


def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("manifest contains duplicate fields")
    return fields


def sign(key, catalog, directory):
    message = directory / "message"
    message.write_bytes(SIGNATURE_PREFIX + catalog)
    with key.open("rb") as private_key:
        public = subprocess.check_output(
            ["openssl", "pkey", "-in", "/dev/stdin", "-pubout", "-outform", "DER"],
            stdin=private_key,
        )
        if not public.startswith(ED25519_SPKI_HEADER) or len(public) != len(ED25519_SPKI_HEADER) + 32:
            raise ValueError("the signing key must use Ed25519")
        private_key.seek(0)
        signature = subprocess.check_output(
            ["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", "/dev/stdin", "-in", "message"],
            stdin=private_key,
            cwd=directory,
        )
    if len(signature) != 64:
        raise ValueError("invalid Ed25519 signature length")
    return signature


def add(archive, name, size, source):
    entry = tarfile.TarInfo(name)
    entry.size = size
    entry.mode = 0o644
    archive.addfile(entry, source)


def build(args):
    if not re.fullmatch(r"[a-z][a-z0-9]*(?:-[a-z0-9]+)*", args.repository) or len(args.repository) > 64:
        raise ValueError("invalid repository ID")
    if not 0 < args.revision < 2**64 or not 0 < args.expires_unix <= 253402300799:
        raise ValueError("invalid revision or expiry")
    if not 0 < len(args.packages) <= 256:
        raise ValueError("expected 1 to 256 package archives")
    if args.output.resolve() in {args.key.resolve(), *(p.resolve() for p in args.packages)}:
        raise ValueError("output must be distinct from the inputs")

    packages = {}
    releases = {}

    def identity(release):
        return tuple(release[k] for k in ("id", "version", "revision", "target"))

    for path in args.packages:
        release = read_package(path)
        key = identity(release)
        if key in releases:
            raise ValueError(f"duplicate release identity: {key}")
        releases[key] = release
        packages[release["sha256"]] = path

    contents = {
        "schema_version": 1, "repository": args.repository, "revision": args.revision,
        "expires_unix": args.expires_unix, "releases": [releases[k] for k in sorted(releases)],
    }
    catalog = (json.dumps(contents, ensure_ascii=False, separators=(",", ":")) + "\n").encode()
    if len(catalog) > MIB:
        raise ValueError("catalog JSON exceeds 1 MiB")
    sizes = {r["sha256"]: r["size"] for r in releases.values()}
    entry_sizes = [len(catalog), 64, *sizes.values()]
    tar_size = 1024 + sum(512 + ((size + 511) // 512) * 512 for size in entry_sizes)
    if ((tar_size + 10239) // 10240) * 10240 > 1024 * MIB:
        raise ValueError("bundle exceeds 1 GiB")
    with (
        output_directory(args.output) as (parent, name, fd),
        tempfile.TemporaryDirectory(dir=parent) as scratch,
    ):
        directory = Path(scratch)
        signature = sign(args.key, catalog, directory)
        bundle = directory / "bundle.tar"
        with tarfile.open(bundle, mode="w|", format=tarfile.USTAR_FORMAT) as archive:
            add(archive, "catalog.json", len(catalog), io.BytesIO(catalog))
            add(archive, "catalog.sig", len(signature), io.BytesIO(signature))
            for digest, path in sorted(packages.items()):
                with path.open("rb") as source:
                    actual = hashlib.file_digest(source, "sha256").hexdigest()
                    if actual != digest:
                        raise ValueError(f"{path}: package changed while publishing")
                    source.seek(0)
                    add(archive, f"packages/{digest}.tar.gz", sizes[digest], source)
        os.replace(bundle, name, dst_dir_fd=fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repository", required=True)
    parser.add_argument("--revision", type=int, required=True)
    parser.add_argument("--expires-unix", type=int, required=True)
    parser.add_argument("--key", type=Path, required=True, help="publisher's Ed25519 PEM key")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("packages", type=Path, nargs="+")
    try:
        build(parser.parse_args())
    except (OSError, EOFError, ValueError, TypeError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"rack-catalog: {error}\n")


if __name__ == "__main__":
    main()
