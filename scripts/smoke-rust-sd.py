#!/usr/bin/env python3
"""Verify writable Rust SD storage after a hard stop and image rebuild."""

import argparse
from contextlib import contextmanager
from pathlib import Path
import subprocess
import tempfile

from rust_smoke_common import ROOT, read_until, spawn_qemu_console
from sd_smoke_common import make_image

BUILD = ROOT / "build"


def guest_fixture(out: Path) -> Path:
    binary = out / "ext4-persist-check"
    subprocess.run(
        [
            "rustc", "--edition=2024", "--target=aarch64-unknown-linux-musl",
            "-C", "linker=aarch64-linux-gnu-gcc", "-C", "opt-level=s",
            "-o", binary, ROOT / "tests/rust-ext4-persistence.rs",
        ],
        check=True,
    )
    return binary


@contextmanager
def boot(
    image: Path | None, log_name: str, *, target: str = "console.target", snapshot: bool = False,
    seed: int | None = None,
):
    cmdline = "hatos.disposable_vm=1"
    if seed is not None:
        cmdline += f" hatos.clock_unix={seed}"
    if image is not None:
        cmdline += " hatos.root=LABEL=hatos-root"
    proc, log = spawn_qemu_console(
        image=BUILD / "rust-kernel/Image-slim",
        initrd=BUILD / "rust-kernel/initramfs-boot.cpio",
        sdcard=image,
        snapshot_sd=snapshot,
        no_reboot=True,
        target=target,
        extra_cmdline=cmdline,
    )
    try:
        if image is None:
            read_until(proc, log, b"no hatos.root= on a boot initramfs; starting recovery", timeout=80)
        else:
            read_until(proc, log, b"HATOS PID 1 running from switched root", timeout=110)
        if image is None or target == "console.target":
            read_until(proc, log, b"hatos> ", timeout=60)
        yield proc, log
    finally:
        if proc.poll() is None:
            proc.kill()
        proc.wait()
        (BUILD / log_name).write_bytes(log)


def send(proc, cmd: bytes) -> None:
    if proc.stdin is None:
        raise RuntimeError("QEMU console input is unavailable")
    proc.stdin.write(cmd + b"\n")
    proc.stdin.flush()


def data_state(image: Path) -> str:
    return subprocess.check_output(
        ["cargo", "run", "--quiet", "--locked", "-p", "hatos-image", "--",
         "probe", "--image", image],
        cwd=ROOT,
        text=True,
    )


def check_recovery() -> None:
    with boot(None, "rust-sd-boot-recovery.log", target="graphical.target") as (proc, log):
        send(proc, b"/bin/echo SD-RECOVERY-CONSOLE")
        read_until(proc, log, b"SD-RECOVERY-CONSOLE\r\n", timeout=20)
    print("PASS: the minimal Rust initramfs opened a working recovery console without an SD root")


def check_degraded(fixture: Path) -> None:
    fixture.mkdir()
    image = make_image(fixture, True, "rust-sd-degraded", data_label="missing-data")
    with boot(image, "rust-sd-degraded.log", target="graphical.target") as (proc, log):
        read_until(
            proc, log, b"storage.service failed; graphical.target continues degraded", timeout=60
        )
        read_until(proc, log, b"launcher: degraded banner (storage.service)", timeout=120)
    print("PASS: the Rust graphical launcher opened with persistent storage unavailable")


