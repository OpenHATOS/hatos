#!/usr/bin/env python3
"""Boot the experimental x86-64 HATOS kernel and check a static musl /init."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / "build/x86-rust-kernel"
OVMF = Path(os.environ.get("OVMF_DIR", "/usr/share/edk2/ovmf"))


def run(*args, **kwargs):
    subprocess.run(args, cwd=ROOT, check=True, **kwargs)


def main():
    BUILD.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="run-", dir=BUILD) as tmp:
        work = Path(tmp)
        init = work / "init"
        run(
            "rustc", "--edition=2024", "--target=x86_64-unknown-linux-musl",
            "-C", "panic=abort", "-C", "opt-level=2", "-D", "warnings", "-o", init,
            "tests/x86-uefi-init.rs",
        )
        manifest = work / "initramfs.list"
        archive = work / "initramfs.cpio"
        manifest.write_text(f"file /init {init} 755 0 0\n")
        run("python3", "scripts/pack-initramfs.py", manifest, archive)
        target = BUILD / "target"
        env = os.environ | {
            "CARGO_TARGET_DIR": str(target),
            "HATOS_INITRAMFS_CPIO": str(archive),
        }
        run(
            "cargo", "build", "--manifest-path", "kernel/Cargo.toml", "--locked",
            "--release", "--target", "x86_64-unknown-uefi", "-p", "hatos-kernel",
            "--features", "x86-uefi", "--bin", "hatos-kernel-x86", env=env,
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
        serial = work / "serial.log"
        result_log = BUILD / "serial.log"
        args = [
            "qemu-system-x86_64", "-machine", "q35,accel=tcg", "-cpu", "max",
            "-smp", "1", "-m", "1536", "-display", "none", "-monitor", "none",
            "-nic", "none", "-no-reboot", "-serial", f"file:{serial}",
            "-drive", f"if=pflash,format=raw,readonly=on,file={OVMF / 'OVMF_CODE.fd'}",
            "-drive", f"if=pflash,format=raw,file={variables}",
            "-drive", f"if=none,id=efi,format=raw,file={disk}",
            "-device", "ide-hd,drive=efi,bootindex=0",
        ]
        with subprocess.Popen(args, cwd=ROOT) as vm:
            try:
                deadline = time.monotonic() + 45
                while time.monotonic() < deadline and vm.poll() is None:
                    if serial.is_file():
                        log = serial.read_text(errors="replace")
                        if ("HATOS x86 musl CRT, PID and mmap: PASS" in log
                                and "HATOS x86 kernel: /init exit=0000000000000000" in log):
                            print(f"PASS: x86-64 UEFI kernel returned to musl /init. Log: {result_log}")
                            return
                    time.sleep(0.1)
                raise RuntimeError(f"x86 UEFI boot did not verify /init. See {result_log}")
            finally:
                if vm.poll() is None:
                    vm.terminate()
                    vm.wait(timeout=10)
                if serial.is_file():
                    serial.replace(result_log)


if __name__ == "__main__":
    main()
