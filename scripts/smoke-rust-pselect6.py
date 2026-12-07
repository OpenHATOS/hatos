#!/usr/bin/env python3
"""Verify AArch64 Linux pselect6 (validation, fd sets, timeout writeback, atomic sigmask/EINTR) in QEMU."""
from __future__ import annotations

from pathlib import Path
import subprocess
import sys
import tempfile

from rust_smoke_common import ROOT, musl_linker, read_until, spawn_qemu_console

PASS_MARKER = b"PSELECT6 TEST PASS"


def build_pselect6_initrd(out: Path) -> Path:
    """Compile the pselect6 guest fixture and pack a 3-entry disposable initramfs."""
    fixture = out / "pselect6-check"
    subprocess.run(
        [
            "rustc",
            "--edition=2024",
            "--target=aarch64-unknown-linux-musl",
            "-C",
            f"linker={musl_linker()}",
            "-C",
            "opt-level=s",
            "-o",
            fixture,
            ROOT / "tests/rust-pselect6.rs",
        ],
        check=True,
    )
    manifest = out / "initramfs.list"
    manifest.write_text(
        "dir /dev 755 0 0\n"
        "nod /dev/console 600 0 0 c 5 1\n"
        f"file /init {fixture.name} 755 0 0\n"
    )
    archive = out / "initramfs.cpio"
    subprocess.run(
        [sys.executable, ROOT / "scripts/pack-initramfs.py", manifest, archive],
        cwd=out,
        check=True,
    )
    return archive


def main() -> None:
    build = ROOT / "build"
    fixtures = build / "fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="rust-pselect6-", dir=fixtures) as directory:
        archive = build_pselect6_initrd(Path(directory))
        guest, log = spawn_qemu_console(
            image=build / "rust-kernel/Image-slim",
            initrd=archive,
            extra_cmdline="earlycon=pl011,mmio32,0x3f201000",
        )
        ok = False
        try:
            read_until(guest, log, PASS_MARKER, timeout=30)
            ok = True
        finally:
            guest.terminate()
            try:
                guest.wait(timeout=5)
            except subprocess.TimeoutExpired:
                guest.kill()
                guest.wait()
            log_bytes = bytes(log)
            (build / "rust-pselect6-smoke.log").write_bytes(log_bytes)
            if not ok:
                print(log_bytes.decode(errors="replace")[-6000:])
    print("PASS: Rust kernel pselect6 validation, fd sets, timeout writeback, and atomic sigmask/EINTR verified")


if __name__ == "__main__":
    main()