def check_swap_pressure() -> None:
    fixtures = BUILD / "fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="rust-swap-", dir=fixtures) as temp:
        out = Path(temp)
        binary = guest_fixture(out)
        files = (f"file /bin/ext4-persist-check {binary} 755 0 0",)
        image = make_image(out, True, "rust-sd-swap", extra_root_entries=files)
        with boot(image, "rust-sd-swap.log", snapshot=True) as (proc, log):
            send(proc, b"/bin/ext4-persist-check swap-pressure")
            for phase in (
                b"RUST SWAP PRESSURE",
                b"RUST SWAP PAGE-OUT",
                b"RUST SWAP REMAP VERIFIED",
                b"RUST SWAP CHILD VERIFIED",
                b"RUST SWAP BEFORE DRAIN",
                b"RUST SWAP PAGE DATA VERIFIED",
            ):
                read_until(
                    proc, log, phase, timeout=300,
                    failure=b"/bin/ext4-persist-check: exit status:",
                )
                start = log.index(phase)
                read_until(proc, log, b"\r\n", timeout=10, start=start)
                print(bytes(log[start:]).splitlines()[0].decode(), flush=True)
            send(proc, b"/bin/hatosctl poweroff")
            read_until(proc, log, b"HATOS storage teardown (userspace): clean", timeout=55)
            read_until(proc, log, b"HATOS-kernel: powering off", timeout=20)
            if proc.wait(timeout=20) != 0:
                raise RuntimeError("QEMU exited with an error after the guest poweroff")
    print("PASS: Rust swap preserved pages under pressure across remap and fork")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--swap-pressure", action="store_true")
    if parser.parse_args().swap_pressure:
        check_swap_pressure()
        return
    fixtures = BUILD / "fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="rust-sd-persist-", dir=fixtures) as temp:
        out = Path(temp)
        binary = guest_fixture(out)
        files = (f"file /bin/ext4-persist-check {binary} 755 0 0",)
        image = make_image(out, True, "rust-sd-initial", extra_root_entries=files)
        with boot(image, "rust-sd-write.log", seed=1800000000) as (proc, log):
            send(proc, b"/bin/ext4-persist-check write")
            read_until(proc, log, b"RUST EXT4 FOUR PERSISTENT PATHS WRITTEN", timeout=90)
        state = data_state(image)
        if "state=NeedsRecovery" not in state.splitlines():
            raise RuntimeError(f"Hard stop did not leave a dirty data filesystem:\n{state}")

        rebuilt = "rust-sd-rebuilt"
        make_image(out, True, rebuilt, extra_root_entries=files)
        with boot(image, "rust-sd-rebuilt.log", seed=1600000000) as (proc, log):
            send(proc, f"/bin/ext4-persist-check verify {rebuilt}".encode())
            read_until(proc, log, b"RUST EXT4 FOUR PERSISTENT PATHS VERIFIED", timeout=60)
            send(proc, b"/bin/hatosctl reboot")
            read_until(proc, log, b"HATOS storage teardown (userspace): clean", timeout=55)
            read_until(proc, log, b"rebooting via BCM2835 watchdog", timeout=20)
            if proc.wait(timeout=20) != 0:
                raise RuntimeError("QEMU exited with an error after the guest reboot")
        if "state=Clean" not in data_state(image).splitlines():
            raise RuntimeError("Guest reboot left the data filesystem dirty")

        with boot(image, "rust-sd-restarted.log") as (proc, log):
            send(proc, f"/bin/ext4-persist-check verify {rebuilt}".encode())
            read_until(proc, log, b"RUST EXT4 FOUR PERSISTENT PATHS VERIFIED", timeout=60)
            send(proc, b"/bin/hatosctl poweroff")
            read_until(proc, log, b"HATOS storage teardown (userspace): clean", timeout=55)
            read_until(proc, log, b"HATOS-kernel: powering off", timeout=20)
            if proc.wait(timeout=20) != 0:
                raise RuntimeError("QEMU exited with an error after the guest poweroff")
        if "state=Clean" not in data_state(image).splitlines():
            raise RuntimeError("Guest poweroff left the data filesystem dirty")
        subprocess.run(
            ["cargo", "run", "--quiet", "--locked", "-p", "hatos-image", "--",
             "fsck", "--image", image, "--check"],
            cwd=ROOT,
            check=True,
        )

        print("PASS: all four Rust ext4 paths survived a hard stop, SD rebuild, and clean guest reboot")
        check_degraded(out / "degraded")
    check_recovery()


if __name__ == "__main__":
    main()
