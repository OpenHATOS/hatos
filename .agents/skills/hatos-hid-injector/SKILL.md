---
name: hatos-hid-injector
description: Type on, and move the mouse of, the physical Raspberry Pi 3 B bench through the ESP32-S3 USB HID injector. Use to send key presses, typed text, mouse motion and clicks to the Pi, to build or flash the injector firmware, or to check whether the Pi's USB host sees it.
---

# HATOS HID injector

An ESP32-S3 on Kudzu's bench acts as a USB keyboard plus mouse for the Pi 3 B. Kudzu
sends it text commands over a UART. Firmware and protocol details:
`tools/esp32s3-hid-injector/README.md`.

**Status on the physical Pi 3 B:** Verified working with the Rust kernel
(Milestone 2B). The kernel's DWC2 driver implements High-Speed hub split
transactions (`HCSPLT`) and periodic LAN9514 hub hotplug polling (250 ms), so
opening the CH340 port (which resets the ESP32-S3) automatically re-enumerates
`1209:0001` on hub port 4 (`STATUS usb=configured`) and feeds both Boot Keyboard
(`/dev/input/event0`) and Boot Mouse (`/dev/input/event1`) events to
`hatos-compositor`. Run `just smoke-pi3-hid` for the end-to-end automated check.

On a Linux host (tested on Kudzu) the injector also enumerates and `STATUS` reads
`usb=configured`.
**Typing into Kudzu's own desktop goes to the focused window, so do not send text
there without asking the user.**

**Status on the x86-64 mini PC (Linux, verified 2026-12-11):** the injector's boot
reports are valid and reach the Linux input stack: `/dev/hidraw*` returns
`00 00 53 00 00 00 00 00` for Num Lock press and evdev emits `EV_KEY` code 69.
Typing through the injector logged in at the COSMIC greeter as `cosmic`, ran
`uname -a` in COSMIC Terminal, and typed into and saved COSMIC Text Editor. A reset also
removes the input node the compositor holds, so before the keys arrive the host
must let the compositor open the **new** node: chown it to `root:seat` during the
`--delay` window and restart the greeter/compositor (or make the node seat-owned
before the compositor starts). A single run then keeps working for the whole
session because the compositor holds the node across the `WAIT` gaps. On the mini
PC, `event0` is USB audio; find the injector keyboard by its
`/proc/bus/input/devices` name, not its index.

## Wiring

- UART/flash: ESP32-S3 UART port (CH340) to Kudzu, `/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0`.
- HID: the ESP32-S3 native USB port to a Pi USB port.

## Send commands

Use the helper. **Every run resets the board** (opening the CH340 port does that), so
the injector's USB device disappears and re-enumerates on the target, and any held
key is lost. Put all commands for one action in one run, and use `--wait-usb S` to wait
until the target has configured the device. `--delay S` sleeps after that wait, which
lets the host finish opening the new device before the first key. `WAIT S` (or
`SLEEP S`) sleeps between lines in the same run; it is never sent to the firmware.
The helper waits out boot text, sends each line, prints each reply, and exits 1 on
`ERR`, a missing reply, no answer to `PING`, or a `--wait-usb` timeout:

```sh
.agents/skills/hatos-hid-injector/scripts/hid.py PING STATUS
.agents/skills/hatos-hid-injector/scripts/hid.py --wait-usb 15 "KEY shift" "MOUSE 1 0"
.agents/skills/hatos-hid-injector/scripts/hid.py "KEY enter" "TYPE hello" "MOUSE 20 -10" "CLICK left"
.agents/skills/hatos-hid-injector/scripts/hid.py --wait-usb 20 --delay 15 "TYPE hatos" "KEY enter" "WAIT 16" "KEY gui"
echo "KEY a" | .agents/skills/hatos-hid-injector/scripts/hid.py -
```

| Command | Effect |
| --- | --- |
| `PING` / `STATUS` | `PONG` / `STATUS usb=configured\|unconfigured\|suspended` |
| `KEY <name>` | Press and release. Names: one ASCII character, `enter`, `esc`, `tab`, `space`, `backspace`, arrows, `capslock`, `numlock`, `scrolllock`, `f1` to `f12`, `ctrl`, `shift`, `alt`, `gui` |
| `DOWN <name>` / `UP <name>` | Hold or release. `UP` releases the modifier the name implies: pair `DOWN A` with `UP A` or `UP shift`, not `UP a`. `KEY` and `TYPE` leave already-held keys held |
| `TYPE <text>` | Printable ASCII only, everything after one space (leading and trailing spaces included). A bad character gives `ERR unmappable <index>` and types nothing |
| `MOUSE <dx> <dy>` | Relative motion, each axis at most 32767 in absolute value; split into steps of at most 127 |
| `CLICK left\|right\|middle` | Press and release |
| `RELEASE` | Release everything |

If you must use raw serial instead, wait about 1.5 s after opening the port and discard
the roughly 400 bytes of boot text.

## Check that input reached the Pi

1. `STATUS` must say `usb=configured`. If it does not, nothing below will work.
2. Send the input, then capture the screen with `hatos-hardware-bench`
   (`bench.sh hdmi`) and look at the image for the effect. Compare with a capture
   from before the input.
3. Also read the Pi's serial log through the XIAO bridge (or check `/run/hatos/running`
   over SSH). The kernel prints `usb: port=N ... hid_ifs=2` and `hid: attached ...` on
   both initial boot and hotplug re-enumeration.

Verified end-to-end on the physical Pi 3 B via `just smoke-pi3-hid` (clicking Console
and System Monitor, typing `uname -sr`, and returning to the launcher with `KEY gui`,
confirmed via Flint HDMI captures).

## Build and flash the firmware

```sh
just check-hid-injector   # fmt, host unit tests, clippy
just flash-hid-injector   # builds, then flashes over the CH340 port
```

Needs the `esp` toolchain (`espup`), `~/export-esp.sh`, and `espflash`. Flashing
resets the board.

## Verify that input reached the host

The enumeration was verified on Kudzu (`lsusb -d 1209:0001`, kernel log, `STATUS`). Seeing
the events themselves needs the `input` group, which the bench user lacks. Ask the
user to run `sudo evtest /dev/input/by-id/usb-HATOS_HID_Injector_0001-event-kbd`
(and `...-if01-event-mouse`) while you send input. The ESP's native USB cable must be
on Kudzu for that, and it is the user's to move.

## Limits

Boot protocol only. US layout, printable ASCII. At most six keys at once. Fixed
10 ms press time. No reply for an empty line.
