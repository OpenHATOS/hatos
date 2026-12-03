---
name: hatos-hardware-bench
description: Inspect the physical HATOS bench on Kudzu with its cameras and microphone. Use to photograph the Raspberry Pi 3 B and XIAO RP2040 and read their LEDs (power, Ethernet activity, NeoPixel), to capture the Pi's HDMI output through the Flint capture card, or to check that the Pi's headphone-jack audio is audible through the C920 microphone.
---

# HATOS hardware bench

Run on Kudzu. Everything below was run on the bench; helper script:
`.agents/skills/hatos-hardware-bench/scripts/bench.sh` (`boards`, `blink`, `hdmi`,
`audio`, `restore`). Output goes to `$BENCH_OUT` (default `/tmp/hatos-bench`). Do
not commit captures. Needs `v4l2-ctl`, `ffmpeg`, `pw-record`/`pactl`, and Python
with `numpy` and `Pillow`.

| Device | Stable path | Role |
| --- | --- | --- |
| Logitech C920 | `/dev/v4l/by-id/usb-046d_HD_Pro_Webcam_C920_EA580FAF-video-index0` | Looks down at the Pi and XIAO; its microphone hears the speakers |
| CA-FLINT4KP-PRO | `/dev/v4l/by-id/usb-RUIPU-WIFI_CA-FLINT4KP-PRO_00000001-video-index0` | HDMI capture card plugged into the Pi |
| Powered speakers | Pi 3.5 mm headphone jack | Audio output under test |

Use the `by-id` paths. `/dev/videoN` numbers change, and the OBS virtual camera
takes `/dev/video0`. Use `index0` for each device; `index1` is metadata only.

## Photograph both boards

`bench.sh boards [focus=10] [exposure=50]` writes `boards.png` and restores the
camera's auto settings on exit. Then read the image, and crop to the LEDs with
`ffmpeg -i boards.png -vf crop=W:H:X:Y,scale=…` to enlarge them.

Camera rules learned the hard way:

- **Turn auto off before setting a value, in separate `v4l2-ctl` calls.** Setting
  `focus_absolute` while `focus_automatic_continuous=1` fails with
  `Permission denied` (`EACCES`). This is not a file-permission problem. The same
  rule applies to exposure and white balance.
- **Focus moves in steps of 5.** Subject distance is short: 10 was sharpest for the
  Ethernet jack, and 5 and 10 tied for the Pi's LED corner. 25 and above is blurry.
  To re-tune, sweep 0 to 50 and compare the Laplacian variance of the crop.
- **Exposure 50 to 60 with gain 60.** Auto-exposure and 120 both wash the LEDs out
  against the white desk.
- Set `exposure_dynamic_framerate=0` for bursts. Otherwise the camera may lower its
  frame rate in dim light and hide short blinks.
- Frames move if someone bumps the boards or camera. Look at a full frame again
  before reusing crop coordinates.

## What to look for

**Raspberry Pi 3 B**

- **Red PWR LED** is by the micro-USB power connector. Lit means the 5 V rail is up.
- **Green Ethernet activity LED** is at the right-hand end of the RJ45 jack (about
  x=1079, y=760 in a 1920×1080 frame at the current camera position). It blinks with
  traffic. The camera looks from above, so it only sees this one. The yellow
  link/speed LED is on the far side of the jack and cannot be seen. Do not report
  link state from this camera.
- The SoC's own green ACT LED sits beside the red one. It has never been seen lit,
  which is expected when nothing touches the SD card.

**Seeed XIAO RP2040** (firmware in `tools/xiao-uart-bridge`; see its README)

- **NeoPixel** (the RGB LED, on the end opposite the USB-C connector). Amber is
  idle, blue is the host terminal open and waiting for the Pi, green is recent Pi
  UART traffic, cyan flashes are bytes from the Pi, magenta flashes are bytes to the
  Pi, and red flashes are errors.
- **Green LED** next to USB-C is lit whenever a host terminal has `/dev/ttyACM*` open.
- **Red LED** next to USB-C: the firmware holds GPIO17 high, which is off, so a lit
  red LED is most likely the board's power indicator (not confirmed). The firmware
  also keeps the blue user LED off, so blue means the NeoPixel.

## The Ethernet LED flashes, so frames will miss it

A single still only shows the instant it was taken. A dark LED in one frame does not
mean no traffic, and a lit one does not mean steady.

- Capture a burst, not a still: `bench.sh blink <seconds> <WxH+X+Y crop>` (for
  example `blink 8 500x400+800+560`). It records at 30 fps and `led_trace.py` finds
  the LED, tracks it per frame, and prints on/off run lengths.
- Observed during a Pi reboot: lit about 75 to 85 % of the time, with 100 ms
  dropouts (2 to 3 frames) every few hundred milliseconds. That looks like traffic.
- Only a few frames cover each blink, so the camera, USB, or MJPEG decode can skip
  or merge a transition. Judge by the counts over at least 5 s. A burst with no
  dropouts at all suggests steady, and no lit frames suggests off. Either one is
  weaker evidence than a burst showing blinks.
- If `led_trace.py` finds no LED, widen the crop, or raise exposure slightly.
- The 100 ms dropout length might partly come from the camera's timing. The pattern
  was irregular, which points at real traffic, but treat it as supporting evidence.
- For link state, confirm from the host (ping, DHCP lease, syslog collector)
  instead of the LEDs.

## Pi HDMI output through the Flint

`bench.sh hdmi` writes `hdmi.png` (YUYV 1920×1080 at 30 fps). The card also offers
NV12 (up to 3840×2160 at 30 fps) and XR24. The script skips the first 10 frames
because the first frames after opening the device are not reliable.

- A black frame means no signal, or that the Pi has not set a mode yet.
- Seen so far: a red/yellow/blue/cyan colour-gradient test pattern, 1080×1080,
  centred with black bars on a 1920×1080 frame. Match the picture against what the
  kernel is meant to draw before calling it right.
- The Flint's own audio input (`alsa_input.usb-RUIPU-WIFI_CA-FLINT4KP-PRO…`) carries
  HDMI audio. The speakers are on the 3.5 mm jack, so it will not hear them.

## Typing on the Pi

The ESP32-S3 HID injector (`hatos-hid-injector` skill) can send keys and mouse input to
the Pi. To see the result, capture `bench.sh hdmi` before and after the input and
compare. That flow is untested: the current Pi kernel cannot enumerate the injector
(its USB is Full-Speed, the kernel only enumerates High-Speed devices).

## Check the Pi's analog audio with the C920 microphone

1. With the Pi silent, run `bench.sh audio 5 base`.
2. Make the Pi play a test tone (check `docs/kernel-build.md`; audio output is not
   documented yet, so do not assume the kernel plays sound). Check that the speaker
   volume knob is up.
3. Run `bench.sh audio 5 tone`.
4. Compare. `audio_stats.py` prints RMS and peak in dBFS, the dominant frequency, and
   a tonality ratio. Audio works when the RMS rises clearly (by roughly 10 dB or
   more) and the dominant frequency matches the tone you asked for.

Caveat: the first baseline on 2026-12-03 already had a steady tone at about 360 Hz
(smaller peaks at 160 and 480 Hz) near −22 dBFS RMS, from an unidentified source,
possibly hum from the speakers. So a steady tone in the baseline is possible.
Compare the frequency and level change, not absolute numbers, and never call audio
working from a single recording.

## Report

Say what was visible and what was inferred. Name what the camera cannot see (the
yellow Ethernet LED), and include the file paths of the images you looked at.
