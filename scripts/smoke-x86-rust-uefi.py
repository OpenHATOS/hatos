#!/usr/bin/env python3
"""Boot the experimental x86-64 HATOS kernel and check a static musl /init."""
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import time

from hatos_launch import qmp_request

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / "build/x86-rust-kernel"
OVMF = Path(os.environ.get("OVMF_DIR", "/usr/share/edk2/ovmf"))


def run(*args, **kwargs):
    subprocess.run(args, cwd=ROOT, check=True, **kwargs)


def qemu_path(path):
    return str(path).replace(",", ",,")


def send_test_input(path, events):
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(5)
        connection.connect(str(path))
        with connection.makefile("rwb") as qmp:
            json.loads(qmp.readline())
            commands = [
                {"execute": "qmp_capabilities"},
                {"execute": "input-send-event", "arguments": {"events": events}},
            ]
            for command in commands:
                qmp.write(json.dumps(command).encode() + b"\n")
                qmp.flush()
                while True:
                    reply = json.loads(qmp.readline())
                    if "error" in reply:
                        raise RuntimeError(f"QEMU key injection failed: {reply['error']}")
                    if "return" in reply:
                        break


def verify_virtio_scanout(qmp: Path, screenshot: Path) -> None:
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(5)
        connection.connect(str(qmp))
        with connection.makefile("rwb", buffering=0) as stream:
            json.loads(stream.readline())
            qmp_request(stream, "qmp_capabilities")
            qmp_request(stream, "screendump", {"filename": str(screenshot)})
    magic, dimensions, depth, pixels = screenshot.read_bytes().split(b"\n", 3)
    if (magic, dimensions, depth) != (b"P6", b"640 480", b"255") or len(pixels) != 640 * 480 * 3:
        raise RuntimeError(f"Unexpected VirtIO scanout bounds. See {screenshot}")
    for x, color in ((160, bytes((41, 179, 83))), (480, bytes((178, 63, 145)))):
        offset = (240 * 640 + x) * 3
        if pixels[offset:offset + 3] != color:
            raise RuntimeError(f"Wrong VirtIO scanout color at x={x}. See {screenshot}")


