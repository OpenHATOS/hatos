#!/usr/bin/env python3
"""Fail if building guest packages compiles C code.

Runs `cargo check` for the guest target with the target C compiler replaced by
`/bin/false`, so any build script that compiles C (the `cc` crate, `ring`,
libgit2, zlib, jemalloc, ...) fails the build. Pure Rust crates are unaffected.
The linker is not replaced: it only links Rust objects.

Usage: check-no-c.py PACKAGE...
"""

import os
import subprocess
import sys

TARGET = "aarch64-unknown-linux-musl"


def main(packages: list[str]) -> int:
    if not packages:
        print(__doc__)
        return 2
    env = dict(os.environ, CC_aarch64_unknown_linux_musl="/bin/false")
    cmd = ["cargo", "check", "--locked", "--release", "--target", TARGET, "--keep-going"]
    for package in packages:
        cmd += ["-p", package]
    result = subprocess.run(cmd, env=env, capture_output=True, text=True)
    if result.returncode != 0:
        failed = sorted({line for line in result.stderr.splitlines() if "failed to run custom build" in line})
        print("\n".join(failed) or result.stderr[-2000:])
        print("C code is compiled when building the guest packages above.")
        return 1
    print(f"No C compiled for: {', '.join(sorted(packages))}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
