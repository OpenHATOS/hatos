#!/usr/bin/env python3
"""Verify VideoCore IV VCHIQ + MMAL hardware H.264 decode and synchronized 48 kHz audio.

Targets:
  --target qemu : Verify VCHIQ/MMAL probe cleanly degrades on QEMU's stub mailbox.
  --target pi3  : Stream an MP4 clip's H.264 Annex-B video + 48 kHz stereo PCM to a live
                  Raspberry Pi 3 B (`/dev/video0` + `/dev/audio`), capture HDMI frames via
                  Flint and room audio via the C920 mic, and verify animation, audio level,
                  zero MMAL errors, and clean HDMI overlay teardown back to the Iced GUI.
"""

from __future__ import annotations

import argparse
import http.server
import os
import re
import secrets
import shlex
import shutil
import socketserver
import struct
import subprocess
import sys
import threading
import time
import wave
from urllib.parse import quote
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH_SH = ROOT / ".agents/skills/hatos-hardware-bench/scripts/bench.sh"
DEFAULT_CLIP = Path("/home/kwhatcher/Videos/test/crab_rave_1080p_h264_1m10s_30s.mp4")


def ssh_base(host: str) -> list[str]:
    return [
        "ssh",
        "-F",
        "/dev/null",
        "-i",
        str(ROOT / "build/ssh/id_ed25519"),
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
        f"UserKnownHostsFile={ROOT / 'build/ssh/known_hosts'}",
        f"hatos@{host}",
    ]


def ssh_run(host: str, cmd: str, timeout: int = 30) -> str:
    res = subprocess.run(
        ssh_base(host) + [cmd],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if res.returncode != 0:
        raise RuntimeError(f"ssh `{cmd}` failed ({res.returncode}): {res.stderr.strip()}")
    return res.stdout


def parse_kv(text: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in text.splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            out[k.strip()] = v.strip()
    return out


def image_mean_abs_diff(path_a: Path, path_b: Path) -> float:
    """Compute normalized mean absolute RGB difference (0.0..1.0) between two same-size PNGs."""
    raw_a = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", str(path_a), "-f", "rawvideo", "-pix_fmt", "rgb24", "-"],
        capture_output=True,
        check=True,
    ).stdout
    raw_b = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", str(path_b), "-f", "rawvideo", "-pix_fmt", "rgb24", "-"],
        capture_output=True,
        check=True,
    ).stdout
    if len(raw_a) != len(raw_b) or not raw_a:
        raise RuntimeError(f"image size mismatch: {len(raw_a)} vs {len(raw_b)}")
    # Sample every 64th byte for speed (~97k samples on 1080p RGB24).
    step = 64
    diffs = [abs(raw_a[i] - raw_b[i]) for i in range(0, len(raw_a), step)]
    return sum(diffs) / (len(diffs) * 255.0)


def parse_rms_dbfs(audio_stats_output: str) -> float:
    m = re.search(r"rms=(-?[0-9]+(?:\.[0-9]+)?)\s*dBFS", audio_stats_output)
    if not m:
        raise RuntimeError(f"could not parse rms dBFS from: {audio_stats_output!r}")
    return float(m.group(1))


def wav_zero_crossing_rate(wav_path: Path) -> float:
    """Measure normalized zero-crossing rate (musical content < 0.06; byte-shifted noise > 0.08)."""
    with wave.open(str(wav_path), "rb") as wf:
        n = wf.getnframes()
        raw = wf.readframes(n)
    if n < 2:
        return 1.0
    samples = struct.unpack(f"<{n}h", raw)
    crossings = sum(1 for a, b in zip(samples, samples[1:]) if (a < 0) != (b < 0))
    return crossings / (len(samples) - 1)


def ensure_demuxed(clip: Path, cache_dir: Path) -> tuple[Path, Path]:
    if not clip.is_file():
        raise FileNotFoundError(f"test clip not found: {clip}")
    cache_dir.mkdir(parents=True, exist_ok=True)
    h264 = cache_dir / "crab.h264"
    pcm = cache_dir / "crab.pcm"
    clip_mtime = clip.stat().st_mtime
    if not h264.is_file() or h264.stat().st_mtime < clip_mtime:
        subprocess.run(
            [
                "ffmpeg",
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                str(clip),
                "-c:v",
                "copy",
                "-bsf:v",
                "h264_mp4toannexb",
                "-an",
                str(h264),
            ],
            check=True,
        )
    if not pcm.is_file() or pcm.stat().st_mtime < clip_mtime:
        subprocess.run(
            [
                "ffmpeg",
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                str(clip),
                "-vn",
                "-f",
                "s16le",
                "-ac",
                "2",
                "-ar",
                "48000",
                str(pcm),
            ],
            check=True,
        )
    return h264, pcm


