#!/usr/bin/env python3
"""Build a disposable x86-64 OTA disk and verify signed updates in QEMU."""

import argparse
from contextlib import contextmanager
import fcntl
from functools import partial
import hashlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import importlib
import json
from pathlib import Path
import socket
import ssl
import subprocess
import tempfile
from threading import Thread
import time

from smoke_common import wait_ready

vm = importlib.import_module("hatos-x86-linux")
IMAGE = vm.ROOT / "target/release/hatos-image"
SELECTOR = vm.ROOT / "kernel/target/x86_64-unknown-uefi/release/hatos-boot-uefi.efi"
RELEASE = "x86-uefi-ota-smoke"
PATH = "/var/lib/hatos/etc-local/update"


def require(output, fragment):
    if fragment not in output:
        raise RuntimeError(f"Expected {fragment!r} in {output!r}")


def certificates(directory):
    base = ("openssl", "req", "-newkey", "rsa:2048", "-noenc")
    vm.run(*base, "-x509", "-days", "2", "-subj", "/CN=HATOS VM OTA smoke CA",
           "-addext", "basicConstraints=critical,CA:TRUE",
           "-keyout", "ca.key", "-out", "ca.pem", cwd=directory, stderr=subprocess.DEVNULL)
    vm.run(*base, "-subj", "/CN=10.0.2.2", "-keyout", "server.key", "-out", "server.csr",
           cwd=directory, stderr=subprocess.DEVNULL)
    (directory / "server.ext").write_text("subjectAltName=IP:10.0.2.2\nextendedKeyUsage=serverAuth\n")
    vm.run("openssl", "x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
           "-CAcreateserial", "-extfile", "server.ext", "-days", "2", "-out", "server.pem",
           cwd=directory)


@contextmanager
def repository(directory):
    served = directory / "repository"
    served.mkdir()
    certificates(directory)
    handler = partial(SimpleHTTPRequestHandler, directory=served)
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(directory / "server.pem", directory / "server.key")
        server.socket = tls.wrap_socket(server.socket, server_side=True)
        (directory / "origin").write_text(f"https://10.0.2.2:{server.server_port}\n")
        worker = Thread(target=server.serve_forever)
        worker.start()
        try:
            yield served
        finally:
            server.shutdown()
            worker.join()


def filesystem_commands(directory, volume, commands):
    script = "\n".join(commands) + "\n"
    run = subprocess.run(
        ["debugfs", "-w", "-f", "/dev/stdin", volume],
        cwd=directory, input=script, text=True, capture_output=True, check=True,
    )
    errors = run.stderr.splitlines()[1:]
    if errors:
        raise RuntimeError(f"Could not populate {volume}: {'; '.join(errors)}")


def provision(directory, served):
    kernel = vm.BUILD / "boot-ota.efi"
    root = vm.BUILD / "root.ext4"
    selector = directory / "selector.fat"
    boot = directory / "initial.fat"
    data = directory / "data.ext4"
    candidate = directory / "candidate.ext4"
    env = directory / "state.raw"
    disk = directory / "storage.raw"
    vm.make_efi_filesystem(selector, SELECTOR, Path("/EFI/BOOT/BOOTX64.EFI"))
    vm.make_efi_filesystem(boot, kernel, Path("/EFI/HATOS/KERNEL.EFI"))
    vm.run(IMAGE, "release", "init-bootenv", "--out", env)
    with env.open("r+b") as file:
        file.truncate(vm.MIB)
    vm.run("cp", "--reflink=auto", "--sparse=always", vm.BUILD / "data.ext4", data)
    vm.run("cp", "--reflink=auto", "--sparse=always", root, candidate)
    vm.run(IMAGE, "release", "keygen", "--out-dir", directory)
    filesystem_commands(directory, data, [
        f"mkdir {PATH}",
        f"write update.pub {PATH}/trusted.pub",
        f"write ca.pem {PATH}/ca.pem",
        f"write origin {PATH}/origin",
    ])
    vm.make_disk(disk, [
        (selector, "U"), (boot, "U"), (boot, "U"), (env, "linux"),
        (root, "linux"), (root, "linux"), (data, "linux"),
    ])
    (directory / "version.txt").write_text(RELEASE + "\n")
    filesystem_commands(directory, candidate, ["write version.txt /etc/hatos/ota-smoke-version"])
    vm.run("resize2fs", "-M", candidate)
    bank_a = directory / "candidate-a.fat"
    bank_b = directory / "candidate-b.fat"
    for bank in (bank_a, bank_b):
        vm.run("cp", "--reflink=auto", boot, bank)
        vm.run("mcopy", "-i", bank, directory / "version.txt", "::/EFI/HATOS/VERSION.TXT")
    signed = directory / "release.hrel"
    key = directory / "update.key"
    vm.run(IMAGE, "release", "build", "--layout", "uefi-ab", "--key", key,
           "--out", signed, "--root-image", candidate, "--kernel", kernel,
           "--boot-a", bank_a, "--boot-b", bank_b, "--version", RELEASE, "--generation", "1")
    channel = served / "channels/demo/x86_64/uefi-ab.json"
    channel.parent.mkdir(parents=True)
    object_path = subprocess.check_output([
        IMAGE, "release", "channel", "--bundle", signed, "--key", key, "--out", channel,
        "--expires-unix", str(int(time.time()) + 3600),
    ], text=True).strip()
    if not object_path.startswith("/releases/x86_64/uefi-ab/1/"):
        raise RuntimeError(f"Incorrect release object path {object_path}")
    release = served / object_path.lstrip("/")
    release.parent.mkdir(parents=True)
    signed.rename(release)
    return disk


