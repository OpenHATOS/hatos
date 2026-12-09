#!/usr/bin/env python3
"""Overlay the separately packaged COSMIC VM payload on the HATOS guest."""
import argparse
from getpass import getpass
import os
from pathlib import Path
import subprocess
import sys
import time
import uuid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("alpine", type=Path)
    parser.add_argument("config", type=Path)
    parser.add_argument("stage", type=Path)
    args = parser.parse_args()

    entries = {}
    for line in args.base.read_text().splitlines():
        fields = line.split()
        if fields and not line.lstrip().startswith("#"):
            entries[fields[1]] = line

    def directory(path, mode="755", owner="0 0"):
        if path == "/" or path in entries:
            return
        directory(str(Path(path).parent))
        entries[path] = f"dir {path} {mode} {owner}"

    def file(path, source, mode="644"):
        if not source.is_file():
            raise FileNotFoundError(f"Missing COSMIC payload file: {source}")
        if any(char.isspace() for char in str(source)):
            raise ValueError("The initramfs manifest requires source paths without whitespace")
        directory(str(Path(path).parent))
        entries[path] = f"file {path} {source} {mode} 0 0"

    def symlink(path, destination):
        directory(str(Path(path).parent))
        entries[path] = f"slink {path} {destination} 777 0 0"

    for line in (args.config / "alpine-files.list").read_text().splitlines():
        if line and not line.startswith("#"):
            path, relative, mode = line.split()
            file(path, args.alpine / relative, mode)

    for tree in (
        "/usr/share/X11/xkb", "/usr/share/xkeyboard-config-2",
        "/usr/share/fonts", "/etc/fonts", "/usr/share/libinput",
    ):
        root = args.alpine / tree.lstrip("/")
        items = [root] if root.is_symlink() else [root, *sorted(root.rglob("*"))]
        for item in items:
            path = "/" + item.relative_to(args.alpine).as_posix()
            if item.is_symlink():
                symlink(path, os.readlink(item))
            elif item.is_dir():
                directory(path)
            elif item.is_file():
                file(path, item)

    for path in ("/home/cosmic", "/home/cosmic/.config", "/home/cosmic/.local",
                 "/home/cosmic/.local/share"):
        directory(path, "700", "1001 1001")
    directory("/tmp/.X11-unix", "1777")
    for path, target in {
        "/bin/sh": "/bin/busybox",
        "/usr/bin/env": "/bin/busybox",
        "/lib/libc.musl-x86_64.so.1": "/lib/ld-musl-x86_64.so.1",
        "/usr/bin/cosmic-applet-time": "/usr/bin/cosmic-applets",
    }.items():
        symlink(path, target)

    for path, name in {
        "/etc/hatos/units/cosmic-probe.target": "cosmic-probe.target",
        "/etc/hatos/units/cosmic-probe.service": "cosmic-probe.service",
        "/etc/hatos/x86-cmdline": "x86-cmdline",
        "/etc/greetd/config.toml": "greetd.toml",
        "/etc/pam.d/greetd": "pam-greetd",
        "/etc/login.defs": "login.defs",
        "/usr/share/wayland-sessions/cosmic.desktop": "cosmic.desktop",
    }.items():
        file(path, args.config / name)
    for path, name in {
        "/etc/greetd/start-greeter.sh": "start-greeter.sh",
        "/usr/bin/hatos-cosmic-session": "session.sh",
        "/usr/bin/hatos-cosmic-session-body": "session-body.sh",
    }.items():
        file(path, args.config / name, "755")
    file("/bin/hatos-cosmic-probe", args.stage / "init", "755")
    file("/usr/bin/hatos-verify-cosmic-editor", args.stage / "verify-editor", "755")

    if sys.stdin.isatty():
        password = getpass("Password for the disposable COSMIC guest: ")
    else:
        password = sys.stdin.readline().removesuffix("\n")
    if not password:
        parser.error("provide a nonempty guest password at the prompt or on standard input")
    shadow_hash = subprocess.run(
        ["openssl", "passwd", "-6", "-stdin"], input=password + "\n", text=True,
        capture_output=True, check=True,
    ).stdout.strip()
    shadow = args.stage / "shadow"
    day = int(time.time()) // 86400
    shadow.write_text(f"root:!:{day}:0:99999:7:::\n"
                      f"cosmic-greeter:!:{day}:0:99999:7:::\n"
                      f"cosmic:{shadow_hash}:{day}:0:99999:7:::\n")
    file("/etc/shadow", shadow, "600")
    for name in ("passwd", "group"):
        file(f"/etc/{name}", args.config / name)
    machine_id = args.stage / "machine-id"
    machine_id.write_text(uuid.uuid4().hex + "\n")
    file("/etc/machine-id", machine_id, "444")
    system_bus = args.stage / "system.conf"
    upstream = args.alpine / "usr/share/dbus-1/system.conf"
    config = upstream.read_text()
    # HATOS starts the system bus as messagebus. Retain the upstream bus policy.
    if config.count("<user>messagebus</user>") != 1:
        raise ValueError("Unexpected Alpine D-Bus system configuration")
    system_bus.write_text(config.replace("<user>messagebus</user>", "", 1))
    file("/usr/share/dbus-1/system.conf", system_bus)

    (args.stage / "guest.list").write_text("\n".join(entries.values()) + "\n")


if __name__ == "__main__":
    main()
