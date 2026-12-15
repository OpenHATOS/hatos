#!/usr/bin/env python3
"""Run the Firefox payload from a relocated store on the Linux fallback kernel (specs/001-firefox-on-hatos, T016).

The Linux fallback is the control (research R1, R14): if the relocated run fails here as well,
the cause is the payload or its configuration, not a HATOS kernel gap.

What it does, and what it cannot do:
  1. Asks rack-pack.py to pack the payload, and records its refusal. Hat Rack v1 refuses the
     payload (a path with '+', and the size limits), so the run cannot come from a signed Rack
     package. This step records that; it does not work around it.
  2. Lays the payload out as a store tree, with the application directory at lib/firefox-esr,
     the way Alpine's /usr is laid out, and writes it into a test-only copy of the guest's data
     volume with debugfs, before the guest starts. The guest's base has no tar to unpack it.
  3. Runs each variant on the guest with the payload's own musl loader, and records its exit
     status and output. Variants: a shell check (background jobs, kill, wait), the version
     query, a headless run for 60 seconds, and the same headless run with the environment
     settings that the payload's own configuration files name.

Outputs: build/firefox/relocate/<run>.json (the record) and build/firefox/relocate/<run>/, which
holds the rack-pack refusal, the guest's storage image and its vm/serial.log. The store itself is
hard links to the payload and is not kept. Nothing here is shipped or is a Hat Rack package.

Requires build/x86-linux/{boot.efi,root.ext4,data.ext4} (just build-x86-linux), debugfs, and KVM.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import socket
import subprocess
import sys
import time
from typing import Optional


ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
BUILD = ROOT / "build/x86-linux"
OUT = ROOT / "build/firefox/relocate"
PAYLOAD = ROOT / "build/firefox/payload"
GUEST_STORE = "/data/hatos-firefox-store"
DATA_STORE = "/hatos-firefox-store"  # The same directory, as the data volume's own root sees it.
GUEST_PROFILE = "/tmp/hatos-firefox-relocate"
TAIL_LINES = 40
RUN_TIMEOUT = 60
GUEST_COMMAND_TIMEOUT = 180
GROWN_DATA_MIB = 1024

sys.path.insert(0, str(SCRIPTS))
from smoke_common import ssh_base, wait_ready  # noqa: E402


def store_path(relative: str) -> str:
    """Where a payload file goes in the store. Alpine's /usr/lib/firefox-esr is payload firefox-esr/."""
    if relative.startswith("firefox-esr/"):
        return "lib/" + relative
    return relative


def store_layout(payload: Path) -> list[tuple[Path, str]]:
    """(payload file, store path) for every regular file, sorted by store path."""
    items = []
    for source in payload.rglob("*"):
        if source.is_symlink():
            raise ValueError(f"symbolic link in the payload: {source}")
        if source.is_file():
            items.append((source, store_path(source.relative_to(payload).as_posix())))
    return sorted(items, key=lambda item: item[1])


def build_store(payload: Path, store: Path) -> int:
    """Hard-link the payload into the store layout. Returns the number of files."""
    count = 0
    for source, relative in store_layout(payload):
        target = store / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        os.link(source, target)
        count += 1
    return count


def debugfs_script(items: list[tuple[Path, str]], root: str = DATA_STORE) -> str:
    """debugfs commands that write the store into an ext4 image, parents before children.

    Each file gets its mode set explicitly, because debugfs does not keep the host's execute
    bits for every file. Modes are 0100644 for files and 0100755 for any file with an execute bit.
    """
    directories = {root}
    for _, relative in items:
        for ancestor in PurePosixPath(relative).parents:
            if ancestor.as_posix() != ".":
                directories.add(f"{root}/{ancestor.as_posix()}")
    directories = sorted(directories, key=lambda path: (path.count("/"), path))
    lines = [f"mkdir {directory}" for directory in directories]
    for source, relative in items:
        destination = f"{root}/{relative}"
        mode = "0100755" if source.stat().st_mode & 0o111 else "0100644"
        lines.append(f"write {source} {destination}")
        lines.append(f"sif {destination} mode {mode}")
    return "\n".join(lines) + "\n"


def environment_settings(store: str = GUEST_STORE) -> dict[str, str]:
    """Settings the payload's own configuration files name, pointed at the store.

    FONTCONFIG_FILE: the fonts.conf that the payload ships under etc/fonts.
    XDG_DATA_DIRS: GSettings schemas and icon and MIME data under share/.
    GSETTINGS_SCHEMA_DIR: the schema sources; the compiled cache is absent (see the record).
    """
    return {
        "FONTCONFIG_FILE": f"{store}/etc/fonts/fonts.conf",
        "XDG_DATA_DIRS": f"{store}/share:/usr/share",
        "GSETTINGS_SCHEMA_DIR": f"{store}/share/glib-2.0/schemas",
    }


