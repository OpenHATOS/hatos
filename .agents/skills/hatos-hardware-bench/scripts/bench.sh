#!/usr/bin/env bash
# Capture helpers for the Kudzu hardware bench (Pi 3 B + XIAO RP2040).
# Usage: bench.sh <boards|blink|hdmi|audio|restore> [args]   (see SKILL.md)
set -euo pipefail

LOGI=/dev/v4l/by-id/usb-046d_HD_Pro_Webcam_C920_EA580FAF-video-index0
FLINT=/dev/v4l/by-id/usb-RUIPU-WIFI_CA-FLINT4KP-PRO_00000001-video-index0
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${BENCH_OUT:-${TMPDIR:-/tmp}/hatos-bench}
mkdir -p "$OUT"

# The C920 rejects a manual value (EACCES, "Permission denied") while its auto
# mode is still on, even inside one v4l2-ctl call. Turn each auto mode off in a
# separate call first, then set the value.
c() { v4l2-ctl -d "$LOGI" -c "$1"; }
manual() { # focus exposure
  c focus_automatic_continuous=0; c focus_absolute="$1"
  c auto_exposure=1;              c exposure_time_absolute="$2"
  c exposure_dynamic_framerate=0  # otherwise the camera lowers fps in dim light
  c gain=60
  c white_balance_automatic=0;    c white_balance_temperature=4500
  sleep 1
}
restore() {
  c focus_automatic_continuous=1; c auto_exposure=3; c white_balance_automatic=1
  c exposure_dynamic_framerate=1
}

cmd=${1:-}; shift || true
case $cmd in
  boards)  # one still of both boards: bench.sh boards [focus=10] [exposure=50]
    trap restore EXIT
    manual "${1:-10}" "${2:-50}"
    ffmpeg -y -loglevel error -f v4l2 -input_format mjpeg -video_size 1920x1080 \
      -i "$LOGI" -vf "select=gte(n\,15)" -frames:v 1 "$OUT/boards.png"
    echo "$OUT/boards.png" ;;
  blink)   # burst for a flickering LED: bench.sh blink <seconds> <WxH+X+Y crop> [focus] [exposure]
    secs=${1:?seconds}; crop=${2:?crop as WxH+X+Y, e.g. 500x400+800+560}
    trap restore EXIT
    manual "${3:-10}" "${4:-50}"
    IFS='x+' read -r w h x y <<<"$crop"
    rm -rf "$OUT/burst"; mkdir -p "$OUT/burst"
    ffmpeg -y -loglevel error -f v4l2 -input_format mjpeg -video_size 1920x1080 \
      -framerate 30 -i "$LOGI" -t "$secs" -vf "crop=$w:$h:$x:$y" "$OUT/burst/f%04d.png"
    python3 -I "$HERE/led_trace.py" "$OUT/burst" ;;
  hdmi)    # still of the Pi's HDMI output through the Flint capture card
    ffmpeg -y -loglevel error -f v4l2 -input_format yuyv422 -video_size 1920x1080 \
      -framerate 30 -i "$FLINT" -vf "select=gte(n\,10)" -frames:v 1 "$OUT/hdmi.png"
    echo "$OUT/hdmi.png" ;;
  audio)   # record the C920 mic: bench.sh audio [seconds=6] [name=audio]
    secs=${1:-6}; name=${2:-audio}
    src=$(pactl list short sources | awk '/C920/ && !/monitor/ {print $2; exit}')
    [ -n "$src" ] || { echo "C920 microphone not found" >&2; exit 1; }
    timeout "$secs" pw-record --target "$src" --rate 48000 --channels 1 "$OUT/$name.wav" || true
    python3 -I "$HERE/audio_stats.py" "$OUT/$name.wav" ;;
  restore) restore ;;
  *) echo "usage: $0 boards|blink|hdmi|audio|restore" >&2; exit 2 ;;
esac
