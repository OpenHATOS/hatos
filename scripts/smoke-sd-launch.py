#!/usr/bin/env python3
"""Exercise the standard SD image and boot recipes on both kernels."""
import argparse
import json
import os
from pathlib import Path
import shlex
import signal
import socket
import subprocess
import tempfile
import time

from hatos_launch import (
    IMAGE_TOOL, artifacts as kernel_artifacts, build_lock, checked_generation,
    qemu_command, qmp_request, wait_for_qemu,
)
from rust_smoke_common import read_until
from smoke_common import ssh_base, wait_ready

ROOT = Path(__file__).resolve().parents[1]
BOOT_COMMANDS = {
    "boot": ["just", "boot"],
    "boot-rust-kernel": ["just", "boot-rust-kernel"],
    "boot-linux": ["just", "boot-linux"],
}


def boot(
    recipe, kernel, commands, env, artifacts, *, setup=None, power_cut=False,
    required_boot_lines=(), recovery_detail=None,
):
    generation = subprocess.check_output(
        [*IMAGE_TOOL, "probe", "--p1-only", "--image", env["HATOS_SD_IMAGE"]],
        cwd=ROOT, timeout=30,
    ).strip().removeprefix(b"generation=")
    command = BOOT_COMMANDS[recipe]
    if power_cut:
        kernel = "rust" if kernel == "rust" else "linux"
        pidfile = Path(env["HATOS_SD_IMAGE"]).parent / f"{kernel}-power-cut.pid"
        command = [
            "python3", "scripts/hatos_launch.py", "boot", kernel,
            "--port", env["HATOS_SSH_PORT"], "-pidfile", str(pidfile),
        ]
        if kernel == "rust":
            command.append("--defer-checkpoint")
    with subprocess.Popen(
        command, cwd=ROOT, env=env, start_new_session=True,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    ) as guest:
        log = bytearray()
        try:
            switched = b"HATOS PID 1 running from switched root"
            if recovery_detail is None:
                read_until(guest, log, switched, timeout=180)
            else:
                recovery_end = b"; starting recovery"
                read_until(guest, log, recovery_end, timeout=180)
                _, prefix, reason = log.partition(recovery_end)[0].rpartition(b"HATOS root ")
                if not prefix or b"Preflight:" not in reason or recovery_detail not in reason:
                    raise RuntimeError(f"unexpected recovery reason: {reason!r}")
            if b"HATOS generation " + generation + b"\r\n" not in log:
                raise RuntimeError(f"{kernel} did not report the generation from the SD image")
            if kernel == "rust" and b"vfs: using embedded boot initramfs" not in log:
                raise RuntimeError("Rust did not use its embedded boot archive")
            read_until(guest, log, b"hatos> ", timeout=40)
            if power_cut and kernel == "rust":
                read_until(guest, log, b"mmcblk0p4: deferring checkpoints for recovery test", timeout=20)
            for marker in required_boot_lines:
                read_until(guest, log, marker, timeout=30)
            if setup is not None:
                setup(guest)
            for command, marker in commands:
                start = len(log)
                guest.stdin.write(command + b"\n")
                guest.stdin.flush()
                failed = command.split(maxsplit=1)[0] + b": exit status:"
                read_until(guest, log, marker, timeout=25, start=start, failure=failed)
                if log.find(failed, start) != -1:
                    raise RuntimeError(f"guest command failed: {command!r}")
            if power_cut:
                pid = int(pidfile.read_text())
                pidfd = os.pidfd_open(pid)
                try:
                    if os.getpgid(pid) != guest.pid:
                        raise RuntimeError("refusing to stop a QEMU outside this fixture's process group")
                    signal.pidfd_send_signal(pidfd, signal.SIGKILL)
                finally:
                    os.close(pidfd)
                if not guest.wait(timeout=20):
                    raise RuntimeError("expected a hard stop after the fixture's durable write")
                print(f"PASS: hard-stopped the disposable {kernel} guest after fsync", flush=True)
                return
            guest.stdin.write(b"/bin/hatosctl poweroff\n")
            guest.stdin.flush()
            if recovery_detail is None:
                read_until(guest, log, b"HATOS storage teardown (userspace): clean", timeout=40)
            else:
                read_until(guest, log, b"HATOS system shutdown complete", timeout=40)
            marker = b"HATOS-kernel: powering off" if kernel == "rust" else b"reboot: Power down"
            read_until(guest, log, marker, timeout=25)
            if guest.wait(timeout=15):
                raise RuntimeError(f"just {recipe}: QEMU did not exit cleanly")
            if recovery_detail is not None and switched in log:
                raise RuntimeError(f"{kernel} switched to the invalid SD root")
        except BaseException:
            artifacts.mkdir(parents=True, exist_ok=True)
            (artifacts / f"{recipe}.log").write_bytes(log)
            print(f"Serial log: {artifacts / f'{recipe}.log'}", flush=True)
            raise
        finally:
            if guest.poll() is None:
                os.killpg(guest.pid, signal.SIGKILL)
                guest.wait()
    environment = "SD root" if recovery_detail is None else "initramfs recovery console"
    print(f"PASS: just {recipe} reached the {kernel} {environment} and powered off", flush=True)


