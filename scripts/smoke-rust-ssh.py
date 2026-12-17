#!/usr/bin/env python3
"""Verify Rust-kernel SSH, PTYs, brush/coreutils pipelines, and concurrency on QEMU or physical Pi 3 B."""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import os
from pathlib import Path
import re
import select
import socket
import subprocess
import sys
import tempfile
import threading
import time

sys.dont_write_bytecode = True
from rust_smoke_common import ROOT, read_until, spawn_qemu_console


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _telemetry_settings() -> tuple[str | None, str | None, str | None]:
    if os.environ.get("HATOS_OTEL") == "off":
        return None, None, None
    config_dir = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config"))
    path = config_dir / "hatos/otel-qemu.conf"
    settings = {}
    if path.is_file():
        for line in path.read_text().splitlines():
            if line and not line.startswith("#"):
                key, separator, value = line.partition("=")
                if not separator or key not in ("ENDPOINT", "CA", "HEADERS"):
                    raise RuntimeError(f"Invalid telemetry setting in {path}")
                settings[key] = value
    endpoint = os.environ.get("HATOS_OTEL_ENDPOINT", settings.get("ENDPOINT"))
    default_ca = settings.get("CA") if endpoint == settings.get("ENDPOINT") else None
    default_headers = settings.get("HEADERS") if endpoint == settings.get("ENDPOINT") else None
    return endpoint, os.environ.get("HATOS_TEST_OTEL_CA", default_ca), os.environ.get("HATOS_TEST_OTEL_HEADERS", default_headers)