def main():
    virtio_gpu = os.environ.get("HATOS_X86_SMOKE_VIRTIO_GPU") == "1"
    virtio_block = os.environ.get("HATOS_X86_SMOKE_VIRTIO_BLOCK") == "1"
    desktop_memory = os.environ.get("HATOS_X86_SMOKE_DESKTOP_MEMORY") == "1"
    kernel_feature = "x86-desktop-memory" if desktop_memory else "x86-uefi"
    memory = "20480" if desktop_memory else "1536"
    machine = "q35,accel=tcg"
    if desktop_memory:
        machine += ",max-ram-below-4g=3328M"
    BUILD.mkdir(parents=True, exist_ok=True)
    results = Path(tempfile.mkdtemp(prefix="run-", dir=BUILD))
    with (tempfile.TemporaryDirectory(dir=results) as tmp,
          tempfile.TemporaryDirectory(prefix="hatos-x86-qmp-") as qmp_dir):
        work = Path(tmp)
        init = work / "init"
        run(
            "rustc", "--edition=2024", "--target=x86_64-unknown-linux-musl",
            "-C", "panic=abort", "-C", "opt-level=2", "-D", "warnings", "-o", init,
            "tests/x86-uefi-init.rs",
        )
        manifest = work / "initramfs.list"
        archive = work / "initramfs.cpio"
        manifest.write_text(
            "".join(f"dir /{name} 755 0 0\n" for name in ("proc", "sys", "dev", "run"))
            + f"file /init {init.relative_to(ROOT)} 755 0 0\n"
            + f"file /exec-child {init.relative_to(ROOT)} 755 0 0\n"
            + "slink /init-link /init 777 0 0\n"
        )
        if virtio_gpu or virtio_block:
            cmdline = work / "cmdline"
            flags = ["hatos.target=console.target"]
            if virtio_gpu:
                flags.append("hatos.virtio-gpu-probe=1")
            if virtio_block:
                flags.append("hatos.virtio-block-probe=1")
            cmdline.write_text(" ".join(flags) + "\n")
            with manifest.open("a") as entries:
                entries.write(f"file /etc/hatos/x86-cmdline {cmdline.relative_to(ROOT)} 644 0 0\n")
        run("python3", "scripts/pack-initramfs.py", manifest, archive)
        target = work / "target"
        env = os.environ | {
            "CARGO_TARGET_DIR": str(target),
            "HATOS_INITRAMFS_CPIO": str(archive),
        }
        run(
            "cargo", "build", "--manifest-path", "kernel/Cargo.toml", "--locked",
            "--release", "--target", "x86_64-unknown-uefi", "-p", "hatos-kernel",
            "--features", kernel_feature, "--bin", "hatos-kernel-x86", env=env,
        )
        kernel = target / "x86_64-unknown-uefi/release/hatos-kernel-x86.efi"
        disk = work / "esp.raw"
        with disk.open("wb") as handle:
            handle.truncate(64 << 20)
        run("mkfs.fat", "-F", "32", disk)
        run("mmd", "-i", disk, "::/EFI", "::/EFI/BOOT")
        run("mcopy", "-i", disk, kernel, "::/EFI/BOOT/BOOTX64.EFI")
        variables = work / "vars.fd"
        shutil.copyfile(OVMF / "OVMF_VARS.fd", variables)
        serial = results / "serial.log"
        qmp = Path(qmp_dir) / "qmp.sock"
        args = [
            "qemu-system-x86_64", "-machine", machine, "-cpu", "max",
            "-smp", "1", "-m", memory, "-display", "none", "-monitor", "none",
            "-nic", "none", "-no-reboot", "-serial", f"file:{serial}",
            "-qmp", f"unix:{qmp},server=on,wait=off",
            "-drive", f"if=pflash,format=raw,readonly=on,file={qemu_path(OVMF / 'OVMF_CODE.fd')}",
            "-drive", f"if=pflash,format=raw,file={qemu_path(variables)}",
            "-drive", f"if=none,id=efi,format=raw,file={qemu_path(disk)}",
            "-device", "ide-hd,drive=efi,bootindex=0",
        ]
        if virtio_gpu:
            args.extend(("-vga", "virtio"))
        if virtio_block:
            block = work / "block.raw"
            marker = b"HATOS-VIRTIO-BLOCK-TEST".ljust(512, b"\0")
            with block.open("xb") as handle:
                handle.truncate(8 << 20)
                handle.write(marker)
            args.extend((
                "-drive", f"if=none,id=probe,format=raw,cache=writeback,file={qemu_path(block)}",
                "-device", "virtio-blk-pci,drive=probe,disable-legacy=on",
            ))
        # Fixed QEMU executable, no shell, and comma-escaped drive filenames.
        # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args
        with subprocess.Popen(args, cwd=ROOT) as vm:
            try:
                deadline = time.monotonic() + (150 if desktop_memory else 45)
                key_sent = False
                pointer_sent = False
                while time.monotonic() < deadline and vm.poll() is None:
                    if serial.is_file():
                        log = serial.read_text(errors="replace")
                        if not key_sent and "HATOS PS/2 fixture waiting" in log:
                            send_test_input(qmp, [
                                {"type": "key", "data": {"down": True, "key": {"type": "qcode", "data": "a"}}},
                                {"type": "key", "data": {"down": False, "key": {"type": "qcode", "data": "a"}}},
                            ])
                            key_sent = True
                        if not pointer_sent and "HATOS PS/2 pointer fixture waiting" in log:
                            send_test_input(qmp, [
                                {"type": "rel", "data": {"axis": "x", "value": 19}},
                            ])
                            pointer_sent = True
                        if ((not virtio_gpu or "VirtIO GPU test scanout presented" in log)
                                and (not virtio_block or "VirtIO block read/write/flush: PASS" in log)
                                and "serial tty: PASS" in log
                                and "HATOS x86 musl CRT, PID, mmap, mounts, metadata, PTY, datagram, directory, clock, wait4, stream pairs, unlink, sleep, file writes, pipes, dup2, vfork, exec, brk, writev, poll, signals, fbdev, Unix listen, epoll, random, child ownership, large maps, peer credentials, SCM_RIGHTS, positioned I/O, keyboard and pointer: PASS" in log
                                and "HATOS x86 kernel: /init exit=0000000000000000" in log):
                            if virtio_gpu:
                                verify_virtio_scanout(qmp, results / "virtio-scanout.ppm")
                            if virtio_block:
                                with block.open("rb") as handle:
                                    handle.seek(512)
                                    if handle.read(512) != marker:
                                        raise RuntimeError("VirtIO block flush did not reach the fixture")
                            print(f"PASS: x86-64 UEFI kernel returned to musl /init. Log: {serial}")
                            return
                    time.sleep(0.1)
                details = f"See {serial}" if serial.is_file() else "QEMU did not create a serial log"
                raise RuntimeError(f"x86 UEFI boot did not verify /init. {details}")
            finally:
                if vm.poll() is None:
                    vm.terminate()
                    try:
                        vm.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        vm.kill()
                        vm.wait()


if __name__ == "__main__":
    main()
