#!/usr/bin/env python3
"""Build, check, and launch the partitioned HATOS SD image."""

import argparse
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import re
import socket
import struct
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
BUILD = ROOT / "build"
LOCK_VAR = "HATOS_BUILD_LOCK_FD"
FIXTURE_FLAGS = {"hatos.disposable_vm", "hatos.ext4.defer_checkpoint"}
PI_FIRMWARE = ("bootcode.bin", "start.elf", "fixup.dat", "bcm2710-rpi-3-b.dtb", "overlays/disable-bt.dtbo")
IMAGE_TOOL = ("cargo", "run", "--locked", "--release", "--quiet", "-p", "hatos-image", "--")


def finalize_qemu_wav(recording):
    """Fill the sizes on an unfinished QEMU stereo S16LE 48 kHz WAV."""
    unfinished = struct.pack("<4sI4s4sIHHIIHH4sI",
                             b"RIFF", 0, b"WAVE", b"fmt ", 16, 1, 2,
                             48000, 192000, 4, 16, b"data", 0)
    with recording.open("r+b") as audio:
        if audio.read(len(unfinished)) != unfinished:
            return
        size = audio.seek(0, os.SEEK_END)
        payload_size = size - len(unfinished)
        if payload_size % 4 or size - 8 > 0xffffffff:
            raise RuntimeError(f"Invalid QEMU WAV recording size. See {recording}")
        audio.seek(4)
        audio.write(struct.pack("<I", size - 8))
        audio.seek(40)
        audio.write(struct.pack("<I", payload_size))


@contextmanager
def build_lock(exclusive):
    BUILD.mkdir(exist_ok=True)
    path = BUILD / ".build.lock"
    inherited = os.environ.get(LOCK_VAR)
    if inherited is not None:
        fd = int(inherited)
        if not os.path.samestat(os.fstat(fd), path.stat()):
            raise ValueError("HATOS build lock descriptor does not refer to this checkout")
        if exclusive:
            fcntl.flock(fd, fcntl.LOCK_EX)
        yield fd
        return
    with path.open("a") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX if exclusive else fcntl.LOCK_SH)
        yield handle.fileno()


def run_build(command, fd, env=None):
    subprocess.run(command, cwd=ROOT, check=True, pass_fds=(fd,),
                   env={**os.environ, **(env or {}), LOCK_VAR: str(fd)})


def artifacts(kernel, graphical=False):
    if kernel == "rust":
        directory = BUILD / "rust-kernel"
        return directory, directory / "Image", directory / "qemu-raspi3b.dtb"
    directory = BUILD / "linux-qemu"
    dtb = BUILD / ("qemu-pi3-display.dtb" if graphical else "qemu-pi3.dtb")
    return directory, directory / "arch/arm64/boot/Image", dtb


def generation(directory):
    try:
        token = (directory / "generation").read_text().strip()
    except FileNotFoundError:
        token = ""
    if not re.fullmatch("[0-9a-f]{32}", token):
        raise RuntimeError(f"No completed kernel build in {directory}")
    return token


def pi_layout():
    """The Pi card layout from HATOS_PI_LAYOUT: single (default) or ab1 (A/B slots, issue #93)."""
    layout = os.environ.get("HATOS_PI_LAYOUT", "single")
    if layout not in ("single", "ab1"):
        raise ValueError("HATOS_PI_LAYOUT must be single or ab1")
    return layout


def update_key():
    """The update verification key to provision into an ab1 image, or None."""
    chosen = os.environ.get("HATOS_UPDATE_KEY")
    path = Path(chosen) if chosen else BUILD / "update-keys/update.pub"
    if path.is_file():
        return path
    if chosen:
        raise FileNotFoundError(f"HATOS_UPDATE_KEY {chosen} is not a file")
    return None


