#!/usr/bin/env python3
"""Compare one immutable initramfs on the pinned x86 Linux and Rust kernels."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "build/x86-abi"
LINUX = OUT / "linux"
CONFIG = ROOT / "config/qemu-x86-64.config"
MATRIX = ROOT / "config/x86-abi.json"
ARCHIVE = OUT / "guest.cpio"
OVMF = Path(os.environ.get("OVMF_DIR", "/usr/share/edk2/ovmf"))


def run(*args, env=None):
    subprocess.run(args, cwd=ROOT, env=env, check=True)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def snapshot(source, target):
    shutil.copyfile(source, target)
    return target


def payload():
    shared = ROOT / "build/x86-linux"
    shared.mkdir(exist_ok=True)
    tools = shared / "guest-tools/bin"
    # Use the launcher lock while installing and snapshotting the pinned tools.
    with (shared / "build.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        run("bash", "-ec", 'source scripts/guest-tools.sh\n'
            'install_guest_tools "$PWD" "$PWD/build/x86-linux/guest-tools" '
            '"$PWD/build/x86-linux/guest-tool-target" x86_64-unknown-linux-musl')
        for tool in ("coreutils", "diffutils"):
            shutil.copyfile(tools / tool, OUT / tool)
    run("rustc", "--edition=2024", "--target=x86_64-unknown-linux-musl", "-C", "panic=abort",
        "-C", "opt-level=2", "-D", "warnings", "tests/x86-abi-init.rs", "-o", OUT / "init")
    libc = next((Path(p) / "libc.so.6" for p in ("/lib64", "/lib/x86_64-linux-gnu")
                 if (Path(p) / "libc.so.6").is_file()), None)
    program = snapshot("/usr/bin/true", OUT / "true")
    if libc is None or "/lib64/ld-linux-x86-64.so.2" not in output("readelf", "-lW", program):
        raise RuntimeError("The dynamic ELF case requires an x86-64 glibc host")
    binaries = {
        "init": OUT / "init",
        "coreutils": OUT / "coreutils",
        "diffutils": OUT / "diffutils",
        "true": program,
        "lib64/ld-linux-x86-64.so.2": snapshot("/lib64/ld-linux-x86-64.so.2", OUT / "ld.so"),
        "lib64/libc.so.6": snapshot(libc, OUT / "libc.so.6"),
    }
    sample = OUT / "sample"
    sample.write_bytes(b"one\ntwo\n")
    manifest = OUT / "guest.list"
    directories = ("proc", "sys", "dev", "lib64", "lib", "lib/x86_64-linux-gnu")
    manifest.write_text("".join(f"dir /{d} 755 0 0\n" for d in directories)
                        + f"file /left {sample} 644 0 0\nfile /right {sample} 644 0 0\n"
                        + "nod /dev/console 600 0 0 c 5 1\n"
                        + "slink /lib/x86_64-linux-gnu/libc.so.6 /lib64/libc.so.6 777 0 0\n"
                        + "".join(f"file /{name} {path} 755 0 0\n" for name, path in binaries.items()))
    run("python3", "scripts/pack-initramfs.py", manifest, ARCHIVE)
    return {name: digest(path) for name, path in binaries.items()}


def rust_boot():
    target = OUT / "target"
    run("cargo", "build", "--manifest-path", "kernel/Cargo.toml", "--locked", "--release",
        "--target", "x86_64-unknown-uefi", "-p", "hatos-kernel", "--features", "x86-uefi",
        "--bin", "hatos-kernel-x86",
        env={**os.environ, "CARGO_TARGET_DIR": str(target), "HATOS_INITRAMFS_CPIO": str(ARCHIVE)})
    disk = OUT / "esp.raw"
    with disk.open("wb") as handle:
        handle.truncate(64 << 20)
    run("mkfs.fat", "-F", "32", disk)
    run("mmd", "-i", disk, "::/EFI", "::/EFI/BOOT")
    binary = target / "x86_64-unknown-uefi/release/hatos-kernel-x86.efi"
    run("mcopy", "-i", disk, binary, "::/EFI/BOOT/BOOTX64.EFI")
    variables = OUT / "vars.fd"
    shutil.copyfile(OVMF / "OVMF_VARS.fd", variables)
    return ["-drive", f"if=pflash,format=raw,readonly=on,file={OVMF / 'OVMF_CODE.fd'}",
            "-drive", f"if=pflash,format=raw,file={variables}",
            "-drive", f"if=none,id=efi,format=raw,file={disk}",
            "-device", "ide-hd,drive=efi,bootindex=0"]


def boot(name, args):
    log = OUT / f"{name}.log"
    log.unlink(missing_ok=True)
    cmd = ["qemu-system-x86_64", "-machine", "q35,accel=tcg", "-cpu", "max", "-smp", "4",
           "-m", "1536", "-display", "none", "-monitor", "none", "-nic", "none",
           "-no-reboot", "-serial", f"file:{log}", *args]
    with subprocess.Popen(cmd, cwd=ROOT) as guest:
        try:
            deadline = time.monotonic() + 120
            while guest.poll() is None and time.monotonic() < deadline:
                if log.exists() and b"ABI END\n" in log.read_bytes().replace(b"\r", b""):
                    return log.read_text(errors="replace")
                time.sleep(0.2)
            raise RuntimeError(f"{name} did not finish, see {log}")
        finally:
            if guest.poll() is None:
                guest.kill()


def output(*args):
    return subprocess.check_output(args, text=True, cwd=ROOT).strip()


def reference(matrix):
    source = ROOT / "linux"
    if (output("git", "rev-parse", "HEAD:linux") != matrix["linux"]
            or output("git", "-C", source, "rev-parse", "HEAD") != matrix["linux"]
            or output("git", "-C", source, "status", "--porcelain")
            or digest(CONFIG) != matrix["config_sha256"]):
        raise RuntimeError("Reference drift: check the linux gitlink, clean checkout and x86 config")
    LINUX.mkdir(exist_ok=True)
    make = ["make", "-C", source, f"O={LINUX}", "ARCH=x86"]
    run(*make, f"KCONFIG_ALLCONFIG={CONFIG}", "allnoconfig")
    resolved = LINUX / ".config"
    enabled = set(resolved.read_text().splitlines())
    for option in ("X86_64", "BLK_DEV_INITRD", "BINFMT_ELF", "DEVTMPFS", "PROC_FS", "SYSFS",
                   "NET", "TTY", "FUTEX", "SERIAL_8250_CONSOLE"):
        if f"CONFIG_{option}=y" not in enabled:
            raise RuntimeError(f"Reference kernel lacks CONFIG_{option}")
    run(*make, "-j" + str(int(os.environ.get("JOBS", "6"))), "bzImage")
    return ["-kernel", LINUX / "arch/x86/boot/bzImage", "-initrd", ARCHIVE,
            "-append", "console=ttyS0 rdinit=/init quiet panic=-1"]


def parse(log, cases):
    lines = [line for line in log.splitlines() if line.startswith("ABI ")]
    if not lines or lines[0] != "ABI BEGIN" or lines[-1] != "ABI END":
        raise ValueError("missing guest markers")
    results = {}
    for line in lines[1:-1]:
        match = re.fullmatch(r"ABI ([a-z]+) (ok|gap)", line)
        if not match or match[1] in results or match[1] not in cases:
            raise ValueError(f"unexpected guest result {line!r}")
        results[match[1]] = match[2]
    if results.keys() != cases.keys():
        raise ValueError(f"missing cases {sorted(cases.keys() - results.keys())}")
    return results


def compare(cases, linux, rust):
    rows = {}
    for name, case in cases.items():
        passed = linux[name] == "ok" and rust[name] == case["rust"]
        rows[name] = {"scope": case["scope"], "expected": case["rust"], "linux": linux[name],
                      "rust": rust[name], "gate": "pass" if passed else "fail"}
    return rows


def native_table(text):
    """Native Linux table numbers, including reserved entries. No inference of parity."""
    table = {}
    for line in text.splitlines():
        fields = line.split("#", 1)[0].split()
        if fields and fields[1] in ("common", "64"):
            number = int(fields[0])
            if number in table:
                raise ValueError(f"duplicate native syscall {number}")
            table[number] = fields[2]
    return table


def logged_gaps(log, table):
    numbers = {int(n, 16) for n in re.findall(r"syscall unimplemented=([0-9a-fA-F]+)", log)}
    return {str(n): table.get(n, "unknown") for n in sorted(numbers)}


def gate_matches(matrix, rows, gaps):
    return (bool(rows) and rows.keys() == matrix["cases"].keys()
            and gaps == matrix["logged_unimplemented"]
            and all(row["gate"] == "pass" for row in rows.values()))


def preserve_evidence(directory):
    """Publish the complete set under a new name before releasing the build lock."""
    with tempfile.TemporaryDirectory(dir=directory, prefix=".pending-") as tmp:
        staging = Path(tmp)
        for name in ("linux.log", "rust.log", "results.json"):
            shutil.copyfile(directory / name, staging / name)
        shutil.copyfile(directory / "linux/.config", staging / "linux.config")
        final = directory / staging.name.replace(".pending-", "evidence-")
        staging.rename(final)
    return final


def main():
    matrix = json.loads(MATRIX.read_text())
    cases = matrix["cases"]
    report = OUT / "results.json"
    report.unlink(missing_ok=True)
    linux_args = reference(matrix)
    binaries = payload()
    archive = digest(ARCHIVE)
    linux = parse(boot("linux", linux_args), cases)
    rust_log = boot("rust", rust_boot())
    rust = parse(rust_log, cases)
    table = native_table((ROOT / "linux/arch/x86/entry/syscalls/syscall_64.tbl").read_text())
    gaps = logged_gaps(rust_log, table)
    if digest(ARCHIVE) != archive:
        raise RuntimeError("Guest archive changed during comparison")
    rows = compare(cases, linux, rust)
    results = {"kernel_tree": output("git", "rev-parse", "HEAD:kernel"),
               "kernel_modified": bool(output("git", "status", "--porcelain", "--", "kernel")),
               "native_table_entries": len(table), "logged_unimplemented": gaps,
               "linux": matrix["linux"], "config_sha256": digest(CONFIG),
               "resolved_config_sha256": digest(LINUX / ".config"),
               "qemu": output("qemu-system-x86_64", "--version").splitlines()[0],
               "rustc": output("rustc", "--version"), "archive_sha256": archive,
               "binary_sha256": binaries, "cases": rows}
    report.write_text(json.dumps(results, indent=2) + "\n")
    print(f"Comparison: {report}")
    for name, row in rows.items():
        print(f"{name:10} Linux={row['linux']} Rust={row['rust']} gate={row['gate']}")
    print("Unimplemented calls observed:", gaps)
    if not gate_matches(matrix, rows, gaps):
        raise SystemExit("Reference failure or reviewed matrix changed. Inspect both serial logs.")
    print("Evidence:", preserve_evidence(OUT))


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    with (OUT / "build.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        main()
