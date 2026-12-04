#!/usr/bin/env python3
"""Stage a standalone Raspberry Pi 3 B FAT32 boot directory (no UART chainloader required)."""
from __future__ import annotations

import argparse
from pathlib import Path
import shutil

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_TARGET = "graphical.target"


def stage_sd_boot(
    boot_dir: Path,
    *,
    target: str = DEFAULT_TARGET,
    cmdline_extra: str = "",
) -> None:
    kernel_src = ROOT / "build/rust-kernel/Image-slim"
    initrd_src = ROOT / "build/rust-kernel/initramfs.cpio"
    if not kernel_src.is_file():
        raise FileNotFoundError(
            f"Missing {kernel_src}; run `just build-rust-kernel-slim` first"
        )
    if not initrd_src.is_file():
        raise FileNotFoundError(
            f"Missing {initrd_src}; run `just build-rust-kernel` first"
        )

    boot_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(kernel_src, boot_dir / "kernel8.img")
    shutil.copy2(initrd_src, boot_dir / "initramfs.cpio")

    config_txt = (
        "arm_64bit=1\n"
        "enable_uart=1\n"
        "dtoverlay=disable-bt\n"
        "kernel=kernel8.img\n"
        "initramfs initramfs.cpio followkernel\n"
        "hdmi_force_hotplug=1\n"
    )
    (boot_dir / "config.txt").write_text(config_txt, encoding="utf-8")

    console = "tty1" if target == DEFAULT_TARGET else "ttyAMA0,115200"
    cmdline_parts = [
        f"console={console}",
        "console=ttyAMA0,115200",
        "rdinit=/init",
        f"hatos.target={target}",
    ]
    if target == "console.target":
        cmdline_parts = [
            "console=ttyAMA0,115200",
            "rdinit=/init",
            f"hatos.target={target}",
        ]
    if cmdline_extra.strip():
        cmdline_parts.extend(cmdline_extra.strip().split())
    (boot_dir / "cmdline.txt").write_text(" ".join(cmdline_parts) + "\n", encoding="utf-8")

    print(
        f"Staged standalone Pi 3 B boot files in {boot_dir}:\n"
        f"  kernel8.img     ({(boot_dir / 'kernel8.img').stat().st_size // 1024} KiB)\n"
        f"  initramfs.cpio  ({(boot_dir / 'initramfs.cpio').stat().st_size // 1024} KiB)\n"
        f"  config.txt\n"
        f"  cmdline.txt     ({(boot_dir / 'cmdline.txt').read_text(encoding='utf-8').strip()})\n"
        f"Copy the Raspberry Pi firmware files (bootcode.bin, start.elf, fixup.dat,\n"
        f"bcm2710-rpi-3-b.dtb, overlays/disable-bt.dtbo) alongside these onto a FAT32 SD card."
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--boot-dir",
        type=Path,
        default=ROOT / "build/pi3-sd",
        help="Destination FAT32 boot directory or staging directory (default: build/pi3-sd)",
    )
    parser.add_argument(
        "--target",
        choices=("console.target", "multi-user.target", DEFAULT_TARGET),
        default=DEFAULT_TARGET,
        help=f"Default systemd-style HATOS boot target (default: {DEFAULT_TARGET})",
    )
    parser.add_argument(
        "--cmdline-extra",
        default="",
        help="Extra kernel cmdline arguments appended to cmdline.txt",
    )
    args = parser.parse_args()
    stage_sd_boot(args.boot_dir, target=args.target, cmdline_extra=args.cmdline_extra)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
