#!/usr/bin/env python3
"""Generate a CycloneDX 1.5 JSON SBOM of the Cargo dependencies HATOS builds.

Snyk does not scan Cargo.lock directly (`snyk test` has no Cargo support), and
`snyk sbom test` needs purl-identified components. This script asks Cargo for
the resolved dependency graph of the workspace for each build target HATOS
ships (`cargo metadata --filter-platform`), then maps every crates.io package
in that graph to a `pkg:cargo/<name>@<version>` component. Lockfile-only
entries that no build reaches are left out, so the report matches what is
compiled rather than everything Cargo.lock happens to record.

Only the Python standard library is used. Cargo must be on PATH, and the
lockfile must be up to date (`--locked`).
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path
from urllib.parse import quote

CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"

# Targets HATOS compiles for: host tools, the guest userspace, and the bare-metal kernel.
DEFAULT_TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-musl",
    "aarch64-unknown-none-softfloat",
)


def resolved_packages(manifest: Path, target: str) -> tuple[list[dict], list[str]]:
    """Return the packages Cargo resolves for `target`, plus non-crates.io sources found."""
    proc = subprocess.run(
        [
            "cargo",
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--manifest-path",
            str(manifest),
            "--filter-platform",
            target,
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    metadata = json.loads(proc.stdout)
    by_id = {package["id"]: package for package in metadata["packages"]}
    reachable = {node["id"] for node in metadata["resolve"]["nodes"]}
    packages: list[dict] = []
    foreign: list[str] = []
    for package_id in sorted(reachable):
        package = by_id[package_id]
        source = package.get("source")
        if source is None:
            continue  # first-party workspace member
        if source != CRATES_IO:
            foreign.append(f"{package['name']} {package['version']} ({source})")
            continue
        packages.append(package)
    return packages, foreign


def component_for(package: dict) -> dict:
    name = package["name"]
    version = package["version"]
    purl = f"pkg:cargo/{quote(name, safe='')}@{quote(version, safe='')}"
    return {
        "type": "library",
        "bom-ref": purl,
        "name": name,
        "version": version,
        "purl": purl,
        "scope": "required",
    }


def build_sbom(manifest: Path, targets: tuple[str, ...], root_name: str, root_version: str) -> tuple[dict, list[str]]:
    components: dict[str, dict] = {}
    foreign: list[str] = []
    for target in targets:
        packages, unmapped = resolved_packages(manifest, target)
        foreign.extend(unmapped)
        for package in packages:
            component = component_for(package)
            components.setdefault(component["purl"], component)
    sbom = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "component": {
                "type": "application",
                "bom-ref": f"pkg:generic/{quote(root_name, safe='')}@{quote(root_version, safe='')}",
                "name": root_name,
                "version": root_version,
            }
        },
        "components": [components[purl] for purl in sorted(components)],
    }
    return sbom, sorted(set(foreign))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--manifest-path", default="Cargo.toml", type=Path, help="Workspace Cargo.toml")
    parser.add_argument("--output", required=True, type=Path, help="Where to write the SBOM JSON")
    parser.add_argument("--target", action="append", dest="targets", help="Build target (repeatable)")
    parser.add_argument("--name", default="hatos", help="Root component name")
    parser.add_argument("--version", default="0.1.0", help="Root component version")
    args = parser.parse_args()

    targets = tuple(args.targets) if args.targets else DEFAULT_TARGETS
    sbom, foreign = build_sbom(args.manifest_path, targets, args.name, args.version)
    if foreign:
        # Fail closed: a dependency Snyk cannot identify must not pass silently.
        print("snyk-cargo-sbom: non-crates.io sources cannot be mapped to purls:", file=sys.stderr)
        for entry in foreign:
            print(f"  {entry}", file=sys.stderr)
        return 1
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(sbom, indent=2) + "\n", encoding="utf-8")
    print(f"snyk-cargo-sbom: wrote {len(sbom['components'])} components for {len(targets)} targets to {args.output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
