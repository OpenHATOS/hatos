#!/usr/bin/env python3
"""Run the HATOS or experimental COSMIC desktop on the x86-64 Rust kernel."""
import argparse
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import time

from hatos_launch import finalize_qemu_wav, qmp_request

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / "build/x86-rust-desktop"
OVMF = Path(os.environ.get("OVMF_DIR", "/usr/share/edk2/ovmf"))
MIB = 1024 * 1024


def qemu_path(path):
    return str(path).replace(",", ",,")


def firmware_images():
    for suffix in ("", "_4M"):
        code = OVMF / f"OVMF_CODE{suffix}.fd"
        variables = OVMF / f"OVMF_VARS{suffix}.fd"
        if code.is_file() and variables.is_file():
            return code, variables
    raise FileNotFoundError(f"no matching OVMF code and variables images in {OVMF}")


def netdev_arguments(network=False, capture=None, restrict=False, forwards=()):
    """The QEMU arguments of the guest's NIC.

    `network` attaches user-mode networking: the guest reaches the host through 10.0.2.2. `restrict`
    adds QEMU's `restrict=on` (T082): QEMU then isolates the guest from the host, so 10.0.2.2 is not
    reachable either, and only explicitly configured forwards would be (none are used now; the test
    servers were on `guestfwd`, which lost every connection after the first, see docs/firefox.md).
    """
    if not network:
        return ["-nic", "none"]
    netdev = "user,id=net0"
    if restrict:
        netdev += ",restrict=on"
    for forward in forwards:
        # HATOS (#597): `forwards` are (host port, guest port) pairs on the host's loopback.
        netdev += f",hostfwd=tcp:127.0.0.1:{int(forward[0])}-:{int(forward[1])}"
    args = ["-netdev", netdev, "-device", "virtio-net-pci,disable-legacy=on,netdev=net0"]
    if capture is not None:
        # HATOS diagnostic (T082): every frame the guest's NIC sends or receives, in a pcap file.
        args += ["-object", f"filter-dump,id=capture0,netdev=net0,file={capture}"]
    return args


def boot(directory, scratch, graphical, *, kernel=None, cosmic=False,
         data_disk=None, desktop_memory=False, audio=None, network=False, restrict=False, capture=None,
         forwards=(), cpus=4):
    if kernel is None:
        kernel = BUILD / "boot.efi"
    machine = "q35,accel=kvm,max-ram-below-4g=3328M" if cosmic else "q35,accel=tcg,max-ram-below-4g=3328M" if desktop_memory else "q35,accel=tcg"
    cpu = "host" if cosmic else "max"
    memory = "8192" if cosmic else "4096" if desktop_memory else "1536"
    video = ["-vga", "none", "-device", "virtio-vga"] if cosmic else ["-vga", "std"]
    name = "HATOS COSMIC VM" if cosmic else "HATOS Desktop"
    esp = scratch / "esp.raw"
    with esp.open("xb") as image:
        image_mib = (kernel.stat().st_size + MIB - 1) // MIB
        image.truncate(max(64, image_mib + 16) * MIB)
    subprocess.run(["mkfs.fat", "-F", "32", esp], check=True)
    subprocess.run(["mmd", "-i", esp, "::/EFI", "::/EFI/BOOT"], check=True)
    subprocess.run(["mcopy", "-i", esp, kernel, "::/EFI/BOOT/BOOTX64.EFI"], check=True)
    code, template = firmware_images()
    variables = scratch / "vars.fd"
    shutil.copyfile(template, variables)
    storage = []
    if data_disk is not None:
        storage.extend((
            "-drive", f"if=none,id=data,format=raw,cache=writeback,file={qemu_path(data_disk)}",
            "-device", "virtio-blk-pci,drive=data,disable-legacy=on",
        ))
    nic = netdev_arguments(network, capture, restrict, forwards)
    audio_args = []
    if audio == "wav":
        recording = qemu_path(directory / "virtio-sound.wav")
        audio_args.extend(("-audiodev", f"wav,id=cosmic-audio,path={recording},out.frequency=48000"))
    elif audio == "pipewire":
        audio_args.extend(("-audiodev", "pipewire,id=cosmic-audio"))
    if audio_args:
        audio_args.extend(("-device", "virtio-sound-pci,audiodev=cosmic-audio,streams=1"))
    # Fixed QEMU executable, no shell, and comma-escaped filenames.
    # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args
    return subprocess.Popen([
        "qemu-system-x86_64", "-machine", machine, "-cpu", cpu, "-name", name,
        "-smp", str(int(cpus)), "-m", memory, "-display", "gtk" if graphical else "none", *video,
        "-monitor", "none", *nic, "-no-reboot",
        "-serial", f"file:{directory / 'serial.log'}",
        "-qmp", f"unix:{qemu_path(scratch / 'qmp')},server=on,wait=off",
        "-drive", f"if=pflash,format=raw,readonly=on,file={qemu_path(code)}",
        "-drive", f"if=pflash,format=raw,file={qemu_path(variables)}",
        "-drive", f"if=none,id=efi,format=raw,file={qemu_path(esp)}",
        "-device", "ide-hd,drive=efi,bootindex=0",
        *storage, *audio_args,
    ], cwd=ROOT)


def wait_serial(vm, serial, marker, timeout=45):
    deadline = time.monotonic() + timeout
    while vm.poll() is None and time.monotonic() < deadline:
        if serial.is_file() and marker in serial.read_text(errors="replace"):
            return
        time.sleep(0.15)
    raise RuntimeError(f"Guest did not report {marker!r}. See {serial}")