def background_run(setup: str, command: str, log: str) -> str:
    """Run `setup` in the foreground, then `command` in the background; stop it after RUN_TIMEOUT.

    `timeout` is not on the guest, so the job is started, slept on and terminated by the shell.
    Its output goes to a file, so the ssh session does not wait for it to end. The job's last
    output lines are printed after the status. `command` must be a single process, not an
    and-list: a background and-list runs in a subshell that a kill would not reach.
    """
    prefix = f"{setup}; " if setup else ""
    return (f"{prefix}{command} > {log} 2>&1 & pid=$!; sleep {RUN_TIMEOUT}; "
            f"kill -s TERM $pid; wait $pid; echo status=$?; tail -n {TAIL_LINES} {log}")


def guest_variants(store: str = GUEST_STORE) -> list[tuple[str, str]]:
    """(name, shell command) for each variant, run in order on the guest.

    The Alpine launcher (bin/firefox-esr) is a /bin/sh script that execs /usr/lib/firefox-esr/
    firefox-esr. The Linux guest has no /bin/sh, and the store has no /usr, so the variants run the
    ELF itself at lib/firefox-esr/firefox-esr through the payload's musl loader. Firefox finds its
    libxul.so from /proc/self/exe; under a loader that is the loader's path. So the variants also
    try the loader copied into the application directory. Every variant is measured, not assumed.
    """
    lib = f"{store}/lib"
    app = f"{store}/lib/firefox-esr"
    libraries = f"--library-path {lib}:{app}"
    firefox = f"{app}/firefox-esr"
    headless = f"--headless --no-remote --profile {GUEST_PROFILE} about:blank"
    settings = " ".join(f"{name}={value}" for name, value in environment_settings(store).items())
    quiet = "MOZ_HEADLESS=1 MOZ_CRASHREPORTER_DISABLE=1"
    app_loader = f"{app}/ld-musl-x86_64.so.1"
    copy_loader = f"cp {lib}/ld-musl-x86_64.so.1 {app_loader}"
    profile = f"mkdir -p {GUEST_PROFILE}"
    return [
        ("shell-features",
         "sleep 30 & p=$!; echo pid=[$p]; kill -s TERM $p; echo kill_s=$?; wait $p; echo wait=$?"),
        ("launcher-as-shipped", f"{store}/bin/firefox-esr --version; echo status=$?"),
        ("direct-exec", f"{firefox} --version; echo status=$?"),
        ("version-loader-in-lib", f"{lib}/ld-musl-x86_64.so.1 {libraries} {firefox} --version; echo status=$?"),
        ("version-loader-in-app-dir",
         f"{copy_loader}; {app_loader} {libraries} {firefox} --version; echo status=$?"),
        ("headless-baseline",
         background_run(f"{copy_loader}; {profile}",
                        f"env {quiet} {app_loader} {libraries} {firefox} {headless}",
                        f"{GUEST_PROFILE}.log")),
        ("headless-environment",
         background_run(f"{copy_loader}; {profile}",
                        f"env {settings} {quiet} {app_loader} {libraries} {firefox} {headless}",
                        f"{GUEST_PROFILE}.log")),
    ]


def tail(text: str, lines: int = TAIL_LINES) -> str:
    return "\n".join(text.splitlines()[-lines:])


def rack_refusal(payload: Path, output: Path) -> dict:
    """Run rack-pack.py on the payload and return what it said. The output is never written."""
    command = [
        sys.executable, str(SCRIPTS / "rack-pack.py"), "--id", "firefox-esr", "--version", "153.8.0",
        "--base-min", "1", "--base-max", "1",
        "--licenses", "GPL-3.0-only AND LGPL-2.1-only AND LGPL-3.0-only AND MPL-2.0",
        "--source-revision", "firefox-relocate", "--payload", str(payload), "--output", str(output),
    ]
    done = subprocess.run(command, capture_output=True, text=True, cwd=ROOT)
    return {"exit": done.returncode, "message": (done.stderr or done.stdout).strip()}


