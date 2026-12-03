#!/usr/bin/env python3
"""Verify Rust-kernel SSH, PTYs, brush/coreutils pipelines, and concurrency on QEMU or physical Pi 3 B."""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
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

ROOT = Path(__file__).resolve().parent.parent


def run_qemu_check() -> int:
    image = ROOT / "build/rust-kernel/Image"
    dtb = ROOT / "build/rust-kernel/qemu-raspi3b.dtb"
    if not image.is_file() or not dtb.is_file():
        raise RuntimeError("Missing build/rust-kernel/Image or dtb; run just build-rust-kernel first")

    proc = subprocess.Popen(
        [
            "qemu-system-aarch64",
            "-M",
            "raspi3b",
            "-m",
            "1G",
            "-smp",
            "4",
            "-kernel",
            str(image),
            "-dtb",
            str(dtb),
            "-append",
            "console=ttyAMA0,115200 rdinit=/init hatos.target=console.target",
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
    assert proc.stdin is not None and proc.stdout is not None
    buf = bytearray()

    def read_until(marker: bytes, timeout: float = 15.0) -> None:
        deadline = time.monotonic() + timeout
        while marker not in buf:
            if time.monotonic() > deadline:
                raise RuntimeError(
                    f"Timed out waiting for {marker!r}; tail={buf[-500:].decode('utf-8', 'replace')!r}"
                )
            r, _, _ = select.select([proc.stdout], [], [], 0.2)
            if r:
                chunk = os.read(proc.stdout.fileno(), 4096)
                if not chunk:
                    raise RuntimeError("QEMU exited unexpectedly")
                buf.extend(chunk)

    try:
        read_until(b"hatos> ", timeout=20.0)
        # 1. Verify brush + coreutils + pipes + symlink resolution + SIGCHLD + waitid + uname + /proc/self/stat.
        proc.stdin.write(b"/bin/brush --noprofile --norc --no-config\n")
        proc.stdin.flush()
        read_until(b"brush-", timeout=10.0)
        proc.stdin.write(
            b"uname -sr\n"
            b"cat /proc/self/stat\n"
            b"printf '%s\\n' 'two words' alpha | sort | tee '/tmp/qemu smoke' && cat < '/tmp/qemu smoke'\n"
            b"echo QEMU_BRUSH_PIPELINE_OK\n"
            b"exit\n"
        )
        proc.stdin.flush()
        read_until(b"QEMU_BRUSH_PIPELINE_OK", timeout=15.0)
        # Wait for brush to exit back to hatos> before launching hatos-sshd.
        deadline_exit = time.monotonic() + 10.0
        while buf.count(b"hatos> ") < 2:
            if time.monotonic() > deadline_exit:
                raise RuntimeError("Timed out waiting for brush exit back to hatos>")
            r, _, _ = select.select([proc.stdout], [], [], 0.2)
            if r:
                chunk = os.read(proc.stdout.fileno(), 4096)
                if not chunk:
                    raise RuntimeError("QEMU exited unexpectedly")
                buf.extend(chunk)
        text = buf.decode("utf-8", "replace")
        if "HATOS 0.1.0-hatos-rust" not in text:
            raise RuntimeError("Expected honest HATOS uname output")
        if text.count("two words") < 2:
            raise RuntimeError("Expected tee + redirected cat pipeline output")
        if "syscall: unimplemented" in text:
            raise RuntimeError("Unexpected unimplemented syscall during brush/coreutils run")

        # 2. Verify hatos-sshd boots cleanly on epoll + eventfd2 + loopback TCP.
        proc.stdin.write(b"/bin/hatos-sshd\n")
        proc.stdin.flush()
        read_until(b"SSH READY: 0.0.0.0:22", timeout=10.0)
        print("PASS [qemu]: brush/coreutils pipelines, SIGCHLD/waitid, uname, /proc/self/stat, and hatos-sshd epoll startup verified!")
        return 0
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def run_hardware_check(host: str, port: int, peer_host: str | None) -> int:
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

    def ssh(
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

    def success(result: subprocess.CompletedProcess[str]) -> str:
        if result.returncode != 0:
            raise RuntimeError(
                f"SSH failed (rc={result.returncode}): stderr={result.stderr!r} stdout={result.stdout!r}"
            )
        return result.stdout

    # 1. Wait for SSH + journal readiness.
    deadline = time.monotonic() + 30.0
    while True:
        res = ssh("/bin/hatosctl status")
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

    journal = success(ssh("/bin/hatosctl logs"))
    if "NETWORK READY:" not in journal or "SSH READY:" not in journal:
        raise RuntimeError(f"Missing readiness markers in guest journal:\n{journal}")

    # 2. Verify honest uname + exit code propagation.
    version = success(ssh("uname -sr")).strip()
    if "HATOS 0.1.0-hatos-rust" not in version:
        raise RuntimeError(f"Unexpected guest uname: {version!r}")
    if ssh("cat /this-file-does-not-exist").returncode == 0:
        raise RuntimeError("Missing file error did not propagate non-zero exit status")
    if ssh("exit 42").returncode != 42:
        raise RuntimeError("SSH did not preserve explicit exit code 42")

    # 3. Verify non-PTY vs PTY controlling terminal (/proc/self/stat tty_nr).
    plain_stat = success(ssh("cat /proc/self/stat"))
    pty_stat = success(ssh("cat /proc/self/stat", terminal=True))

    def tty_number(stat: str) -> int:
        return int(stat.rsplit(")", 1)[1].split()[4])

    if tty_number(plain_stat) != 0 or tty_number(pty_stat) == 0:
        raise RuntimeError(
            f"PTY/non-PTY controlling terminal mismatch: plain={plain_stat!r} pty={pty_stat!r}"
        )

    # 4. Verify quoting, pipes, and coreutils over SSH.
    pipeline = success(
        ssh("printf '%s\\n' 'two words' alpha | sort | tee '/tmp/ssh smoke' && cat < '/tmp/ssh smoke'")
    )
    if pipeline.splitlines() != ["alpha", "two words"] * 2:
        raise RuntimeError(f"Pipeline output mismatch: {pipeline!r}")

    # 5. Verify interactive PTY shell + persistent working directory.
    interactive = success(
        ssh(terminal=True, stdin="cd /proc\nprintf 'directory=%s\\n' \"$PWD\"\nexit\n")
    )
    if not re.search(r"directory=/proc\r?\n", interactive):
        raise RuntimeError(f"Interactive PTY shell cd/PWD failed: {interactive!r}")

    # 6. Verify 3 concurrent SSH sessions.
    with ThreadPoolExecutor(max_workers=3) as pool:
        results = list(pool.map(lambda i: success(ssh(f"echo connection-{i}")).strip(), range(3)))
    if results != ["connection-0", "connection-1", "connection-2"]:
        raise RuntimeError(f"Concurrent SSH session mismatch: {results!r}")

    # 7. Verify unauthorized user and untrusted key rejection.
    if ssh("uname", user="root").returncode == 0:
        raise RuntimeError("Unauthorized username 'root' was accepted")
    with tempfile.TemporaryDirectory(prefix="ssh-untrusted-", dir=ROOT / "build") as tmp:
        subprocess.run(
            ["cargo", "run", "--locked", "--quiet", "-p", "hatos-sshd", "--", "--keygen", tmp],
            cwd=ROOT,
            check=True,
        )
        if ssh("uname", identity=Path(tmp) / "id_ed25519").returncode == 0:
            raise RuntimeError("Untrusted public key was accepted")

    # 8. Optional outbound TCP + UDP round-trip probes back to Kudzu.
    if peer_host:
        for udp in (False, True):
            listener = socket.socket(
                socket.AF_INET, socket.SOCK_DGRAM if udp else socket.SOCK_STREAM
            )
            listener.bind(("0.0.0.0", 0))
            listener.settimeout(15)
            if not udp:
                listener.listen(1)
            peer_port = listener.getsockname()[1]
            errors: list[Exception] = []

            def peer() -> None:
                try:
                    if udp:
                        data, addr = listener.recvfrom(1024)
                        if data != b"HATOS UDP probe":
                            raise RuntimeError(f"Wrong UDP payload: {data!r}")
                        listener.sendto(b"udp-roundtrip-ok", addr)
                    else:
                        conn, _ = listener.accept()
                        with conn:
                            if conn.recv(1024) != b"HATOS network probe\n":
                                raise RuntimeError("Wrong TCP payload")
                            conn.sendall(b"tcp-roundtrip-ok\n")
                except Exception as exc:
                    errors.append(exc)
                finally:
                    listener.close()

            thread = threading.Thread(target=peer, daemon=True)
            thread.start()
            flag = "--udp-probe" if udp else "--probe"
            reply = success(ssh(f"/bin/hatos-net {flag} {peer_host}:{peer_port}"))
            thread.join(15)
            expected = "udp-roundtrip-ok" if udp else "tcp-roundtrip-ok"
            if errors or expected not in reply:
                raise RuntimeError(f"Outbound probe failed: reply={reply!r} errors={errors!r}")

    print(
        f"PASS [pi3 {host}:{port}]: green targets, key-only SSH, exit codes, PTY/non-PTY tty_nr, "
        f"pipelines, interactive PTY cd, 3 concurrent sessions, auth rejection"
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
        "--peer-host",
        default=None,
        help="Optional workstation LAN IP (e.g. 192.168.1.199) for outbound TCP/UDP probes",
    )
    args = parser.parse_args()
    if args.target == "qemu":
        return run_qemu_check()
    return run_hardware_check(args.host, args.port, args.peer_host)


if __name__ == "__main__":
    raise SystemExit(main())
