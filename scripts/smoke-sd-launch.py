#!/usr/bin/env python3
"""Exercise the standard SD image and boot recipes on both kernels."""
import argparse
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile

from hatos_launch import IMAGE_TOOL
from rust_smoke_common import read_until
from smoke_common import ssh_base, wait_ready

ROOT = Path(__file__).resolve().parents[1]


def boot(recipe, kernel, commands, env, artifacts, *, setup=None, power_cut=False):
    generation = subprocess.check_output(
        [*IMAGE_TOOL, "probe", "--p1-only", "--image", env["HATOS_SD_IMAGE"]],
        cwd=ROOT, timeout=30,
    ).strip().removeprefix(b"generation=")
    command = ["just", recipe]
    if power_cut:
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
            read_until(guest, log, b"HATOS PID 1 running from switched root", timeout=180)
            if b"HATOS generation " + generation + b"\r\n" not in log:
                raise RuntimeError(f"{kernel} did not report the generation from the SD image")
            if kernel == "rust" and b"vfs: using embedded boot initramfs" not in log:
                raise RuntimeError("Rust did not use its embedded boot archive")
            read_until(guest, log, b"hatos> ", timeout=40)
            if power_cut and kernel == "rust":
                read_until(guest, log, b"mmcblk0p4: deferring checkpoints for recovery test", timeout=20)
            if setup is not None:
                setup(guest)
            for command, marker in commands:
                start = len(log)
                guest.stdin.write(command + b"\n")
                guest.stdin.flush()
                read_until(guest, log, marker, timeout=25, start=start)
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
            read_until(guest, log, b"HATOS storage teardown (userspace): clean", timeout=40)
            marker = b"HATOS-kernel: powering off" if kernel == "rust" else b"reboot: Power down"
            read_until(guest, log, marker, timeout=25)
            if guest.wait(timeout=15):
                raise RuntimeError(f"just {recipe}: QEMU did not exit cleanly")
        except BaseException:
            artifacts.mkdir(parents=True, exist_ok=True)
            (artifacts / f"{recipe}.log").write_bytes(log)
            print(f"Serial log: {artifacts / f'{recipe}.log'}", flush=True)
            raise
        finally:
            if guest.poll() is None:
                os.killpg(guest.pid, signal.SIGKILL)
                guest.wait()
    print(f"PASS: just {recipe} reached the {kernel} SD root and powered off", flush=True)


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

    def guest_shell(guest):
        base = [*ssh_base(env["HATOS_SSH_PORT"], ROOT / "build/ssh"), "hatos@127.0.0.1"]

        def ssh(command):
            return subprocess.run([*base, command], cwd=ROOT, capture_output=True, text=True, timeout=45)

        wait_ready(guest, ssh)

        def checked(command):
            result = ssh(command)
            if result.returncode:
                raise RuntimeError(f"{command}: {result.stderr}")
            return result.stdout

        return checked

    def write_from_linux(guest):
        shell = guest_shell(guest)
        sizes = shell(
            "/bin/printf '%4096s' a | /bin/tr ' ' a > /root/jx; "
            "/bin/printf '%4096s' b | /bin/tr ' ' b > /root/jy; "
            "/bin/wc -c /root/jx /root/jy"
        )
        if not all(f"4096 /root/j{which}" in sizes for which in ("x", "y")):
            raise RuntimeError(f"Linux could not write the journal fixture: {sizes}")

    def verify_from_rust(guest):
        shell = guest_shell(guest)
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
        shell = guest_shell(guest)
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
        shell = guest_shell(guest)
        if shell("/bin/cat /root/jl") != durable_payload:
            raise RuntimeError("Rust did not see the file fsynced by the hard-stopped Linux guest")
        shell("/bin/test ! -e /root/rv")
        write_durable(shell, "jr")

    def verify_from_linux(guest):
        shell = guest_shell(guest)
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
    parser.add_argument("--journal-interchange", action="store_true")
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
               "HATOS_SSH_PORT": str(port), "HATOS_KERNEL": "rust"}

        def run(recipe):
            subprocess.run(["just", recipe], cwd=ROOT, env=env, check=True, timeout=900)

        if args.journal_interchange:
            journal_interchange(directory / "card.img", env, artifacts, run)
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
