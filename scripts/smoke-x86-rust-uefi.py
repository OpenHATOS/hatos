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


def qemu_path(path):
    return str(path).replace(",", ",,")


def main():
    BUILD.mkdir(parents=True, exist_ok=True)
    results = Path(tempfile.mkdtemp(prefix="run-", dir=BUILD))
    with tempfile.TemporaryDirectory(dir=results) as tmp:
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
        run("python3", "scripts/pack-initramfs.py", manifest, archive)
        target = work / "target"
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
        serial = results / "serial.log"
        args = [
            "qemu-system-x86_64", "-machine", "q35,accel=tcg", "-cpu", "max",
            "-smp", "1", "-m", "1536", "-display", "none", "-monitor", "none",
            "-nic", "none", "-no-reboot", "-serial", f"file:{serial}",
            "-drive", f"if=pflash,format=raw,readonly=on,file={qemu_path(OVMF / 'OVMF_CODE.fd')}",
            "-drive", f"if=pflash,format=raw,file={qemu_path(variables)}",
            "-drive", f"if=none,id=efi,format=raw,file={qemu_path(disk)}",
            "-device", "ide-hd,drive=efi,bootindex=0",
        ]
        # Fixed QEMU executable, no shell, and comma-escaped drive filenames.
        # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args
        with subprocess.Popen(args, cwd=ROOT) as vm:
            try:
                deadline = time.monotonic() + 45
                while time.monotonic() < deadline and vm.poll() is None:
                    if serial.is_file():
                        log = serial.read_text(errors="replace")
                        if ("serial tty: PASS" in log
                                and "HATOS x86 musl CRT, PID, mmap, mounts, metadata, PTY, datagram, directory, clock, wait4, stream pairs, unlink, sleep, file writes, pipes, dup2, vfork, exec, brk, writev, poll, signals, fbdev, Unix listen, epoll, random, child ownership, large maps, peer credentials, SCM_RIGHTS and positioned I/O: PASS" in log
                                and "HATOS x86 kernel: /init exit=0000000000000000" in log):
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
