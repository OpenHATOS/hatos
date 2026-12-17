#!/usr/bin/env python3
"""Force an x86-64 kernel panic (`hatos.test=panic`) and check the panic record.

Boots the x86-64 Rust UEFI kernel in headless QEMU q35 (OVMF, TCG, 4 CPUs)
twice and asserts each time that:

* COM1 carries exactly one record whose header starts with
  `HATOS1 kind=panic sev=fatal` and whose body has `msg=hatos.test=panic`,
  `loc=` and at least one `bt=` line;
* a QMP `screendump` of the UEFI GOP framebuffer shows the panic screen (hat
  logo and "HATOS kernel panic" title regions hold foreground pixels);
* the kernel then halts: QEMU is still running, no second record appears,
  `/init` never starts, and every vCPU is halted with interrupts masked (the
  other CPUs were parked by the stop NMI).

Run 1 sets `hatos.panic=10.0.2.2:6600` and attaches a VirtIO NIC (the cached
target path; Task 7b adds the transmitter). Run 2 builds the mini PC's
`x86-hardware` drivers and sets no target and no NIC.
"""
from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
BUILD = ROOT / "build/x86-rust-panic"
OVMF = Path(os.environ.get("OVMF_DIR", "/usr/share/edk2/ovmf"))
HEADER = b"HATOS1 kind=panic sev=fatal"
STOPPED = (b"HATOS x86 probe failed:", b"HATOS x86 kernel: exception vector=", b"/init exit=")

_SPEC = importlib.util.spec_from_file_location("smoke_rust_panic", SCRIPTS / "smoke-rust-panic.py")
assert _SPEC is not None and _SPEC.loader is not None
PANIC = importlib.util.module_from_spec(_SPEC)
sys.path.insert(0, str(SCRIPTS))
_SPEC.loader.exec_module(PANIC)
from hatos_launch import qmp_request  # noqa: E402  (needs SCRIPTS on sys.path)

RUNS = (
    # (name, kernel features, panic target, NIC)
    ("target-virtio", "x86-uefi", "10.0.2.2:6600", "virtio-net-pci,disable-legacy=on"),
    ("no-target-hardware", "x86-uefi,x86-hardware", None, None),
)


def run(*args, **kwargs) -> None:
    kwargs.setdefault("cwd", ROOT)
    subprocess.run(args, check=True, **kwargs)


def cmdline(target: str | None) -> str:
    """The `/etc/hatos/x86-cmdline` text for one run."""
    options = ["hatos.target=console.target", "hatos.test=panic"]
    if target:
        options.append(f"hatos.panic={target}")
    return " ".join(options) + "\n"


def check_halted(log: bytes) -> None:
    """After the record: no kernel failure line and no user space."""
    for marker in STOPPED:
        if marker in log:
            raise RuntimeError(f"unexpected {marker.decode()!r} on serial")
    if b"HATOS x86 kernel: kernel CR3=" not in log:
        raise RuntimeError("kernel did not reach the forced panic point")


def check_cpus_stopped(qmp: Path, cpus: int) -> str:
    """Every vCPU halted with interrupts masked.

    Idle APs wait in `sti; hlt` (IF set), so IF clear on all of them means the
    stop NMI reached each one and parked it in the NMI handler.
    """
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(10)
        connection.connect(str(qmp))
        with connection.makefile("rwb", buffering=0) as stream:
            json.loads(stream.readline())
            qmp_request(stream, "qmp_capabilities")
            text = qmp_request(stream, "human-monitor-command",
                               {"command-line": "info registers -a"})
    return stopped_summary(text, cpus)


def stopped_summary(text: str, cpus: int) -> str:
    """Check `info registers -a` output: `cpus` CPUs, all HLT=1 with IF clear."""
    flags = [int(value, 16) for value in re.findall(r"[ER]FL=([0-9a-f]+)", text)]
    halted = re.findall(r"HLT=(\d)", text)
    if len(flags) != cpus or len(halted) != cpus:
        raise RuntimeError(f"expected {cpus} CPUs in info registers, found {len(flags)}")
    running = [i for i, (efl, hlt) in enumerate(zip(flags, halted)) if hlt != "1" or efl & 0x200]
    if running:
        raise RuntimeError(f"CPUs {running} are not halted with interrupts masked")
    return f"{cpus} CPUs halted with IF=0"


