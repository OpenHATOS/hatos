# ESP32-S3 USB HID injector: design

Status: approved by the user on 2026-12-03 (short design, approved in conversation).

## Intent

Let an agent or script on Kudzu type on, and move the pointer of, the physical
Raspberry Pi 3 B, then check the result on the Flint HDMI capture. This lets the
Pi's future USB HID input path be tested automatically.

## Bench wiring (as the user described it)

- ESP32-S3 dev board, UART bridge (CH340, `1a86:7522`, `/dev/ttyUSB1`) to Kudzu's
  USB hub. This carries the command channel and flashing.
- The board's native USB port (USB-OTG on GPIO19/20) to a USB port on the Pi.

## Goals

- A standalone firmware crate, `tools/esp32s3-hid-injector`, that enumerates on the
  Pi as one composite USB device: a boot-protocol keyboard and a boot-protocol
  relative mouse.
- A line-based ASCII command protocol on the UART, usable from a plain shell.
- A helper script and skills so agents know how to use it.
- `just` recipes for check, build, and flash. Documentation and worklog in the same
  commit.

## Non-goals

- Report-protocol descriptors, absolute pointer, consumer keys, or gamepads.
- Any change to the Pi kernel. It has no USB HID input yet (Milestone 2), so the
  visible effect today is device enumeration in the kernel's logs.
- Wi-Fi or Bluetooth control of the injector.

## Approaches considered

1. **Rust with `esp-hal` and `embassy-usb` on the `esp` toolchain (chosen).** Matches
   the project's Rust-only direction and the existing XIAO bridge crate. The
   toolchain (`espup`, `esp`, `espflash`) is already installed on Kudzu.
2. Arduino or ESP-IDF C. Rejected: breaks the all-Rust policy.
3. A CircuitPython or MicroPython HID. Rejected: same reason, and weaker timing.

## Design

- **USB:** one configuration, two HID interfaces. Interface 0 is a keyboard (boot
  subclass, protocol 1, 8-byte report). Interface 1 is a mouse (boot subclass,
  protocol 2, 3-byte report: buttons, dx, dy, relative). Boot protocol is the
  simplest thing for an early Pi driver to parse.
- **UART:** UART0 at 115200 8N1 via the CH340. One command per line, `\n`
  terminated, replies `OK` or `ERR <reason>`. Commands:
  `KEY <name>` (press and release), `DOWN <name>`, `UP <name>`, `RELEASE`,
  `TYPE <text>`, `MOUSE <dx> <dy>`, `CLICK <left|right|middle>`, `PING`, `STATUS`.
  `STATUS` reports whether the USB host has configured the device, so a test can
  tell whether the Pi sees it.
- **Parsing:** keep the line parser and key map in a `no_std` library module that
  can be unit-tested on the host, separate from the hardware code.
- **Host helper:** a Python script using `pyserial` inside the skill, which sends
  a line and returns the reply.
- **Skills:** a new `hatos-hid-injector` skill, plus an update to
  `hatos-hardware-bench` for the type-then-capture-HDMI flow.

## Left to the builder

Exact `esp-hal` and `embassy-usb` versions, pin details, report timing, and the
size of the key map (US layout, printable ASCII plus a few named keys).

## Verification

Host unit tests for the parser and key map, `cargo clippy` on the `esp` toolchain,
a real build, flashing over the CH340, and a hardware check that `STATUS` reports
configured when the Pi's USB port is connected and powered. Anything not verified
is documented as such.
