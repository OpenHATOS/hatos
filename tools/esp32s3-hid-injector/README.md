# HATOS ESP32-S3 USB HID injector

Firmware that lets a script on Kudzu type on, and move the pointer of, a target
machine (the physical Raspberry Pi 3 B). The ESP32-S3's native USB port enumerates
as one composite device, a boot-protocol keyboard and a boot-protocol relative
mouse. Commands arrive as text lines on UART0.

## Wiring (bench)

| Link | Purpose |
| --- | --- |
| ESP32-S3 UART port (CH340 `1a86:7522`, `/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0`) to Kudzu | Commands, flashing |
| ESP32-S3 native USB port (GPIO19 D-, GPIO20 D+) to a Pi USB port | HID device |

UART0 uses GPIO43 (TX) and GPIO44 (RX) at 115200 8N1. Both were verified on the bench.

## Protocol

One command per line, terminated by `\n` (a trailing `\r` is fine). Commands are
case-insensitive. Every command gets one reply line.

| Command | Effect | Reply |
| --- | --- | --- |
| `PING` | Liveness check | `PONG` |
| `STATUS` | USB state seen by the host | `STATUS usb=configured`, `usb=unconfigured`, or `usb=suspended` |
| `KEY <name>` | Press and release one key (10 ms) | `OK` |
| `DOWN <name>` / `UP <name>` | Hold or release a key | `OK` |
| `TYPE <text>` | Type printable ASCII, rest of line verbatim | `OK` |
| `MOUSE <dx> <dy>` | Relative motion (each at most 32767 in absolute value), split into steps of at most 127 | `OK` |
| `CLICK <left\|right\|middle>` | Press and release a button | `OK` |
| `RELEASE` | Release all keys, modifiers, and buttons | `OK` |

`<name>` is one printable ASCII character (`a`, `A`, `!`), or `enter`, `esc`, `tab`,
`space`, `backspace`, `up`, `down`, `left`, `right`, `capslock`, `numlock`,
`scrolllock`, `f1` to `f12`, and the modifiers `ctrl`, `shift`, `alt`, `gui`. Commands other than `TYPE` ignore extra whitespace.
`TYPE` types everything after the single space that follows it, including leading
and trailing spaces (only the line ending is dropped). `KEY` and `TYPE` leave keys and
modifiers that were already held (`DOWN shift`, then `KEY A`) held. `UP` releases the
key and the modifier its name implies, so `DOWN A` pairs with `UP A` (or `UP shift`),
not `UP a`. A failed `DOWN` or `UP` leaves the held-key state unchanged, a failed
release report is retried once, and a failed press sends no release. Errors reply `ERR <reason>`: `unknown command`,
`missing argument`, `bad number` (also a `MOUSE` delta beyond 32767), `bad button`, `unknown key`, `too many keys held`,
`unmappable <index>` (nothing is typed), `line too long` (over 128 bytes),
`not utf-8`, `usb not configured`, `usb write timeout`, `usb write failed`. Empty
lines get no reply.

The ROM bootloader prints about 400 bytes of boot text on UART0 after every reset.
Read and discard it, or wait about 1.5 s after opening the port, before sending
commands. **Opening the CH340 port resets the board**, even with DTR and RTS preset
low, and the USB device then re-enumerates on the host (seen in the Kudzu kernel log
as a disconnect and a new device on every open). `STATUS` right after a reset reads
`unconfigured` until the host has re-enumerated it, which takes a few seconds. Send
several commands in one open, and wait for `usb=configured` before input.

## Build and flash

Needs the `esp` Rust toolchain (`espup`), `~/export-esp.sh`, and `espflash`.

```sh
just check-hid-injector     # fmt, host unit tests, clippy (host and ESP target)
just build-hid-injector     # release ELF + build/esp32s3-hid-injector.bin
just flash-hid-injector     # flashes over the CH340 UART port
```

Resolved versions: `esp-hal` 1.2.3, `esp-rtos` 0.4.0, `embassy-usb` 0.6.0,
`embassy-executor` 0.10.0, `embassy-time` 0.5.1. A panic resets the chip. Panic text
is not printed because UART0 carries the protocol.

## Tested

- 61 host unit tests (parser, key map, HID reports, motion splitting, descriptors,
  USB state, line assembly, and command execution against a mock USB sink, including
  press and release ordering, held-modifier handling, rollback on failed sends,
  and release retry).
- Clippy with `-D warnings` for the host and the ESP32-S3 target.
- Flashed on the bench board (ESP32-S3 QFN56 rev v0.2). `PING`, `STATUS`, and the
  `ERR` replies (unknown command, missing argument, bad number, unmappable
  character, `line too long` for 129 bytes with exactly 128 accepted, `not utf-8`,
  huge `MOUSE` deltas including `-2147483648`) behave as listed above over the real
  CH340 UART.
- **Enumeration on a real host (Kudzu, Linux, xHCI).** The ESP's native USB port on a
  Kudzu hub port enumerates as `1209:0001` "HATOS HID Injector" at Full Speed with two
  HID interfaces (boot subclass, protocols keyboard and mouse, 8-byte endpoints, 10 ms
  poll). Linux bound `hid-generic` to both and created a keyboard and a mouse input
  device. `STATUS` reads `usb=configured` and `KEY shift`, `MOUSE 1 0`, `MOUSE -1 0`,
  and `RELEASE` answer `OK`.

## Not tested, and known limits

- **Receipt of the reports by the host was not observed.** Reading Kudzu's input
  devices needs the `input` group, which the bench user lacks, and typing text would
  land in the focused desktop window. `OK` means the firmware wrote the report to
  the USB endpoint, not that an input event was seen. Confirm with
  `sudo evtest /dev/input/by-id/usb-HATOS_HID_Injector_0001-event-kbd`.
- **`SET_PROTOCOL` and `SET_REPORT` handling** (added after review) is built and flashed,
  but no host has been observed sending them.
- **The current HATOS kernel cannot enumerate this device.** Its DWC2 host only
  enumerates High-Speed devices behind the LAN9514 hub and logs
  `usb: hub port=N non-HS device ... skipping for now` for everything else. The
  ESP32-S3 USB is Full-Speed only, so `STATUS` will read `usb=unconfigured` on the
  Pi until the kernel supports split transactions and HID (Milestone 2). Not tested
  on the Pi: the Pi was not rebooted.
- Boot protocol only: no absolute pointer or consumer keys. The keyboard LED output
  report is accepted and ignored.
- US key layout, printable ASCII only. Six keys at once at most.
- Report timing is a fixed 10 ms press, not tuned against a real driver.
- A UART read error (RX FIFO overflow) discards the partial line and replies
  `ERR line too long` at the next newline. Covered by a host test, not provoked on
  hardware.
