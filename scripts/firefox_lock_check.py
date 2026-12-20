#!/usr/bin/env python3
"""Check that every archive pinned in config/firefox/packages.lock is still served (issue #513).

Alpine replaces a package build with a later build and stops serving the old archive, so a
lock that built when it was written can stop building. This script sends an HTTP HEAD request
for each pinned archive, at REPOSITORY/x86_64/NAME-VERSION.apk, and reports every archive that
does not answer 2xx after redirects. It exits 1 when an archive is missing (404), answers with
another status, or cannot be reached, and 0 when all are served.

It needs network access, so it is not part of `just check`; run it with `just firefox-lock-check`.
The unit tests in tests/test_firefox_lock_check.py mock the HTTP layer and make no requests.

Only the standard library is used. The lock is read and never written.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
import sys
import urllib.error
import urllib.request


ARCH = "x86_64"
DEFAULT_LOCK = Path("config/firefox/packages.lock")
TIMEOUT_SECONDS = 30.0
WORKERS = 8


class LockCheckError(ValueError):
    """The lock cannot be read as a list of pinned archives."""


@dataclass(frozen=True)
class Archive:
    name: str
    version: str
    url: str


@dataclass(frozen=True)
class Result:
    archive: Archive
    status: int | None  # None when the request failed before a status arrived
    detail: str = ""

    @property
    def served(self):
        return self.status is not None and 200 <= self.status < 300


def parse_archives(text):
    """Return one Archive per `package NAME VERSION REPOSITORY DIGEST LICENCE` record."""
    archives = []
    for number, line in enumerate(text.splitlines(), 1):
        if not line.startswith("package "):
            continue
        fields = line.split()
        if len(fields) < 6:
            raise LockCheckError(f"packages.lock line {number}: expected a package record")
        _, name, version, repository = fields[:4]
        url = f"{repository.rstrip('/')}/{ARCH}/{name}-{version}.apk"
        archives.append(Archive(name, version, url))
    if not archives:
        # An empty lock would otherwise pass the check without testing anything.
        raise LockCheckError("packages.lock has no package records")
    return archives


def head_status(url, timeout=TIMEOUT_SECONDS):
    """Return the HTTP status of a HEAD request for url. Transport failures raise OSError."""
    request = urllib.request.Request(url, method="HEAD")
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status
    except urllib.error.HTTPError as error:
        # Close the error response: an unclosed one warns when it is garbage collected.
        with error:
            return error.code


def check_archives(archives, head):
    """Ask head(url) for the status of each archive. Results keep the lock's order."""
    def probe(archive):
        try:
            return Result(archive, head(archive.url))
        except OSError as error:
            # urllib wraps connection failures in URLError, which keeps the cause in .reason.
            return Result(archive, None, str(getattr(error, "reason", error)))

    with ThreadPoolExecutor(max_workers=WORKERS) as pool:
        return list(pool.map(probe, archives))


def describe(result):
    if result.status == 404:
        return f"MISSING (404): {result.archive.name} {result.archive.version}"
    if result.status is None:
        return f"UNCHECKED ({result.detail}): {result.archive.name} {result.archive.version}"
    return f"HTTP {result.status}: {result.archive.name} {result.archive.version}"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--lock", type=Path, default=DEFAULT_LOCK)
    parser.add_argument("--timeout", type=float, default=TIMEOUT_SECONDS,
                        help="seconds to wait for each request")
    args = parser.parse_args(argv)
    try:
        archives = parse_archives(args.lock.read_text())
    except (OSError, LockCheckError) as error:
        print(f"firefox lock check: {error}", file=sys.stderr)
        return 1
    results = check_archives(archives, head=lambda url: head_status(url, args.timeout))
    failed = [result for result in results if not result.served]
    for result in failed:
        print(describe(result), file=sys.stderr)
        print(f"  {result.archive.url}", file=sys.stderr)
    print(f"firefox lock check: {len(results)} pinned archives, {len(failed)} not served "
          f"({args.lock.name})")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
