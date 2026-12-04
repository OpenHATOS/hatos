#!/usr/bin/env python3
"""Read and execute from the real HATOS ext4 image format in QEMU."""

from contextlib import contextmanager
from pathlib import Path
import subprocess
import sys
import tempfile

from rust_smoke_common import ROOT, read_until, spawn_qemu_console
from sd_smoke_common import make_image


def build_archive(out: Path) -> Path:
    fixture = out / "ext4-check"
    subprocess.run(
        [
            "rustc", "--edition=2024", "--target=aarch64-unknown-linux-musl",
            "-C", "linker=aarch64-linux-gnu-gcc", "-C", "opt-level=s",
            "-o", fixture, ROOT / "tests/rust-ext4-read.rs",
        ],
        check=True,
    )
    manifest = out / "initramfs.list"
    entries = (ROOT / "build/initramfs.list").read_text()
    manifest.write_text(f"{entries}file /bin/ext4-check {fixture} 755 0 0\n")
    archive = out / "initramfs.cpio"
    subprocess.run(
        [sys.executable, ROOT / "scripts/pack-initramfs.py", manifest, archive], check=True
    )
    return archive


def build_card(out: Path) -> Path:
    marker = out / "marker"
    marker.write_text("rust-ext4\n")
    generation = out / "generation"
    generation.write_text("rust-ext4-smoke\n")
    payload = out / "payload"
    payload.write_bytes((bytes(range(251)) * (3 * 1024 * 1024 // 251 + 1))[:3 * 1024 * 1024])
    coreutils = ROOT / "build/guest-tools/bin/coreutils"
    manifest = out / "root.list"
    manifest.write_text(
        "dir /etc 755 0 0\n"
        "dir /usr 755 0 0\n"
        "dir /usr/bin 755 0 0\n"
        "dir /private 700 0 0\n"
        "slink /bin usr/bin 777 0 0\n"
        f"file /etc/marker {marker} 644 0 0\n"
        f"file /secret {marker} 600 0 0\n"
        f"file /private/visible-file {marker} 644 0 0\n"
        f"file /usr/bin/coreutils {coreutils} 755 0 0\n"
        f"file /payload {payload} 644 0 0\n"
    )
    card = out / "card.img"
    subprocess.run(
        [
            "cargo", "run", "--locked", "-p", "hatos-image", "--", "build",
            "--image", card, "--rootfs-list", manifest,
            "--data-layout", "config/data-layout", "--boot", f"generation={generation}",
        ],
        cwd=ROOT,
        check=True,
    )
    return card


@contextmanager
def boot(sdcard: Path, initrd: Path, name: str, extra: str = ""):
    build = ROOT / "build"
    guest, log = spawn_qemu_console(
        image=build / "rust-kernel/Image-slim",
        initrd=initrd,
        sdcard=sdcard,
        extra_cmdline=f"hatos.disposable_vm=1 {extra}".strip(),
    )
    try:
        yield guest, log
    finally:
        guest.terminate()
        try:
            guest.wait(timeout=5)
        except subprocess.TimeoutExpired:
            guest.kill()
            guest.wait()
        (build / name).write_bytes(log)


def send(guest, command: bytes) -> None:
    if guest.stdin is None:
        raise RuntimeError("QEMU console input is unavailable")
    guest.stdin.write(command + b"\n")
    guest.stdin.flush()


def check_handoff(card: Path, initrd: Path) -> None:
    with boot(card, initrd, "rust-sd-readonly-handoff.log", "hatos.root=LABEL=hatos-root") as (guest, log):
        read_until(guest, log, b"HATOS PID 1 running from switched root", timeout=80)
        read_until(guest, log, b"storage.service failed; console.target continues degraded", timeout=35)
        read_until(guest, log, b"hatos> ", timeout=20)
        send(guest, b"/bin/cat /etc/generation")
        read_until(guest, log, b"rust-ext4-handoff", timeout=15)
        send(guest, b"/bin/cat /proc/self/mountinfo")
        read_until(guest, log, b" - ext4 /dev/mmcblk0p2 ro", timeout=15)
        if not any(b"179:2 / / ro" in line for line in log.splitlines()):
            raise RuntimeError("PID 1 did not switch to the read-only ext4 root")
    with boot(card, initrd, "rust-sd-readonly-recovery.log", "hatos.root=LABEL=missing-data") as (guest, log):
        read_until(guest, log, b"starting recovery", timeout=60)
        read_until(guest, log, b"hatos> ", timeout=25)
        if b"Preflight:" not in log or b"HATOS PID 1 running from switched root" in log:
            raise RuntimeError("Expected recovery after failing SD root preflight")
    print("PASS: Rust SD-root handoff, degraded console and failed-root recovery")


def main() -> None:
    build = ROOT / "build"
    fixtures = build / "fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="rust-ext4-ro-", dir=fixtures) as directory:
        out = Path(directory)
        initrd = build_archive(out)
        sdcard = build_card(out)
        with boot(sdcard, initrd, "rust-ext4-smoke.log") as (guest, log):
            read_until(guest, log, b"hatos> ", timeout=35)
            send(guest, b"/bin/ext4-check")
            read_until(guest, log, b"EXT4 READ AND EXEC PASS", timeout=80)
        print("PASS: read-only Rust ext4, permissions, exec, and partition lifetime")
        handoff = out / "handoff"
        handoff.mkdir()
        card = make_image(handoff, True, "rust-ext4-handoff", data_label="missing-data")
        check_handoff(card, build / "rust-kernel/initramfs.cpio")


if __name__ == "__main__":
    main()