def guest_shell(guest, env, keys=ROOT / "build/ssh"):
    base = [*ssh_base(env["HATOS_SSH_PORT"], keys), "hatos@127.0.0.1"]

    def ssh(command, input_text=None):
        return subprocess.run(
            [*base, command], cwd=ROOT, input=input_text, capture_output=True, text=True, timeout=45,
        )

    wait_ready(guest, ssh)

    def checked(command, input_text=None):
        result = ssh(command, input_text)
        if result.returncode:
            raise RuntimeError(f"{command}: {result.stderr}")
        return result.stdout

    return checked


def persistent_ssh(directory, env, artifacts, run):
    image_keys = ROOT / "build/ssh"
    local_keys = directory / "ssh"
    local_keys.mkdir(mode=0o700)
    for name in ("id_ed25519", "host_key"):
        subprocess.run(
            ["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", local_keys / name],
            check=True, timeout=10,
        )
    host_public_key = (local_keys / "host_key.pub").read_text().strip()
    (local_keys / "known_hosts").write_text(f"hatos {host_public_key}\n")
    public_key = (local_keys / "id_ed25519.pub").read_text().strip()
    stages = (
        "umask 077",
        f"/bin/printf '%s\\n' {shlex.quote(public_key)} > /etc/local/.ssh-stage/authorized_keys",
        "/bin/mv -T /etc/local/.ssh-stage /etc/local/ssh",
        "/bin/sync",
    )

    def provision(guest):
        shell = guest_shell(guest, env)
        shell(
            "umask 077 && /bin/mkdir /etc/local/.ssh-stage && "
            "/bin/cat > /etc/local/.ssh-stage/host_key",
            (local_keys / "host_key").read_text(),
        )
        shell(" && ".join(stages))

    def verify(guest):
        shell = guest_shell(guest, env, local_keys)
        journal = shell("/bin/hatosctl logs")
        if "SSH credentials: /etc/local/ssh" not in journal:
            raise RuntimeError("sshd did not load the persistent credentials")
        base = ssh_base(env["HATOS_SSH_PORT"], local_keys)
        base[base.index("-i") + 1] = str(image_keys / "id_ed25519")
        response = subprocess.run(
            [*base, "hatos@127.0.0.1", "/bin/true"],
            cwd=ROOT, capture_output=True, text=True, timeout=45,
        )
        if response.returncode != 255 or "Permission denied (publickey)" not in response.stderr:
            raise RuntimeError(f"sshd did not reject the image's login key: {response.stderr}")

    run("sd-image-rust")
    boot("boot", "rust", [], env, artifacts, setup=provision)
    run("sd-image-rust")
    boot("boot", "rust", [], env, artifacts, setup=verify)
    print("PASS: the provisioned SSH credentials survived the SD root rebuild", flush=True)


