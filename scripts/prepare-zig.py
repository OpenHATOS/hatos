#!/usr/bin/env python3
"""Cache a verified Zig toolchain for compiling guest C dependencies."""
import hashlib
from pathlib import Path
import platform
import shutil
import tarfile
import tempfile
import urllib.request

VERSION = '0.15.2'
CHECKSUMS = {
    'x86_64': '02aa270f183da276e5b5920b1dac44a63f1a49e55050ebde3aecc9eb82f93239',
    'aarch64': '958ed7d1e00d0ea76590d27666efbf7a932281b3d7ba0c6b01b0ff26498f667f',
}

machine = platform.machine()
if platform.system() != 'Linux' or machine not in CHECKSUMS:
    raise SystemExit('Set HATOS_ZIG to a Zig executable on this host')

name = f'zig-{machine}-linux-{VERSION}'
cache = Path(__file__).resolve().parent.parent / 'build' / 'toolchains'
toolchain = cache / name
if not (toolchain / 'zig').is_file():
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=cache) as directory:
        temp = Path(directory)
        archive = temp / f'{name}.tar.xz'
        url = f'https://ziglang.org/download/{VERSION}/{archive.name}'
        with urllib.request.urlopen(url, timeout=60) as stream, archive.open('wb') as output:
            shutil.copyfileobj(stream, output)
        with archive.open('rb') as source:
            digest = hashlib.file_digest(source, 'sha256').hexdigest()
        if digest != CHECKSUMS[machine]:
            raise SystemExit(f'Unexpected checksum for {archive.name}')
        with tarfile.open(archive) as source:
            source.extractall(temp, filter='data')
        (temp / name).rename(toolchain)

print(toolchain / 'zig')