def build_kernel(work: Path, features: str, target: str | None) -> Path:
    init = work / "init"
    run("rustc", "--edition=2024", "--target=x86_64-unknown-linux-musl", "-C", "panic=abort",
        "-C", "opt-level=2", "-D", "warnings", "-o", init, "tests/x86-uefi-init.rs")
    line = work / "cmdline"
    line.write_text(cmdline(target))
    manifest = work / "initramfs.list"
    manifest.write_text(
        "".join(f"dir /{name} 755 0 0\n" for name in ("proc", "sys", "dev", "run"))
        + f"file /init {init} 755 0 0\n"
        + f"file /etc/hatos/x86-cmdline {line} 644 0 0\n"
    )
    archive = work / "initramfs.cpio"
    run("python3", "scripts/pack-initramfs.py", manifest, archive)
    target_dir = work / "target"
    hardware = "x86-hardware" in features
    run("cargo", "build", "--manifest-path", str(ROOT / "kernel/Cargo.toml"), "--locked",
        "--release", "--target", "x86_64-unknown-uefi", "-p", "hatos-kernel",
        "--features", features, "--bin", "hatos-kernel-x86",
        env=os.environ | {"CARGO_TARGET_DIR": str(target_dir), "HATOS_INITRAMFS_CPIO": str(archive)},
        # Same as smoke-x86-rust-uefi: the mini PC build uses kernel/.cargo/config.toml.
        cwd=ROOT / ("kernel" if hardware else "."))
    disk = work / "esp.raw"
    with disk.open("wb") as handle:
        handle.truncate(64 << 20)
    run("mkfs.fat", "-F", "32", disk)
    run("mmd", "-i", disk, "::/EFI", "::/EFI/BOOT")
    run("mcopy", "-i", disk, target_dir / "x86_64-unknown-uefi/release/hatos-kernel-x86.efi",
        "::/EFI/BOOT/BOOTX64.EFI")
    return disk


def wait_for_record(vm: subprocess.Popen, serial: Path, timeout: float) -> bytes:
    """Poll the serial file until a complete record (through `bt=`) appears."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if vm.poll() is not None:
            raise RuntimeError(f"QEMU exited with {vm.returncode} before the panic record")
        log = serial.read_bytes() if serial.is_file() else b""
        start = log.find(HEADER)
        if start >= 0 and b"\nbt=" in log[start:] and log.endswith(b"\n"):
            return log
        if any(marker in log for marker in STOPPED[:2]):
            raise RuntimeError("kernel stopped without a panic record")
        time.sleep(0.5)
    raise RuntimeError("no panic record on serial")


def boot(name: str, features: str, target: str | None, nic: str | None) -> str:
    results = BUILD / name
    shutil.rmtree(results, ignore_errors=True)
    results.mkdir(parents=True)
    with (tempfile.TemporaryDirectory(dir=BUILD) as tmp,
          tempfile.TemporaryDirectory(prefix="hatos-x86-panic-") as qmp_dir):
        work = Path(tmp)
        disk = build_kernel(work, features, target)
        variables = work / "vars.fd"
        shutil.copyfile(OVMF / "OVMF_VARS.fd", variables)
        serial = results / "serial.log"
        ppm = results / "panic.ppm"
        qmp = Path(qmp_dir) / "qmp.sock"
        args = [
            "qemu-system-x86_64", "-machine", "q35,accel=tcg", "-cpu", "max",
            "-smp", "4", "-m", "1536", "-display", "none", "-monitor", "none",
            "-no-reboot", "-serial", f"file:{serial}",
            "-qmp", f"unix:{qmp},server=on,wait=off",
            "-drive", f"if=pflash,format=raw,readonly=on,file={OVMF / 'OVMF_CODE.fd'}",
            "-drive", f"if=pflash,format=raw,file={variables}",
            "-drive", f"if=none,id=efi,format=raw,file={disk}",
            "-device", "ide-hd,drive=efi,bootindex=0",
        ]
        if nic:
            args += ["-netdev", "user,id=net0", "-device", f"{nic},netdev=net0"]
        else:
            args += ["-nic", "none"]
        with subprocess.Popen(args, cwd=ROOT) as vm:
            try:
                wait_for_record(vm, serial, timeout=180)
                screen = PANIC.check_screen(qmp, ppm)
                # Give a duplicate record (re-entry, another CPU) time to show up.
                time.sleep(2)
                if vm.poll() is not None:
                    raise RuntimeError(f"QEMU exited with {vm.returncode}: the kernel did not halt")
                log = serial.read_bytes()
                record = PANIC.panic_record(log)
                PANIC.check_record(record)
                check_halted(log)
                cpus = check_cpus_stopped(qmp, 4)
            except RuntimeError as error:
                raise RuntimeError(f"{name}: {error}. See {serial}") from error
            finally:
                vm.terminate()
                try:
                    vm.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    vm.kill()
    return f"{name}: one record ({len(record) - 1} body lines), panic screen {screen}, {cpus}"


def main() -> None:
    BUILD.mkdir(parents=True, exist_ok=True)
    for name, features, target, nic in RUNS:
        print(f"PASS: {boot(name, features, target, nic)}", flush=True)


if __name__ == "__main__":
    try:
        main()
    except RuntimeError as error:
        print(f"FAIL: {error}", file=sys.stderr)
        sys.exit(1)
