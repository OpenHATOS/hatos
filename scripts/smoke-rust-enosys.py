#!/usr/bin/env python3
"""Verify 1,000 repeated unimplemented syscalls return ENOSYS with zero UART log lines."""
from __future__ import annotations

from pathlib import Path
import subprocess
import sys
import tempfile

from rust_smoke_common import ROOT, musl_linker, read_until, spawn_qemu_console

BURST_BEGIN = b"ENOSYS BURST BEGIN"
BURST_PASS = b"ENOSYS BURST PASS count=1000 nr=9999"
UNIMPLEMENTED_LOG_TOKEN = b"syscall: unimplemented"


def verify_no_unimplemented_syscall_spam(log: bytes) -> None:
    """Ensure the 1000-call ENOSYS burst succeeded with zero per-call UART log lines."""
    begin_idx = log.find(BURST_BEGIN)
    if begin_idx == -1:
        raise RuntimeError(f"Missing {BURST_BEGIN!r} marker in guest serial log")
    begin_line_end = log.find(b"\n", begin_idx)
    if begin_line_end == -1:
        raise RuntimeError("Missing newline after ENOSYS BURST BEGIN marker")
    pass_idx = log.find(BURST_PASS, begin_line_end + 1)
    if pass_idx == -1:
        raise RuntimeError(f"Missing {BURST_PASS!r} marker after {BURST_BEGIN!r}")

    between = log[begin_line_end + 1 : pass_idx]
    burst_spam = [
        line
        for line in between.splitlines()
        if UNIMPLEMENTED_LOG_TOKEN in line and b"nr=9999" in line
    ]
    if burst_spam:
        preview = b"\n".join(burst_spam[:5]).decode("utf-8", "replace")
        raise RuntimeError(
            f"Expected 0 unimplemented-syscall UART lines for nr=9999 during 1000-call burst, got {len(burst_spam)}: {preview}"
        )

    spam_count = log.count(UNIMPLEMENTED_LOG_TOKEN)
    if spam_count:
        raise RuntimeError(
            f"Found {spam_count} {UNIMPLEMENTED_LOG_TOKEN.decode()!r} UART log lines in serial output"
        )


def build_enosys_initrd(out: Path) -> Path:
    """Compile the ENOSYS burst fixture and pack a 3-entry disposable initramfs."""
    fixture = out / "unimplemented-syscall-check"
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
            ROOT / "tests/rust-unimplemented-syscall.rs",
        ],
        check=True,
    )
    manifest = out / "initramfs.list"
    manifest.write_text(
        "dir /dev 755 0 0\n"
        "nod /dev/console 600 0 0 c 5 1\n"
        f"file /init {fixture} 755 0 0\n"
    )
    archive = out / "initramfs.cpio"
    subprocess.run(
        [sys.executable, ROOT / "scripts/pack-initramfs.py", manifest, archive],
        check=True,
    )
    return archive


def main() -> None:
    build = ROOT / "build"
    fixtures = build / "fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="rust-enosys-", dir=fixtures) as directory:
        archive = build_enosys_initrd(Path(directory))
        guest, log = spawn_qemu_console(
            image=build / "rust-kernel/Image",
            initrd=archive,
            extra_cmdline="earlycon=pl011,mmio32,0x3f201000",
        )
        ok = False
        try:
            read_until(guest, log, BURST_PASS, timeout=30)
            verify_no_unimplemented_syscall_spam(bytes(log))
            ok = True
        finally:
            guest.terminate()
            try:
                guest.wait(timeout=5)
            except subprocess.TimeoutExpired:
                guest.kill()
                guest.wait()
            log_bytes = bytes(log)
            (build / "rust-enosys-smoke.log").write_bytes(log_bytes)
            if not ok:
                print(log_bytes.decode(errors="replace")[-6000:])
    print("PASS: Rust kernel 1000x unimplemented syscall ENOSYS verified with zero UART log lines")


if __name__ == "__main__":
    main()
