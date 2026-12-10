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


def scan_manifest(
    manifest_path: Path,
    target: str | None = None,
    features: list[str] | None = None,
) -> dict[str, str]:
    """Run cargo-geiger for a single crate manifest and return parsed root metrics."""
    env = os.environ.copy()
    if target:
        env["CARGO_BUILD_TARGET"] = target
    cmd = [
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
    ]
    if features:
        cmd.extend(["--features", ",".join(features)])
    proc = subprocess.run(
        cmd,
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


REF_RE = re.compile(r"^[0-9A-Za-z_./-]+$")


def changed_userspace_manifests(root: Path, base_ref: str) -> list[Path]:
    """Return userspace crate manifests touched since base_ref, or hatos-init as baseline."""
    if base_ref.startswith("-") or ".." in base_ref or not REF_RE.fullmatch(base_ref):
        raise ValueError(f"invalid base ref: {base_ref!r}")
    proc = subprocess.run(
        [
            "git",
            "-C",
            str(root),
            "diff",
            "--name-only",
            "--end-of-options",
            f"{base_ref}...HEAD",
            "--",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"git diff failed for {base_ref}...HEAD: {proc.stderr.strip()}")
    crates: set[Path] = set()
    for rel in proc.stdout.splitlines():
        parts = Path(rel).parts
        if len(parts) >= 2 and parts[0] == "crates":
            manifest = root / "crates" / parts[1] / "Cargo.toml"
            if manifest.is_file():
                crates.add(manifest)
    if not crates:
        return [root / "crates" / "hatos-init" / "Cargo.toml"]
    return sorted(crates)


def collect_reports(root: Path, pr_base: str | None = None) -> list[tuple[str, dict[str, str]]]:
    """Scan userspace (all, or PR-changed + baseline) and all kernel crates under root."""
    reports: list[tuple[str, dict[str, str]]] = []
    if pr_base is not None:
        userspace_manifests = changed_userspace_manifests(root, pr_base)
    else:
        userspace_manifests = [
            Path(manifest) for manifest in sorted(glob.glob(str(root / "crates/*/Cargo.toml")))
        ]
    for manifest in userspace_manifests:
        reports.append(("userspace", scan_manifest(manifest)))
    for manifest_str in sorted(glob.glob(str(root / "kernel/crates/*/Cargo.toml"))):
        manifest = Path(manifest_str)
        if manifest.parent.name == "hatos-kernel":
            reports.append(
                (
                    "kernel (aarch64)",
                    scan_manifest(
                        manifest,
                        target="aarch64-unknown-none-softfloat",
                        features=["x86-uefi"],
                    ),
                )
            )
            x86_row = scan_manifest(
                manifest,
                target="x86_64-unknown-uefi",
                features=["x86-uefi"],
            )
            x86_row["crate"] = "hatos-kernel-x86"
            reports.append(("kernel (x86_64-uefi)", x86_row))
        elif manifest.parent.name == "hatos-boot-uefi":
            reports.append(
                (
                    "kernel (x86_64-uefi)",
                    scan_manifest(manifest, target="x86_64-unknown-uefi", features=["x86-uefi"]),
                )
            )
        else:
            reports.append(
                ("kernel", scan_manifest(manifest, target="aarch64-unknown-none-softfloat"))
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
        "--pr-base",
        default=None,
        help="Optional git base ref/SHA; scans changed crates/* (or hatos-init) plus all kernel crates.",
    )
    parser.add_argument(
        "--summary-file",
        type=Path,
        default=None,
        help="Optional path (e.g. $GITHUB_STEP_SUMMARY) to append the Markdown table.",
    )
    args = parser.parse_args(argv)

    root = Path(__file__).resolve().parent.parent
    reports = collect_reports(root, pr_base=args.pr_base)
    markdown = format_markdown(reports)
    sys.stdout.write(markdown)
    if args.summary_file is not None:
        with args.summary_file.open("a", encoding="utf-8") as handle:
            handle.write(markdown)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
