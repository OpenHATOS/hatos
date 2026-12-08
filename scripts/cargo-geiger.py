#!/usr/bin/env python3
"""Run cargo-geiger across userspace and kernel crates and summarize unsafe usage."""

from __future__ import annotations

import argparse
import glob
import os
import re
import subprocess
import sys
from pathlib import Path

ROW_RE = re.compile(
    r"^\s*(\d+/\d+)\s+(\d+/\d+)\s+(\d+/\d+)\s+(\d+/\d+)\s+(\d+/\d+)\s+(:?\)|[?!])\s+(\S+)"
)


def parse_root_row(stdout: str) -> dict[str, str] | None:
    """Extract the root crate's unsafe-usage metrics from cargo-geiger Ascii output."""
    for line in stdout.splitlines():
        if "|--" in line or "`--" in line:
            continue
        match = ROW_RE.match(line)
        if match:
            return {
                "functions": match.group(1),
                "expressions": match.group(2),
                "impls": match.group(3),
                "traits": match.group(4),
                "methods": match.group(5),
                "status": match.group(6),
                "crate": match.group(7),
            }
    return None


def scan_manifest(manifest_path: Path, target: str | None = None) -> dict[str, str]:
    """Run cargo-geiger for a single crate manifest and return parsed root metrics."""
    env = os.environ.copy()
    if target:
        env["CARGO_BUILD_TARGET"] = target
    proc = subprocess.run(
        [
            "cargo",
            "geiger",
            "--locked",
            "--color",
            "never",
            "--output-format",
            "Ascii",
            "--manifest-path",
            str(manifest_path.resolve()),
            "--quiet",
        ],
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )
    row = parse_root_row(proc.stdout)
    if row is None:
        detail = proc.stderr.strip() or proc.stdout.strip() or f"exit code {proc.returncode}"
        raise RuntimeError(f"cargo geiger failed for {manifest_path}: {detail}")
    return row


def collect_reports(root: Path) -> list[tuple[str, dict[str, str]]]:
    """Scan all userspace and kernel crates under root."""
    reports: list[tuple[str, dict[str, str]]] = []
    for manifest in sorted(glob.glob(str(root / "crates/*/Cargo.toml"))):
        reports.append(("userspace", scan_manifest(Path(manifest))))
    for manifest in sorted(glob.glob(str(root / "kernel/crates/*/Cargo.toml"))):
        reports.append(
            ("kernel", scan_manifest(Path(manifest), target="aarch64-unknown-none-softfloat"))
        )
    return reports


def format_markdown(reports: list[tuple[str, dict[str, str]]]) -> str:
    """Render collected cargo-geiger rows as a Markdown table."""
    lines = [
        "## cargo-geiger unsafe usage report",
        "",
        "| Scope | Crate | Status | Functions | Expressions | Impls | Traits | Methods |",
        "| --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for scope, row in reports:
        lines.append(
            f"| {scope} | `{row['crate']}` | `{row['status']}` | "
            f"{row['functions']} | {row['expressions']} | {row['impls']} | "
            f"{row['traits']} | {row['methods']} |"
        )
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--summary-file",
        type=Path,
        default=None,
        help="Optional path (e.g. $GITHUB_STEP_SUMMARY) to append the Markdown table.",
    )
    args = parser.parse_args(argv)

    root = Path(__file__).resolve().parent.parent
    reports = collect_reports(root)
    markdown = format_markdown(reports)
    sys.stdout.write(markdown)
    if args.summary_file is not None:
        with args.summary_file.open("a", encoding="utf-8") as handle:
            handle.write(markdown)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
