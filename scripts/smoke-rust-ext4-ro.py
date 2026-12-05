#!/usr/bin/env python3
"""Read and execute from the real HATOS ext4 image format in QEMU."""

from contextlib import contextmanager
from pathlib import Path
import re
import struct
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


def add_dirty_root_journal(card: Path, fixture: Path) -> int:
    volume = fixture / "root.ext4"
    with card.open("r+b") as image:
        mbr = image.read(512)
        root_part = 446 + 16
        if mbr[510:512] != b"\x55\xaa" or mbr[root_part + 4] != 0x83:
            raise RuntimeError("Missing ext4 root partition in the smoke image")
        lba, sectors = struct.unpack_from("<II", mbr, root_part + 8)
        offset, length = lba * 512, sectors * 512
        if offset == 0 or length == 0 or offset + length > card.stat().st_size:
            raise RuntimeError("Invalid root partition bounds in the smoke image")
        image.seek(offset)
        with volume.open("wb") as output:
            remaining = length
            while remaining:
                chunk = image.read(min(remaining, 1024 * 1024))
                if not chunk:
                    raise RuntimeError("Short read of the smoke root partition")
                output.write(chunk)
                remaining -= len(chunk)

        blocks = subprocess.check_output(
            ["debugfs", "-R", "blocks /etc/generation", volume], text=True
        ).split()
        if len(blocks) != 1 or not blocks[0].isdigit():
            raise RuntimeError("Expected one data block for the root generation marker")
        data = b"rust-jbd2-replay!\n"
        (fixture / "marker.block").write_bytes(data.ljust(4096, b"\0"))
        (fixture / "orphan.block").write_bytes(b"orphan on the SD root\n")
        created = subprocess.check_output(
            ["debugfs", "-w", "-R", "write orphan.block /smoke-orphan", volume.name],
            cwd=fixture,
            text=True,
        )
        match = re.search(r"Allocated inode: ([0-9]+)", created)
        if match is None:
            raise RuntimeError("Failed to allocate an orphan inode for the smoke image")
        orphan = int(match.group(1))
        commands = fixture / "journal.debugfs"
        commands.write_text(
            f"unlink /smoke-orphan\nsif <{orphan}> links_count 0\n"
            f"sif <{orphan}> dtime 0\nset_super_value last_orphan {orphan}\n"
            f"jo -c\njw -b {blocks[0]} marker.block\njc\n"
        )
        subprocess.run(["debugfs", "-w", "-f", commands.name, volume.name], cwd=fixture, check=True)
        header = subprocess.check_output(["dumpe2fs", "-h", volume], text=True)
        if "needs_recovery" not in header or "journal_checksum_v3" not in header:
            raise RuntimeError("Failed to build a dirty checksum-v3 root journal")
        with volume.open("rb") as root:
            root.seek(1024 + 0xE8)
            if root.read(4) != struct.pack("<I", orphan):
                raise RuntimeError("The dirty root is missing the expected orphan link")
        match = re.search(r"^Free inodes:\s+([0-9]+)$", header, re.MULTILINE)
        if match is None:
            raise RuntimeError("Failed to find the inode count on the dirty root")
        free_after_recovery = int(match.group(1)) + 1
        if volume.stat().st_size != length:
            raise RuntimeError("Journal fixture changed the root partition size")
        image.seek(offset)
        with volume.open("rb") as root:
            while chunk := root.read(1024 * 1024):
                image.write(chunk)
    return free_after_recovery


def check_handoff(card: Path, initrd: Path, free_after_recovery: int) -> None:
    with boot(card, initrd, "rust-sd-readonly-handoff.log", "hatos.root=LABEL=hatos-root") as (guest, log):
        read_until(guest, log, b"HATOS PID 1 running from switched root", timeout=80)
        read_until(guest, log, b"storage.service failed; console.target continues degraded", timeout=35)
        read_until(guest, log, b"hatos> ", timeout=20)
        send(guest, b"/bin/cat /etc/generation")
        read_until(guest, log, b"rust-jbd2-replay!", timeout=15)
        send(guest, b"/bin/coreutils stat -f -c orphan-free=%d /")
        read_until(guest, log, f"orphan-free={free_after_recovery}\r\n".encode(), timeout=15)
        send(guest, b"/bin/cat /proc/self/mountinfo")
        read_until(guest, log, b" - ext4 /dev/mmcblk0p2 ro", timeout=15)
        if not any(b"179:2 / / ro" in line for line in log.splitlines()):
            raise RuntimeError("PID 1 did not switch to the read-only ext4 root")
    with boot(card, initrd, "rust-sd-readonly-recovery.log", "hatos.root=LABEL=missing-data") as (guest, log):
        read_until(guest, log, b"starting recovery", timeout=60)
        read_until(guest, log, b"hatos> ", timeout=25)
        if b"Preflight:" not in log or b"HATOS PID 1 running from switched root" in log:
            raise RuntimeError("Expected recovery after failing SD root preflight")
    print("PASS: Rust SD-root journal replay, orphan reclamation, handoff, degraded console and failed-root recovery")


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
        free_after_recovery = add_dirty_root_journal(card, handoff)
        check_handoff(card, build / "rust-kernel/initramfs-boot.cpio", free_after_recovery)


if __name__ == "__main__":
    main()