def storage_faults(kernel, image, env, artifacts, run):
    recipe = "boot-rust-kernel" if kernel == "rust" else "boot-linux"
    persistent = ("/data", "/home", "/var", "/usr/local", "/etc/local")
    contents = "sd-faults-before-repair"
    marker = "/root/.hatos-sd-faults"

    def tool(*arguments, check=True):
        return subprocess.run([*IMAGE_TOOL, *arguments, "--image", image], cwd=ROOT,
                              capture_output=True, check=check, text=True, timeout=120)

    def mountinfo(shell):
        return {row[4]: row for line in shell("/bin/cat /proc/self/mountinfo").splitlines()
                if len(row := line.split()) >= 6}

    def healthy(guest, *, write=False):
        shell = guest_shell(guest, env)
        mounts = mountinfo(shell)
        for path in persistent:
            row = mounts.get(path)
            if row is None or row[2] != "179:4" or "rw" not in row[5].split(","):
                raise RuntimeError(f"{path} is not writable on p4: {row}")
        if write:
            shell(f"/bin/printf %s {contents} > {marker}")
        elif shell(f"/bin/cat {marker}") != contents:
            raise RuntimeError("repair lost the persistent marker")

    def degraded(guest, diagnosis):
        shell = guest_shell(guest, env)
        journal = shell("/bin/hatosctl logs storage.service --stream stdout")
        if diagnosis not in journal:
            raise RuntimeError(f"storage.service did not report {diagnosis!r}: {journal!r}")
        mounts = mountinfo(shell)
        if any(path in mounts for path in persistent):
            raise RuntimeError("a damaged p4 is still mounted")
        root = mounts.get("/")
        tmp = mounts.get("/tmp")
        if root is None or root[2] != "179:2" or "ro" not in root[5].split(","):
            raise RuntimeError("degraded boot lost the read-only SD root")
        if tmp is None or tmp[tmp.index("-") + 1] != "tmpfs":
            raise RuntimeError("degraded boot lost its temporary filesystem")
        if "storage.service" not in shell("/bin/cat /run/hatos/degraded"):
            raise RuntimeError("degraded status did not name storage.service")

    run(f"sd-image-{kernel}")
    boot(recipe, kernel, [], env, artifacts / "initial", setup=lambda guest: healthy(guest, write=True))
    generation = tool("probe", "--p1-only").stdout
    for flag, diagnosis, repairable in (
        ("--error-state", "errors recorded; run just sd-fsck", True),
        ("--tear-superblock", "superblock checksum mismatch; run just sd-fsck", True),
        ("--grow-blocks", "is larger than its partition", False),
    ):
        tool("corrupt-for-test", "--part", "4", flag)
        if flag == "--tear-superblock":
            probe = tool("probe", check=False)
            if probe.returncode == 0 or "checksum" not in probe.stderr:
                raise RuntimeError(f"full probe failed to diagnose torn superblock: {probe}")
            if tool("probe", "--p1-only").stdout != generation:
                raise RuntimeError("tearing p4 changed the FAT generation")
        boot(
            recipe, kernel, [(b"/bin/echo SD-FAULT  CONSOLE-READY", b"SD-FAULT CONSOLE-READY\r\n")],
            env, artifacts / flag[2:], setup=lambda guest, diagnosis=diagnosis: degraded(guest, diagnosis),
            required_boot_lines=(b"storage.service failed; console.target continues degraded",),
        )
        print(f"PASS [{kernel}]: {flag} left the console running without p4", flush=True)
        if repairable:
            run("sd-fsck")
            boot(recipe, kernel, [], env, artifacts / f"{flag[2:]}-repair", setup=healthy)
            run("sd-fsck-check")
            print(f"PASS [{kernel}]: {flag} repaired and the marker survived", flush=True)
        else:
            run("sd-reset")
            run("sd-fsck-check")


