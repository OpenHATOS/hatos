#!/usr/bin/env python3
"""Run the HATOS Linux x86-64 Q35/OVMF guest or its end-to-end smoke."""
import argparse
import fcntl
import json
import os
from pathlib import Path
from shlex import join as shlex_join
import shutil
import socket
import subprocess
import tempfile
import time

from hatos_launch import qmp_request
from smoke_common import ssh_base, wait_ready

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / "build/x86-linux"
OVMF = Path(os.environ.get("OVMF_DIR", "/usr/share/edk2/ovmf"))
MIB = 1024 * 1024


def run(*argv, **kwargs):
    subprocess.run(argv, check=True, stdout=subprocess.DEVNULL, **kwargs)


def allocate(path, mib):
    with path.open("xb") as handle:
        handle.truncate(mib * MIB)


def make_disk(path, partitions):
    """Create a GPT disk from a list of MiB-aligned (file, type) partitions."""
    sizes = [volume.stat().st_size // MIB for volume, _ in partitions]
    with tempfile.TemporaryDirectory(prefix=".disk-", dir=path.parent) as temporary:
        staged = Path(temporary) / "disk"
        allocate(staged, sum(sizes) + 2)
        start = 1
        table = ["label: gpt"]
        for (_, kind), size in zip(partitions, sizes):
            table.append(f"start={start * 2048},size={size * 2048},type={kind}")
            start += size
        run("sfdisk", staged, input=("\n".join(table) + "\n").encode())
        start = 1
        for (volume, _), size in zip(partitions, sizes):
            run("dd", f"if={volume}", f"of={staged}", "bs=1M", f"seek={start}",
                "conv=notrunc,sparse", "status=none")
            start += size
        os.link(staged, path)  # Publish without overwriting an existing disk.


def make_efi_filesystem(esp, image, destination):
    allocate(esp, 64)
    run("mkfs.fat", "-F", "32", esp)
    run("mmd", "-i", esp, "::/EFI", f"::/EFI/{destination.parent.name}")
    run("mcopy", "-i", esp, image, f"::{destination}")


def make_efi(directory):
    with tempfile.TemporaryDirectory(dir=directory) as temporary:
        esp = Path(temporary) / "esp"
        make_efi_filesystem(esp, BUILD / "boot.efi", Path("/EFI/BOOT/BOOTX64.EFI"))
        disk = directory / "boot.raw"
        make_disk(disk, [(esp, "U")])
    return disk


def qemu_path(path):
    return str(path).replace(",", ",,")


def launch(directory, disk, port, accel, graphical=False, *, ota=False):
    storage = disk or directory / "storage.raw"
    if ota:
        if disk is None or not disk.is_file():
            raise ValueError("OTA requires a provisioned VM disk")
        drives = [
            "-drive", f"if=none,id=ota,format=raw,file={qemu_path(storage)}",
            "-device", "virtio-blk-pci,drive=ota,bootindex=0",
            "-device", "i6300esb", "-action", "watchdog=reset",
        ]
    else:
        with (BUILD / "build.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_SH)
            boot = make_efi(directory)
            if not storage.exists():
                make_disk(storage, [
                    (BUILD / "root.ext4", "linux"), (BUILD / "data.ext4", "linux"),
                ])
        drives = [
            "-drive", f"if=none,id=esp,format=raw,file={qemu_path(boot)}",
            "-device", "ide-hd,drive=esp,bootindex=0",
            "-drive", f"if=virtio,format=raw,file={qemu_path(storage)}",
        ]
    variables = directory / "vars.fd"
    shutil.copyfile(OVMF / "OVMF_VARS.fd", variables)
    qmp = directory / "qmp"
    cpu = "host" if accel == "kvm" else "max"
    # Fixed QEMU executable, no shell, and comma-escaped filenames.
    # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args
    return subprocess.Popen([
        "qemu-system-x86_64", "-machine", f"q35,accel={accel}", "-cpu", cpu,
        "-smp", "2", "-m", "1536", "-display", "gtk" if graphical else "none",
        "-vga", "std", "-monitor", "none", "-serial", f"file:{directory / 'serial.log'}",
        "-qmp", f"unix:{qemu_path(qmp)},server=on,wait=off", "-no-reboot",
        "-drive", f"if=pflash,format=raw,readonly=on,file={qemu_path(OVMF / 'OVMF_CODE.fd')}",
        "-drive", f"if=pflash,format=raw,file={qemu_path(variables)}",
        *drives,
        "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-10.0.2.15:22",
        "-device", "virtio-net-pci,netdev=net0",
        "-device", "qemu-xhci", "-device", "usb-kbd", "-device", "usb-tablet",
    ], cwd=ROOT)


def ssh_command(port, timeout=30):
    base = ssh_base(port, BUILD / "ssh")

    def ssh(command):
        return subprocess.run(
            [*base, "hatos@127.0.0.1", command],
            capture_output=True, text=True, timeout=timeout,
        )
    return ssh


def success(result):
    if result.returncode:
        raise RuntimeError(f"Guest command failed: {result.stderr}\n{result.stdout}")
    return result.stdout


def wait_for_log(read, marker, vm, timeout=45):
    deadline = time.monotonic() + timeout
    while vm.poll() is None and time.monotonic() < deadline:
        if marker in read():
            return
        time.sleep(0.2)
    raise RuntimeError(f"Guest did not report {marker!r}")


def verify_graphics(directory, ssh, vm):
    def journal():
        return success(ssh("/bin/hatosctl logs"))
    wait_for_log(journal, "APP FOCUS: launcher", vm)
    for marker in (
        "FRAMEBUFFER: 1024x768 XRGB8888 pitch=4096",
        "INPUT DEVICE READY: QEMU QEMU USB Tablet",
        "INPUT DEVICE READY: QEMU QEMU USB Keyboard",
    ):
        wait_for_log(journal, marker, vm)
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(5)
        sock.connect(str(directory / "qmp"))
        with sock.makefile("rwb", buffering=0) as wire:
            if "QMP" not in json.loads(wire.readline()):
                raise RuntimeError("QEMU monitor did not identify itself")

            def command(name, **arguments):
                return qmp_request(wire, name, arguments or None)

            def capture(name):
                shot = directory / f"{name}.ppm"
                command("screendump", filename=str(shot))
                magic, size, levels, pixels = shot.read_bytes().split(b"\n", 3)
                if (magic, size, levels, len(pixels)) != (b"P6", b"1024 768", b"255", 1024 * 768 * 3):
                    raise RuntimeError("unexpected OVMF screenshot geometry")
                return b"".join(pixels[(y * 1024 + 65) * 3:(y * 1024 + 150) * 3]
                                for y in range(167, 198))

            def click(x, y):
                command("input-send-event", events=[
                    {"type": "abs", "data": {"axis": "x", "value": round(x / 1023 * 32767)}},
                    {"type": "abs", "data": {"axis": "y", "value": round(y / 767 * 32767)}},
                ])
                time.sleep(0.15)
                for down in (True, False):
                    command("input-send-event", events=[
                        {"type": "btn", "data": {"button": "left", "down": down}},
                    ])
                    time.sleep(0.1)

            command("qmp_capabilities")
            time.sleep(0.5)
            launcher = capture("launcher")
            click(200, 440)
            wait_for_log(journal, "APP FOCUS: notes", vm)
            click(310, 260)
            time.sleep(0.5)
            empty = capture("notes-empty")
            if launcher == empty:
                raise RuntimeError("Notes did not replace the launcher on screen")
            for key in "hatosvm":
                command("human-monitor-command", **{"command-line": f"sendkey {key} 60"})
                time.sleep(0.2)
            for _ in range(25):
                time.sleep(0.2)
                typed = capture("notes-typed")
                if sum(a != b for a, b in zip(empty, typed)) > 200:
                    return
            raise RuntimeError("Notes did not display keyboard input")


def stop(vm):
    if vm.poll() is None:
        vm.terminate()
        try:
            vm.wait(timeout=10)
        except subprocess.TimeoutExpired:
            vm.kill()
            vm.wait()


def smoke(directory, port, accel):
    storage = directory / "storage.raw"
    for attempt in range(2):
        artifacts = directory / f"boot-{attempt + 1}"
        artifacts.mkdir()
        vm = launch(artifacts, storage, port, accel)
        try:
            ssh = ssh_command(port)
            wait_ready(vm, ssh)
            if success(ssh("uname -m")).strip() != "x86_64":
                raise RuntimeError("guest machine is not x86-64")
            mounted = success(ssh("cat /proc/self/mountinfo"))
            if " / / ro," not in mounted or " / /data rw," not in mounted:
                raise RuntimeError("guest root/data mounts have unexpected modes")
            marker = "/data/home/root/x86-storage-marker"
            if attempt == 0:
                verify_graphics(artifacts, ssh, vm)
                success(ssh(f"echo x86-persistent > {marker} && sync"))
                success(ssh("/bin/hatosctl isolate console.target"))
                wait_for_log(
                    lambda: success(ssh("/bin/hatosctl status console.service")),
                    "console.service active pid=", vm,
                )
            elif success(ssh(f"cat {marker}")).strip() != "x86-persistent":
                raise RuntimeError("guest data did not survive reboot")
            ssh("/bin/hatosctl poweroff")
            if vm.wait(timeout=45):
                raise RuntimeError("guest failed to power off")
            serial = (artifacts / "serial.log").read_text(errors="replace")
            for marker in ("efi: EFI v", "HATOS PID 1 running from switched root", "Power down"):
                if marker not in serial:
                    raise RuntimeError(f"serial log does not contain {marker!r}")
        finally:
            stop(vm)
    print(f"PASS: x86-64 Linux EFI boot, storage, SSH, console, Wayland and USB input. Artifacts: {directory}")


def rack_disk(directory):
    payload = directory / "payload"
    payload.mkdir()
    guest_ui = BUILD / "guest-target/x86_64-unknown-linux-musl/release/hatos-ui"
    data = directory / "seed.ext4"
    with (BUILD / "build.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_SH)
        shutil.copy2(guest_ui, payload / "hatos-ui")
        shutil.copyfile(BUILD / "data.ext4", data)
    archive = directory / "packages.tar"
    with tempfile.TemporaryDirectory(prefix="rack-sign-") as secret:
        key = Path(secret) / "key.pem"
        run("openssl", "genpkey", "-algorithm", "Ed25519", "-out", key)
        public = subprocess.check_output(
            ["openssl", "pkey", "-in", key, "-pubout", "-outform", "DER"]
        )[-32:].hex()
        (directory / "trust.json").write_text(json.dumps({
            "repository": "rack-smoke", "ed25519_public_key": public,
            "not_before_unix": 1000000000,
        }))
        packages = []
        for schema in (1, 2):
            package = directory / f"fixture-{schema}.tar.gz"
            run("python3", ROOT / "scripts/rack-pack.py", "--id", "rack-fixture",
                "--version", f"{schema}.0.0", "--base-min", "1", "--base-max", "1",
                "--data-schema", str(schema), "--licenses", "MIT", "--source-revision", "smoke",
                "--wayland", "Rack Fixture", "hatos-ui", "--payload", payload, "--output", package)
            packages.append(package)
        run("python3", ROOT / "scripts/rack-catalog.py", "--repository", "rack-smoke",
            "--revision", "1", "--expires-unix", str(int(time.time()) + 86400),
            "--key", key, "--output", archive, *packages)
    for name in ("packages.tar", "trust.json"):
        run("debugfs", "-w", "-R", f"write {name} /{name}", data, cwd=directory)
    disk = directory / "storage.raw"
    with (BUILD / "build.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_SH)
        make_disk(disk, [(BUILD / "root.ext4", "linux"), (data, "linux")])
    data.unlink()
    return disk


def select_rack_tile(directory):
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(5)
        connection.connect(str(directory / "qmp"))
        with connection.makefile("rwb", buffering=0) as wire:
            if "QMP" not in json.loads(wire.readline()):
                raise RuntimeError("QEMU monitor did not identify itself")
            qmp_request(wire, "qmp_capabilities")
            for key in ("down", "down", "down", "ret"):
                qmp_request(wire, "human-monitor-command", {"command-line": f"sendkey {key} 60"})
                time.sleep(0.3)


def smoke_rack(directory, port, accel):
    disk = rack_disk(directory)
    rack = "/bin/rack --trust /data/trust.json"
    for attempt in (1, 2):
        artifacts = directory / f"boot-{attempt}"
        artifacts.mkdir()
        vm = launch(artifacts, disk, port, accel)
        try:
            ssh = ssh_command(port)
            wait_ready(vm, ssh)

            def serial():
                return (artifacts / "serial.log").read_text(errors="replace")

            wait_for_log(serial, "APP FOCUS: launcher", vm)
            if attempt == 1:
                success(ssh(f"{rack} import /data/packages.tar"))
                success(ssh(f"{rack} install rack-fixture@1.0.0"))
                success(ssh(f"{rack} install rack-fixture@2.0.0"))
            listing = success(ssh(f"{rack} list"))
            expected = "2.0.0" if attempt == 1 else "1.0.0"
            if f"rack-fixture {expected}-r0" not in listing:
                raise RuntimeError(f"Rack selected the wrong release: {listing!r}")
            time.sleep(2)
            select_rack_tile(artifacts)
            if attempt == 1:
                wait_for_log(serial, "APP FOCUS: rack-fixture@", vm)
                marker = "/root/.local/share/hatos/rack/apps/rack-fixture/.rack-data-schema"
                if success(ssh(f"cat {marker}")).strip() != "2":
                    raise RuntimeError("Rack failed to advance the app data schema")
                success(ssh(f"{rack} rollback"))
            else:
                wait_for_log(serial, "rack-fixture data requires schema 2", vm)
                if "APP START: rack-fixture@" in serial():
                    raise RuntimeError("Rack unexpectedly started the older package")
            ssh("/bin/hatosctl poweroff")
            if vm.wait(timeout=45):
                raise RuntimeError("guest failed to power off")
        finally:
            stop(vm)
    print(f"PASS: x86-64 Rack launched schema 2 and blocked the older app after reboot. Artifacts: {directory}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--smoke", action="store_true")
    modes.add_argument("--rack-smoke", action="store_true")
    parser.add_argument("--disk", type=Path, help="Persistent GPT guest disk for interactive use")
    parser.add_argument("--ssh-port", type=int)
    parser.add_argument("--accel", choices=("kvm", "tcg"), default="kvm")
    args = parser.parse_args()
    if (args.smoke or args.rack_smoke) and args.disk is not None:
        parser.error("the smoke uses a disposable disk")
    if args.ssh_port is not None and not 1 <= args.ssh_port <= 65535:
        parser.error("--ssh-port must be between 1 and 65535")
    if not (BUILD / "boot.efi").is_file():
        parser.error("run just build-x86-linux first")
    port = args.ssh_port
    if port is None:
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
    directory = Path(tempfile.mkdtemp(prefix="guest-", dir=BUILD))
    print(f"VM artifacts: {directory}", flush=True)
    if args.rack_smoke:
        smoke_rack(directory, port, args.accel)
    elif args.smoke:
        smoke(directory, port, args.accel)
    else:
        disk = args.disk.resolve() if args.disk else None
        if disk is not None and disk.exists() and not disk.is_file():
            parser.error("--disk must be a regular image file")
        print(f"SSH: {shlex_join([*ssh_base(port, BUILD / 'ssh'), 'hatos@127.0.0.1'])}", flush=True)
        vm = launch(directory, disk, port, args.accel, graphical=True)
        try:
            raise SystemExit(vm.wait())
        finally:
            stop(vm)


if __name__ == "__main__":
    main()
