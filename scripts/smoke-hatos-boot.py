#!/usr/bin/env python3
"""Boot hatos-boot on QEMU raspi3b and verify Phases 1-3 (EL1, MMU, SDHOST, MBR, ext4load, redundant saveenv, wdt reset, fdt, booti)."""
import os
import selectors
import shutil
import struct
import subprocess
import time
from pathlib import Path

os.chdir(Path(__file__).resolve().parent.parent)

BANNER = b"hatos-boot 0.1.0 (aarch64-rust)"
PROMPT = b"hatos-boot> "
SECTOR_SIZE = 512
SD_IMG = Path("build/hatos-boot-smoke-sd.img")
STAGING_DIR = Path("build/hatos-boot-smoke-stage")


# 130-byte ARM64 Linux Image: verifies [x0] == FDT_MAGIC (0xd00dfeed) and prints "BOOTI-OK\n" to PL011 (0x3f201000).
TEST_KERNEL_IMAGE = bytes.fromhex(
    "1000001400000000000008000000000000100000000000000a00000000000000"
    "00000000000000000000000000000000000000000000000041524d6400000000"
    "010040b902ba8152c2bfbd723f00026b01010054030082d203e4a7f2e4000010"
    "8514403865000034650000b9fdffff175f2003d5ffffff17424f4f54492d4f4b0a00"
)


def build_disposable_sd_image() -> None:
    """Build a 64 MiB raw MBR SD image with p1=FAT32 and p2=ext4 (/boot/payload.bin, /boot/test-kernel.img)."""
    if STAGING_DIR.exists():
        shutil.rmtree(STAGING_DIR)
    ext4_root = STAGING_DIR / "ext4-root"
    (ext4_root / "boot").mkdir(parents=True)
    # 0xdeadbeef little-endian = ef be ad de
    (ext4_root / "boot" / "payload.bin").write_bytes(b"\xef\xbe\xad\xdeHATOS-EXT4-OK")
    (ext4_root / "boot" / "test-kernel.img").write_bytes(TEST_KERNEL_IMAGE)

    p1_path = STAGING_DIR / "p1.vfat"
    p2_path = STAGING_DIR / "p2.ext4"

    with p1_path.open("wb") as f:
        f.truncate(34 * 1024 * 1024)
    subprocess.run(["mkfs.vfat", "-F", "32", str(p1_path)], check=True, stdout=subprocess.DEVNULL)

    subprocess.run(
        [
            "mke2fs",
            "-q",
            "-t",
            "ext4",
            "-b",
            "4096",
            "-I",
            "256",
            "-O",
            "none,has_journal,ext_attr,filetype,extent,flex_bg,sparse_super,large_file,huge_file,dir_nlink,extra_isize,metadata_csum",
            "-J",
            "size=4",
            "-d",
            str(ext4_root),
            str(p2_path),
            "16M",
        ],
        check=True,
    )

    p1_bytes = p1_path.read_bytes()
    p2_bytes = p2_path.read_bytes()
    shutil.rmtree(STAGING_DIR)

    p1_start = 2048
    p1_sectors = len(p1_bytes) // SECTOR_SIZE
    p2_start = p1_start + p1_sectors
    p2_sectors = len(p2_bytes) // SECTOR_SIZE

    # QEMU raspi3b SD card requires a power-of-two image size (64 MiB).
    total_size = 64 * 1024 * 1024
    mbr = bytearray(SECTOR_SIZE)
    struct.pack_into("<B3xB3xII", mbr, 446, 0, 0x0C, p1_start, p1_sectors)
    struct.pack_into("<B3xB3xII", mbr, 462, 0, 0x83, p2_start, p2_sectors)
    mbr[510] = 0x55
    mbr[511] = 0xAA

    with SD_IMG.open("wb") as img:
        img.truncate(total_size)
        img.seek(0)
        img.write(mbr)
        img.seek(p1_start * SECTOR_SIZE)
        img.write(p1_bytes)
        img.seek(p2_start * SECTOR_SIZE)
        img.write(p2_bytes)