def run_qemu() -> int:
    image = ROOT / "build/rust-kernel/Image"
    dtb = ROOT / "build/rust-kernel/qemu-raspi3b.dtb"
    if not image.is_file() or not dtb.is_file():
        raise FileNotFoundError("build/rust-kernel/Image or dtb missing; run just build-rust-kernel")

    cmd = [
        "qemu-system-aarch64",
        "-M",
        "raspi3b",
        "-m",
        "1G",
        "-smp",
        "4",
        "-kernel",
        str(image),
        "-initrd", str(image.with_name("initramfs.cpio")),
        "-dtb",
        str(dtb),
        "-append",
        "console=ttyAMA0,115200 earlycon=pl011,mmio32,0x3f201000 rdinit=/init hatos.target=console.target",
        "-display",
        "none",
        "-serial",
        "stdio",
        "-monitor",
        "none",
    ]
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    if proc.stdin is None or proc.stdout is None:
        raise RuntimeError("QEMU process pipes unavailable")
    os.set_blocking(proc.stdout.fileno(), False)

    buf = bytearray()

    def read_until(marker: bytes, timeout_s: float) -> bytes:
        deadline = time.monotonic() + timeout_s
        while time.monotonic() < deadline:
            try:
                chunk = proc.stdout.read(4096)
                if chunk:
                    buf.extend(chunk)
                    if marker in buf:
                        return bytes(buf)
            except BlockingIOError:
                pass
            time.sleep(0.05)
        raise TimeoutError(f"timed out waiting for {marker!r}; tail={bytes(buf[-600:])!r}")

    def send_paced(line: str) -> None:
        raw = (line + "\n").encode()
        for i in range(0, len(raw), 12):
            proc.stdin.write(raw[i : i + 12])
            proc.stdin.flush()
            time.sleep(0.03)

    try:
        read_until(b"hatos> ", 25.0)
        if b"vchiq: unavailable" not in buf:
            raise AssertionError("expected clean vchiq: unavailable on QEMU")
        send_paced("/bin/brush --noprofile --norc --no-config")
        read_until(b"brush-", 10.0)
        buf.clear()
        send_paced("cat /proc/vchiq && echo VCHIQ_END")
        out = read_until(b"VCHIQ_END\r\n", 10.0)
        if b"ready=false" not in out or b"connected=false" not in out:
            raise AssertionError(f"unexpected /proc/vchiq: {out!r}")
        read_until(b"brush-", 5.0)
        buf.clear()
        send_paced("cat /proc/video && test ! -e /dev/video0 && echo VIDEO_QEMU_OK")
        out = read_until(b"VIDEO_QEMU_OK\r\n", 10.0)
        if b"ready=false" not in out:
            raise AssertionError(f"unexpected /proc/video: {out!r}")
        print("[smoke-video][qemu] PASS: VCHIQ/MMAL cleanly degrade on QEMU stub mailbox")
        return 0
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()


def media_handler(directory: Path, token: str, names: set[str]):
    """Serve only the named files to holders of the per-run capability."""
    allowed = {quote(name) for name in names}

    class MediaHandler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=str(directory), **kwargs)

        def do_GET(self):
            prefix = f"/{token}/"
            if not self.path.startswith(prefix) or self.path[len(prefix):] not in allowed:
                self.send_error(404)
                return
            self.path = "/" + self.path[len(prefix):]
            super().do_GET()

        def do_HEAD(self):
            self.send_error(405)

        def log_message(self, format, *args):
            # Do not print the capability in request logs.
            pass

    return MediaHandler


