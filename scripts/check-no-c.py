#!/usr/bin/env python3
"""Fail if building guest packages compiles C code.

Runs `cargo check` for the guest target with the target C compiler replaced by
`/bin/false`, so any build script that compiles C (the `cc` crate, `ring`,
libgit2, zlib, jemalloc, ...) fails the build. Pure Rust crates are unaffected.
The linker is not replaced: it only links Rust objects.

Usage: check-no-c.py [--tools] PACKAGE...

With --tools it also installs the crates.io guest tools listed in
scripts/guest-tools.sh (brush, coreutils, diffutils) the same way, into a
scratch directory under target/, because they are not workspace packages.
"""

import os
import subprocess
import sys

TARGET = "aarch64-unknown-linux-musl"


def check_tools(env: dict[str, str]) -> int:
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    scratch = os.path.join(root, "target", "check-no-c-tools")
    script = 'source "$1/scripts/guest-tools.sh" && install_guest_tools "$1" "$2" "$3"'
    result = subprocess.run(
        ["bash", "-c", script, "bash", root, scratch, os.path.join(scratch, "target")],
        env=env, capture_output=True, text=True,
    )
    if result.returncode != 0:
        failed = sorted({l for l in result.stderr.splitlines() if "failed to run custom build" in l})
        print("\n".join(failed) or result.stderr[-2000:])
        print("C code is compiled when building the crates.io guest tools.")
        return 1
    print("No C compiled for the crates.io guest tools: brush-shell, coreutils, diffutils")
    return 0


def main(args: list[str]) -> int:
    tools = "--tools" in args
    packages = [a for a in args if a != "--tools"]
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
    return check_tools(env) if tools else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
