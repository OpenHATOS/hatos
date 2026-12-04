#!/usr/bin/env python3
"""Verify CYW43438 Wi-Fi scan, WPA2-PSK join, DHCPv4, ICMP ping, and SSH over wlan0 on Pi 3 B."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent.parent
WLAN_IP_RE = re.compile(r"^wlan0 ip=(\d+\.\d+\.\d+\.\d+)/\d+.*link=up$", re.MULTILINE)


def ssh_cmd(host: str, port: int, remote_cmd: str, timeout: float = 20.0) -> subprocess.CompletedProcess[str]:
    keys = ROOT / "build/ssh"
    return subprocess.run(
        [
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
            f"hatos@{host}",
            remote_cmd,
        ],
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Smoke-test HATOS Rust kernel CYW43438 Wi-Fi (wlan0)")
    parser.add_argument("--host", default="192.168.1.91", help="Control SSH IP (eth0)")
    parser.add_argument("--port", type=int, default=22)
    parser.add_argument(
        "--ssid-env",
        default="HATCHNET_SSID",
        help="Environment variable holding target SSID (injected via sops exec-env)",
    )
    parser.add_argument(
        "--pass-env",
        default="HATCHNET_PASS",
        help="Environment variable holding WPA2 passphrase (never logged)",
    )
    args = parser.parse_args()

    # 1. Verify /proc/wifi and active 2.4 GHz escan results.
    res = ssh_cmd(args.host, args.port, "cat /proc/wifi")
    if res.returncode != 0 or "ready=true chip=0xa9a6" not in res.stdout:
        raise RuntimeError(f"CYW43438 not ready in /proc/wifi:\n{res.stdout}\n{res.stderr}")
    if "scan_count=0" in res.stdout:
        ssh_cmd(args.host, args.port, "echo scan > /dev/wifi")
        time.sleep(2.5)
        res = ssh_cmd(args.host, args.port, "cat /proc/wifi")
    m_scan = re.search(r"scan_count=(\d+)", res.stdout)
    scan_count = int(m_scan.group(1)) if m_scan else 0
    if scan_count < 1:
        raise RuntimeError(f"Expected >= 1 AP from 2.4 GHz escan:\n{res.stdout}")
    print(f"[pi3-wifi] CYW43438 ready (chip=0xa9a6, scan_count={scan_count})")

    # 2. Associate via WPA2-PSK using environment credentials (never printed).
    ssid = os.environ.get(args.ssid_env, "")
    pw = os.environ.get(args.pass_env, "")
    if not ssid:
        raise RuntimeError(
            f"Missing {args.ssid_env} env var; run under `sops exec-env \"$HOME/secrets/secrets.env\" ...`"
        )
    join_cmd = f"printf %s {shlex.quote(f'join {ssid}\t{pw}\n')} > /dev/wifi"
    join_res = ssh_cmd(args.host, args.port, join_cmd)
    if join_res.returncode != 0:
        raise RuntimeError(f"Writing join command to /dev/wifi failed (rc={join_res.returncode}): {join_res.stderr}")

    # 3. Poll until link=true, psk_keyed=true, and wlan0 has a DHCPv4 lease.
    deadline = time.monotonic() + 20.0
    wlan_ip = None
    wifi_text = ""
    while time.monotonic() < deadline:
        wifi_text = ssh_cmd(args.host, args.port, "cat /proc/wifi").stdout
        ip_text = ssh_cmd(args.host, args.port, "cat /proc/net/ip").stdout
        m_ip = WLAN_IP_RE.search(ip_text)
        if "link=true associated=true psk_keyed=true" in wifi_text and m_ip:
            wlan_ip = m_ip.group(1)
            break
        time.sleep(0.5)
    if not wlan_ip:
        raise RuntimeError(f"Timed out waiting for wlan0 WPA2+DHCP:\n{wifi_text}")
    print(f"[pi3-wifi] Associated + WPA2-PSK keyed + DHCPv4 leased: wlan0={wlan_ip}")

    # 4. Verify ICMP ping over wlan0.
    ping = subprocess.run(["ping", "-c", "5", "-W", "2", wlan_ip], capture_output=True, text=True, check=False)
    if ping.returncode != 0:
        raise RuntimeError(f"Ping to wlan0 ({wlan_ip}) failed:\n{ping.stdout}\n{ping.stderr}")
    rtt_line = [ln for ln in ping.stdout.splitlines() if "rtt" in ln or "round-trip" in ln]
    print(f"[pi3-wifi] Ping {wlan_ip}: {rtt_line[-1] if rtt_line else 'ok'}")

    # 5. Verify full OpenSSH session directly over the Wi-Fi IP (wlan0)!
    wifi_ssh = ssh_cmd(wlan_ip, args.port, "uname -sr && cat /proc/net/ip")
    if wifi_ssh.returncode != 0 or "HATOS 0.1.0-hatos-rust" not in wifi_ssh.stdout or wlan_ip not in wifi_ssh.stdout:
        raise RuntimeError(
            f"OpenSSH directly over wlan0 ({wlan_ip}) failed (rc={wifi_ssh.returncode}): "
            f"{wifi_ssh.stderr} {wifi_ssh.stdout}"
        )

    print(
        f"PASS [pi3 wlan0={wlan_ip}]: CYW43438 2.4GHz escan ({scan_count} APs), "
        f"WPA2-PSK association, DHCPv4 lease, ICMP ping, and OpenSSH over Wi-Fi verified!"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