def run_pi3(host: str, peer: str, clip: Path, seconds: int, port: int, out_dir: Path) -> int:
    h264, pcm = ensure_demuxed(clip, ROOT / "build/crab-media")
    print(f"[smoke-video][pi3] media ready: {h264} ({h264.stat().st_size // 1024} KiB), {pcm} ({pcm.stat().st_size // 1024} KiB)")

    vchiq_kv = parse_kv(ssh_run(host, "cat /proc/vchiq"))
    video_kv = parse_kv(ssh_run(host, "cat /proc/video"))
    if vchiq_kv.get("connected") != "true" or video_kv.get("ready") != "true":
        raise RuntimeError(f"VCHIQ/MMAL not ready on Pi 3 B: vchiq={vchiq_kv} video={video_kv}")
    print(
        f"[smoke-video][pi3] VCHIQ vc_ver={vchiq_kv.get('vc_version')} MMAL version={video_kv.get('version')}"
    )

    out_dir.mkdir(parents=True, exist_ok=True)
    bench_env = dict(os.environ, BENCH_OUT=str(out_dir))

    def capture_hdmi(name: str) -> Path:
        subprocess.run(["bash", str(BENCH_SH), "hdmi"], env=bench_env, check=True, capture_output=True)
        dst = out_dir / f"{name}.png"
        shutil.move(str(out_dir / "hdmi.png"), str(dst))
        print(f"[smoke-video][pi3] captured HDMI: {dst}")
        return dst

    def capture_audio(name: str, dur: int) -> tuple[float, str]:
        res = subprocess.run(
            ["bash", str(BENCH_SH), "audio", str(dur), name],
            env=bench_env,
            check=True,
            capture_output=True,
            text=True,
        )
        line = res.stdout.strip()
        rms = parse_rms_dbfs(line)
        print(f"[smoke-video][pi3] captured mic ({name}): {line}")
        return rms, line

    img_before = capture_hdmi("01_before")
    base_rms, _ = capture_audio("01_baseline", 2)

    token = secrets.token_urlsafe(32)
    handler = media_handler(h264.parent, token, {h264.name, pcm.name})

    class MediaServer(socketserver.ThreadingTCPServer):
        allow_reuse_address = True
        daemon_threads = True

    httpd = MediaServer((peer, port), handler)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()

    try:
        play_cmd = (
            f"hatosctl play --video {shlex.quote(f'http://{peer}:{port}/{token}/{quote(h264.name)}')} "
            f"--audio {shlex.quote(f'http://{peer}:{port}/{token}/{quote(pcm.name)}')} --fps 30 --seconds {seconds}"
        )
        proc = subprocess.Popen(
            ssh_base(host) + [play_cmd],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        time.sleep(4.0)
        img_mid1 = capture_hdmi("02_crab_mid1")
        live_rms, _ = capture_audio("02_crab_live", 3)
        time.sleep(1.5)
        img_mid2 = capture_hdmi("03_crab_mid2")

        stdout, stderr = proc.communicate(timeout=seconds + 25)
        if proc.returncode != 0:
            raise RuntimeError(f"hatosctl play failed ({proc.returncode}): {stderr}\n{stdout}")
        print(f"[smoke-video][pi3] player: {stdout.strip()}")
    finally:
        httpd.shutdown()
        httpd.server_close()

    img_after = capture_hdmi("04_after")
    post_video = parse_kv(ssh_run(host, "cat /proc/video"))
    post_vchiq = parse_kv(ssh_run(host, "cat /proc/vchiq"))
    print(f"[smoke-video][pi3] /proc/video: {post_video}")
    print(f"[smoke-video][pi3] /proc/vchiq: {post_vchiq}")

    diff_before_mid1 = image_mean_abs_diff(img_before, img_mid1)
    diff_mid1_mid2 = image_mean_abs_diff(img_mid1, img_mid2)
    diff_before_after = image_mean_abs_diff(img_before, img_after)
    audio_delta = live_rms - base_rms
    live_zcr = wav_zero_crossing_rate(out_dir / "02_crab_live.wav")
    print(
        f"[smoke-video][pi3] diffs: before->mid1={diff_before_mid1:.3f}, "
        f"mid1->mid2={diff_mid1_mid2:.3f}, before->after={diff_before_after:.4f}, "
        f"audio_delta={audio_delta:+.1f} dB, live_zcr={live_zcr:.4f}"
    )

    if int(post_video.get("bytes_fed", "0")) < 1_000_000:
        raise RuntimeError(f"too few H.264 bytes fed: {post_video}")
    if int(post_video.get("errors", "1")) != 0:
        raise RuntimeError(f"MMAL reported errors: {post_video}")
    if post_video.get("active") != "false":
        raise RuntimeError(f"MMAL session still active after close: {post_video}")
    if diff_before_mid1 < 0.08:
        raise RuntimeError(f"HDMI did not switch to video overlay (diff={diff_before_mid1:.3f})")
    if diff_mid1_mid2 < 0.02:
        raise RuntimeError(f"HDMI video appears frozen between captures (diff={diff_mid1_mid2:.3f})")
    if diff_before_after > 0.03:
        raise RuntimeError(f"HDMI did not restore Iced launcher after close (diff={diff_before_after:.3f})")
    if audio_delta < 4.0:
        raise RuntimeError(
            f"C920 mic did not detect audible Crab Rave music (baseline={base_rms:.1f}, live={live_rms:.1f} dBFS)"
        )
    if live_zcr > 0.06:
        raise RuntimeError(
            f"C920 mic audio looks like high-frequency static/noise (zcr={live_zcr:.4f} > 0.06)"
        )

    print("[smoke-video][pi3] PASS: 1080p hardware H.264 video + 48 kHz stereo audio + clean teardown verified!")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=["qemu", "pi3"], required=True)
    parser.add_argument("--host", default="192.168.1.91")
    parser.add_argument("--peer", default="192.168.1.199")
    parser.add_argument("--clip", type=Path, default=DEFAULT_CLIP)
    parser.add_argument("--seconds", type=int, default=14)
    parser.add_argument("--port", type=int, default=18082)
    parser.add_argument("--out-dir", type=Path, default=ROOT / "build/bench/smoke-video")
    args = parser.parse_args()

    if args.target == "qemu":
        return run_qemu()
    return run_pi3(args.host, args.peer, args.clip, args.seconds, args.port, args.out_dir)


if __name__ == "__main__":
    sys.exit(main())
