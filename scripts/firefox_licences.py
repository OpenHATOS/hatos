#!/usr/bin/env python3
"""Write one licence file per package in config/firefox/packages.lock (specs/001-firefox-on-hatos, T097, FR-026).

It also writes config/licenses/firefox-packages.spdx, the one-line record per package that the
payload gate compares with the lock (FR-026).

For each `package` record the file config/licenses/firefox/NAME-VERSION.txt holds:

1. a header with the package, its version, its APK source and SHA-256, and its SPDX expression
   from the lock;
2. the standard SPDX text of each licence the expression names, from config/licenses/spdx/.

The Alpine APKs in the lock carry no licence file and no upstream copyright notice (checked
on every archive, see issue #535). So the file says so, and it does not invent them. A
licence with no SPDX text (for example the non-SPDX word `custom`) is marked as missing.

The build copies every file into the package at share/licenses/firefox-packages/, and the
payload gate (scripts/firefox_payload_check.py) refuses a payload that lacks one of them.

Run from the repository root after changing packages.lock or the SPDX texts:

  python3 scripts/firefox_licences.py

The output is deterministic: packages are written in lock order and identifiers in
expression order. Only the standard library is used.
"""
import argparse
from pathlib import Path
import sys


# The GitHub issue that tracks the upstream copyright notices and the missing licence texts.
TRACKING_ISSUE = "#535"
OPERATORS = {"AND", "OR", "WITH"}
DEFAULT_LOCK = Path("config/firefox/packages.lock")
DEFAULT_SPDX = Path("config/licenses/spdx")
DEFAULT_OUTPUT = Path("config/licenses/firefox")
DEFAULT_RECORDS = Path("config/licenses/firefox-packages.spdx")
RECORDS_HEADER = [
    "# Licence records for the Firefox payload (specs/001-firefox-on-hatos, FR-026, T045).",
    "# One line per package in config/firefox/packages.lock: NAME VERSION SPDX-EXPRESSION.",
    "# Written by scripts/firefox_licences.py (just firefox-licences) from the lock. Do not edit by hand.",
    "# The build fails if a locked package has no matching line. The per-package licence files are",
    "# config/licenses/firefox/ (T097); they hold the standard SPDX texts, not the upstream notices",
    f"# (issue {TRACKING_ISSUE}).",
]


def lock_packages(lock):
    """Return (name, version, url, digest, expression) for each package record, in lock order."""
    packages = []
    for line in lock.read_text().splitlines():
        if line.startswith("package "):
            _, name, version, url, digest, expression = line.split(None, 5)
            packages.append((name, version, url, digest, expression))
    return packages


def identifiers(expression):
    """Return the licence identifiers of an SPDX expression, in order, without duplicates."""
    names = []
    for token in expression.replace("(", " ").replace(")", " ").split():
        if token not in OPERATORS and token not in names:
            names.append(token)
    return names


def render(name, version, url, digest, expression, spdx_dir):
    """Return the licence file for one package."""
    lines = [
        f"HATOS licence file for {name} {version}",
        f"Source: {url}/x86_64/{name}-{version}.apk (SHA-256 {digest})",
        f"Licence (config/firefox/packages.lock): {expression}",
        "",
        "This file holds the standard SPDX text of each licence the expression names. The",
        "Alpine APK for this package ships no licence file and no upstream copyright notice,",
        "and this file does not add them. Where a text below carries a placeholder such as",
        f"'<year> <copyright holders>', the notice is missing. Tracked in issue {TRACKING_ISSUE}.",
    ]
    for identifier in identifiers(expression):
        lines.append("")
        lines.append("=" * 72)
        lines.append(f"Licence: {identifier}")
        lines.append("=" * 72)
        text = spdx_dir / f"{identifier}.txt"
        if text.is_file():
            lines.append(text.read_text().rstrip("\n"))
        else:
            lines.append(f"No standard SPDX text exists for '{identifier}'. The upstream licence "
                         f"text is missing; see issue {TRACKING_ISSUE}.")
    return "\n".join(lines) + "\n"


def file_name(name, version):
    return f"{name}-{version}.txt"


def write_records(lock, output):
    """Write the one-line licence records for the lock, in lock order."""
    lines = list(RECORDS_HEADER)
    lines.extend(f"{name} {version} {expression}"
                 for name, version, _url, _digest, expression in lock_packages(lock))
    output.write_text("\n".join(lines) + "\n")


def build(lock, spdx_dir, output):
    packages = lock_packages(lock)
    if not packages:
        raise ValueError(f"{lock} has no package records")
    output.mkdir(parents=True, exist_ok=True)
    expected = set()
    for name, version, url, digest, expression in packages:
        expected.add(file_name(name, version))
        (output / file_name(name, version)).write_text(
            render(name, version, url, digest, expression, spdx_dir))
    for stale in output.glob("*.txt"):
        if stale.name not in expected:
            stale.unlink()
    return len(packages)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--lock", type=Path, default=DEFAULT_LOCK)
    parser.add_argument("--spdx", type=Path, default=DEFAULT_SPDX)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--records", type=Path, default=DEFAULT_RECORDS)
    args = parser.parse_args(argv)
    count = build(args.lock, args.spdx, args.output)
    write_records(args.lock, args.records)
    print(f"firefox_licences: wrote {count} licence files to {args.output} and {args.records}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
