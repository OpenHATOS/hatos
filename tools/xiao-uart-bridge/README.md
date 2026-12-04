# HATOS XIAO RP2040 USB-to-UART Bridge

Minimal `#![no_std]` Embassy firmware turning a **Seeed Studio XIAO RP2040**
into a 3.3V full-duplex USB CDC-ACM (`/dev/ttyACM*`) to `UART0` (default
`115200 8N1`, dynamically following host CDC baud rates `19200`–`3000000` for
fast UART kernel uploads) serial adapter for booting HATOS on a physical
Raspberry Pi 3 B.

## Wiring (3.3V Logic Only)

| XIAO RP2040 Pin | RP2040 GPIO | Signal | Raspberry Pi 3 B Header Pin | Pi Signal |
| --- | --- | --- | --- | --- |
| `GND` | — | Ground | Pin 6 | `GND` |
| `D6` | `GPIO0` | `UART0_TX` | Pin 10 | `GPIO15 / RXD0` |
| `D7` | `GPIO1` | `UART0_RX` | Pin 8 | `GPIO14 / TXD0` |

Do **not** connect 5V between the XIAO and Raspberry Pi; power each board
separately over its own USB cable and share only `GND`, `TX`, and `RX`.

### Status Indicators

The onboard **WS2812B NeoPixel** (`GPIO11` power, `GPIO12` data) shows live
bridge state at a glance:

| NeoPixel Color | Meaning |
| --- | --- |
| **White** (brief at power-on) | Firmware booted |
| **Amber** (steady) | Idle — powered on USB, no host serial terminal open yet |
| **Amber ↔ Cyan** (blinking) | Raspberry Pi is transmitting on `D7`, but no host terminal is open |
| **Blue** (steady) | Host terminal connected (`/dev/ttyACM*`), waiting for data from the Pi |
| **Green** (steady) | Host terminal connected and recent Pi UART traffic received (last 5 s) |
| **Cyan** (flash) | Receiving data from the Pi (`UART0_RX` → USB) |
| **Magenta** (flash) | Sending keystrokes to the Pi (USB → `UART0_TX`) |
| **Red** (flash) | UART framing/overrun or write error |

The onboard **green LED (`GPIO16`)** also stays lit whenever a host terminal has
`/dev/ttyACM*` open.

## Build and Flash

Requires Rust `thumbv6m-none-eabi` (`rust-toolchain.toml`) and `picotool`:

```sh
just check-uart-bridge   # fmt + clippy (-D warnings)
just build-uart-bridge   # build release ELF and emit build/xiao-uart-bridge.uf2
```

### Initial Flash (First Time Only)

1. Hold **B (BOOT)** on the XIAO RP2040 while tapping **R (RESET)** (or while
   plugging in USB) so it enters RP2040 BOOTSEL mode (`2e8a:0003`).
2. Run:
   ```sh
   just flash-uart-bridge
   ```
   (or drag-and-drop `build/xiao-uart-bridge.uf2` onto the `RPI-RP2` USB drive).

### Subsequent Updates Over USB (No Buttons Required)

Once this firmware is running, it exposes both the standard Raspberry Pi
**USB Reset Interface** (`0xff/0x00/0x01`) and a **1200-baud CDC-ACM touch**
trigger:

- **One-step rebuild & flash:** `just flash-uart-bridge` (`picotool load -f`
  automatically reboots the running XIAO into BOOTSEL, flashes the new UF2,
  and restarts it).
- **Reboot to BOOTSEL only:** `just bootsel-uart-bridge` (`picotool reboot -f -u`),
  or from any terminal without `picotool`:
  ```sh
  stty -F /dev/serial/by-id/usb-HATOS_XIAO_RP2040_UART_Bridge_HATOS-UART0-if00 1200
  ```

### Connect to the Raspberry Pi Console

```sh
picocom -b 115200 /dev/serial/by-id/usb-HATOS_XIAO_RP2040_UART_Bridge_HATOS-UART0-if00
```
