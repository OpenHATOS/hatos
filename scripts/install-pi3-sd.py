#!/usr/bin/env python3
"""Stage boot files for the Raspberry Pi 3 B."""
from __future__ import annotations

import argparse
from pathlib import Path
import re
import shutil

from hatos_launch import FIXTURE_FLAGS

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_TARGET = "graphical.target"


def stage_sd_boot(
    boot_dir: Path,
    *,
    target: str = DEFAULT_TARGET,
    cmdline_extra: str = "",
    variant: str = "standalone",
    generation: str | None = None,
) -> None:
    extra = cmdline_extra.split()
    if any(arg.partition("=")[0] in FIXTURE_FLAGS for arg in extra):
        raise ValueError("checkpoint and disposable VM flags are reserved for disposable QEMU tests")
    rust = ROOT / "build/rust-kernel"
    kernel_path = {
        "standalone": "Image-slim",
        "sdroot": "Image",
        "uartboot": "uartboot.img",
        "hatos-boot": "hatos-boot.img",
    }
    kernel_src = rust / kernel_path[variant]
    if not kernel_src.is_file():
        raise FileNotFoundError(f"Missing {kernel_src}. Build the selected boot variant first.")
    initrd_src = rust / "initramfs.cpio"
    needs_initrd = variant == "standalone"
    if needs_initrd and not initrd_src.is_file():
        raise FileNotFoundError(f"Missing {initrd_src}. Run just build-rust-kernel first.")
    needs_generation = variant in ("sdroot", "uartboot")
    if needs_generation and (generation is None or not re.fullmatch("[0-9a-f]{32}", generation)):
        raise ValueError("The SD boot variant needs its kernel build generation")

    boot_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(kernel_src, boot_dir / "kernel8.img")
    if needs_initrd:
        shutil.copy2(initrd_src, boot_dir / "initramfs.cpio")

    config_txt = (
        "arm_64bit=1\n"
        "enable_uart=1\n"
        "dtoverlay=disable-bt\n"
        "kernel=kernel8.img\n"
        + ("initramfs initramfs.cpio followkernel\n" if needs_initrd else "")
        + "hdmi_force_hotplug=1\n"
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
    if variant == "sdroot":
        cmdline_parts.extend(("hatos.root=LABEL=hatos-root", f"hatos.generation={generation}"))
    cmdline_parts.extend(extra)
    (boot_dir / "cmdline.txt").write_text(" ".join(cmdline_parts) + "\n", encoding="utf-8")

    print(f"Staged {variant} Pi 3 B boot files in {boot_dir}")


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
    parser.add_argument(
        "--variant",
        choices=("standalone", "sdroot", "uartboot", "hatos-boot"),
        default="standalone",
    )
    parser.add_argument("--generation", type=Path, help="File holding the SD kernel generation")
    args = parser.parse_args()
    generation = args.generation.read_text().strip() if args.generation else None
    stage_sd_boot(args.boot_dir, target=args.target, cmdline_extra=args.cmdline_extra,
                  variant=args.variant, generation=generation)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
