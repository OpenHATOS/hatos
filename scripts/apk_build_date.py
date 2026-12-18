#!/usr/bin/env python3
"""Print the build date of an Alpine APK: its `.PKGINFO` `builddate`, in Unix seconds.

The Firefox package records this date as `origin.built` (specs/001-firefox-on-hatos, T099), so
the package reports the date of the Alpine release it was built from. The date comes from the
pinned archive, which the build checks against its SHA-256 before this runs.

An APK is three concatenated gzip members: a signature, a control segment that holds
`.PKGINFO`, and the data. Only the first two are read; the data segment is never decompressed.
"""
import io
import re
import sys
import tarfile
import zlib


BUILDDATE = re.compile(r"builddate\s*=\s*(\S+)\s*$")
MAX_UNIX = 253_402_300_799


def build_date(pkginfo):
    """Return the one `builddate` value in `.PKGINFO` text, as an integer; raise ValueError otherwise."""
    values = [match.group(1) for line in pkginfo.splitlines()
              if (match := BUILDDATE.match(line))]
    if not values:
        raise ValueError("no builddate in .PKGINFO")
    if len(values) > 1:
        raise ValueError("more than one builddate in .PKGINFO")
    if not re.fullmatch(r"[1-9][0-9]*", values[0]):
        raise ValueError("builddate is not a positive integer")
    value = int(values[0])
    if value > MAX_UNIX:
        raise ValueError("builddate is out of range")
    return value


def gzip_segment(apk, path):
    """Decompress the gzip member at the file position and leave the position after it."""
    start = apk.tell()
    decoder = zlib.decompressobj(16 + zlib.MAX_WBITS)
    output = bytearray()
    fed = 0
    while not decoder.eof:
        chunk = apk.read(64 * 1024)
        if not chunk:
            raise ValueError(f"{path}: no control segment after the signature")
        fed += len(chunk)
        output += decoder.decompress(chunk)
    apk.seek(start + fed - len(decoder.unused_data))
    return bytes(output)


def read_pkginfo(path):
    """Return the text of `.PKGINFO`, read from the control segment of the APK at `path`."""
    try:
        with open(path, "rb") as apk:
            gzip_segment(apk, path)
            control = gzip_segment(apk, path)
    except zlib.error as error:
        raise ValueError(f"{path} is not an APK: {error}") from error
    except OSError as error:
        raise ValueError(f"cannot read {path}: {error}") from error
    with tarfile.open(fileobj=io.BytesIO(control), mode="r:") as archive:
        try:
            member = archive.getmember(".PKGINFO")
        except KeyError as error:
            raise ValueError(f"{path}: no .PKGINFO in the control segment") from error
        return archive.extractfile(member).read().decode("utf-8", errors="strict")


def main(argv):
    if len(argv) != 2:
        print("usage: apk_build_date.py PACKAGE.apk", file=sys.stderr)
        return 2
    try:
        print(build_date(read_pkginfo(argv[1])))
    except (UnicodeDecodeError, ValueError) as error:
        print(f"apk_build_date: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
