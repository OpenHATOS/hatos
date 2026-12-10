#!/usr/bin/env python3
"""Build a native Rack guest and exercise two signed generations across a VM stop."""

import fcntl
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-unknown-linux-musl"
OUTPUT = ROOT / "build/rack-x86-native"


def run(*args, **options):
    options.setdefault("cwd", ROOT)
    subprocess.run(args, check=True, **options)


def seed_packages(directory, disk):
    payload = directory / "payload"
    payload.mkdir()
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
        for revision in (1, 2):
            version = f"{revision}.0.0"
            run("rustc", "--target", TARGET, "--crate-name", "rack_fixture", "-O",
                "-o", payload / "rack-fixture", "-", input=f'fn main() {{ println!("{version}"); }}',
                text=True)
            package = directory / f"fixture-{revision}.tar.gz"
            run("python3", "scripts/rack-pack.py", "--id", "rack-fixture",
                "--version", version, "--base-min", "1", "--base-max", "1",
                "--licenses", "MIT", "--source-revision", "smoke",
                "--cli", "rack-fixture", "rack-fixture", "--payload", payload, "--output", package)
            packages.append(package)
            bundle = directory / f"packages-v{revision}.tar"
            run("python3", "scripts/rack-catalog.py", "--repository", "rack-native-smoke",
                "--revision", str(revision), "--expires-unix", str(int(time.time()) + 86400),
                "--key", key, "--output", bundle, *packages)
            run("debugfs", "-w", "-R", f"write {bundle.name} /{bundle.name}", disk, cwd=directory)
    run("debugfs", "-w", "-R", "write trust.json /trust.json", disk, cwd=directory)


def build_guest(directory):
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
        f"file /etc/hatos/app-api {ROOT / 'config/app-api'} 644 0 0\n"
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


def main():
    OUTPUT.mkdir(parents=True, exist_ok=True)
    directory = Path(tempfile.mkdtemp(prefix="run-", dir=OUTPUT))
    print(f"VM artifacts: {directory}", flush=True)
    kernel = build_guest(directory)
    disk = directory / "data.ext4"
    run("cargo", "run", "--locked", "--release", "-p", "hatos-image", "--", "build-volume",
        "--data-layout", "config/data-layout", "--out", disk)
    seed_packages(directory, disk)
    desktop = runpy.run_path(str(ROOT / "scripts/hatos-x86-rust-desktop.py"))
    for name, marker in (("first", "RACK NATIVE FIRST BOOT PASS"),
                         ("reboot", "RACK NATIVE REBOOT PASS")):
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


if __name__ == "__main__":
    main()