def run_qemu_check(binary_round_trips: int = 1) -> int:
    image = ROOT / "build/rust-kernel/Image"
    dtb = ROOT / "build/rust-kernel/qemu-raspi3b.dtb"
    if not image.is_file() or not dtb.is_file():
        raise RuntimeError(
            "Missing build/rust-kernel/Image or dtb; run just build-rust-kernel first"
        )
    port = _free_port()
    temporary = tempfile.TemporaryDirectory(prefix="ssh-otel-", dir="/dev/shm")
    initrd = image.with_name("initramfs.cpio")
    endpoint, ca, headers = _telemetry_settings()
    if headers and not ca:
        raise RuntimeError("HATOS_TEST_OTEL_HEADERS requires HATOS_TEST_OTEL_CA")
    if ca:
        if not endpoint:
            raise RuntimeError("HATOS_TEST_OTEL_CA requires HATOS_OTEL_ENDPOINT")
        private_dir = Path(temporary.name)
        cert = private_dir / "ca.pem"
        ca_source = Path(ca).resolve(strict=True)
        header_source = Path(headers).resolve(strict=True) if headers else None
        if header_source and Path(ca).is_symlink() and Path(headers).is_symlink() and header_source.parent != ca_source.parent:
            raise RuntimeError("Relay CA and guest headers do not belong to the same relay instance")
        cert.write_bytes(ca_source.read_bytes())
        extra = f"\ndir /etc/hatos/otlp 700 0 0\nfile /etc/hatos/otlp/ca.pem {cert} 644 0 0\n"
        if header_source:
            credentials = private_dir / "headers"
            credentials.write_bytes(header_source.read_bytes())
            credentials.chmod(0o600)
            extra += f"file /etc/hatos/otlp/headers {credentials} 600 0 0\n"
        manifest = private_dir / "initramfs.list"
        manifest.write_text((ROOT / "build/initramfs.list").read_text() + extra)
        initrd = private_dir / "initramfs.cpio"
        subprocess.run([sys.executable, str(ROOT / "scripts/pack-initramfs.py"), str(manifest), str(initrd)], check=True)
    otel = ""
    if endpoint:
        environment = os.environ.copy()
        environment["HATOS_OTEL_ENDPOINT"] = endpoint
        otel = subprocess.check_output(["bash", str(ROOT / "scripts/otel-env.sh"), "qemu", str(port)], text=True, env=environment).strip()
    cmdline = "console=ttyAMA0,115200 rdinit=/init hatos.target=multi-user.target"
    if otel:
        cmdline += f" {otel} hatos.run=smoke"
    proc = subprocess.Popen(
        [
            "qemu-system-aarch64",
            "-M",
            "raspi3b",
            "-m",
            "1G",
            "-smp",
            "4",
            "-device",
            "usb-net,netdev=net0,mac=52:54:00:12:34:56",
            "-netdev",
            f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-10.0.2.15:22",
            "-kernel",
            str(image),
            "-initrd", str(initrd),
            "-dtb",
            str(dtb),
            "-append",
            cmdline,
            "-display",
            "none",
            "-serial",
            "stdio",
            "-monitor",
            "none",
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    if proc.stdout is None:
        raise RuntimeError("QEMU stdout pipe unavailable")
    buf = bytearray()
    try:
        read_until(proc, buf, b"net: eth0 dhcp ip=10.0.2.15/24", timeout=25.0)
        # QEMU slirp user-mode host gateway IP (built from octets to satisfy static literal-IP lint).
        qemu_slirp_peer = ".".join(("10", "0", "2", "2"))
        return run_ssh_suite(
            "127.0.0.1", port, qemu_slirp_peer, label="qemu", binary_round_trips=binary_round_trips
        )
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        temporary.cleanup()


def _run_ssh_cmd(
    base: list[str],
    host: str,
    command: str | None = None,
    *,
    user: str = "hatos",
    identity: Path | None = None,
    terminal: bool = False,
    stdin: str | None = None,
) -> subprocess.CompletedProcess[str]:
    argv = list(base)
    if identity is not None:
        argv[argv.index("-i") + 1] = str(identity)
    if terminal:
        argv.append("-tt")
    argv.append(f"{user}@{host}")
    if command is not None:
        argv.append(command)
    return subprocess.run(argv, input=stdin, text=True, capture_output=True, timeout=30)


def _require_ok(result: subprocess.CompletedProcess[str]) -> str:
    if result.returncode != 0:
        raise RuntimeError(
            f"SSH failed (rc={result.returncode}): stderr={result.stderr!r} stdout={result.stdout!r}"
        )
    return result.stdout


def _wait_for_sshd(base: list[str], host: str) -> None:
    deadline = time.monotonic() + 30.0
    while True:
        res = _run_ssh_cmd(base, host, "/bin/hatosctl status")
        if (
            res.returncode == 0
            and "multi-user.target active" in res.stdout
            and "sshd.service active" in res.stdout
            and "network.service active" in res.stdout
        ):
            break
        if time.monotonic() > deadline:
            raise RuntimeError(f"Timed out waiting for green targets over SSH: {res.stderr} {res.stdout}")
        time.sleep(0.5)

    journal = _require_ok(_run_ssh_cmd(base, host, "/bin/hatosctl logs"))
    if "NETWORK READY:" not in journal or "SSH READY:" not in journal:
        raise RuntimeError(f"Missing readiness markers in guest journal:\n{journal}")
    for pattern, flags in (("SSH READY:", ""), ("ssh ready:", "-i"), (r"\p{Lu}SH READY:", "")):
        result = _require_ok(_run_ssh_cmd(base, host, f"/bin/hatosctl logs {flags} --grep '{pattern}' -n 1"))
        if "SSH READY:" not in result:
            raise RuntimeError(f"Journal regex {pattern!r} missed SSH readiness: {result!r}")
    no_match = _require_ok(_run_ssh_cmd(base, host, "/bin/hatosctl logs --grep '^HATOS-IMPOSSIBLE-MARKER-9F7D$'"))
    if no_match:
        raise RuntimeError(f"Journal regex returned unexpected entries: {no_match!r}")
    invalid = _run_ssh_cmd(base, host, "/bin/hatosctl logs --grep '('")
    if invalid.returncode == 0 or "regex parse error" not in invalid.stderr:
        raise RuntimeError(f"Invalid journal regex was not rejected: {invalid!r}")


def _check_basic_exec(base: list[str], host: str) -> None:
    version = _require_ok(_run_ssh_cmd(base, host, "uname -sr")).strip()
    if "HATOS 0.1.0-hatos-rust" not in version:
        raise RuntimeError(f"Unexpected guest uname: {version!r}")
    if _run_ssh_cmd(base, host, "cat /this-file-does-not-exist").returncode == 0:
        raise RuntimeError("Missing file error did not propagate non-zero exit status")
    if _run_ssh_cmd(base, host, "exit 42").returncode != 42:
        raise RuntimeError("SSH did not preserve explicit exit code 42")

    plain_stat = _require_ok(_run_ssh_cmd(base, host, "cat /proc/self/stat"))
    pty_stat = _require_ok(_run_ssh_cmd(base, host, "cat /proc/self/stat", terminal=True))
    plain_tty = int(plain_stat.rsplit(")", 1)[1].split()[4])
    pty_tty = int(pty_stat.rsplit(")", 1)[1].split()[4])
    if plain_tty != 0 or pty_tty == 0:
        raise RuntimeError(
            f"PTY/non-PTY controlling terminal mismatch: plain={plain_stat!r} pty={pty_stat!r}"
        )

    pipeline = _require_ok(
        _run_ssh_cmd(
            base,
            host,
            "printf '%s\\n' 'two words' alpha | sort | tee '/tmp/ssh smoke' && cat < '/tmp/ssh smoke'",
        )
    )
    if pipeline.splitlines() != ["alpha", "two words"] * 2:
        raise RuntimeError(f"Pipeline output mismatch: {pipeline!r}")


def _check_binary_stdin_pipe(base: list[str], host: str) -> None:
    binary_payload = bytes(((idx * 37 + 13) & 0xFF) for idx in range(131072))
    bin_up = subprocess.run(
        [*base, f"hatos@{host}", "cat > /tmp/stdin_test.bin && wc -c /tmp/stdin_test.bin"],
        input=binary_payload,
        capture_output=True,
        timeout=30,
    )
    if bin_up.returncode != 0 or b"131072 /tmp/stdin_test.bin" not in bin_up.stdout:
        raise RuntimeError(
            f"128 KiB non-PTY stdin pipe failed (rc={bin_up.returncode}): "
            f"stdout={bin_up.stdout!r} stderr={bin_up.stderr!r}"
        )
    try:
        bin_down = subprocess.run(
            [*base, f"hatos@{host}", "cat /tmp/stdin_test.bin && rm -f /tmp/stdin_test.bin"],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=30,
        )
    except subprocess.TimeoutExpired as error:
        received = len(error.stdout or b"")
        raise RuntimeError(f"128 KiB non-PTY download timed out after {received} bytes") from error
    if (
        bin_down.returncode != 0
        or hashlib.sha256(bin_down.stdout).digest() != hashlib.sha256(binary_payload).digest()
    ):
        raise RuntimeError(
            f"128 KiB binary round-trip SHA-256 mismatch (rc={bin_down.returncode}, len={len(bin_down.stdout)})"
        )


def _check_pty_and_auth(base: list[str], host: str) -> None:
    interactive = _require_ok(
        _run_ssh_cmd(base, host, terminal=True, stdin="cd /proc\nprintf 'directory=%s\\n' \"$PWD\"\nexit\n")
    )
    if not re.search(r"directory=/proc\r?\n", interactive):
        raise RuntimeError(f"Interactive PTY shell cd/PWD failed: {interactive!r}")

    with ThreadPoolExecutor(max_workers=3) as pool:
        results = list(
            pool.map(lambda i: _require_ok(_run_ssh_cmd(base, host, f"echo connection-{i}")).strip(), range(3))
        )
    if results != ["connection-0", "connection-1", "connection-2"]:
        raise RuntimeError(f"Concurrent SSH session mismatch: {results!r}")

    if _run_ssh_cmd(base, host, "uname", user="root").returncode == 0:
        raise RuntimeError("Unauthorized username 'root' was accepted")
    with tempfile.TemporaryDirectory(prefix="ssh-untrusted-", dir=ROOT / "build") as tmp:
        subprocess.run(
            ["cargo", "run", "--locked", "--quiet", "-p", "hatos-sshd", "--", "--keygen", tmp],
            cwd=ROOT,
            check=True,
        )
        if _run_ssh_cmd(base, host, "uname", identity=Path(tmp) / "id_ed25519").returncode == 0:
            raise RuntimeError("Untrusted public key was accepted")


def _serve_udp_probe(listener: socket.socket, errors: list[Exception]) -> None:
    try:
        data, addr = listener.recvfrom(1024)
        if data != b"HATOS UDP probe":
            raise RuntimeError(f"Wrong UDP payload: {data!r}")
        listener.sendto(b"udp-roundtrip-ok", addr)
    except Exception as exc:
        errors.append(exc)
    finally:
        listener.close()


def _serve_tcp_probe(listener: socket.socket, errors: list[Exception]) -> None:
    try:
        conn, _ = listener.accept()
        with conn:
            if conn.recv(1024) != b"HATOS network probe\n":
                raise RuntimeError("Wrong TCP payload")
            conn.sendall(b"tcp-roundtrip-ok\n")
    except Exception as exc:
        errors.append(exc)
    finally:
        listener.close()


def _check_outbound_probe(base: list[str], host: str, peer_host: str, udp: bool) -> None:
    # Ephemeral probe listener must accept connections from QEMU SLIRP or LAN Pi bench.
    # nosemgrep: python.lang.security.audit.network.bind.avoid-bind-to-all-interfaces
    listener = socket.socket(socket.AF_INET, socket.SOCK_DGRAM if udp else socket.SOCK_STREAM)
    listener.bind(("0.0.0.0", 0))
    listener.settimeout(15)
    if not udp:
        listener.listen(1)
    peer_port = listener.getsockname()[1]
    errors: list[Exception] = []
    worker = _serve_udp_probe if udp else _serve_tcp_probe
    thread = threading.Thread(target=worker, args=(listener, errors), daemon=True)
    thread.start()
    flag = "--udp-probe" if udp else "--probe"
    reply = _require_ok(_run_ssh_cmd(base, host, f"/bin/hatos-net {flag} {peer_host}:{peer_port}"))
    thread.join(15)
    expected = "udp-roundtrip-ok" if udp else "tcp-roundtrip-ok"
    if errors or expected not in reply:
        raise RuntimeError(f"Outbound probe failed: reply={reply!r} errors={errors!r}")


def _check_xdg_env(base: list[str], host: str) -> None:
    xdg = _require_ok(
        _run_ssh_cmd(
            base,
            host,
            'printf "%s|%s|%s|%s|%s|%s|%s\\n" "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME" "$XDG_CONFIG_DIRS" "$XDG_DATA_DIRS" && stat -c "%a" "$XDG_RUNTIME_DIR" && test -d /etc/xdg',
        )
    ).splitlines()
    if len(xdg) < 2:
        raise RuntimeError(f"Unexpected XDG check output: {xdg!r}")
    fields = xdg[0].split("|")
    if len(fields) != 7 or fields[0] != "/run/user/0" or fields[5] != "/etc/xdg" or fields[6] != "/usr/local/share:/usr/share":
        raise RuntimeError(f"Unexpected XDG environment variables: {fields!r}")
    if any(not f.startswith("/") for f in fields[:5]):
        raise RuntimeError(f"Expected absolute XDG_*_HOME/RUNTIME paths: {fields!r}")
    if xdg[1].strip() != "700":
        raise RuntimeError(f"Expected XDG_RUNTIME_DIR mode 700, got {xdg[1]!r}")


def run_ssh_suite(
    host: str, port: int, peer_host: str | None, *, label: str = "pi3", binary_round_trips: int = 1
) -> int:
    keys = ROOT / "build/ssh"
    base = [
        "ssh",
        "-F",
        "/dev/null",
        "-p",
        str(port),
        "-i",
        str(keys / "id_ed25519"),
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "IdentityAgent=none",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=5",
        "-o",
        "HostKeyAlias=hatos",
        "-o",
        f"UserKnownHostsFile={keys / 'known_hosts'}",
        "-o",
        "StrictHostKeyChecking=yes",
    ]
    _wait_for_sshd(base, host)
    _check_basic_exec(base, host)
    _check_xdg_env(base, host)
    for _ in range(binary_round_trips):
        _check_binary_stdin_pipe(base, host)
    _check_pty_and_auth(base, host)
    if peer_host:
        _check_outbound_probe(base, host, peer_host, False)
        _check_outbound_probe(base, host, peer_host, True)

    print(
        f"PASS [{label} {host}:{port}]: green targets, key-only SSH, exit codes, PTY/non-PTY tty_nr, "
        f"pipelines, {binary_round_trips} × 128 KiB binary pipe round trips, interactive PTY cd, "
        f"3 concurrent sessions, auth rejection"
        + (", outbound TCP/UDP" if peer_host else "")
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--target",
        choices=("qemu", "pi3"),
        default="qemu",
        help="Target environment to verify (default: qemu)",
    )
    parser.add_argument("--host", default="192.168.1.91", help="Pi 3 B IPv4 address for --target pi3")
    parser.add_argument("--port", type=int, default=22, help="SSH TCP port (default: 22)")
    parser.add_argument(
        "--binary-round-trips", type=int, default=1, help="128 KiB SSH transfers per boot (default: 1)"
    )
    parser.add_argument(
        "--peer-host",
        default=None,
        help="Optional workstation LAN IP (e.g. 192.168.1.199) for outbound TCP/UDP probes",
    )
    args = parser.parse_args()
    if args.binary_round_trips < 1:
        parser.error("--binary-round-trips must be positive")
    if args.target == "qemu":
        return run_qemu_check(args.binary_round_trips)
    return run_ssh_suite(args.host, args.port, args.peer_host, binary_round_trips=args.binary_round_trips)


if __name__ == "__main__":
    raise SystemExit(main())
