#!/usr/bin/env python3
"""Verify persistent BCM2835 SDHOST + MBR/FAT32 /data storage across reboots (QEMU & Pi 3 B)."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent


def create_mbr_fat32_image(path: Path, size_mib: int = 64) -> None:
    """Create a valid MBR + single FAT32 partition SD image (pure Python, no root needed)."""
    total_sectors = size_mib * 2048
    part_start = 2048
    part_sectors = total_sectors - part_start
    spc = 8  # 4 KiB clusters
    reserved = 32
    num_fats = 2
    # Approximate FAT32 table size in sectors (128 cluster entries per 512 B sector).
    approx_clusters = (part_sectors - reserved) // spc
    fat_sectors = (approx_clusters + 2 + 127) // 128

    with path.open("wb") as f:
        f.truncate(total_sectors * 512)
        # Sector 0: MBR with 1 FAT32 LBA (0x0c) partition starting at LBA 2048.
        mbr = bytearray(512)
        mbr[446 + 4] = 0x0C
        struct.pack_into("<II", mbr, 446 + 8, part_start, part_sectors)
        mbr[510] = 0x55
        mbr[511] = 0xAA
        f.seek(0)
        f.write(mbr)

        # Partition BPB at part_start.
        bpb = bytearray(512)
        bpb[0:3] = b"\xeb\x58\x90"
        bpb[3:11] = b"HATOSFAT"
        struct.pack_into("<H", bpb, 11, 512)
        bpb[13] = spc
        struct.pack_into("<H", bpb, 14, reserved)
        bpb[16] = num_fats
        bpb[21] = 0xF8
        struct.pack_into("<I", bpb, 28, part_start)
        struct.pack_into("<I", bpb, 32, part_sectors)
        struct.pack_into("<I", bpb, 36, fat_sectors)
        struct.pack_into("<I", bpb, 44, 2)  # root cluster 2
        struct.pack_into("<H", bpb, 48, 1)  # FSInfo sector
        struct.pack_into("<H", bpb, 50, 6)  # Backup boot sector
        bpb[66] = 0x29
        bpb[71:82] = b"NO NAME    "
        bpb[82:90] = b"FAT32   "
        bpb[510] = 0x55
        bpb[511] = 0xAA
        f.seek(part_start * 512)
        f.write(bpb)
        f.seek((part_start + 6) * 512)
        f.write(bpb)

        # Valid FSInfo sector at part_start + 1 (initial free clusters = total_clusters - 1 for root).
        total_clusters = (part_sectors - reserved - num_fats * fat_sectors) // spc
        fsinfo = bytearray(512)
        struct.pack_into("<I", fsinfo, 0, 0x41615252)
        struct.pack_into("<I", fsinfo, 484, 0x61417272)
        struct.pack_into("<II", fsinfo, 488, total_clusters - 1, 3)
        struct.pack_into("<I", fsinfo, 508, 0xAA550000)
        f.seek((part_start + 1) * 512)
        f.write(fsinfo)

        # Initialize FAT1 and FAT2 (clusters 0, 1, and root cluster 2 = EOC).
        fat0 = bytearray(512)
        struct.pack_into("<III", fat0, 0, 0x0FFFFFF8, 0x0FFFFFFF, 0x0FFFFFFF)
        for fat_i in range(num_fats):
            f.seek((part_start + reserved + fat_i * fat_sectors) * 512)
            f.write(fat0)


def run_qemu_session(image: Path, dtb: Path, sd_img: Path, commands: list[bytes], marker: bytes) -> str:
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
            "-drive",
            f"file={sd_img},if=sd,format=raw",
            "-append",
            "console=ttyAMA0,115200 rdinit=/init hatos.target=console.target",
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
    buf = bytearray()

    def read_until(target: bytes, timeout: float = 20.0) -> None:
        deadline = time.monotonic() + timeout
        while target not in buf:
            if time.monotonic() > deadline:
                raise RuntimeError(
                    f"Timed out waiting for {target!r}; tail={buf[-600:].decode('utf-8', 'replace')!r}"
                )
            r, _, _ = select.select([proc.stdout], [], [], 0.2)
            if r:
                chunk = os.read(proc.stdout.fileno(), 4096)
                if not chunk:
                    raise RuntimeError(
                        f"QEMU exited early; tail={buf[-600:].decode('utf-8', 'replace')!r}"
                    )
                buf.extend(chunk)

    try:
        read_until(b"hatos> ", timeout=25.0)
        proc.stdin.write(b"/bin/brush --noprofile --norc --no-config\n")
        proc.stdin.flush()
        read_until(b"brush-", timeout=10.0)
        for idx, cmd in enumerate(commands):
            step_tag = f"__S{idx}__".encode("utf-8")
            full = cmd + b" && echo " + step_tag
            for i in range(0, len(full), 12):
                proc.stdin.write(full[i : i + 12])
                proc.stdin.flush()
                time.sleep(0.015)
            proc.stdin.write(b"\n")
            proc.stdin.flush()
            read_until(step_tag + b"\r\n", timeout=20.0)
            # Wait for brush reedline to redraw its prompt before typing the next command.
            pos = len(buf)
            deadline = time.monotonic() + 5.0
            while b"brush-" not in buf[pos:] and time.monotonic() < deadline:
                r, _, _ = select.select([proc.stdout], [], [], 0.1)
                if r:
                    chunk = os.read(proc.stdout.fileno(), 4096)
                    if not chunk:
                        break
                    buf.extend(chunk)
            time.sleep(0.1)
        read_until(marker, timeout=10.0)
        proc.stdin.write(b"exit\n")
        proc.stdin.flush()
        return buf.decode("utf-8", "replace")
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()


def run_qemu_check() -> int:
    image = ROOT / "build/rust-kernel/Image"
    dtb = ROOT / "build/rust-kernel/qemu-raspi3b.dtb"
    if not image.is_file() or not dtb.is_file():
        raise RuntimeError("Missing build/rust-kernel/Image or dtb; run just build-rust-kernel first")

    with tempfile.TemporaryDirectory(prefix="hatos-sd-") as tmp:
        sd_img = Path(tmp) / "sdcard.img"
        create_mbr_fat32_image(sd_img, size_mib=64)

        # Boot 1: verify SDHOST mount, write LFN file + subdir + multi-cluster file, rename/delete.
        out1 = run_qemu_session(
            image,
            dtb,
            sd_img,
            [
                b"cat /proc/storage",
                b"mkdir /data/persist-dir",
                b"echo 'HATOS_SD_PERSIST_OK_42' > /data/persist-dir/long-filename-test.txt",
                b"dd if=/bin/hatosctl of=/data/persist-dir/chunk.bin bs=4096 count=4 conv=fsync",
                b"echo 'temp' > /data/ephemeral.tmp && mv /data/ephemeral.tmp /data/moved.tmp && rm /data/moved.tmp",
                b"ls /data /data/persist-dir",
                b"echo BOOT1_STORAGE_DONE",
            ],
            b"BOOT1_STORAGE_DONE",
        )
        if "mounted=true driver=bcm2835-sdhost" not in out1 or "boot_safe_subdir=true" not in out1:
            raise RuntimeError(f"Expected boot-safe SDHOST mount in /proc/storage:\n{out1[-800:]}")

        # Boot 2 (fresh QEMU on same SD image): verify files survived full power-off & reboot.
        out2 = run_qemu_session(
            image,
            dtb,
            sd_img,
            [
                b"cat /proc/storage",
                b"cat /data/persist-dir/long-filename-test.txt",
                b"wc -c /data/persist-dir/chunk.bin",
                b"ls /data",
                b"echo BOOT2_STORAGE_DONE",
            ],
            b"BOOT2_STORAGE_DONE",
        )
        if "HATOS_SD_PERSIST_OK_42" not in out2:
            raise RuntimeError(f"Persisted file content missing after reboot:\n{out2[-800:]}")
        if "16384" not in out2:
            raise RuntimeError(f"Persisted 16 KiB multi-cluster file size mismatch:\n{out2[-800:]}")

        # Optional host fsck.vfat check on the partition if dosfstools is installed.
        fsck = shutil.which("fsck.vfat") or shutil.which("fsck.fat")
        if fsck:
            part_img = Path(tmp) / "part1.img"
            with sd_img.open("rb") as src, part_img.open("wb") as dst:
                src.seek(2048 * 512)
                shutil.copyfileobj(src, dst)
            res = subprocess.run([fsck, "-n", str(part_img)], capture_output=True, text=True, check=False)
            if res.returncode != 0:
                raise RuntimeError(f"fsck.vfat reported issues:\n{res.stdout}\n{res.stderr}")
            print(f"[qemu-storage] fsck.vfat clean: {res.stdout.strip().splitlines()[-1]}")

    print("PASS [qemu]: BCM2835 SDHOST + MBR/FAT32 /data persisted LFN + 16 KiB multi-cluster files across reboot")
    return 0


def run_pi3_check(host: str, port: int, reboot_test: bool) -> int:
    keys = ROOT / "build/ssh"
    ssh_base = [
        "ssh",
        "-F",
        "/dev/null",
        "-p",
        str(port),
        "-i",
        str(keys / "id_ed25519"),
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "IdentityAgent=none",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=5",
        "-o",
        "HostKeyAlias=hatos",
        "-o",
        f"UserKnownHostsFile={keys / 'known_hosts'}",
        "-o",
        "StrictHostKeyChecking=yes",
        f"hatos@{host}",
    ]

    def ssh(cmd: str) -> str:
        res = subprocess.run([*ssh_base, cmd], capture_output=True, text=True, timeout=20, check=False)
        if res.returncode != 0:
            raise RuntimeError(f"SSH command failed ({cmd!r}, rc={res.returncode}): {res.stderr} {res.stdout}")
        return res.stdout

    storage = ssh("cat /proc/storage")
    print(f"[pi3-storage]\n{storage.strip()}")
    if "mounted=true driver=bcm2835-sdhost" not in storage:
        raise RuntimeError(f"SDHOST /data not mounted on Pi 3 B:\n{storage}")

    token = f"HATOS_PI3_PERSIST_{int(time.time())}"
    ssh(
        f"mkdir -p /data/smoke && "
        f"printf '%s\\n' '{token}' > /data/smoke/persist-check.txt && "
        f"dd if=/bin/hatosctl of=/data/smoke/blob.bin bs=4096 count=8"
    )
    readback = ssh("cat /data/smoke/persist-check.txt && wc -c /data/smoke/blob.bin")
    if token not in readback or "32768" not in readback:
        raise RuntimeError(f"Immediate SD readback failed:\n{readback}")

    if reboot_test:
        print("[pi3-storage] Rebooting Pi 3 B via deploy-pi3.py --ssh-reboot to verify persistence across real reboot...")
        subprocess.run(
            [
                sys.executable,
                str(ROOT / "scripts/deploy-pi3.py"),
                "--ssh-reboot",
                host,
                "--kernel",
                str(ROOT / "build/rust-kernel/Image-slim"),
                "--serve-dir",
                str(ROOT / "build/rust-kernel"),
                "--wait-marker",
                "unit=sshd.service",
            ],
            check=True,
            timeout=90,
        )
        # Wait for SSH to accept connections after reboot.
        deadline = time.monotonic() + 30.0
        while True:
            try:
                post = ssh("cat /data/smoke/persist-check.txt && wc -c /data/smoke/blob.bin")
                break
            except RuntimeError:
                if time.monotonic() > deadline:
                    raise
                time.sleep(0.5)
        if token not in post or "32768" not in post:
            raise RuntimeError(f"Post-reboot SD persistence verification failed:\n{post}")
        print(f"[pi3-storage] Post-reboot verified token={token} + 32768 B blob intact!")

    print(
        f"PASS [pi3 {host}]: BCM2835 SDHOST + FAT32 /data verified "
        f"(reboot_persistence={reboot_test}, token={token})"
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Smoke-test HATOS Rust kernel SDHOST /data storage")
    parser.add_argument("--target", choices=("qemu", "pi3"), default="qemu")
    parser.add_argument("--host", default="192.168.1.91")
    parser.add_argument("--port", type=int, default=22)
    parser.add_argument(
        "--reboot",
        action="store_true",
        help="On pi3, perform a real watchdog reboot + redeploy and verify /data survives",
    )
    args = parser.parse_args()
    if args.target == "qemu":
        return run_qemu_check()
    return run_pi3_check(args.host, args.port, args.reboot)


if __name__ == "__main__":
    raise SystemExit(main())