def build_image(kernel, image, fd, reset=False, pi=False):
    extra = os.environ.get("HATOS_EXTRA_CMDLINE", "").split()
    if any(arg.partition("=")[0] in FIXTURE_FLAGS for arg in extra):
        raise ValueError("checkpoint and disposable VM flags are reserved for disposable QEMU tests")
    boot_dir = None
    pi_variant = None
    if pi:
        if kernel != "rust":
            raise ValueError("Pi SD packaging uses the Rust kernel")
        firmware = os.environ.get("HATOS_PI_BOOT_DIR")
        if not firmware:
            raise ValueError("Set HATOS_PI_BOOT_DIR to the Pi 3 B firmware directory")
        boot_dir = Path(firmware).resolve()
        for name in PI_FIRMWARE:
            if not (boot_dir / name).is_file():
                raise FileNotFoundError(f"Missing Pi 3 B firmware file {boot_dir / name}")
        requested = os.environ.get("HATOS_PI_KERNEL8", "hatos")
        if requested not in ("hatos", "uartboot"):
            raise ValueError("HATOS_PI_KERNEL8 must be hatos or uartboot")
        pi_variant = "sdroot" if requested == "hatos" else "uartboot"
        if pi_layout() == "ab1":
            if requested != "hatos":
                raise ValueError("HATOS_PI_LAYOUT=ab1 boots hatos-boot; leave HATOS_PI_KERNEL8 unset")
            pi_variant = "hatos-boot"
    env = {}
    if os.environ.get("HATOS_JOURNAL_FORWARD") and not os.environ.get("HATOS_JOURNAL_TLS_DIR"):
        config = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
        env["HATOS_JOURNAL_TLS_DIR"] = str(config / "hatos-logd/tls")
    run_build(("just", "build-rust-kernel" if kernel == "rust" else "build-linux"), fd, env)
    directory, binary, dtb = artifacts(kernel)
    token = generation(directory)
    args = [
        *IMAGE_TOOL, "build", "--image", str(image), "--rootfs-list", str(directory / "rootfs.list"),
        "--data-layout", "config/data-layout",
    ]
    boot_files = [("Image", binary), ("raspi3b.dtb", dtb), ("generation", directory / "generation")]
    ab1 = pi_variant == "hatos-boot"
    if ab1:
        # The slots carry the kernel as /boot/Image; p1 holds only firmware and hatos-boot.
        boot_files = [("generation", directory / "generation")]
        args.extend(("--layout", "ab1", "--slot-kernel", str(binary)))
        root_key = os.environ.get("HATOS_UPDATE_ROOT_KEY")
        if root_key:
            if os.environ.get("HATOS_UPDATE_KEY"):
                raise ValueError("Set only one of HATOS_UPDATE_ROOT_KEY and HATOS_UPDATE_KEY")
            args.extend(("--update-root-key", root_key))
        else:
            key = update_key()
            if key is not None:
                args.extend(("--update-key", str(key)))
            else:
                print("HATOS SD: no update key; set HATOS_UPDATE_ROOT_KEY for managed cards "
                      "or HATOS_UPDATE_KEY for demo cards")
        run_build(("just", "build-boot"), fd)
    if boot_dir is not None:
        if pi_variant == "uartboot":
            run_build(("just", "build-uartboot"), fd)
            run_build(("bash", "scripts/build-rust-slim.sh", "sdroot"), fd, {
                "HATOS_EXTRA_CMDLINE":
                    f"hatos.root=LABEL=hatos-root hatos.target=graphical.target hatos.generation={token}"
            })
        staged = BUILD / "pi3-sdroot-boot"
        run_build(("python3", "scripts/install-pi3-sd.py", "--variant", pi_variant, "--boot-dir",
                   str(staged), "--generation", str(directory / "generation")), fd)
        boot_files.extend((name, boot_dir / name) for name in PI_FIRMWARE)
        staged_names = ("kernel8.img", "config.txt") if ab1 else ("kernel8.img", "config.txt", "cmdline.txt")
        boot_files.extend((name, staged / name) for name in staged_names)
    else:
        boot_files.append(("cmdline.txt", ROOT / "config/cmdline.txt"))
    for name, source in boot_files:
        args.extend(("--boot", f"{name}={source}"))
    if reset:
        args.append("--reset")
    run_build(args, fd)