build_disposable_sd_image()

args = [
    "qemu-system-aarch64",
    "-M", "raspi3b",
    "-m", "1G",
    "-smp", "4",
    "-kernel", "build/rust-kernel/hatos-boot.img",
    "-dtb", "build/rust-kernel/qemu-raspi3b.dtb",
    "-drive", f"file={SD_IMG},if=sd,format=raw",
    "-display", "none",
    "-serial", "stdio",
    "-monitor", "none",
]

p = subprocess.Popen(
    args,
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT,
)
s = selectors.DefaultSelector()
s.register(p.stdout, selectors.EVENT_READ)
log = b""

boot1_cmds = (
    b"bdinfo\n"
    b"mmc info\n"
    b"mmc part\n"
    b"ext4load mmc 0:2 0x00200000 /boot/payload.bin\n"
    b"md.l 0x00200000 1\n"
    b"printenv filesize\n"
    b"setenv persist_marker hatos_phase2_v1\n"
    b"saveenv\n"
    b"setenv persist_marker hatos_phase2_v2\n"
    b"saveenv\n"
    b"wdt start 9000\n"
)

boot2_cmds = (
    b"printenv persist_marker\n"
    b"fdt set /chosen bootargs 'console=ttyAMA0,115200 hatos.root=LABEL=hatos-root-b'\n"
    b"fdt print /chosen bootargs\n"
    b"setenv bootargs 'console=ttyAMA0,115200 hatos.root=LABEL=hatos-root-a'\n"
    b"ext4load mmc 0:2 0x00080000 /boot/test-kernel.img\n"
    b"booti 0x00080000 - $fdt_addr_r\n"
)

required = [
    BANNER,
    b"EL1 mmu=on",
    b"model       = Raspberry Pi 3 Model B",
    b"part 1: type=0x0c",
    b"part 2: type=0x83",
    b"17 bytes read (0x200000)",
    b"00200000: deadbeef",
    b"filesize=11",
    b"saveenv: wrote Primary copy (flags=1)",
    b"saveenv: wrote Redundant copy (flags=2)",
    b"wdt: armed for 9000 ms (589824 ticks)",
    b"Env:   loaded Some(Redundant) copy (flags=2)",
    b"persist_marker=hatos_phase2_v2",
    b'/chosen/bootargs = "console=ttyAMA0,115200 hatos.root=LABEL=hatos-root-b"',
    b"Starting kernel at 0x00080000",
    b"BOOTI-OK",
]

sent_boot1 = False
sent_boot2 = False
passed = False

try:
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        for key, _ in s.select(0.25):
            chunk = os.read(key.fileobj.fileno(), 65536)
            if not chunk:
                raise RuntimeError("QEMU exited before hatos-boot verification completed")
            log += chunk
            if not sent_boot1 and PROMPT in log:
                p.stdin.write(boot1_cmds)
                p.stdin.flush()
                sent_boot1 = True
            if sent_boot1 and not sent_boot2 and log.count(BANNER) >= 2 and log.endswith(PROMPT):
                p.stdin.write(boot2_cmds)
                p.stdin.flush()
                sent_boot2 = True
            if sent_boot2 and all(token in log for token in required):
                passed = True
                Path("build/hatos-boot-smoke.log").write_bytes(log)
                print(
                    "PASS: hatos-boot Phases 1-3 verified in QEMU "
                    "(EL1, MMU, SDHOST, MBR, ext4load, redundant saveenv, wdt reset, fdt, booti)"
                )
                raise SystemExit(0)
    raise RuntimeError("hatos-boot smoke test timed out")
finally:
    p.terminate()
    try:
        p.wait(timeout=5)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
    Path("build/hatos-boot-smoke.log").write_bytes(log)
    if not passed:
        print(log.decode(errors="replace")[-6000:])
