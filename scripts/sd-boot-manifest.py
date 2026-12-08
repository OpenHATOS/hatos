#!/usr/bin/env python3
"""Derive the SD boot and recovery manifest from the full guest manifest."""

import argparse
from pathlib import Path


BOOT_PATHS = {
    "/init",
    "/bin",
    "/bin/brush",
    "/bin/coreutils",
    "/bin/hatos-console",
    "/bin/hatos-mount",
    "/bin/hatos-shell",
    "/bin/hatosctl",
    "/dev",
    "/dev/console",
    "/etc",
    "/etc/hatos",
    "/etc/hatos/licenses",
    "/etc/hatos/licenses/brush.txt",
    "/etc/hatos/licenses/coreutils.txt",
    "/etc/hatos/units",
    "/proc",
    "/run",
    "/sys",
    "/sysroot",
    "/tmp",
}
FIRMWARE_ROOTS = {"/lib", "/lib/firmware", "/lib/firmware/brcm"}
RECOVERY_UNITS = ("console.target", "console.service")


def boot_manifest(full_manifest: Path, units: Path) -> str:
    entries = {}
    for raw_line in full_manifest.read_text().splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        kind, path, *fields = line.split()
        if (
            path in BOOT_PATHS
            or path in FIRMWARE_ROOTS
            or path.startswith("/lib/firmware/brcm/")
            or (kind == "slink" and path.startswith("/bin/") and fields[0] == "coreutils")
        ):
            entries[path] = line

    missing = BOOT_PATHS - entries.keys()
    if missing:
        raise ValueError(f"Full guest manifest is missing boot entries: {', '.join(sorted(missing))}")
    for name in RECOVERY_UNITS:
        source = units / name
        if not source.is_file():
            raise FileNotFoundError(source)
        path = f"/etc/hatos/units/{name}"
        entries[path] = f"file {path} {source} 644 0 0"
    return "\n".join(entries.values()) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", choices=("rust", "linux"))
    parser.add_argument("--input", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    build = root / "build"
    output = build / "rust-kernel" if args.kernel == "rust" else build / "linux-qemu"
    source = args.input or build / "initramfs.list"
    manifest = boot_manifest(source, root / "config/units-initramfs")
    (args.output or output / "initramfs-boot.list").write_text(manifest)


if __name__ == "__main__":
    main()
