#!/usr/bin/env python3
"""Verify the A/B update kernel nodes (issue #93) in a disposable QEMU guest.

Boots the slim Rust kernel with a synthetic MBR card (p1 FAT, p2/p3 root slots,
p4 data) and runs tests/rust-update-nodes.rs: the /dev/watchdog confirmation
window (software-simulated, see `hatos.wdt_sim=1`), refusal of the running slot
and of p1/p4/whole-disk writes, bounded no-short-write slot writes, the
/dev/hatos-bootenv two-copy mapping and non-root refusal.
"""

from pathlib import Path
import struct
import subprocess
import sys
import tempfile

from rust_smoke_common import ROOT, read_until, spawn_qemu_console

SECTORS = 131072  # 64 MiB card
PARTITIONS = [(0x0C, 2048), (0x83, 10240), (0x83, 18432), (0x83, 26624)]
PART_SECTORS = 8192


def build_card(path: Path) -> None:
    mbr = bytearray(512)
    for index, (kind, start) in enumerate(PARTITIONS):
        base = 446 + index * 16
        mbr[base + 4] = kind
        mbr[base + 8 : base + 16] = struct.pack("<II", start, PART_SECTORS)
    mbr[510:512] = b"\x55\xaa"
    with path.open("wb") as card:
        card.truncate(SECTORS * 512)
        card.write(mbr)


def main() -> None:
    build = ROOT / "build"
    fixtures = build / "fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="rust-update-nodes-", dir=fixtures) as directory:
        out = Path(directory)
        fixture = out / "update-nodes"
        subprocess.run(
            [
                "rustc", "--edition=2024", "--target=aarch64-unknown-linux-musl",
                "-C", "linker=aarch64-linux-gnu-gcc", "-C", "opt-level=s",
                "-o", fixture, ROOT / "tests/rust-update-nodes.rs",
            ],
            check=True,
        )
        manifest = out / "initramfs.list"
        # The fixture owns the card: replace storage.service (hatos-mount) with a
        # no-op unit so nothing mounts or claims a partition behind its back.
        storage = out / "storage.service"
        storage.write_text(
            'description = "Disabled for the update nodes smoke"\n'
            '[service]\nexec = ["/bin/true"]\nkind = "oneshot"\n'
        )
        entries = "".join(
            line
            for line in (build / "initramfs.list").read_text().splitlines(keepends=True)
            if "/etc/hatos/units/storage.service" not in line
        )
        manifest.write_text(
            f"{entries}file /etc/hatos/units/storage.service {storage} 644 0 0\n"
            f"file /bin/update-nodes {fixture} 755 0 0\n"
        )
        archive = out / "initramfs.cpio"
        subprocess.run(
            [sys.executable, ROOT / "scripts/pack-initramfs.py", manifest, archive],
            check=True,
        )
        card = out / "card.img"
        build_card(card)
        guest, log = spawn_qemu_console(
            image=build / "rust-kernel/Image-slim",
            initrd=archive,
            sdcard=card,
            extra_cmdline=(
                "hatos.disposable_vm=1 hatos.root=LABEL=hatos-root-a "
                "hatos.wdt_sim=1 hatos.confirm_window=30"
            ),
        )
        try:
            read_until(guest, log, b"hatos> ", timeout=35)
            assert guest.stdin is not None
            guest.stdin.write(b"/bin/update-nodes\n")
            guest.stdin.flush()
            read_until(
                guest, log, b"UPDATE NODES PASS", timeout=90,
                failure=b"note: run with `RUST_BACKTRACE",
            )
        finally:
            guest.terminate()
            try:
                guest.wait(timeout=5)
            except subprocess.TimeoutExpired:
                guest.kill()
                guest.wait()
            (build / "rust-update-nodes-smoke.log").write_bytes(log)
    print("PASS: watchdog window, slot refusal and bounded writes, bootenv copies")


if __name__ == "__main__":
    main()