def root_preflight(kernel, image, env, artifacts, run):
    run(f"sd-image-{kernel}")
    for case in ("no-drive", "no-root-selector"):
        framebuffer_recovery(kernel, case, image, env, artifacts / case)

    directory, binary, dtb = kernel_artifacts(kernel)
    source = (directory / "rootfs.list").read_text().splitlines()
    root_list = image.with_name("rootfs.list")
    invalid_file = image.with_name("invalid-entry")
    recipe = "boot-rust-kernel" if kernel == "rust" else "boot-linux"
    recovery_commands = (
        (b"/bin/sync", b"hatos> "),
        (b"/bin/stat /bin/sync", b"File: /bin/sync"),
        (b"/bin/echo SD-PREFLIGHT  RECOVERY", b"SD-PREFLIGHT RECOVERY\r\n"),
    )

    for name, path, replacement, reason in (
        ("missing-init", "/sbin/init", None, b"sbin/init"),
        ("invalid-unit", "/etc/hatos/units/console.service", b"[service\n", b"console.service"),
        ("truncated-console", "/usr/bin/hatos-console", b"\x7fELF", b"/bin/hatos-console"),
    ):
        manifest = []
        found = 0
        for line in source:
            fields = line.split()
            if len(fields) < 2 or fields[1] != path:
                manifest.append(line)
                continue
            found += 1
            if replacement is not None:
                invalid_file.write_bytes(replacement)
                fields[2] = str(invalid_file)
                manifest.append(" ".join(fields))
        if found != 1:
            raise RuntimeError(f"expected one root manifest entry for {path}, found {found}")
        root_list.write_text("\n".join(manifest) + "\n")
        subprocess.run([
            *IMAGE_TOOL, "build", "--image", image, "--rootfs-list", root_list,
            "--data-layout", "config/data-layout", "--boot", f"Image={binary}",
            "--boot", f"raspi3b.dtb={dtb}", "--boot", f"generation={directory / 'generation'}",
            "--boot", "cmdline.txt=config/cmdline.txt",
        ], cwd=ROOT, check=True, timeout=120)
        if name == "missing-init":
            framebuffer_recovery(kernel, name, image, env, artifacts / name)
        boot(recipe, kernel, recovery_commands, env, artifacts / name, recovery_detail=reason)
        print(f"PASS [{kernel}]: {name} was refused before switching root", flush=True)


def qmp_key(stream, *codes):
    qmp_request(stream, "send-key", {
        "keys": [{"type": "qcode", "data": code} for code in codes], "hold-time": 40,
    })
    time.sleep(0.12)


def gui_poweroff(stream):
    codes = {" ": "spc", "/": "slash"}
    for letter in "/bin/hatosctl poweroff":
        qmp_key(stream, codes.get(letter, letter))
    qmp_key(stream, "ret")


def recovery_prompt(screen):
    # Golden 8x13 bitmap of "hatos>" at the start of a text row.
    glyphs = [bytes.fromhex(bits) for bits in (
        "00004040405c62424242420000", "00000000003c023e42463a0000",
        "00000020207c202020221c0000", "00000000003c424242423c0000",
        "00000000003c42300c423c0000", "00004020100804081020400000",
    )]
    header = b"P6\n1024 768\n255\n"
    if not screen.startswith(header):
        return False
    rows = [bytes(248 if bits & (128 >> x) else 0 for bits in row for x in range(8))
            for row in zip(*glyphs)]
    # QEMU PPM uses packed RGB. RGB565 white expands to (248, 252, 248).
    stride = 1024 * 3
    for start in range(len(header), len(screen) - stride * 12, stride * 13):
        if all(screen[pos:pos + len(row) * 3:3] == row
               for pos, row in zip(range(start, len(screen), stride), rows)):
            return True
    return False


def wait_for_prompt(stream, image, artifacts, case):
    screen = image.with_suffix(".ppm")
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        qmp_request(stream, "screendump", {"filename": str(screen)})
        if recovery_prompt(screen.read_bytes()):
            return
        time.sleep(0.5)
    artifacts.mkdir(parents=True, exist_ok=True)
    screen.replace(artifacts / "tty1.ppm")
    raise RuntimeError(f"{case}: no visible hatos> prompt in {artifacts}")


