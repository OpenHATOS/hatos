#!/usr/bin/env python3
"""Build the ext4 SD root manifest from the complete guest build manifest."""

import argparse
from pathlib import Path


def root_manifest(full_manifest: Path, config: Path) -> str:
    lines = [
        "dir /usr 755 0 0",
        "dir /usr/bin 755 0 0",
        "dir /sbin 755 0 0",
        "dir /usr/local 755 0 0",
        "dir /usr/share 755 0 0",
        "dir /usr/share/hatos 755 0 0",
        "dir /usr/share/hatos/apps 755 0 0",
        "dir /usr/share/applications 755 0 0",
        "dir /boot 755 0 0",
        "dir /data 755 0 0",
        "dir /home 755 0 0",
        "dir /var 755 0 0",
        "dir /opt 755 0 0",
        "dir /opt/rust 755 0 0",
        "slink /bin usr/bin 777 0 0",
        "slink /sbin/init ../usr/bin/hatos-init 777 0 0",
        "slink /root home/root 777 0 0",
    ]
    for raw_line in full_manifest.read_text().splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        kind, path, *fields = line.split()
        if path in ("/bin", "/sysroot", "/usr/share", "/usr/share/applications"):
            continue
        if path == "/init":
            path = "/usr/bin/hatos-init"
        elif path.startswith("/bin/"):
            path = "/usr" + path
        if path == "/etc/resolv.conf":
            kind, fields = "slink", ["../run/hatos/resolv.conf", "777", "0", "0"]
        lines.append(" ".join((kind, path, *fields)))
    lines.extend([
        "dir /etc/local 755 0 0",
        f"file /etc/fstab {config / 'fstab'} 644 0 0",
        f"file /usr/share/hatos/data-layout {config / 'data-layout'} 644 0 0",
    ])
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", choices=("rust", "linux"))
    parser.add_argument("--input", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    build = root / "build"
    out = build / "rust-kernel/rootfs.list" if args.kernel == "rust" else build / "linux-qemu/rootfs.list"
    source = args.input or build / "initramfs.list"
    (args.output or out).write_text(root_manifest(source, root / "config"))


if __name__ == "__main__":
    main()
