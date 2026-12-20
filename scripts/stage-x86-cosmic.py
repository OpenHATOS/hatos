#!/usr/bin/env python3
"""Overlay the separately packaged COSMIC VM payload on the HATOS guest."""
import argparse
from getpass import getpass
import os
import ipaddress
import re
from urllib.parse import urlsplit
from pathlib import Path
import subprocess
import sys
import time
import uuid

from firefox_stage import overlay_items, overlay_plan


ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("alpine", type=Path)
    parser.add_argument("stage", type=Path)
    parser.add_argument("--editor-proof", action="store_true")
    parser.add_argument("--persistent-data", action="store_true")
    parser.add_argument("--installed", action="store_true")
    parser.add_argument("--wifi", action="store_true")
    parser.add_argument("--store-binary", type=Path)
    # THROWAWAY (specs/001-firefox-on-hatos, T015): never shipped. The Firefox payload from
    # `just build-firefox-package`, the kernel's gap log option and a headless probe run.
    parser.add_argument("--firefox-payload", type=Path)
    parser.add_argument("--syscall-log", action="store_true")
    parser.add_argument("--firefox-probe", action="store_true")
    # SMOKE (specs/001-firefox-on-hatos, T061): never shipped. The guest probe that installs
    # the Firefox package from the data volume with rack and starts it against the test page.
    # The base gets no Firefox file; the package is only on the data volume.
    parser.add_argument("--firefox-smoke", action="store_true")
    # LIFECYCLE (specs/001-firefox-on-hatos, T091): the base after a base update, with /etc/hatos/base-generation
    # set to N (2 or more). Without it the smoke base is generation 1 and has no such file.
    parser.add_argument("--firefox-smoke-base-generation", type=int, metavar="N")
    args = parser.parse_args()
    if args.firefox_probe and args.firefox_payload is None:
        parser.error("--firefox-probe needs --firefox-payload")
    if args.firefox_smoke:
        if not args.persistent_data or args.installed or args.wifi or args.firefox_payload or args.firefox_probe:
            parser.error("--firefox-smoke needs --persistent-data and no other Firefox or install option")
    if args.firefox_smoke_base_generation is not None:
        if not args.firefox_smoke or not 2 <= args.firefox_smoke_base_generation <= 9:
            parser.error("--firefox-smoke-base-generation needs --firefox-smoke and a generation from 2 to 9")
    alpine = args.alpine.resolve(strict=True)
    stage = args.stage.resolve(strict=True)
    if (
        stage.parent != ROOT / "build/x86-cosmic"
        or not stage.name.startswith("stage.")
        or not stage.is_dir()
        or stage.stat().st_mode & 0o077
    ):
        parser.error("stage must be a private build/x86-cosmic/stage.* directory")
    config = ROOT / "config/cosmic-vm"

    base = ROOT / "build/x86-linux/stage/guest.list"
    entries = {}
    for line in base.read_text().splitlines():
        fields = line.split()
        if fields and not line.lstrip().startswith("#"):
            entries[fields[1]] = line

    def directory(path, mode="755", owner="0 0"):
        if path == "/" or path in entries:
            return
        directory(str(Path(path).parent))
        entries[path] = f"dir {path} {mode} {owner}"

    def file(path, source, mode="644", owner="0 0"):
        if not source.is_file():
            raise FileNotFoundError(f"Missing COSMIC payload file: {source}")
        if any(char.isspace() for char in str(source)):
            raise ValueError("The initramfs manifest requires source paths without whitespace")
        directory(str(Path(path).parent))
        entries[path] = f"file {path} {source} {mode} {owner}"

    def symlink(path, destination):
        directory(str(Path(path).parent))
        entries[path] = f"slink {path} {destination} 777 0 0"

    def payload_file(path):
        source = path.resolve(strict=True)
        if not source.is_relative_to(alpine):
            raise ValueError(f"COSMIC payload path escapes its root: {path}")
        return source

    lists = ["alpine-files.list"]
    if args.wifi:
        if args.installed or args.persistent_data:
            parser.error("Wi-Fi is for the Linux RAM boot only")
        lists.append("wifi-files.list")
    for name in lists:
        for line in (config / name).read_text().splitlines():
            if line and not line.startswith("#"):
                path, relative, mode = line.split()
                file(path, payload_file(alpine / relative), mode)

    if args.persistent_data or args.installed:
        # The base network service writes the resolver on DHCP readiness.
        if not {"/bin/hatos-net", "/etc/hatos/units/network.service"} <= entries.keys():
            parser.error("missing COSMIC network service or resolver writer")
        symlink("/etc/resolv.conf", "../run/hatos/resolv.conf")
        bundle = "etc/ssl/certs/ca-certificates.crt"
        file("/" + bundle, payload_file(alpine / bundle))
        file("/.cargo/config.toml", config / "cargo-config.toml")
        for obj in ("Scrt1.o", "crti.o", "crtn.o"):
            file("/usr/lib/" + obj, stage / obj)
        symlink("/usr/lib/libc.so", "../../lib/ld-musl-x86_64.so.1")
        symlink("/usr/lib/libgcc_s.so", "libgcc_s.so.1")

    pcm_path = "/usr/lib/gstreamer-1.0/libgsthatospcm.so"
    pcm_plugin = alpine / pcm_path.lstrip("/")
    if pcm_plugin.is_file():
        file(pcm_path, payload_file(pcm_plugin), "755")
        file("/usr/share/licenses/hatos-pcm/LICENSE", ROOT / "LICENSE-MIT")

    notification_daemon = alpine / "usr/bin/hatos-cosmic-notifications"
    if notification_daemon.is_file():
        file("/usr/bin/hatos-cosmic-notifications", payload_file(notification_daemon), "755")
        launcher = alpine / "usr/libexec/hatos-cosmic-notifications-launcher"
        file("/usr/bin/cosmic-notifications", payload_file(launcher), "755")
        file("/usr/share/licenses/hatos-cosmic-notifications/LICENSE",
             ROOT / "config/licenses/hatos-cosmic-notifications.txt")

    for tree in (
        "/usr/share/X11/xkb", "/usr/share/X11/locale", "/usr/share/xkeyboard-config-2",
        "/usr/share/fonts", "/etc/fonts", "/usr/share/libinput",
        "/usr/share/cosmic", "/usr/share/icons", "/usr/lib/pop-launcher",
        "/usr/share/backgrounds/cosmic",
    ):
        root = alpine / tree.lstrip("/")
        items = [root] if root.is_symlink() else [root, *sorted(root.rglob("*"))]
        for item in items:
            path = "/" + item.relative_to(alpine).as_posix()
            if item.is_symlink():
                symlink(path, os.readlink(item))
            elif item.is_dir():
                directory(path)
            elif item.is_file():
                file(path, payload_file(item))

    actions_name = "/usr/share/cosmic/com.system76.CosmicSettings.Shortcuts/v1/system_actions"
    actions = payload_file(alpine / actions_name.lstrip("/")).read_text()
    if actions.count('LockScreen: "loginctl lock-session"') != 1:
        parser.error("unexpected upstream COSMIC lock shortcut")
    lock_actions = stage / "system_actions"
    lock_actions.write_text(actions.replace(
        'LockScreen: "loginctl lock-session"', 'LockScreen: "/bin/sh /usr/bin/hatos-cosmic-lock"'
    ))
    file(actions_name, lock_actions)

    default_wallpaper = "/usr/share/backgrounds/cosmic/orion_nebula_nasa_heic0601a.jpg"
    if default_wallpaper not in entries:
        file("/usr/share/cosmic/com.system76.CosmicBackground/v1/all", config / "background.ron")

    if args.installed:
        # The session service creates and owns /home/cosmic after the data bind.
        for path in ("/home", "/var", "/data"):
            directory(path)
    else:
        for path in ("/home/cosmic", "/home/cosmic/.config", "/home/cosmic/.local",
                     "/home/cosmic/.local/share"):
            directory(path, "700", "1001 1001")
    for path, target in {
        "/bin/sh": "/bin/busybox",
        "/usr/bin/env": "/bin/busybox",
        "/usr/bin/nproc": "/bin/busybox",
        "/lib/libc.musl-x86_64.so.1": "/lib/ld-musl-x86_64.so.1",
    }.items():
        symlink(path, target)

    applets = alpine / "usr/bin"
    for entry in sorted(applets.glob("cosmic-*")):
        if entry.is_symlink() and os.readlink(entry) == "/usr/bin/cosmic-applets":
            symlink(f"/usr/bin/{entry.name}", "/usr/bin/cosmic-applets")

    applications = alpine / "usr/share/applications"
    for entry in sorted(applications.glob("com.system76.Cosmic*.desktop")):
        source = payload_file(entry)
        desktop = source.read_text()
        command = next(
            (line.removeprefix("Exec=").split() for line in desktop.splitlines()
             if line.startswith("Exec=")),
            [],
        )
        if command and f"/usr/bin/{command[0]}" in entries:
            if entry.name == "com.system76.CosmicPlayer.desktop" and command[0] == "cosmic-player":
                source = stage / entry.name
                source.write_text(desktop.replace(
                    "Exec=cosmic-player", "Exec=/bin/sh /usr/bin/hatos-cosmic-player", 1,
                ))
                file("/usr/bin/hatos-cosmic-player", config / "start-player.sh", "755")
            file(f"/usr/share/applications/{entry.name}", source)

    if args.store_binary is not None:
        file("/usr/bin/hatos-cosmic-store-probe", args.store_binary.resolve(), "755")
        file("/usr/share/applications/org.hatos.CosmicStore.desktop",
             config / "store/org.hatos.CosmicStore.desktop")
        file("/usr/share/licenses/hatos-cosmic-store-probe/LICENSE",
             ROOT / "config/licenses/hatos-cosmic-store.txt")

    for path, name in {
        "/etc/hatos/units/cosmic-probe.target": "cosmic-probe.target",
        "/etc/hatos/units/cosmic-probe.service": "cosmic-probe.service",
        "/etc/hatos/x86-cmdline": "x86-cmdline",
        "/etc/greetd/config.toml": "greetd.toml",
        "/etc/pam.d/greetd": "pam-greetd",
        "/etc/pam.d/cosmic-greeter": "pam-locker",
        "/usr/share/dbus-1/system.d/org.freedesktop.login1.conf": "session-bus.conf",
        "/etc/login.defs": "login.defs",
        "/usr/share/wayland-sessions/cosmic.desktop": "cosmic.desktop",
    }.items():
        file(path, config / name)
    if args.wifi:
        # Never export the SSH host key in the HTTP-served wireless initramfs.
        del entries["/etc/ssh/host_key"], entries["/etc/ssh/authorized_keys"]
        file("/etc/hatos/wifi.age", stage / "wifi.age", "600")
        for name in ("wifi-unlock.sh", "wifi-connect.sh", "wifi-dhcp.sh"):
            file(f"/etc/hatos/{name}", config / name, "755")
        units = "/etc/hatos/units"
        for name in ("wifi-unlock.service", "wifi-supplicant.service"):
            file(f"{units}/{name}", config / name)
        file(f"{units}/network.service", config / "wifi-network.service")
        probe = stage / "cosmic-probe.service"
        probe.write_text('requires = ["wifi-unlock.service"]\n' + (config / probe.name).read_text())
        file(f"{units}/{probe.name}", probe)
        required = ['"cosmic-probe.service"', '"network.service"']
        marker = os.getenv("HATOS_WIFI_MARKER_URL")
        if marker:
            url = urlsplit(marker)
            if (url.scheme != "http" or not url.hostname or url.username is not None
                    or url.query or url.fragment or url.path != "/marker"
                    or not ipaddress.IPv4Address(url.hostname).is_private or not url.port):
                parser.error("expected HATOS_WIFI_MARKER_URL=http://private-IPv4:port/marker")
            (stage / "marker").write_text(marker + "\n")
            file("/etc/hatos/wifi-marker-url", stage / "marker")
            file("/etc/hatos/wifi-marker.sh", config / "wifi-marker.sh", "755")
            file(f"{units}/wifi-marker.service", config / "wifi-marker.service")
            required.append('"wifi-marker.service"')
        target = stage / "cosmic-probe.target"
        target.write_text('description = "Linux COSMIC Wi-Fi"\nrequires = [' + ", ".join(required) + ']\n')
        file(f"{units}/{target.name}", target)
    update_url = os.getenv("HATOS_X86_UPDATE_URL")
    update_pub = os.getenv("HATOS_X86_UPDATE_PUB")
    if update_url or update_pub:
        if not (args.installed and update_pub):
            parser.error("installed updates require an installer and HATOS_X86_UPDATE_PUB")
        service = "release-update.service"
        if update_url:
            url = urlsplit(update_url)
            if (url.scheme != "http" or not url.hostname or not url.path or url.username is not None
                    or url.query or url.fragment or any(c.isspace() for c in update_url)):
                parser.error("expected http://IPv4[:port]/file on the private provisioning network")
            ipaddress.IPv4Address(url.hostname)
            (stage / "bench-url").write_text(update_url + "\n")
            file("/etc/hatos/update/bench-url", stage / "bench-url")
            service = "bench-update.service"
        elif any(path.startswith("/etc/hatos/syslog/") for path in entries):
            parser.error("unset HATOS_JOURNAL_TLS_DIR before building a public release")
        public = Path(update_pub).resolve(strict=True)
        if public.suffix != ".pub" or not re.fullmatch(rb"[a-fA-F0-9]{64}", public.read_bytes().strip()):
            parser.error("provide a hex Ed25519 .pub file, never the signing key")
        file("/etc/hatos/update/trusted.pub", public)
        file(f"/etc/hatos/units/{service}", config / service)
        target = stage / "cosmic-probe.target"
        target.write_text((config / target.name).read_text().replace(
            '"network.service"', f'"network.service", "{service}"'))
        file("/etc/hatos/units/cosmic-probe.target", target)
    if args.firefox_payload is not None:
        # THROWAWAY: the payload's own paths, with base files kept on a collision (research R1).
        payload = args.firefox_payload.resolve(strict=True)
        items = overlay_items((ROOT / "config/firefox/packages.lock").read_text(), payload)
        base_symlinks = {path for path, line in entries.items() if line.startswith("slink ")}
        plan = overlay_plan(items, set(entries), base_symlinks)
        for guest, source in plan.to_add:
            file(guest, source, "755" if source.stat().st_mode & 0o111 else "644")
        report = ROOT / "build/firefox/throwaway-overlay.txt"
        report.parent.mkdir(parents=True, exist_ok=True)
        report.write_text(
            f"added {len(plan.to_add)} files from {payload}\n"
            f"base kept {len(plan.base_kept)} paths\n"
            f"duplicate lock records (same Alpine file) {len(plan.duplicates)}\n"
            + "".join(f"base kept {path}\n" for path in plan.base_kept)
        )
        print(f"THROWAWAY Firefox overlay: {len(plan.to_add)} files added, {len(plan.base_kept)} base paths kept, "
              f"{len(plan.duplicates)} duplicate lock records", file=sys.stderr)
    if args.firefox_probe:
        file("/usr/bin/hatos-firefox-probe", ROOT / "config/firefox/throwaway/hatos-firefox-probe.sh", "755")
        file("/etc/hatos/units/firefox-probe.service", ROOT / "config/firefox/throwaway/firefox-probe.service")
        target = stage / "cosmic-probe.target"
        target.write_text((config / "cosmic-probe.target").read_text().replace(
            '"sshd.service"', '"sshd.service", "firefox-probe.service"', 1))
        if '"firefox-probe.service"' not in target.read_text():
            raise ValueError("unexpected cosmic-probe.target requirements")
        file("/etc/hatos/units/cosmic-probe.target", target)
    if args.firefox_smoke:
        # SMOKE (T061): never shipped. The probe is a unit of the COSMIC probe target, as the
        # throwaway probe is. It waits for the network unit it requires.
        smoke = ROOT / "config/firefox/smoke"
        file("/usr/bin/hatos-firefox-smoke", smoke / "hatos-firefox-smoke.sh", "755")
        file("/etc/hatos/units/firefox-smoke.service", smoke / "firefox-smoke.service")
        if args.firefox_smoke_base_generation is not None:
            # LIFECYCLE (T091): the base update. The probe reads this file to name the base it runs on.
            generation = stage / "base-generation"
            generation.write_text(f"{args.firefox_smoke_base_generation}\n")
            file("/etc/hatos/base-generation", generation)
        target = stage / "cosmic-probe.target"
        target.write_text((config / "cosmic-probe.target").read_text().replace(
            '"sshd.service"', '"sshd.service", "firefox-smoke.service"', 1))
        if '"firefox-smoke.service"' not in target.read_text():
            raise ValueError("unexpected cosmic-probe.target requirements")
        file("/etc/hatos/units/cosmic-probe.target", target)
    cmdline_options = []
    otlp_endpoint = os.getenv("HATOS_OTLP_ENDPOINT")
    otlp_headers = os.getenv("HATOS_OTLP_HEADERS")
    otlp_ca = os.getenv("HATOS_OTLP_CA")
    if otlp_endpoint or otlp_headers or otlp_ca:
        # Telemetry on the data volume: the previous boot log is forwarded at each boot.
        # Private builds only, because the headers file holds a credential.
        if not ((args.installed or args.persistent_data) and otlp_endpoint and otlp_headers):
            parser.error("HATOS_OTLP_ENDPOINT and HATOS_OTLP_HEADERS need a persistent data or installer build")
        if os.getenv("HATOS_PUBLIC_RELEASE") == "1":
            parser.error("unset HATOS_OTLP_* before building a public release")
        endpoint = urlsplit(otlp_endpoint)
        if (endpoint.scheme != "https" or not endpoint.hostname or endpoint.username is not None
                or endpoint.query or endpoint.fragment or any(c.isspace() for c in otlp_endpoint)):
            parser.error("HATOS_OTLP_ENDPOINT must be an https URL without credentials, query or fragment")
        if not Path(otlp_headers).read_bytes().strip():
            parser.error("HATOS_OTLP_HEADERS is empty")
        file("/etc/hatos/otlp/headers", Path(otlp_headers).resolve(strict=True), "600")
        if otlp_ca:
            file("/etc/hatos/otlp/ca.pem", Path(otlp_ca).resolve(strict=True), "644")
        # Telemetry units go into the shipped probe target. Refuse to combine with a step that
        # already rewrote that target, because that step's requirements would be lost.
        if "/etc/hatos/units/cosmic-probe.target" in entries:
            parser.error("HATOS_OTLP_* cannot be combined with the update, Firefox or probe options")
        target = stage / "cosmic-probe.target"
        target.write_text((config / "cosmic-probe.target").read_text().replace(
            '"sshd.service"', '"sshd.service", "otel-collector.service", "boot-log-forward.service"', 1))
        if '"boot-log-forward.service"' not in target.read_text():
            raise ValueError("unexpected cosmic-probe.target requirements")
        file("/etc/hatos/units/cosmic-probe.target", target)
        cmdline_options.append(f"hatos.otel={otlp_endpoint}")
    if args.persistent_data:
        cmdline_options.append("hatos.virtio-data=1")
    if args.syscall_log:
        cmdline_options.append("hatos.syscall-log=1")
    if cmdline_options:
        cmdline = stage / "x86-cmdline"
        cmdline.write_text(" ".join([(config / "x86-cmdline").read_text().strip(), *cmdline_options]) + "\n")
        file("/etc/hatos/x86-cmdline", cmdline)
    for path, name in {
        "/etc/greetd/start-greeter.sh": "start-greeter.sh",
        "/usr/bin/hatos-cosmic-lock": "lock-session.sh",
        "/usr/bin/hatos-cosmic-session": "session.sh",
        "/usr/bin/hatos-cosmic-session-body": "session-body.sh",
    }.items():
        file(path, config / name, "755")
    file("/bin/hatos-cosmic-probe", stage / "init", "755")
    file("/usr/bin/hatos-cosmic-session-service", stage / "session-service", "755")
    file("/usr/sbin/unix_chkpwd", payload_file(alpine / "usr/sbin/unix_chkpwd"), "2755", "0 42")
    if args.editor_proof:
        file("/usr/bin/hatos-verify-cosmic-editor", stage / "verify-editor", "755")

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
    shadow = stage / "shadow"
    day = int(time.time()) // 86400
    shadow.write_text(f"root:!:{day}:0:99999:7:::\n"
                      f"cosmic-greeter:!:{day}:0:99999:7:::\n"
                      f"cosmic:{shadow_hash}:{day}:0:99999:7:::\n")
    file("/etc/shadow", shadow, "640", "0 42")
    for name in ("passwd", "group"):
        file(f"/etc/{name}", config / name)
    machine_id = stage / "machine-id"
    machine_id.write_text(uuid.uuid4().hex + "\n")
    file("/etc/machine-id", machine_id, "444")
    system_bus = stage / "system.conf"
    upstream = payload_file(alpine / "usr/share/dbus-1/system.conf").read_text()
    # HATOS starts the system bus as messagebus. Retain the upstream bus policy.
    if upstream.count("<user>messagebus</user>") != 1:
        raise ValueError("Unexpected Alpine D-Bus system configuration")
    system_bus.write_text(upstream.replace("<user>messagebus</user>", "", 1))
    file("/usr/share/dbus-1/system.conf", system_bus)

    if update_pub and not update_url:
        # Build both roots without ever writing private bytes into their ext4 blocks.
        seed = ["dir /ssh 700 0 0"]
        for name in ("shadow", "machine-id", "ssh/host_key", "ssh/authorized_keys"):
            path = f"/etc/{name}"
            fields = entries[path].split()
            fields[1] = f"/{name}"
            seed.append(" ".join(fields))
            symlink(path, f"/var/lib/hatos/etc-local/{name}")
        if any(path.startswith("/etc/ssh/") and line.startswith("file ")
               for path, line in entries.items()):
            parser.error("unexpected SSH material in the release image")
        (stage / "guest.list.seed").write_text("\n".join(seed) + "\n")

    (stage / "guest.list").write_text("\n".join(entries.values()) + "\n")


if __name__ == "__main__":
    main()