def framebuffer_recovery(kernel, case, image, env, artifacts):
    monitor = image.with_suffix(".qmp")
    monitor.unlink(missing_ok=True)
    with build_lock(False):
        generation = checked_generation(kernel, image)
        command = qemu_command(kernel, image, generation, env["HATOS_SSH_PORT"], True, None)
        command[command.index("-serial") + 1] = "none"
        command[command.index("-display") + 1] = "none"
        command.remove("-daemonize")
        if case == "no-drive":
            drive = command.index("-drive")
            del command[drive:drive + 2]
        elif case == "no-root-selector":
            append = command.index("-append") + 1
            command[append] = command[append].replace(" hatos.root=LABEL=hatos-root", "")
        # Keep QEMU open after the guest powers off so QMP can report its run state.
        command.extend(("-no-shutdown", "-qmp", f"unix:{monitor},server=on,wait=off"))
        guest = subprocess.Popen(command, cwd=ROOT, stdin=subprocess.DEVNULL)
        try:
            wait_for_qemu(guest, monitor, False)
        except BaseException:
            guest.kill()
            guest.wait()
            raise
    with guest:
        try:
            with socket.socket(socket.AF_UNIX) as connection:
                connection.settimeout(10)
                connection.connect(str(monitor))
                with connection.makefile("rwb", buffering=0) as stream:
                    if "QMP" not in json.loads(stream.readline()):
                        raise RuntimeError("QEMU monitor did not identify itself")
                    qmp_request(stream, "qmp_capabilities")
                    if kernel == "rust":
                        wait_for_prompt(stream, image, artifacts, case)
                    deadline = time.monotonic() + 60
                    while time.monotonic() < deadline:
                        qmp_key(stream, "ctrl", "u")
                        gui_poweroff(stream)
                        if qmp_request(stream, "query-status")["status"] == "shutdown":
                            qmp_request(stream, "quit")
                            break
                        time.sleep(0.5)
                    else:
                        artifacts.mkdir(parents=True, exist_ok=True)
                        screen = artifacts / "tty1.ppm"
                        qmp_request(stream, "screendump", {"filename": str(screen)})
                        raise RuntimeError(f"{case}: recovery did not power off from USB input; see {screen}")
            if guest.wait(timeout=15):
                raise RuntimeError(f"{case}: failed to exit after guest poweroff")
        finally:
            if guest.poll() is None:
                guest.kill()
                guest.wait()
    print(f"PASS [{kernel}]: {case} recovered on tty1 and accepted USB poweroff with serial disabled", flush=True)


def graphical_storage_failure(kernel, image, env, artifacts, run):
    run(f"sd-image-{kernel}")
    subprocess.run([
        *IMAGE_TOOL, "corrupt-for-test", "--image", image, "--part", "4", "--error-state",
    ], cwd=ROOT, check=True, timeout=120)

    monitor = image.with_suffix(".qmp")
    log = bytearray()
    with build_lock(False):
        generation = checked_generation(kernel, image)
        args = qemu_command(kernel, image, generation, env["HATOS_SSH_PORT"], True, None)
        # Linux needs a serial console for the markers. Rust keeps the UART
        # active on tty1 boots, so exercise its normal graphical handoff.
        if kernel == "linux":
            append = args.index("-append") + 1
            args[append] = args[append].replace("console=tty1", "console=ttyAMA0,115200")
        args[args.index("-display") + 1] = "none"
        args[args.index("-serial") + 1] = "stdio"
        args.remove("-daemonize")
        args.extend(("-qmp", f"unix:{monitor},server=on,wait=off"))
        guest = subprocess.Popen(
            args, cwd=ROOT, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        )
        try:
            wait_for_qemu(guest, monitor, False)
        except BaseException:
            guest.kill()
            guest.communicate()
            raise

    keyboard = b"HATOS USB Keyboard" if kernel == "rust" else b"QEMU QEMU USB Keyboard"
    with guest:
        try:
            for marker in (
                f"HATOS generation {generation}\r\n".encode(),
                b"HATOS PID 1 running from switched root",
                b"storage.service failed; graphical.target continues degraded",
                b"WAYLAND FRAME PRESENTED", b"APP FOCUS: launcher",
                b"launcher: degraded banner (storage.service)",
                b"INPUT DEVICE READY: " + keyboard,
            ):
                read_until(guest, log, marker, timeout=120)
            shell = guest_shell(guest, env)
            mounts = shell("/bin/cat /proc/self/mountinfo")
            if any(line.split()[2] == "179:4" for line in mounts.splitlines()):
                raise RuntimeError("the graphical session mounted the rejected data partition")

            with socket.socket(socket.AF_UNIX) as connection:
                connection.settimeout(10)
                connection.connect(str(monitor))
                with connection.makefile("rwb", buffering=0) as stream:
                    if "QMP" not in json.loads(stream.readline()):
                        raise RuntimeError("QEMU monitor did not identify itself")
                    qmp_request(stream, "qmp_capabilities")

                    qmp_key(stream, "ret")
                    read_until(guest, log, b"APP FOCUS: console", timeout=45)
                    time.sleep(0.3)
                    gui_poweroff(stream)
            read_until(guest, log, b"HATOS storage teardown (userspace): clean", timeout=40)
            marker = b"HATOS-kernel: powering off" if kernel == "rust" else b"reboot: Power down"
            read_until(guest, log, marker, timeout=30)
            if guest.wait(timeout=15):
                raise RuntimeError("QEMU did not exit cleanly after the graphical Console requested poweroff")
        except BaseException:
            artifacts.mkdir(parents=True, exist_ok=True)
            path = artifacts / "degraded-gui.log"
            path.write_bytes(log)
            print(f"Serial log: {path}", flush=True)
            raise
        finally:
            if guest.poll() is None:
                guest.kill()
                guest.wait()
    print(f"PASS [{kernel}]: launched Console by USB keyboard and powered off without p4", flush=True)