def checked_generation(kernel, image):
    token = generation(artifacts(kernel)[0])
    line = subprocess.check_output(
        (*IMAGE_TOOL, "probe", "--image", str(image), "--p1-only"), cwd=ROOT, text=True
    ).strip()
    prefix = "generation="
    if not line.startswith(prefix):
        raise RuntimeError(f"No boot generation in {image}")
    actual = line[len(prefix):]
    if actual != token:
        raise RuntimeError(
            f"HATOS {image} holds generation {actual} but the {kernel} kernel artifacts "
            f"are generation {token}. Run just sd-image-{kernel}."
        )
    return token


def qemu_command(kernel, image, token, port, graphical, pidfile, *, defer_checkpoint=False):
    _, binary, dtb = artifacts(kernel, graphical)
    console = "ttyAMA0,115200"
    if graphical and kernel == "linux":
        console = "tty1"
    target = "graphical.target" if graphical else "console.target"
    cmdline = f"console={console} rdinit=/init hatos.root=LABEL=hatos-root hatos.target={target} hatos.generation={token}"
    if address := os.environ.get("HATOS_JOURNAL_FORWARD"):
        if any(char.isspace() for char in address):
            raise ValueError("The journal forwarding address cannot contain whitespace")
        cmdline += f" hatos.journal_forward={address} hatos.clock_unix={int(time.time())}"
    if not defer_checkpoint:
        # Development telemetry: empty when OpenObserve is not installed or HATOS_OTEL=off.
        if kernel not in ("rust", "linux") or not 0 < int(port) < 65536:
            raise ValueError("telemetry arguments need the rust or linux kernel and a TCP port")
        otel = subprocess.run(
            ("bash", str(ROOT / "scripts/otel-env.sh"), "qemu", str(int(port))),
            check=True, capture_output=True, text=True,
            env={**os.environ, "HATOS_KERNEL": "rust" if kernel == "rust" else "linux"},
        ).stdout.strip()
        if otel:
            cmdline += f" {otel}"
    if defer_checkpoint:
        if (kernel != "rust" or graphical or pidfile is None
                or not image.resolve().is_relative_to((BUILD / "fixtures").resolve())):
            raise ValueError("checkpoint deferral requires a headless Rust QEMU fixture and PID file")
        cmdline += " hatos.disposable_vm=1 hatos.ext4.defer_checkpoint=1"
    drive = str(image).replace(",", ",,")
    command = [
        "qemu-system-aarch64", "-M", "raspi3b", "-m", "1G", "-smp", "4",
        "-kernel", str(binary), "-dtb", str(dtb), "-drive", f"if=sd,format=raw,file={drive}",
        "-device", "usb-net,netdev=net0,mac=52:54:00:12:34:56",
        "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-10.0.2.15:22",
        "-append", cmdline, "-display", "gtk" if graphical else "none",
        "-serial", "vc" if graphical else "stdio", "-monitor", "none",
    ]
    if graphical:
        command.extend((
            "-global", "bcm2835-fb.xres=1024", "-global", "bcm2835-fb.yres=768",
            "-device", "usb-kbd", "-device", "usb-mouse" if kernel == "rust" else "usb-tablet",
            "-daemonize",
        ))
    if pidfile:
        command.extend(("-pidfile", str(pidfile)))
    return command


def qmp_request(stream, command, arguments=None):
    request = {"execute": command}
    if arguments is not None:
        request["arguments"] = arguments
    stream.write(json.dumps(request).encode() + b"\n")
    while line := stream.readline():
        reply = json.loads(line)
        if "error" in reply:
            raise RuntimeError(f"QEMU rejected {command} with {reply['error']}")
        if "return" in reply:
            return reply["return"]
    raise RuntimeError("QEMU closed its monitor before replying")


