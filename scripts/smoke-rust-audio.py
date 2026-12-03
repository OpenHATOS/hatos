#!/usr/bin/env python3
"""Verify Rust-kernel /dev/audio & /proc/audio on QEMU or physical Pi 3 B (via C920 mic)."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import select
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent.parent
AUDIO_RE = re.compile(
    r"rms=(?P<rms>-?\d+(?:\.\d+)?)\s+dBFS\s+peak=(?P<peak>-?\d+(?:\.\d+)?)\s+dBFS\s+"
    r"dominant=(?P<freq>\d+(?:\.\d+)?)\s+Hz\s+tonality=(?P<tonality>\d+)x"
)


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
        proc.stdin.write(b"/bin/brush --noprofile --norc --no-config\n")
        proc.stdin.flush()
        read_until(b"brush-", timeout=10.0)
        proc.stdin.write(
            b"cat /proc/audio\n"
            b"dd if=/bin/hatosctl of=/dev/audio bs=4096 count=4\n"
            b"echo QEMU_AUDIO_OK\n"
            b"exit\n"
        )
        proc.stdin.flush()
        read_until(b"QEMU_AUDIO_OK", timeout=15.0)
        text = buf.decode("utf-8", "replace")
        if "ready=true" not in text:
            raise RuntimeError(f"Expected ready=true in /proc/audio output:\n{text[-600:]}")
        if "16384 bytes" not in text:
            raise RuntimeError(f"Expected 16384 bytes written to /dev/audio:\n{text[-600:]}")
        print("PASS [qemu]: /dev/audio + /proc/audio ready and accepted 16 KiB PCM stream")
        return 0
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()


def parse_audio_stats(output: str) -> tuple[float, float, float, int]:
    match = AUDIO_RE.search(output)
    if not match:
        raise RuntimeError(f"Could not parse bench.sh audio stats: {output!r}")
    return (
        float(match.group("rms")),
        float(match.group("peak")),
        float(match.group("freq")),
        int(match.group("tonality")),
    )


def record_mic(bench_sh: Path, seconds: int, name: str) -> tuple[float, float, float, int]:
    res = subprocess.run(
        [str(bench_sh), "audio", str(seconds), name],
        capture_output=True,
        text=True,
        timeout=seconds + 15,
        check=True,
    )
    line = res.stdout.strip()
    print(f"[pi3-audio] {line}")
    return parse_audio_stats(line)


def run_pi3_check(host: str, port: int) -> int:
    bench_sh = ROOT / ".agents/skills/hatos-hardware-bench/scripts/bench.sh"
    if not bench_sh.is_file():
        raise RuntimeError(f"Missing hardware bench helper: {bench_sh}")

    keys = ROOT / "build/ssh"
    ssh_base = [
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
    ]

    # 1. Verify /proc/audio reports live hardware PWM + DMA.
    proc_audio = subprocess.run(
        [*ssh_base, "cat /proc/audio"],
        capture_output=True,
        text=True,
        timeout=15,
        check=True,
    ).stdout
    if "ready=true hw_ready=true" not in proc_audio or "gpio40=4" not in proc_audio or "gpio41=4" not in proc_audio:
        raise RuntimeError(f"Unexpected /proc/audio state on Pi 3 B:\n{proc_audio}")

    # 2. Record silent baseline through C920 mic.
    base_rms, _, base_freq, _ = record_mic(bench_sh, 3, "audio_smoke_base")

    # 3. Synthesize an 8.192 s 1000 Hz stereo square wave (48 kHz s16le) on the Pi and play to /dev/audio.
    tone_cmd = (
        'p="\\xc0\\x5d\\xc0\\x5d"; n="\\x40\\xa2\\x40\\xa2"; '
        'printf "$p$p$p$p$p$p$p$p$p$p$p$p$p$p$p$p$p$p$p$p$p$p$p$p'
        '$n$n$n$n$n$n$n$n$n$n$n$n$n$n$n$n$n$n$n$n$n$n$n$n" > /tmp/smoke_tone.raw; '
        "for i in 1 2 3 4 5 6 7 8 9 10 11 12 13; do "
        "cat /tmp/smoke_tone.raw /tmp/smoke_tone.raw > /tmp/smoke_tone2.raw && "
        "mv /tmp/smoke_tone2.raw /tmp/smoke_tone.raw; done; "
        "cat /tmp/smoke_tone.raw > /dev/audio"
    )
    play_start = time.monotonic()
    player = subprocess.Popen(
        [*ssh_base, tone_cmd],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        time.sleep(2.0)
        tone_rms, tone_peak, tone_freq, tone_tonality = record_mic(bench_sh, 3, "audio_smoke_tone")
        _, err = player.communicate(timeout=20)
        if player.returncode != 0:
            raise RuntimeError(f"Guest /dev/audio playback failed (rc={player.returncode}): {err}")
        elapsed = time.monotonic() - play_start
    finally:
        if player.poll() is None:
            player.kill()
            player.wait(timeout=5)

    # 4. Confirm post-playback return to silent baseline (DMA ring clears back to silence).
    time.sleep(0.5)
    after_rms, _, after_freq, _ = record_mic(bench_sh, 2, "audio_smoke_after")

    rms_delta = tone_rms - base_rms
    if rms_delta < 8.0:
        raise RuntimeError(
            f"Expected >= +8.0 dB RMS rise during tone; got {rms_delta:+.1f} dB "
            f"(base={base_rms:.1f}, tone={tone_rms:.1f})"
        )
    if not (970.0 <= tone_freq <= 1030.0):
        raise RuntimeError(f"Expected dominant tone near 1000 Hz; got {tone_freq:.1f} Hz")
    if after_rms > tone_rms - 6.0:
        raise RuntimeError(
            f"Audio did not return to silent baseline after playback "
            f"(after={after_rms:.1f} dBFS vs tone={tone_rms:.1f} dBFS)"
        )
    if elapsed < 7.5:
        raise RuntimeError(
            f"8.192 s PCM write finished too fast ({elapsed:.2f} s); real-time 48 kHz DMA pacing failed"
        )

    print(
        f"PASS [pi3 {host}]: /dev/audio 48kHz PWM+DMA verified via C920 mic "
        f"(base={base_rms:.1f} dBFS/{base_freq:.0f}Hz -> tone={tone_rms:.1f} dBFS/{tone_freq:.0f}Hz "
        f"[+{rms_delta:.1f} dB, peak={tone_peak:.1f} dBFS, tonality={tone_tonality}x] -> "
        f"after={after_rms:.1f} dBFS/{after_freq:.0f}Hz, elapsed={elapsed:.2f}s)"
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Smoke-test HATOS Rust kernel /dev/audio")
    parser.add_argument("--target", choices=("qemu", "pi3"), default="qemu")
    parser.add_argument("--host", default="192.168.1.91")
    parser.add_argument("--port", type=int, default=22)
    args = parser.parse_args()
    if args.target == "qemu":
        return run_qemu_check()
    return run_pi3_check(args.host, args.port)


if __name__ == "__main__":
    raise SystemExit(main())
