#!/usr/bin/env python3
"""Verify the live Rust mount namespace in a drive-less QEMU guest."""

from pathlib import Path
import subprocess
import sys
import tempfile

from rust_smoke_common import ROOT, read_until, spawn_qemu_console


def main() -> None:
    build = ROOT / "build"
    fixtures = build / "fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="rust-mounts-", dir=fixtures) as directory:
        out = Path(directory)
        fixture = out / "mount-check"
        subprocess.run(
            [
                "rustc", "--edition=2024", "--target=aarch64-unknown-linux-musl",
                "-C", "linker=aarch64-linux-gnu-gcc", "-C", "opt-level=s",
                "-o", fixture, ROOT / "tests/rust-mount-namespace.rs",
            ],
            check=True,
        )
        manifest = out / "initramfs.list"
        entries = (build / "initramfs.list").read_text()
        manifest.write_text(f"{entries}file /bin/mount-check {fixture} 755 0 0\n")
        archive = out / "initramfs.cpio"
        subprocess.run(
            [sys.executable, ROOT / "scripts/pack-initramfs.py", manifest, archive],
            check=True,
        )
        guest, log = spawn_qemu_console(
            image=build / "rust-kernel/Image-slim",
            initrd=archive,
            extra_cmdline="hatos.disposable_vm=1",
        )
        try:
            read_until(guest, log, b"hatos> ", timeout=35)
            assert guest.stdin is not None
            guest.stdin.write(b"/bin/mount-check --disposable-vm\n")
            guest.stdin.flush()
            read_until(guest, log, b"PIVOT ROOT PASS", timeout=20)
            if b"MOUNT SEMANTICS PASS" not in log:
                raise RuntimeError("Guest did not finish the mount semantics checks")
        finally:
            guest.terminate()
            try:
                guest.wait(timeout=5)
            except subprocess.TimeoutExpired:
                guest.kill()
                guest.wait()
            (build / "rust-mount-smoke.log").write_bytes(log)
    print("PASS: Rust mount lifetimes, restrictions, mountinfo and root pivot")


if __name__ == "__main__":
    main()
