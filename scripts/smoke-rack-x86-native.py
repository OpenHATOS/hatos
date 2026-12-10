#!/usr/bin/env python3
"""Build a native Rack guest and exercise two signed generations across a VM stop."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import socket
import subprocess
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-unknown-linux-musl"
OUTPUT = ROOT / "build/rack-x86-native"


def run(*args, **options):
    options.setdefault("cwd", ROOT)
    subprocess.run(args, check=True, **options)


def seed_packages(directory, disk, ui, base_fallback):
    payload = directory / "payload"
    payload.mkdir()
    wayland = []
    if ui is not None:
        shutil.copy2(ui, payload / "hatos-ui")
        wayland = ["--wayland", "Rack Fixture", "hatos-ui"]
    trust = directory / "trust.json"
    with tempfile.TemporaryDirectory(prefix="rack-native-key-") as scratch:
        key = Path(scratch) / "key.pem"
        run("openssl", "genpkey", "-algorithm", "Ed25519", "-out", key)
        public = subprocess.check_output(
            ["openssl", "pkey", "-in", key, "-pubout", "-outform", "DER"]
        )[-32:].hex()
        trust.write_text(json.dumps({
            "repository": "rack-native-smoke", "ed25519_public_key": public,
            "not_before_unix": 1_000_000_000,
        }))
        packages = []
        for revision in range(1, 4 if base_fallback else 3):
            version = f"{revision}.0.0"
            run("rustc", "--target", TARGET, "--crate-name", "rack_fixture", "-O",
                "-o", payload / "rack-fixture", "-", input=f'fn main() {{ println!("{version}"); }}',
                text=True)
            package = directory / f"fixture-{revision}.tar.gz"
            run("python3", "scripts/rack-pack.py", "--id", "rack-fixture",
                "--version", version, "--base-min", "2" if revision == 3 else "1", "--base-max", "2",
                "--licenses", "MIT", "--source-revision", "smoke",
                "--cli", "rack-fixture", "rack-fixture", *wayland, "--payload", payload, "--output", package)
            packages.append(package)
            bundle = directory / f"packages-v{revision}.tar"
            run("python3", "scripts/rack-catalog.py", "--repository", "rack-native-smoke",
                "--revision", str(revision), "--expires-unix", str(int(time.time()) + 86400),
                "--key", key, "--output", bundle, *packages)
            run("debugfs", "-w", "-R", f"write {bundle.name} /{bundle.name}", disk, cwd=directory)
    run("debugfs", "-w", "-R", "write trust.json /trust.json", disk, cwd=directory)


def build_guest(directory, base_api):
    guest_target = OUTPUT / "guest-target"
    run("cargo", "build", "--locked", "--release", "--target", TARGET, "-p", "hatos-rack",
        env={**os.environ, "CARGO_TARGET_DIR": str(guest_target)})
    init = directory / "init"
    run("rustc", "--edition", "2024", "--target", TARGET, "-O", "tests/rack-native-init.rs",
        "-o", init)
    cmdline = directory / "cmdline"
    cmdline.write_text("hatos.virtio-data=1\n")
    manifest = directory / "guest.list"
    rack = guest_target / TARGET / "release/rack"
    manifest.write_text(
        f"file /init {init} 755 0 0\n"
        "dir /bin 755 0 0\n"
        f"file /bin/rack {rack} 755 0 0\n"
        "dir /etc 755 0 0\n"
        "dir /etc/hatos 755 0 0\n"
        f"file /etc/hatos/app-api {base_api} 644 0 0\n"
        f"file /etc/hatos/x86-cmdline {cmdline} 644 0 0\n"
        "slink /root home/root 777 0 0\n"
    )
    cpio = directory / "root.cpio"
    run("python3", "scripts/pack-initramfs.py", manifest, cpio)
    kernel_target = OUTPUT / "kernel-target"
    with (OUTPUT / "kernel-build.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        run("cargo", "build", "--locked", "--release", "--manifest-path", "kernel/Cargo.toml",
            "--target", "x86_64-unknown-uefi", "-p", "hatos-kernel", "--features", "x86-uefi",
            "--bin", "hatos-kernel-x86",
            env={**os.environ, "CARGO_TARGET_DIR": str(kernel_target), "HATOS_INITRAMFS_CPIO": str(cpio)})
        kernel = directory / "boot.efi"
        shutil.copyfile(kernel_target / "x86_64-unknown-uefi/release/hatos-kernel-x86.efi", kernel)
    return kernel


def launch_wayland_fixture(desktop, directory, kernel, disk, digest):
    boot_dir = directory / "desktop"
    boot_dir.mkdir()
    serial = boot_dir / "serial.log"
    with tempfile.TemporaryDirectory(prefix="rack-native-desktop-") as scratch:
        scratch = Path(scratch)
        vm = desktop["boot"](boot_dir, scratch, False, kernel=kernel, data_disk=disk)
        try:
            desktop["wait_serial"](vm, serial, "APP FOCUS: launcher", timeout=90)
            with socket.socket(socket.AF_UNIX) as connection:
                connection.settimeout(5)
                connection.connect(str(scratch / "qmp"))
                with connection.makefile("rwb", buffering=0) as wire:
                    if "QMP" not in json.loads(wire.readline()):
                        raise RuntimeError("QEMU monitor did not identify itself")
                    request = desktop["qmp_request"]
                    request(wire, "qmp_capabilities")
                    launcher = boot_dir / "launcher.ppm"
                    request(wire, "screendump", {"filename": str(launcher)})
                    for key in ("down", "down", "down", "ret"):
                        request(wire, "human-monitor-command", {"command-line": f"sendkey {key} 60"})
                        time.sleep(0.3)
                    desktop["wait_serial"](vm, serial, f"APP FOCUS: rack-fixture@{digest}")
                    frame = boot_dir / "rack-fixture.ppm"
                    for _ in range(25):
                        request(wire, "screendump", {"filename": str(frame)})
                        if frame.read_bytes() != launcher.read_bytes():
                            break
                        time.sleep(0.2)
                    else:
                        raise RuntimeError("Rack fixture did not replace the launcher frame")
            print("RACK NATIVE WAYLAND PASS", flush=True)
        finally:
            if vm.poll() is None:
                vm.kill()
                vm.wait(timeout=10)


def check_boot(desktop, directory, name, kernel, disk, marker):
    boot_dir = directory / name
    boot_dir.mkdir()
    with tempfile.TemporaryDirectory(prefix="rack-native-efi-") as scratch:
        vm = desktop["boot"](boot_dir, Path(scratch), False, kernel=kernel, data_disk=disk)
        try:
            desktop["wait_serial"](vm, boot_dir / "serial.log", marker, timeout=150)
            print(marker, flush=True)
        finally:
            if vm.poll() is None:
                vm.kill()
                vm.wait(timeout=10)


def free_blocks(disk):
    stats = subprocess.check_output(["debugfs", "-R", "stats", disk], text=True)
    return next(int(line.partition(":")[2]) for line in stats.splitlines() if line.startswith("Free blocks:"))


def check_full_disk(desktop, directory, kernel, disk):
    nearly_full = directory / "nearly-full.ext4"
    shutil.copyfile(disk, nearly_full)
    # The first two boots tested guest journal replay. Prepare this separate
    # copy offline before allocating nearly all of its remaining blocks.
    run("e2fsck", "-E", "journal_only", "-y", nearly_full)
    run("debugfs", "-w", "-R", "write /dev/null /fill", nearly_full)
    blocks = free_blocks(nearly_full)
    if blocks < 16:
        raise RuntimeError(f"unexpected free block count before filling the fixture: {blocks}")
    run("debugfs", "-w", "-R", f"fallocate /fill 0 {blocks - 12}", nearly_full)
    remaining = free_blocks(nearly_full)
    if remaining > 12:
        raise RuntimeError(f"could not fill the fixture disk, {remaining} free blocks remain")
    check_boot(desktop, directory, "full-disk", kernel, nearly_full, "RACK NATIVE LOW SPACE PASS")
    check_boot(desktop, directory, "full-disk-reboot", kernel, nearly_full, "RACK NATIVE REBOOT PASS")


def check_base_fallback(desktop, directory, old_kernel, disk):
    newer = directory / "newer-base"
    newer.mkdir()
    api = newer / "app-api"
    api.write_text("2\n")
    new_kernel = build_guest(newer, api)
    shared_disk = newer / "shared.ext4"
    shutil.copyfile(disk, shared_disk)
    check_boot(desktop, directory, "base-new", new_kernel, shared_disk, "RACK NATIVE NEW BASE PASS")
    check_boot(desktop, directory, "base-fallback", old_kernel, shared_disk, "RACK NATIVE BASE FALLBACK PASS")
    check_boot(desktop, directory, "base-restored", new_kernel, shared_disk, "RACK NATIVE BASE RESTORED PASS")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gui", action="store_true", help="Also launch the fixture in the stock native desktop")
    parser.add_argument("--full-disk", action="store_true", help="Also verify refusal and retry on a nearly full clone")
    parser.add_argument("--base-fallback", action="store_true", help="Boot with newer and older base API declarations")
    args = parser.parse_args()
    OUTPUT.mkdir(parents=True, exist_ok=True)
    directory = Path(tempfile.mkdtemp(prefix="run-", dir=OUTPUT))
    print(f"VM artifacts: {directory}", flush=True)
    kernel = build_guest(directory, ROOT / "config/app-api")
    disk = directory / "data.ext4"
    run("cargo", "run", "--locked", "--release", "-p", "hatos-image", "--", "build-volume",
        "--data-layout", "config/data-layout", "--out", disk)
    desktop = runpy.run_path(str(ROOT / "scripts/hatos-x86-rust-desktop.py"))
    ui = None
    if args.gui:
        run("just", "build-x86-rust-desktop", env={**os.environ, "HATOS_X86_RUST_DATA": "1"})
        desktop_build = desktop["BUILD"]
        desktop_kernel = directory / "boot-desktop.efi"
        with (desktop_build / "build.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_SH)
            shutil.copyfile(desktop_build / "boot-data.efi", desktop_kernel)
        ui = directory / "hatos-ui"
        linux_build = ROOT / "build/x86-linux"
        with (linux_build / "build.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_SH)
            shutil.copy2(linux_build / "guest-target" / TARGET / "release/hatos-ui", ui)
    seed_packages(directory, disk, ui, args.base_fallback)
    check_boot(desktop, directory, "first", kernel, disk, "RACK NATIVE FIRST BOOT PASS")
    check_boot(desktop, directory, "reboot", kernel, disk, "RACK NATIVE REBOOT PASS")
    if args.full_disk:
        check_full_disk(desktop, directory, kernel, disk)
    if args.base_fallback:
        check_base_fallback(desktop, directory, kernel, disk)
    if args.gui:
        # The second CLI boot rolled back the removal and left v2 active.
        with (directory / "fixture-2.tar.gz").open("rb") as package:
            digest = hashlib.file_digest(package, "sha256").hexdigest()
        launch_wayland_fixture(desktop, directory, desktop_kernel, disk, digest)


if __name__ == "__main__":
    main()
