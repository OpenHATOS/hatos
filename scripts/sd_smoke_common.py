"""Build throwaway HATOS SD boot fixtures for the kernel smokes."""

from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parent.parent
BUILD = ROOT / "build"
DATA_MOUNTS = ("/data", "/home", "/var", "/usr/local", "/etc/local")


def make_image(
    fixture: Path,
    bootable: bool,
    generation: str,
    data_label: str | None = None,
    *,
    extra_root_entries: tuple[str, ...] = (),
) -> Path:
    marker = fixture / "generation"
    marker.write_text(f"{generation}\n")
    manifest = fixture / "root.list"
    lines = ["dir /etc 755 0 0"]
    if bootable:
        lines = ["dir /sbin 755 0 0"]
        for line in (BUILD / "initramfs.list").read_text().splitlines():
            if line.startswith("file /init "):
                line = line.replace("file /init ", "file /sbin/init ", 1)
            if line.startswith("file /etc/resolv.conf "):
                line = "slink /etc/resolv.conf ../run/hatos/resolv.conf 777 0 0"
            lines.append(line)
        lines.extend(
            f"dir {path} 755 0 0"
            for path in [
                "/boot", "/usr", *DATA_MOUNTS, "/usr/share", "/usr/share/hatos",
            ]
        )
        lines.extend([
            "slink /root home/root 777 0 0",
            f"file /etc/fstab {ROOT / 'config/fstab'} 644 0 0",
            f"file /usr/share/hatos/data-layout {ROOT / 'config/data-layout'} 644 0 0",
        ])
    lines.extend(extra_root_entries)
    lines.append(f"file /etc/generation {marker} 644 0 0")
    manifest.write_text("\n".join(lines) + "\n")
    image = fixture / "card.img"
    build_args = [
        "cargo", "run", "--locked", "-p", "hatos-image", "--", "build",
        "--image", image, "--rootfs-list", manifest, "--data-layout", "config/data-layout",
        "--boot", f"generation={marker}",
    ]
    if data_label is not None:
        build_args.extend(["--data-label", data_label])
    subprocess.run(build_args, cwd=ROOT, check=True)
    return image
