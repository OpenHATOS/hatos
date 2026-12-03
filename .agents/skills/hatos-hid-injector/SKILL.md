---
name: hatos-hid-injector
description: Type on, and move the mouse of, the physical Raspberry Pi 3 B bench through the ESP32-S3 USB HID injector. Use to send key presses, typed text, mouse motion and clicks to the Pi, to build or flash the injector firmware, or to check whether the Pi's USB host sees it.
---

# HATOS HID injector

An ESP32-S3 on Kudzu's bench acts as a USB keyboard plus mouse for the Pi 3 B. Kudzu
sends it text commands over a UART. Firmware and protocol details:
`tools/esp32s3-hid-injector/README.md`.

**Read this first: with the current Pi kernel, this does not reach the Pi.** The
kernel's DWC2 host only enumerates High-Speed devices behind the LAN9514 hub, and
the ESP32-S3's USB is Full-Speed only. `STATUS` therefore reads `usb=unconfigured`,
and key or mouse commands answer `ERR usb not configured`. Treat a Pi-side result as
unproven until the kernel gains split transactions and HID support (Milestone 2).
The USB device side has not yet been tested against any host (see Verify the USB side).

## Wiring

- UART/flash: ESP32-S3 UART port (CH340) to Kudzu, `/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0`.
- HID: the ESP32-S3 native USB port to a Pi USB port.

## Send commands

Use the helper. It opens the port without resetting the board, waits out boot text,
sends each line, prints each reply, and exits 1 on `ERR`, a missing reply, or no
answer to `PING`:

```sh
.agents/skills/hatos-hid-injector/scripts/hid.py PING STATUS
.agents/skills/hatos-hid-injector/scripts/hid.py "KEY enter" "TYPE hello" "MOUSE 20 -10" "CLICK left"
echo "KEY a" | .agents/skills/hatos-hid-injector/scripts/hid.py -
```

| Command | Effect |
| --- | --- |
| `PING` / `STATUS` | `PONG` / `STATUS usb=configured\|unconfigured` |
| `KEY <name>` | Press and release. Names: one ASCII character, `enter`, `esc`, `tab`, `space`, `backspace`, arrows, `f1` to `f12`, `ctrl`, `shift`, `alt`, `gui` |
| `DOWN <name>` / `UP <name>` | Hold or release |
| `TYPE <text>` | Printable ASCII only. A bad character gives `ERR unmappable <index>` and types nothing |
| `MOUSE <dx> <dy>` | Relative motion, split into steps of at most 127 |
| `CLICK left\|right\|middle` | Press and release |
| `RELEASE` | Release everything |

If you must use raw serial instead, wait about 1.5 s after opening the port and discard
the roughly 400 bytes of boot text. Opening the port can reset the board.

## Check that input reached the Pi

1. `STATUS` must say `usb=configured`. If it does not, nothing below will work.
2. Send the input, then capture the screen with `hatos-hardware-bench`
   (`bench.sh hdmi`) and look at the image for the effect. Compare with a capture
   from before the input.
3. Also read the Pi's serial log through the XIAO bridge. The kernel prints USB
   enumeration at boot (`usb: ...` lines), and only at boot.

The type-then-capture flow is untested: no Pi has configured the injector yet.

## Build and flash the firmware

```sh
just check-hid-injector   # fmt, host unit tests, clippy
just flash-hid-injector   # builds, then flashes over the CH340 port
```

Needs the `esp` toolchain (`espup`), `~/export-esp.sh`, and `espflash`. Flashing
resets the board.

## Verify the USB side (not yet done)

The firmware's USB descriptors and reports have not been tested against a real host.
To test them, a person must move the ESP32-S3's native USB cable to a Kudzu USB
port. Then `lsusb -d 1209:0001` should show "HATOS HID Injector", and typing
`hid.py "TYPE hello"` into a text field should produce the text, with
`MOUSE 50 0` moving the pointer. Do not move cables yourself. Ask the user.

## Limits

Boot protocol only. US layout, printable ASCII. At most six keys at once. Fixed
10 ms press time. No reply for an empty line.
