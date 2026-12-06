#!/usr/bin/env python3
"""Verify packaged POSIX utilities (diffutils diff/cmp, coreutils, Brush builtins) via a static PID 1 fixture in Rust-kernel QEMU."""
from __future__ import annotations

from pathlib import Path
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
from rust_smoke_common import ROOT, musl_linker, read_until, spawn_qemu_console

EXPECTED_BUILTINS = (
    "alias",
    "bg",
    "cd",
    "command",
    "fc",
    "fg",
    "getopts",
    "hash",
    "jobs",
    "kill",
    "read",
    "type",
    "ulimit",
    "umask",
    "unalias",
    "wait",
)

GUEST_CHECK_SCRIPT = """printf '%s\\n' H90-BRUSH-ENTERED
set -u
fail() {
    printf '%s-%s:%s\\n' H90 POSIX-SMOKE-FAIL "$1"
    exit 1
}
test -x /bin/diffutils || fail diffutils-bin
test -L /bin/diff || fail diff-symlink
test -L /bin/cmp || fail cmp-symlink
test -f /etc/hatos/licenses/diffutils.txt || fail diffutils-license
printf 'alpha\\nbeta\\n' > /tmp/h90_a
printf 'alpha\\nbeta\\n' > /tmp/h90_b
printf 'alpha\\ngamma\\n' > /tmp/h90_c
eq_out=$(diff /tmp/h90_a /tmp/h90_b) || fail diff-eq-rc
test -z "$eq_out" || fail diff-eq-out
diff -u /tmp/h90_a /tmp/h90_c > /tmp/h90_diff_u
rc=$?
test "$rc" -eq 1 || fail diff-ne-rc
cat /tmp/h90_diff_u
cmp_eq=$(cmp /tmp/h90_a /tmp/h90_b) || fail cmp-eq-rc
test -z "$cmp_eq" || fail cmp-eq-out
cmp /tmp/h90_a /tmp/h90_c > /tmp/h90_cmp_ne
rc=$?
test "$rc" -eq 1 || fail cmp-ne-rc
cat /tmp/h90_cmp_ne
cmp_quiet=$(cmp -s /tmp/h90_a /tmp/h90_c 2>&1)
rc=$?
test "$rc" -eq 1 || fail cmp-s-rc
test -z "$cmp_quiet" || fail cmp-s-out
command -v diff || fail cmd-v-diff
command -v cmp || fail cmd-v-cmp
printf '%s\\n' H90-COREUTILS-BEGIN
/bin/coreutils --list
printf '%s\\n' H90-COREUTILS-END
printf '%s\\n' H90-BUILTINS-BEGIN
enable -a
printf '%s\\n' H90-BUILTINS-END
rm -f /tmp/h90_a /tmp/h90_b /tmp/h90_c /tmp/h90_diff_u /tmp/h90_cmp_ne
printf '%s-%s\\n' H90 POSIX-SMOKE-PASS
"""


def _build_disposable_initrd(tmp_dir: Path) -> Path:
    manifest_src = ROOT / "build/initramfs.list"
    if not manifest_src.is_file():
        raise RuntimeError("Missing build/initramfs.list; run just build-rust-kernel first")

    init_fixture = tmp_dir / "rust-posix-utilities-init"
    subprocess.run(
        [
            "rustc",
            "--edition=2024",
            "--target=aarch64-unknown-linux-musl",
            "-C",
            f"linker={musl_linker()}",
            "-C",
            "opt-level=s",
            "-o",
            str(init_fixture),
            str(ROOT / "tests/rust-posix-utilities-init.rs"),
        ],
        check=True,
    )

    guest_script = tmp_dir / "h90-posix-check.sh"
    guest_script.write_text(GUEST_CHECK_SCRIPT, encoding="utf-8")

    keep_paths = {
        "/dev",
        "/dev/console",
        "/tmp",
        "/proc",
        "/bin",
        "/bin/brush",
        "/bin/coreutils",
        "/bin/diffutils",
        "/etc",
        "/etc/hatos",
        "/etc/hatos/licenses",
        "/etc/hatos/licenses/diffutils.txt",
    }
    replaced_init = False
    lines: list[str] = []
    for raw_line in manifest_src.read_text(encoding="utf-8").splitlines():
        parts = raw_line.split()
        if len(parts) < 2:
            continue
        kind, path = parts[0], parts[1]
        if kind == "file" and path == "/init":
            lines.append(f"file /init {init_fixture} 755 0 0")
            replaced_init = True
        elif path in keep_paths or (
            kind == "slink"
            and path.startswith("/bin/")
            and len(parts) >= 3
            and parts[2] in ("coreutils", "diffutils")
        ):
            lines.append(raw_line)
    if not replaced_init:
        raise RuntimeError("build/initramfs.list missing 'file /init ...' entry")
    lines.append("nod /dev/null 666 0 0 c 1 3")
    lines.append(f"file /bin/h90-posix-check.sh {guest_script} 755 0 0")

    manifest_tmp = tmp_dir / "initramfs-posix-smoke.list"
    manifest_tmp.write_text("\n".join(lines) + "\n", encoding="utf-8")
    cpio_tmp = tmp_dir / "initramfs-posix-smoke.cpio"
    subprocess.run(
        [sys.executable, str(ROOT / "scripts/pack-initramfs.py"), str(manifest_tmp), str(cpio_tmp)],
        cwd=ROOT,
        check=True,
    )
    return cpio_tmp


def _run_pid1_brush_checks() -> tuple[list[str], str]:
    fixtures = ROOT / "build/fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="h90-smoke-", dir=fixtures) as tmp:
        initrd = _build_disposable_initrd(Path(tmp))
        proc, buf = spawn_qemu_console(
            image=ROOT / "build/rust-kernel/Image",
            initrd=initrd,
            extra_cmdline="earlycon=pl011,mmio32,0x3f201000",
        )
        try:
            read_until(
                proc,
                buf,
                b"H90-POSIX-SMOKE-PASS",
                timeout=30.0,
                failure=b"H90-POSIX-SMOKE-FAIL",
            )
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
            (ROOT / "build/posix-utilities-smoke.log").write_bytes(buf)

    text = buf.decode("utf-8", "replace")
    if "-beta" not in text or "+gamma" not in text:
        raise RuntimeError(f"diff -u output missing expected hunk:\n{text[-2000:]}")
    if "char 7, line 2" not in text:
        raise RuntimeError(f"cmp output missing expected 'char 7, line 2':\n{text[-2000:]}")

    coreutils_block = text.split("H90-COREUTILS-BEGIN", 1)[1].split("H90-COREUTILS-END", 1)[0]
    if "cat" not in coreutils_block.split() or "sort" not in coreutils_block.split():
        raise RuntimeError(f"coreutils --list missing expected applets:\n{coreutils_block}")

    builtins_block = text.split("H90-BUILTINS-BEGIN", 1)[1].split("H90-BUILTINS-END", 1)[0]
    builtins = [
        line.removeprefix("enable ").strip()
        for line in builtins_block.splitlines()
        if line.strip().startswith("enable ")
    ]
    for expected in EXPECTED_BUILTINS:
        if expected not in builtins:
            raise RuntimeError(f"Expected Brush builtin {expected!r} missing from enable -a: {builtins!r}")
    return builtins, text


def main() -> int:
    builtins, _ = _run_pid1_brush_checks()
    print(
        f"PASS [qemu pid1 fixture]: diffutils (diff, cmp, license), "
        f"coreutils --list, and {len(builtins)} Brush builtins verified"
    )
    print(f"Observed Brush builtins: {', '.join(builtins)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
