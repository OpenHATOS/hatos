"""Shared QEMU console and Pi 3 B SSH helpers for Rust-kernel smoke scripts."""
from __future__ import annotations

import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent


def musl_linker() -> str:
    """Return the AArch64 musl C linker, honoring Cargo's native-runner override."""
    return os.environ.get("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER") or "aarch64-linux-gnu-gcc"


def spawn_qemu_console(
    *,
    image: Path | None = None,
    initrd: Path | None = None,
    sdcard: Path | None = None,
    snapshot_sd: bool = True,
    no_reboot: bool = False,
    target: str = "console.target",
    extra_cmdline: str = "",
) -> tuple[subprocess.Popen[bytes], bytearray]:
    """Start headless QEMU raspi3b running the default Rust kernel to the selected target."""
    if image is None:
        image = ROOT / "build/rust-kernel/Image"
        initrd = initrd or image.with_name("initramfs.cpio")
    dtb = ROOT / "build/rust-kernel/qemu-raspi3b.dtb"
    if not image.is_file() or not dtb.is_file():
        raise RuntimeError(
            "Missing build/rust-kernel/Image or dtb; run just build-rust-kernel first"
        )
    bootargs = f"console=ttyAMA0,115200 rdinit=/init hatos.target={target}"
    if extra_cmdline:
        bootargs += f" {extra_cmdline}"
    fixture_args = ["-initrd", str(initrd)] if initrd is not None else []
    if sdcard is not None:
        storage = "snapshot=on" if snapshot_sd else "snapshot=off,cache=directsync"
        fixture_args.extend(["-drive", f"if=sd,format=raw,{storage},file={sdcard}"])
    if no_reboot:
        fixture_args.append("-no-reboot")
    proc = subprocess.Popen(
        [
            "qemu-system-aarch64",
            "-M",
            "raspi3b",
            "-m",
            "1G",
            "-smp",
            "4",
            "-kernel",
            str(image),
            "-dtb",
            str(dtb),
            *fixture_args,
            "-append",
            bootargs,
            "-display",
            "none",
            "-serial",
            "stdio",
            "-monitor",
            "none",
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    if proc.stdin is None or proc.stdout is None:
        raise RuntimeError("QEMU process pipes unavailable")
    return proc, bytearray()


def read_until(
    proc: subprocess.Popen[bytes],
    buf: bytearray,
    marker: bytes,
    timeout: float = 15.0,
    *,
    start: int = 0,
    failure: bytes | None = None,
) -> None:
    """Read from `proc.stdout` into `buf` until `marker` appears or `timeout` elapses."""
    if proc.stdout is None:
        raise RuntimeError("QEMU stdout pipe unavailable")
    deadline = time.monotonic() + timeout
    while buf.find(marker, start) == -1:
        if failure is not None and buf.find(failure, start) != -1:
            tail = buf[-500:].decode("utf-8", "replace")
            raise RuntimeError(f"Guest command failed while waiting for {marker!r}; tail={tail!r}")
        if time.monotonic() > deadline:
            tail = buf[-500:].decode("utf-8", "replace")
            raise RuntimeError(f"Timed out waiting for {marker!r}; tail={tail!r}")
        ready, _, _ = select.select([proc.stdout], [], [], 0.2)
        if ready:
            chunk = os.read(proc.stdout.fileno(), 4096)
            if not chunk:
                raise RuntimeError("QEMU exited unexpectedly")
            buf.extend(chunk)


def run_slim_fixture_smoke(
    *,
    name: str,
    fixture_source: str,
    pass_marker: bytes,
    fail_marker: bytes | None,
    log_filename: str,
    success_message: str,
    timeout: float = 30.0,
) -> None:
    """Compile a static AArch64 guest fixture, pack a 3-entry initrd, and run it on Image-slim."""
    build = ROOT / "build"
    fixtures = build / "fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f"rust-{name}-", dir=fixtures) as directory:
        out = Path(directory)
        fixture = out / f"{name}-check"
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
                ROOT / fixture_source,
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
        guest, log = spawn_qemu_console(
            image=build / "rust-kernel/Image-slim",
            initrd=archive,
            extra_cmdline="earlycon=pl011,mmio32,0x3f201000",
        )
        ok = False
        try:
            read_until(guest, log, pass_marker, timeout=timeout, failure=fail_marker)
            ok = True
        finally:
            guest.terminate()
            try:
                guest.wait(timeout=5)
            except subprocess.TimeoutExpired:
                guest.kill()
                guest.wait()
            log_bytes = bytes(log)
            (build / log_filename).write_bytes(log_bytes)
            if not ok:
                print(log_bytes.decode(errors="replace")[-6000:])
    print(success_message)


def ssh_run(host: str, command: str) -> str:
    """Execute one command on the physical Raspberry Pi 3 B over pinned-key OpenSSH."""
    key = ROOT / "build/ssh/id_ed25519"
    known = ROOT / "build/ssh/known_hosts"
    res = subprocess.run(
        [
            "ssh",
            "-F",
            "/dev/null",
            "-i",
            str(key),
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "HostKeyAlias=hatos",
            "-o",
            f"UserKnownHostsFile={known}",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ConnectTimeout=10",
            f"hatos@{host}",
            command,
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(
            f"SSH command {command!r} failed (rc={res.returncode}): {res.stderr.strip()}"
        )
    return res.stdout