def notes_region(screenshot):
    """Read the upper-left area of the Notes editor, clear of the pointer."""
    magic, shape, levels, rgb = screenshot.read_bytes().split(b"\n", 3)
    width, height = map(int, shape.split())
    if magic != b"P6" or levels != b"255" or len(rgb) != width * height * 3:
        raise RuntimeError(f"Unexpected QEMU screenshot format in {screenshot}")
    left, right = width * 4 // 100, width * 25 // 100
    top, bottom = height * 21 // 100, height * 28 // 100
    return b"".join(rgb[(y * width + left) * 3:(y * width + right) * 3]
                    for y in range(top, bottom))


def verify_desktop(vm, directory, qmp):
    serial = directory / "serial.log"
    for marker in (
        "HATOS x86 kernel: ExitBootServices succeeded",
        "HATOS system manager PID 1 target=graphical.target",
        "WAYLAND FRAME PRESENTED",
        "APP FOCUS: launcher",
        "INPUT DEVICE READY: HATOS PS/2 Keyboard",
        "INPUT DEVICE READY: HATOS PS/2 Mouse",
    ):
        wait_serial(vm, serial, marker)

    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(5)
        connection.connect(str(qmp))
        with connection.makefile("rwb", buffering=0) as stream:
            if "QMP" not in json.loads(stream.readline()):
                raise RuntimeError("QEMU monitor did not identify itself")

            def command(name, **arguments):
                return qmp_request(stream, name, arguments or None)

            def capture(name):
                screenshot = directory / f"{name}.ppm"
                command("screendump", filename=str(screenshot))
                return notes_region(screenshot)

            command("qmp_capabilities")
            launcher = capture("launcher")
            # The pointer starts at guest coordinate (512, 384). The Notes
            # card contains (272, 384), reached with two PS/2-safe steps.
            for _ in range(2):
                command("input-send-event", events=[
                    {"type": "rel", "data": {"axis": "x", "value": -120}},
                ])
                time.sleep(0.2)
            for down in (True, False):
                command("input-send-event", events=[
                    {"type": "btn", "data": {"button": "left", "down": down}},
                ])
                time.sleep(0.2)
            wait_serial(vm, serial, "APP FOCUS: notes")
            for _ in range(25):
                empty = capture("notes-empty")
                if sum(a != b for a, b in zip(launcher, empty, strict=True)) > 200:
                    break
                time.sleep(0.2)
            else:
                raise RuntimeError("Notes did not replace the launcher on screen")
            for key in "hatos":
                command("human-monitor-command", **{"command-line": f"sendkey {key} 60"})
                time.sleep(0.2)
            for _ in range(25):
                typed = capture("notes-typed")
                if sum(a != b for a, b in zip(empty, typed, strict=True)) > 200:
                    return
                time.sleep(0.2)
            raise RuntimeError("Notes did not display keyboard input")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--cosmic", action="store_true")
    parser.add_argument("--data-disk", type=Path, help="Ext4 data image for the native guest")
    parser.add_argument("--desktop-memory", action="store_true", help="Use the 20 GiB persistent desktop profile")
    parser.add_argument("--audio", choices=("wav", "pipewire"))
    parser.add_argument("--network", action="store_true", help="Attach user-mode VirtIO Ethernet to the COSMIC data VM")
    args = parser.parse_args()
    if args.network and not (args.cosmic and args.data_disk):
        parser.error("--network requires --cosmic and --data-disk")
    if args.audio and not args.cosmic:
        parser.error("--audio requires --cosmic")
    if args.cosmic and args.smoke:
        parser.error("the COSMIC file test runs in an interactive guest")
    build = ROOT / "build/x86-cosmic" if args.cosmic else BUILD
    data_disk = args.data_disk.resolve() if args.data_disk else None
    if data_disk is not None and not data_disk.is_file():
        parser.error("--data-disk requires a regular ext4 image")
    if args.desktop_memory and (args.cosmic or data_disk is None):
        parser.error("--desktop-memory requires a stock desktop with --data-disk")
    image = "boot-data.efi" if data_disk else "boot.efi"
    if args.desktop_memory:
        image = "boot-data-desktop-memory.efi"
    kernel = build / image
    if not kernel.is_file():
        recipe = "build-x86-cosmic" if args.cosmic else "build-x86-rust-desktop"
        if args.desktop_memory:
            parser.error("run just run-x86-rust-persistent-large with the ext4 image")
        if data_disk:
            parser.error(f"build the data-enabled guest with HATOS_X86_RUST_DATA=1 just {recipe}")
        parser.error(f"run just {recipe} first")
    directory = Path(tempfile.mkdtemp(prefix="guest-", dir=build))
    print(f"VM artifacts: {directory}", flush=True)
    with tempfile.TemporaryDirectory(prefix="hatos-x86-desktop-") as temporary:
        scratch = Path(temporary)
        vm = boot(
            directory, scratch, graphical=not args.smoke, kernel=kernel,
            cosmic=args.cosmic, data_disk=data_disk, desktop_memory=args.desktop_memory,
            audio=args.audio, network=args.network,
        )
        try:
            if args.smoke:
                verify_desktop(vm, directory, scratch / "qmp")
                print("PASS: x86-64 Rust kernel, stock Wayland desktop, mouse and keyboard")
            else:
                raise SystemExit(vm.wait())
        finally:
            if vm.poll() is None:
                vm.terminate()
                try:
                    vm.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    vm.kill()
                    vm.wait()
            if args.audio == "wav":
                recording = directory / "virtio-sound.wav"
                if recording.is_file():
                    finalize_qemu_wav(recording)


if __name__ == "__main__":
    main()