@contextmanager
def boot(directory, name, disk, port, accel):
    artifacts = directory / name
    artifacts.mkdir()
    guest = vm.launch(artifacts, disk, port, accel, ota=True)
    try:
        ssh = vm.ssh_command(port)
        wait_ready(guest, ssh)
        yield guest, ssh, artifacts / "serial.log"
    finally:
        vm.stop(guest)


def status(ssh, running, confirmed, generation, trial):
    output = vm.success(ssh("/bin/hatosctl update status"))
    values = dict(line.split(":", 1) for line in output.splitlines())
    for field, value in {
        "running": running, "confirmed": confirmed, "generation": generation, "trial": trial,
    }.items():
        if values[field].strip() != str(value):
            raise RuntimeError(f"Wanted {field}={value}, got {output}")
    print(output, flush=True)


def stop_after(guest, ssh, action):
    result = ssh(f"/bin/hatosctl {action}")
    if result.returncode not in (0, 255):
        vm.success(result)
    if guest.wait(timeout=45):
        raise RuntimeError(f"VM did not exit cleanly after {action}")


def wait_for_watchdog(guest, monitor):
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(165)
        connection.connect(str(monitor))
        with connection.makefile("rwb", buffering=0) as stream:
            if "QMP" not in json.loads(stream.readline()):
                raise RuntimeError("QEMU monitor did not identify itself")
            vm.qmp_request(stream, "qmp_capabilities")
            for line in stream:
                event = json.loads(line)
                if event.get("event") == "WATCHDOG":
                    if event["data"]["action"] != "reset":
                        raise RuntimeError(f"Unexpected watchdog action {event}")
                    break
            else:
                raise RuntimeError("VM exited without a watchdog reset event")
    if guest.wait(timeout=15):
        raise RuntimeError("The VM did not exit cleanly on watchdog reset")


def verify_bank(disk, bank, part):
    with bank.open("rb") as image:
        expected = hashlib.file_digest(image, "sha256").hexdigest()
    table = json.loads(subprocess.check_output(["sfdisk", "--json", disk]))["partitiontable"]
    partition = table["partitions"][part - 1]
    size = partition["size"] * table["sectorsize"]
    if size != bank.stat().st_size:
        raise RuntimeError(f"EFI bank at partition {part} has size {size}")
    digest = hashlib.sha256()
    with disk.open("rb") as image:
        image.seek(partition["start"] * table["sectorsize"])
        remaining = size
        while remaining:
            block = image.read(min(remaining, vm.MIB))
            if not block:
                raise RuntimeError(f"Disk ends inside EFI bank at partition {part}")
            digest.update(block)
            remaining -= len(block)
    if digest.hexdigest() != expected:
        raise RuntimeError(f"EFI bank at partition {part} does not match {bank.name}")


def smoke(directory, disk, port, accel):
    with boot(directory, "a-initial", disk, port, accel) as (guest, ssh, _):
        status(ssh, "a", "a", 0, "none")
        require(vm.success(ssh("uname -m")), "x86_64")
        vm.success(ssh("echo retained > /data/home/root/ota-marker && sync"))
        require(vm.success(ssh("/bin/hatosctl update check")), f"channel release {RELEASE}")
        output = vm.success(vm.ssh_command(port, timeout=600)("/bin/hatosctl update fetch"))
        require(output, f"staged release {RELEASE} in slot b")
        print(output, flush=True)
        stop_after(guest, ssh, "update trial")
    verify_bank(disk, directory / "initial.fat", 2)
    verify_bank(disk, directory / "candidate-b.fat", 3)

    with boot(directory, "b-unconfirmed", disk, port, accel) as (guest, ssh, serial):
        status(ssh, "b", "a", 0, "b (running, unconfirmed)")
        require(vm.success(ssh("cat /etc/hatos/ota-smoke-version")), RELEASE)
        require(serial.read_text(errors="replace"), "HATOS UEFI trial watchdog armed")
        wait_for_watchdog(guest, serial.with_name("qmp"))

    with boot(directory, "a-fallback", disk, port, accel) as (guest, ssh, _):
        status(ssh, "a", "a", 0, "b (failed: never confirmed, fell back)")
        stop_after(guest, ssh, "update trial")

    with boot(directory, "b-trial", disk, port, accel) as (guest, ssh, _):
        status(ssh, "b", "a", 0, "b (running, unconfirmed)")
        require(vm.success(ssh("/bin/hatosctl update confirm")), "slot b confirmed")
        stop_after(guest, ssh, "reboot")

    with boot(directory, "b-confirmed", disk, port, accel) as (guest, ssh, _):
        status(ssh, "b", "b", 1, "none")
        require(vm.success(ssh("cat /data/home/root/ota-marker")), "retained")
        require(vm.success(ssh("/bin/hatosctl update check")), "no release newer than generation 1")
        stop_after(guest, ssh, "update rollback")

    with boot(directory, "a-rollback", disk, port, accel) as (guest, ssh, _):
        status(ssh, "a", "a", 0, "none")
        require(vm.success(ssh("/bin/hatosctl update check")), "no release newer than generation 1")
        stop_after(guest, ssh, "poweroff")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--accel", choices=("kvm", "tcg"), default="kvm")
    args = parser.parse_args()
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    directory = Path(tempfile.mkdtemp(prefix="ota-smoke-", dir=vm.BUILD))
    print(f"VM artifacts: {directory}", flush=True)
    with (vm.BUILD / "build.lock").open("a") as lock, repository(directory) as served:
        fcntl.flock(lock, fcntl.LOCK_SH)
        disk = provision(directory, served)
        smoke(directory, disk, port, args.accel)
    print("PASS: signed HTTPS x86-64 OTA, watchdog fallback, durable confirmation, and rollback")


if __name__ == "__main__":
    main()
