"""Shared QEMU console and Pi 3 B SSH helpers for Rust-kernel smoke scripts."""
from __future__ import annotations

import os
from pathlib import Path
import select
import subprocess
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
    qmp: Path | None = None,
) -> tuple[subprocess.Popen[bytes], bytearray]:
    """Start headless QEMU raspi3b running the default Rust kernel to the selected target.

    With `qmp`, QEMU also listens for QMP on that Unix socket (for `screendump`).
    """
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
    if qmp is not None:
        fixture_args.extend(["-qmp", f"unix:{qmp},server,nowait"])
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