def journal_interchange(image, env, artifacts, run):
    def tool(*args):
        return subprocess.check_output([*IMAGE_TOOL, *args], cwd=ROOT, text=True, timeout=150)

    def extract(path):
        tool("extract", "--image", image, "--part", "4", "--out", path)

    def debug(data, command, *, bypass_journal=False):
        options = ["-c"] if bypass_journal else []
        return subprocess.check_output(["debugfs", *options, "-R", command, data], cwd=ROOT)

    def digest(path):
        return subprocess.check_output(["openssl", "dgst", "-sha256", path], cwd=ROOT).split()[-1]

    def write_from_linux(guest):
        shell = guest_shell(guest, env)
        sizes = shell(
            "/bin/printf '%4096s' a | /bin/tr ' ' a > /root/jx; "
            "/bin/printf '%4096s' b | /bin/tr ' ' b > /root/jy; "
            "/bin/wc -c /root/jx /root/jy"
        )
        if not all(f"4096 /root/j{which}" in sizes for which in ("x", "y")):
            raise RuntimeError(f"Linux could not write the journal fixture: {sizes}")

    def verify_from_rust(guest):
        shell = guest_shell(guest, env)
        for file, contents in (("jx", "A" * 4096), ("jy", "b" * 4096)):
            result = shell(f"/bin/cat /root/{file}")
            if result != contents:
                raise RuntimeError(f"wrong contents after replay in /root/{file}: {len(result)} bytes")

    run("sd-image-linux")
    boot("boot-linux", "linux", [], env, artifacts, setup=write_from_linux)
    if "state=Clean" not in tool("probe", "--image", image).splitlines():
        raise RuntimeError("Linux did not leave the data partition clean")
    data = image.parent / "linux-clean.ext4"
    extract(data)
    targets = [int(debug(data, f"bmap /home/root/j{which} 0")) for which in ("x", "y")]
    x, y = targets
    if x <= 0 or y <= 0 or x == y:
        raise RuntimeError(f"unexpected Linux file blocks: {targets}")

    a = image.parent / "new-x"
    b = image.parent / "new-y"
    a.write_bytes(b"A" * 4096)
    b.write_bytes(b"B" * 4096)
    script = image.parent / "journal.script"
    script.write_text(f"jo -c\njw -b {y} {b}\njw -b {x} -r {y} {a}\njc\n")
    tool("corrupt-for-test", "--image", image, "--part", "4", "--debugfs-script", script)
    identity = tool("probe", "--image", image)
    if not {"journal_incompat=0x11", "state=NeedsRecovery"} <= set(identity.splitlines()):
        raise RuntimeError(f"fixture is missing its revoke and checksum features: {identity}")
    before = image.parent / "journal-before.ext4"
    extract(before)
    logs = debug(before, "logdump")
    if logs.count(b"type 2 (commit block)") != 2 or b"revoke" not in logs:
        raise RuntimeError(f"expected two committed transactions and a revoke: {logs!r}")
    if debug(before, "cat /home/root/jx", bypass_journal=True) != b"a" * 4096:
        raise RuntimeError("the new X data reached its home block before replay")
    saved = digest(before)
    before.unlink()
    data.unlink()

    run("sd-image-rust")
    after = image.parent / "journal-after.ext4"
    extract(after)
    if digest(after) != saved or "state=NeedsRecovery" not in tool("probe", "--image", image).splitlines():
        raise RuntimeError("the kernel handoff changed the unreplayed data partition")
    after.unlink()
    boot("boot-rust-kernel", "rust", [], env, artifacts, setup=verify_from_rust)
    run("sd-fsck-check")
    print("PASS: Rust replayed two Linux-volume journal transactions and honored the revoke", flush=True)

    durable_payload = (ROOT / "config/fstab").read_text()

    def write_durable(shell, file):
        shell(f"/bin/dd if=/etc/fstab of=/root/{file} conv=fsync status=none")
        if f"{len(durable_payload)} /root/{file}" not in shell(f"/bin/wc -c /root/{file}"):
            raise RuntimeError(f"could not create and fsync /root/{file}")

    def crash_from_linux(guest):
        shell = guest_shell(guest, env)
        shell(
            "set -e; "
            "if /bin/test -w /proc/sys/vm/dirty_expire_centisecs; then "
            "echo 360000 > /proc/sys/vm/dirty_expire_centisecs; fi; "
            "if /bin/test -w /proc/sys/vm/dirty_writeback_centisecs; then "
            "echo 0 > /proc/sys/vm/dirty_writeback_centisecs; fi; "
            "/bin/mkdir /root/rv; "
            "for entry in $(/bin/seq 1 300); do : > /root/rv/$entry; done; "
            "/bin/rm -r /root/rv"
        )
        write_durable(shell, "jl")

    def create_on_rust(guest):
        shell = guest_shell(guest, env)
        if shell("/bin/cat /root/jl") != durable_payload:
            raise RuntimeError("Rust did not see the file fsynced by the hard-stopped Linux guest")
        shell("/bin/test ! -e /root/rv")
        write_durable(shell, "jr")

    def verify_from_linux(guest):
        shell = guest_shell(guest, env)
        expected = {"jx": "A" * 4096, "jy": "b" * 4096, "jl": durable_payload, "jr": durable_payload}
        for file, contents in expected.items():
            if shell(f"/bin/cat /root/{file}") != contents:
                raise RuntimeError(f"Linux saw incorrect contents after replay in /root/{file}")

    run("sd-image-linux")
    boot("boot-linux", "linux", [], env, artifacts, setup=crash_from_linux, power_cut=True)
    if "state=NeedsRecovery" not in tool("probe", "--image", image).splitlines():
        raise RuntimeError("the live Linux hard stop did not leave a recovery flag")
    extract(before)
    commits = debug(before, "logdump").count(b"type 2 (commit block)")
    home = debug(before, "ls -l /home/root", bypass_journal=True)
    outstanding = commits > 0 and b" jl" not in home
    if outstanding:
        print(f"Outstanding Linux journal transactions: {commits}. The fsynced file had not been checkpointed.", flush=True)
    else:
        print("Linux checkpointed the live test's file before the hard stop", flush=True)
    saved = digest(before)
    before.unlink()
    run("sd-image-rust")
    extract(after)
    if digest(after) != saved:
        raise RuntimeError("rebuilding for Rust changed the data after the live Linux hard stop")
    after.unlink()

    boot("boot-rust-kernel", "rust", [], env, artifacts, setup=create_on_rust, power_cut=True)
    if "state=NeedsRecovery" not in tool("probe", "--image", image).splitlines():
        raise RuntimeError("the Rust hard stop did not leave an outstanding journal")
    extract(before)
    if b"type 2 (commit block)" not in debug(before, "logdump"):
        raise RuntimeError("Rust did not leave a committed transaction for Linux")
    home = debug(before, "ls -l /home/root", bypass_journal=True)
    if b" jr" in home:
        raise RuntimeError("Rust had already checkpointed the crash fixture's directory entry")
    saved = digest(before)
    before.unlink()
    run("sd-image-linux")
    extract(after)
    if digest(after) != saved:
        raise RuntimeError("rebuilding for Linux changed the committed Rust journal")
    after.unlink()
    boot("boot-linux", "linux", [], env, artifacts, setup=verify_from_linux)
    run("sd-fsck-check")
    print(f"PASS: Rust preserved live Linux writes ({'replayed' if outstanding else 'checkpointed'})", flush=True)
    print("PASS: Linux replayed an outstanding Rust commit after a hard stop", flush=True)