def wait_for_qemu(process, monitor, daemon):
    deadline = time.monotonic() + 60
    with socket.socket(socket.AF_UNIX) as connection:
        while True:
            try:
                connection.connect(str(monitor))
                break
            except (FileNotFoundError, ConnectionRefusedError):
                code = process.poll()
                if code is not None and (code != 0 or not daemon):
                    raise RuntimeError(f"QEMU exited during startup (status {code})") from None
                if time.monotonic() >= deadline:
                    raise RuntimeError("QEMU did not open its monitor within 60 seconds") from None
                time.sleep(0.05)
        connection.settimeout(max(0.1, deadline - time.monotonic()))
        with connection.makefile("rwb", buffering=0) as wire:
            if "QMP" not in json.loads(wire.readline()):
                raise RuntimeError("QEMU monitor did not identify itself")
            qmp_request(wire, "qmp_capabilities")
            qmp_request(wire, "query-status")


def launch(kernel, image, port, graphical=False, build=False, pidfile=None, *, defer_checkpoint=False):
    with tempfile.TemporaryDirectory(prefix="hatos-qmp-") as temporary:
        monitor = Path(temporary) / "qmp"
        with build_lock(build) as fd:
            if build:
                build_image(kernel, image, fd)
            token = checked_generation(kernel, image)
            args = qemu_command(kernel, image, token, port, graphical, pidfile,
                                defer_checkpoint=defer_checkpoint)
            with subprocess.Popen([*args, "-qmp", f"unix:{monitor},server=on,wait=off"],
                                  cwd=ROOT, close_fds=True) as process:
                try:
                    wait_for_qemu(process, monitor, graphical)
                    if graphical:
                        return process.wait(timeout=10)
                    # The running VM holds the image lock itself. Builders for
                    # other images can proceed without waiting for this VM.
                    fcntl.flock(fd, fcntl.LOCK_UN)
                    return process.wait()
                finally:
                    if process.poll() is None:
                        process.terminate()
                        try:
                            process.wait(timeout=10)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="action", required=True)
    locked = modes.add_parser("lock")
    locked.add_argument("command", nargs=argparse.REMAINDER)
    for action in ("image", "image-pi", "boot", "run", "gui", "boot-gui"):
        mode = modes.add_parser(action)
        mode.add_argument("kernel", choices=("rust", "linux"))
        mode.add_argument("--port", type=int, default=2222)
        mode.add_argument("-pidfile", type=Path)
        if action == "boot":
            mode.add_argument("--defer-checkpoint", action="store_true")
    check = modes.add_parser("fsck")
    check.add_argument("mode", choices=("repair", "check", "rollback"))
    args = parser.parse_args()
    image = Path(os.environ.get("HATOS_SD_IMAGE", "build/hatos-sd.img")).resolve()
    if args.action == "fsck":
        with build_lock(args.mode != "check") as fd:
            flag = [] if args.mode == "repair" else ["--" + args.mode]
            run_build((*IMAGE_TOOL, "fsck", "--image", str(image), *flag), fd)
    elif args.action == "lock":
        with build_lock(True) as fd:
            command = args.command[1:] if args.command[:1] == ["--"] else args.command
            run_build(command, fd)
    elif args.action in ("image", "image-pi"):
        with build_lock(True) as fd:
            build_image(args.kernel, image, fd, reset=os.environ.get("HATOS_SD_RESET") == "1",
                        pi=args.action == "image-pi")
    else:
        return launch(args.kernel, image, args.port, graphical=args.action in ("gui", "boot-gui"),
                      build=args.action in ("run", "gui"), pidfile=args.pidfile,
                      defer_checkpoint=getattr(args, "defer_checkpoint", False))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        raise SystemExit(f"HATOS SD: {error}") from None