def free_port() -> int:
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        return reservation.getsockname()[1]


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run_guest(ssh_argv: list[str], command: str, timeout: float) -> dict:
    try:
        done = subprocess.run([*ssh_argv, "hatos@127.0.0.1", command],
                              capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired as expired:
        partial = lambda data: tail((data.decode(errors="replace") if isinstance(data, bytes) else data) or "")
        return {"exit": None, "timed_out": True,
                "stdout": partial(expired.stdout), "stderr": partial(expired.stderr)}
    return {"exit": done.returncode, "timed_out": False,
            "stdout": tail(done.stdout), "stderr": tail(done.stderr)}


def image_size(stat_output: str) -> Optional[int]:
    """The Size field from `debugfs -R stat`, which prints it after User, Group and Project."""
    for line in stat_output.splitlines():
        tokens = line.split()
        if "Size:" in tokens:
            following = tokens[tokens.index("Size:") + 1:]
            if following and following[0].isdigit():
                return int(following[0])
    return None


def grown_data_volume(data: Path, hxl, storage: Path, items: list[tuple[Path, str]]) -> dict:
    """Build the test guest's disk with a larger data partition, holding the store.

    The shipped data.ext4 is copied, grown with truncate and resize2fs, and kept under its label
    (the guest mounts LABEL=hatos-data). The store is written into the copy with debugfs. The
    size is test-only: the store is 537 MiB before it is unpacked, which the shipped 256 MiB
    volume cannot hold. build/x86-linux/data.ext4 is not changed.
    """
    shutil.copyfile(BUILD / "data.ext4", data)
    subprocess.run(["truncate", "-s", f"{GROWN_DATA_MIB}M", str(data)], check=True)
    checked = subprocess.run(["e2fsck", "-fy", str(data)], capture_output=True, text=True)
    if checked.returncode > 1:
        raise RuntimeError(f"e2fsck failed on the test data copy: {checked.stdout}{checked.stderr}")
    subprocess.run(["resize2fs", str(data)], check=True, capture_output=True, text=True)
    script = data.parent / "debugfs-store.txt"
    script.write_text(debugfs_script(items), encoding="utf-8")
    written = subprocess.run(["debugfs", "-w", "-f", str(script), str(data)],
                             capture_output=True, text=True)
    if written.returncode != 0:
        raise RuntimeError(f"debugfs exited {written.returncode}: {written.stderr[-800:]}")
    # Read two files back from the image and compare their sizes with the host copies.
    checks = {}
    for source, relative in items:
        if relative in ("bin/firefox-esr", "lib/firefox-esr/application.ini"):
            found = subprocess.run(["debugfs", "-R", f"stat {DATA_STORE}/{relative}", str(data)],
                                   capture_output=True, text=True)
            size = image_size(found.stdout)
            checks[relative] = {"host_bytes": source.stat().st_size, "image_bytes": size}
            if size != source.stat().st_size:
                raise RuntimeError(f"debugfs wrote {relative} with the wrong size: {checks[relative]}")
    hxl.make_disk(storage, [(BUILD / "root.ext4", "linux"), (data, "linux")])
    data.unlink()
    return {"shipped_mib": (BUILD / "data.ext4").stat().st_size // (1 << 20),
            "test_mib": GROWN_DATA_MIB, "files_written": len(items),
            "debugfs_exit": written.returncode,
            "read_back": checks,
            "note": "test-only size; the shipped volume is not changed"}


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--run", help="run identifier; default is built from the time")
    parser.add_argument("--accel", choices=("kvm", "tcg"), default="kvm")
    args = parser.parse_args(argv)
    for path in (PAYLOAD / "bin/firefox-esr", BUILD / "boot.efi", BUILD / "root.ext4", BUILD / "data.ext4"):
        if not path.is_file():
            parser.error(f"{path} is missing: run just build-firefox-package and just build-x86-linux first")
    if shutil.which("debugfs") is None:
        parser.error("debugfs is required to write the store into the test data volume")
    run = args.run or f"firefox-esr-153.8.0-r0-linux-relocated-{time.strftime('%Y%m%dT%H%M%SZ', time.gmtime())}"
    # QEMU's QMP socket path must stay under 108 bytes: the run directory is relative to the
    # repository root, which is also QEMU's working directory (launch() runs QEMU there).
    os.chdir(ROOT)
    directory = Path(os.path.relpath(OUT / run, ROOT))
    directory.mkdir(parents=True)  # Fails rather than reuse an earlier run's artifacts.
    store = directory / "store"
    store.mkdir()
    items = store_layout(PAYLOAD)
    record: dict = {"run": run, "kernel": "linux", "store": GUEST_STORE,
                    "environment": environment_settings()}
    record["rack_pack"] = rack_refusal(PAYLOAD, directory / "rack-pack.tar.gz")
    record["files"] = build_store(PAYLOAD, store)

    hxl = load_module("hatos_x86_linux", SCRIPTS / "hatos-x86-linux.py")
    vm_dir = directory / "vm"  # The launcher writes vm/serial.log here.
    vm_dir.mkdir()
    port = free_port()
    ssh_argv = ssh_base(port, BUILD / "ssh")
    storage = directory / "storage.raw"
    record["data_volume"] = grown_data_volume(directory / "data.ext4", hxl, storage, items)
    vm = hxl.launch(vm_dir, storage, port, args.accel)
    try:
        wait_ready(vm, hxl.ssh_command(port))
        record["guest"] = run_guest(ssh_argv, "uname -m; cat /proc/mounts | grep ' /data '; "
                                    f"ls -ld {GUEST_STORE} {GUEST_STORE}/bin {GUEST_STORE}/lib/firefox-esr; "
                                    f"ls -l {GUEST_STORE}/bin/firefox-esr {GUEST_STORE}/lib/ld-musl-x86_64.so.1",
                                    60)
        record["variants"] = [
            {"name": name, **run_guest(ssh_argv, command, GUEST_COMMAND_TIMEOUT)}
            for name, command in guest_variants()
        ]
        run_guest(ssh_argv, "/bin/hatosctl poweroff", 30)
        try:
            vm.wait(timeout=60)
            record["poweroff"] = "clean"
        except subprocess.TimeoutExpired:
            record["poweroff"] = "timeout"
    finally:
        if vm.poll() is None:
            vm.terminate()
            try:
                vm.wait(timeout=10)
            except subprocess.TimeoutExpired:
                vm.kill()
                vm.wait()
    (OUT / f"{run}.json").write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
    print(f"relocation record: {(OUT / f'{run}.json').relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