def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--journal-interchange", action="store_true")
    mode.add_argument("--storage-faults", choices=("rust", "linux"))
    mode.add_argument("--root-preflight", choices=("rust", "linux"))
    mode.add_argument("--degraded-gui", choices=("rust", "linux"))
    mode.add_argument("--persistent-ssh", action="store_true")
    args = parser.parse_args()
    fixtures = ROOT / "build/fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="sd-launch-", dir=fixtures) as temporary:
        directory = Path(temporary)
        artifacts = fixtures / f"{directory.name}-failure"
        with socket.socket() as reserve:
            reserve.bind(("127.0.0.1", 0))
            port = reserve.getsockname()[1]
        env = {**os.environ, "HATOS_SD_IMAGE": str(directory / "card.img"),
               "HATOS_SSH_PORT": str(port), "HATOS_KERNEL": args.storage_faults or args.root_preflight or args.degraded_gui or "rust"}

        def run(recipe):
            subprocess.run(["just", recipe], cwd=ROOT, env=env, check=True, timeout=900)

        if args.journal_interchange:
            journal_interchange(directory / "card.img", env, artifacts, run)
            return

        if args.storage_faults:
            storage_faults(args.storage_faults, directory / "card.img", env, artifacts, run)
            return

        if args.root_preflight:
            root_preflight(args.root_preflight, directory / "card.img", env, artifacts, run)
            return

        if args.degraded_gui:
            graphical_storage_failure(args.degraded_gui, directory / "card.img", env, artifacts, run)
            return

        if args.persistent_ssh:
            persistent_ssh(directory, env, artifacts, run)
            return

        home = b"/home/sd-recipe-marker"
        local = b"/etc/local/sd-linux-marker"
        swap = (b"/bin/cat /proc/swaps", b"/dev/mmcblk0p3")
        run("sd-image-rust")
        boot("boot", "rust", [
            swap, (b"/bin/touch " + home, b"hatos> "), (b"/bin/stat " + home, b"File: " + home),
        ], env, artifacts)
        run("sd-image-linux")
        mismatch = subprocess.run(["just", "boot"], cwd=ROOT, env=env,
                                  capture_output=True, text=True, timeout=30)
        if not (mismatch.returncode and "holds generation" in mismatch.stderr
                and "sd-image-rust" in mismatch.stderr):
            raise RuntimeError(f"Rust boot did not refuse the Linux generation: {mismatch}")
        print("PASS: Rust boot refused the Linux generation", flush=True)
        boot("boot-linux", "linux", [
            swap, (b"/bin/stat " + home, b"File: " + home),
            (b"/bin/touch " + local, b"hatos> "),
        ], env, artifacts)
        run("sd-image-rust")
        boot("boot-rust-kernel", "rust", [
            (b"/bin/stat " + home, b"File: " + home),
            (b"/bin/stat " + local, b"File: " + local),
        ], env, artifacts)
        run("sd-fsck-check")


if __name__ == "__main__":
    main()
