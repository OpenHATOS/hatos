#!/usr/bin/env python3
"""Verify writable Rust SD storage after a hard stop and image rebuild."""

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
def boot(image: Path, log_name: str):
    proc, log = spawn_qemu_console(
        image=BUILD / "rust-kernel/Image-slim",
        initrd=BUILD / "rust-kernel/initramfs.cpio",
        sdcard=image,
        snapshot_sd=False,
        no_reboot=True,
        extra_cmdline="hatos.disposable_vm=1 hatos.root=LABEL=hatos-root",
    )
    try:
        read_until(proc, log, b"HATOS PID 1 running from switched root", timeout=110)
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


def main() -> None:
    fixtures = BUILD / "fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="rust-sd-persist-", dir=fixtures) as temp:
        out = Path(temp)
        binary = guest_fixture(out)
        files = (f"file /bin/ext4-persist-check {binary} 755 0 0",)
        image = make_image(out, True, "rust-sd-initial", extra_root_entries=files)
        with boot(image, "rust-sd-write.log") as (proc, log):
            send(proc, b"/bin/ext4-persist-check write")
            read_until(proc, log, b"RUST EXT4 FOUR PERSISTENT PATHS WRITTEN", timeout=90)
        state = data_state(image)
        if "state=NeedsRecovery" not in state.splitlines():
            raise RuntimeError(f"Hard stop did not leave a dirty data filesystem:\n{state}")

        rebuilt = "rust-sd-rebuilt"
        make_image(out, True, rebuilt, extra_root_entries=files)
        with boot(image, "rust-sd-rebuilt.log") as (proc, log):
            send(proc, b"/bin/cat /etc/generation")
            read_until(proc, log, rebuilt.encode() + b"\r\n", timeout=15)
            send(proc, b"/bin/ext4-persist-check verify")
            read_until(proc, log, b"RUST EXT4 FOUR PERSISTENT PATHS VERIFIED", timeout=60)
            send(proc, b"/bin/hatosctl reboot")
            read_until(proc, log, b"HATOS storage teardown (userspace): clean", timeout=55)
            read_until(proc, log, b"rebooting via BCM2835 watchdog", timeout=20)
            if proc.wait(timeout=20) != 0:
                raise RuntimeError("QEMU exited with an error after the guest reboot")
        if "state=Clean" not in data_state(image).splitlines():
            raise RuntimeError("Guest reboot left the data filesystem dirty")

        with boot(image, "rust-sd-restarted.log") as (proc, log):
            send(proc, b"/bin/ext4-persist-check verify")
            read_until(proc, log, b"RUST EXT4 FOUR PERSISTENT PATHS VERIFIED", timeout=60)
            send(proc, b"/bin/hatosctl poweroff")
            read_until(proc, log, b"HATOS storage teardown (userspace): clean", timeout=55)
            read_until(proc, log, b"poweroff/halt requested; halting", timeout=20)
        if "state=Clean" not in data_state(image).splitlines():
            raise RuntimeError("Guest poweroff left the data filesystem dirty")
        subprocess.run(
            ["cargo", "run", "--quiet", "--locked", "-p", "hatos-image", "--",
             "fsck", "--image", image, "--check"],
            cwd=ROOT,
            check=True,
        )

    print("PASS: all four Rust ext4 paths survived a hard stop, SD rebuild, and clean guest reboot")


if __name__ == "__main__":
    main()
