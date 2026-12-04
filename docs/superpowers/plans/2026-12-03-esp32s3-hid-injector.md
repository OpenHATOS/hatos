# ESP32-S3 USB HID Injector Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Firmware for the bench's ESP32-S3 that enumerates on the Pi as a boot-protocol keyboard plus relative mouse, driven by line commands on the UART, with a helper script and skills for agents.

**Architecture:** A standalone crate, `tools/esp32s3-hid-injector`, split into a `no_std` library (`protocol`, `keymap`, `report`) that is unit-tested on the host, and a `main.rs` binary for the `xtensa-esp32s3-none-elf` target that wires UART0 to the parser and feeds `embassy-usb` HID endpoints. The skill ships a `pyserial` helper.

**Tech Stack:** Rust on the `esp` toolchain (`espup`), `esp-hal` 1.2 (`unstable`, `esp32s3`), `esp-rtos` 0.4 with `embassy`, `embassy-usb` 0.6, `embassy-executor` 0.10, `espflash` 4.6, `pyserial` 3.5.

**Spec:** `docs/superpowers/specs/2026-12-03-esp32s3-hid-injector-design.md`

## Global Constraints

- Crate path `tools/esp32s3-hid-injector`, standalone with its own `[workspace]` (like `tools/xiao-uart-bridge`), edition 2024, license GPL-3.0-only, `publish = false`.
- `unsafe_code = "deny"` and the pedantic clippy settings from `tools/xiao-uart-bridge/Cargo.toml`. Any unavoidable `unsafe` needs a `SAFETY:` comment.
- USB: one composite device, keyboard interface (boot subclass 1, protocol 1, 8-byte report) and mouse interface (boot subclass 1, protocol 2, 3-byte report: buttons, dx, dy).
- UART0 at 115200 8N1; one command per `\n`-terminated line; replies `OK`, `ERR <reason>`, or `PONG`/`STATUS ...` lines exactly as in Task 1.
- The ESP32-S3 UART bridge on this bench is `/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0` (CH340, `/dev/ttyUSB1`, user is in `dialout`).
- Source the toolchain with `. ~/export-esp.sh` and build with `cargo +esp`.
- Documentation (README, `docs/`, skills) and a worklog entry in the same commits as the code. Do not edit prior `worklog.md` entries.
- Claims about hardware behaviour must be tested on the bench or documented as untested.
- No change to the Pi kernel or to the `linux` submodule.

## Review Focus

- Empty line, trailing `\r`, extra spaces, or tabs in a command: tolerated, no crash.
- Over-long line (longer than the 128-byte buffer): `ERR line too long`, parser resynchronizes at the next newline.
- `TYPE` with a non-ASCII or unmapped character: `ERR unmappable <char index>`, nothing is sent.
- `MOUSE` deltas outside -127..127: split into several reports so the total movement is exact.
- A key held with `DOWN` and then `RELEASE`: all keys and buttons are released.
- `STATUS` before the Pi enumerates the device: `STATUS usb=unconfigured`, not an error.
- Report sent while the host is suspended or detached: `ERR usb not configured`, no hang.

---

### Task 1: Protocol parser (host-testable library)

**Files:**
- Create: `tools/esp32s3-hid-injector/Cargo.toml`, `tools/esp32s3-hid-injector/src/lib.rs`, `tools/esp32s3-hid-injector/src/protocol.rs`
- Test: unit tests in `src/protocol.rs`

**Interfaces:**
- Produces: `pub enum Command<'a> { Ping, Status, Release, Key(&'a str), Down(&'a str), Up(&'a str), Type(&'a str), Mouse { dx: i32, dy: i32 }, Click(Button) }`, `pub enum Button { Left, Right, Middle }`, `pub enum ParseError { Empty, Unknown, MissingArgument, BadNumber, BadButton }`, and `pub fn parse(line: &str) -> Result<Command<'_>, ParseError>`. `ParseError` has `pub fn reason(&self) -> &'static str` giving the text after `ERR `: `"empty"`, `"unknown command"`, `"missing argument"`, `"bad number"`, `"bad button"`.

- [ ] **Step 1: Write the failing tests** in `protocol.rs`: `parse("PING") == Ok(Command::Ping)`; `parse("  KEY   a \r") == Ok(Command::Key("a"))`; `parse("TYPE hello world") == Ok(Command::Type("hello world"))` (rest of line kept verbatim); `parse("MOUSE 10 -5") == Ok(Command::Mouse{dx:10,dy:-5})`; `parse("CLICK left") == Ok(Command::Click(Button::Left))`; `parse("") == Err(ParseError::Empty)`; `parse("KEY") == Err(ParseError::MissingArgument)`; `parse("MOUSE x 1") == Err(ParseError::BadNumber)`; `parse("CLICK up") == Err(ParseError::BadButton)`; `parse("FOO") == Err(ParseError::Unknown)`; commands are case-insensitive (`"ping"`).
- [ ] **Step 2: Run** `cargo test --manifest-path tools/esp32s3-hid-injector/Cargo.toml --lib` (host target). Expected: FAIL to compile (`parse` undefined).
- [ ] **Step 3: Implement** `parse` in `protocol.rs`. `Cargo.toml` makes the crate a `[lib]` (`#![no_std]`, tests run on the host with `#![cfg_attr(not(test), no_std)]`) plus a `[[bin]]` that is only built for the ESP target (set `required-features = ["firmware"]` on the bin, with the ESP dependencies optional under that feature).
- [ ] **Step 4: Run** the same command. Expected: PASS.
- [ ] **Step 5: Commit** `git add tools/esp32s3-hid-injector && git commit -m "feat(hid-injector): add command parser"`.

### Task 2: Key map and HID reports

**Files:**
- Create: `tools/esp32s3-hid-injector/src/keymap.rs`, `tools/esp32s3-hid-injector/src/report.rs`; modify `src/lib.rs` to declare both.
- Test: unit tests in each file.

**Interfaces:**
- Consumes: `Button` from Task 1.
- Produces: `pub fn keycode(name: &str) -> Option<(u8 /*usage*/, u8 /*modifier bits*/)>` for single printable ASCII characters (US layout, shifted symbols set `0x02`) and the names `enter`, `esc`, `tab`, `space`, `backspace`, `up`, `down`, `left`, `right`, `f1`..`f12`, `ctrl`, `shift`, `alt`, `gui` (modifier-only names return usage 0 with the modifier bit); `pub fn char_key(c: char) -> Option<(u8, u8)>`; `pub struct KeyboardState { .. }` with `pub fn new() -> Self`, `pub fn press(&mut self, usage: u8, modifiers: u8) -> Result<(), ()>` (up to 6 keys, `Err` when full), `pub fn release(&mut self, usage: u8, modifiers: u8)`, `pub fn release_all(&mut self)`, and `pub fn report(&self) -> [u8; 8]`; `pub struct MouseState` with `buttons: u8`, `pub fn press(&mut self, b: Button)`, `pub fn release_all(&mut self)`, `pub fn report(&self, dx: i8, dy: i8) -> [u8; 3]`; `pub fn split_motion(dx: i32, dy: i32) -> impl Iterator<Item = (i8, i8)>` that yields steps of at most 127 per axis and sums exactly to `(dx, dy)`.

- [ ] **Step 1: Write the failing tests**: `char_key('a') == Some((0x04, 0))`; `char_key('A') == Some((0x04, 0x02))`; `char_key('!') == Some((0x1E, 0x02))`; `char_key('é') == None`; `keycode("enter") == Some((0x28, 0))`; `keycode("ctrl") == Some((0, 0x01))`; a keyboard report with `a` pressed is `[0,0,0x04,0,0,0,0,0]`; pressing 7 distinct keys returns `Err` on the seventh; `release_all` yields eight zero bytes; the mouse report for `Left` held with `(3,-4)` is `[1,3,0xFC]`; `split_motion(300,-5)` sums to exactly `(300,-5)` with every step in -127..=127.
- [ ] **Step 2: Run** `cargo test --lib` as in Task 1. Expected: FAIL.
- [ ] **Step 3: Implement** the functions above. Use the HID Usage Tables keyboard page (letters 0x04..0x1D, digits 0x1E..0x27).
- [ ] **Step 4: Run** the tests. Expected: PASS.
- [ ] **Step 5: Commit** `feat(hid-injector): add key map and HID reports`.

### Task 3: Firmware binary (UART, USB, command execution)

**Files:**
- Create: `tools/esp32s3-hid-injector/src/main.rs`, `tools/esp32s3-hid-injector/src/descriptors.rs`, `tools/esp32s3-hid-injector/.cargo/config.toml` (target `xtensa-esp32s3-none-elf`, `build-std = ["core"]`), `tools/esp32s3-hid-injector/rust-toolchain.toml` (`channel = "esp"`).
- Modify: `tools/esp32s3-hid-injector/Cargo.toml` (optional ESP dependencies behind a `firmware` feature, default-enabled for the ESP target via the bin).

**Interfaces:**
- Consumes: everything from Tasks 1 and 2.
- Produces: `descriptors::KEYBOARD_REPORT_DESCRIPTOR: &[u8]` and `descriptors::MOUSE_REPORT_DESCRIPTOR: &[u8]` (standard boot keyboard and 3-button relative mouse descriptors), and a binary that:
  - builds the USB device with `esp_hal::usb::otg::Usb::new_fs(peripherals.USB0, peripherals.GPIO20, peripherals.GPIO19)` and `esp_hal::usb::otg::embassy_usb_device::Driver::new`, then two `embassy_usb::class::hid::HidReaderWriter`/`HidWriter` instances with `HidSubclass::Boot` and `HidBootProtocol::Keyboard`/`Mouse`;
  - reads UART0 lines into a 128-byte buffer (overflow gives `ERR line too long` and discards to the next `\n`);
  - executes each `Command` and replies `OK`, `ERR <reason>`, `PONG`, or `STATUS usb=configured|unconfigured`;
  - key presses send a press report, wait 10 ms, then a release report; `TYPE` presses and releases each character in turn; `DOWN`/`UP` hold and release; `RELEASE` sends zero reports on both interfaces; `MOUSE` sends one report per `split_motion` step; `CLICK` presses then releases a button with a 10 ms gap;
  - returns `ERR usb not configured` instead of waiting when the host has not configured the device.

- [ ] **Step 1: Write the descriptors** and a host test in `descriptors.rs` asserting the keyboard descriptor starts with `[0x05, 0x01, 0x09, 0x06]` (Generic Desktop, Keyboard) and the mouse descriptor with `[0x05, 0x01, 0x09, 0x02]`, and that each ends with `0xC0` (End Collection). Run `cargo test --lib`; expected: PASS after writing.
- [ ] **Step 2: Resolve versions.** Add the ESP dependencies (`esp-hal` `~1.2` with `esp32s3` and `unstable`, `esp-rtos` `0.4` with `embassy` and `esp32s3`, `esp-bootloader-esp-idf` with `esp32s3`, `esp-backtrace`, `embassy-executor` 0.10, `embassy-usb` 0.6, `embassy-time`, `embassy-sync`, `static_cell`). Run `. ~/export-esp.sh && cargo +esp check --manifest-path tools/esp32s3-hid-injector/Cargo.toml --release`. If the resolver rejects a pairing, pick the newest set that resolves and record the final versions in the `README`.
- [ ] **Step 3: Implement** `main.rs` as described. Keep the hardware code thin: all decisions go through `parse`, `KeyboardState`, `MouseState`, and `split_motion`.
- [ ] **Step 4: Verify the build.** Run `cargo +esp clippy --manifest-path tools/esp32s3-hid-injector/Cargo.toml --release -- -D warnings` and `cargo +esp build --release`. Expected: both succeed with no warnings.
- [ ] **Step 5: Commit** `feat(hid-injector): add ESP32-S3 firmware`.

### Task 4: Flash and verify on the bench

**Files:**
- Modify: `justfile`; create `tools/esp32s3-hid-injector/README.md`.

**Interfaces:**
- Produces: `just check-hid-injector` (fmt check, host tests, ESP clippy), `just build-hid-injector` (writes `build/esp32s3-hid-injector.bin` via `espflash save-image --chip esp32s3`), `just flash-hid-injector port=/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0` (`espflash flash` the release ELF).

- [ ] **Step 1: Add the three recipes** next to the XIAO bridge recipes, each sourcing `~/export-esp.sh` first.
- [ ] **Step 2: Run** `just check-hid-injector` and `just build-hid-injector`. Expected: success, with `build/esp32s3-hid-injector.bin` present.
- [ ] **Step 3: Flash** with `just flash-hid-injector`. Expected: `espflash` finishes and the board resets.
- [ ] **Step 4: Check the UART** with `python3` and `pyserial`: send `PING\n` and expect `PONG`; send `STATUS\n` and record the answer (`usb=configured` if the Pi port is connected and powered).
- [ ] **Step 5: Check the USB side.** Capture the Pi's kernel log on the UART bridge (`/dev/ttyACM0`), reset the ESP, and record what the Pi's DWC2 driver reports. If nothing is visible (the kernel has no HID enumeration logging yet), say so in the README. Also check with `lsusb` on a host port if the cable is moved, and record that result separately.
- [ ] **Step 6: Write the README** describing wiring, commands, the protocol table, tested and untested behaviour, and the limits. Commit `docs(hid-injector): document and verify on the bench`.

### Task 5: Helper script, skills, docs, worklog

**Files:**
- Create: `.agents/skills/hatos-hid-injector/SKILL.md`, `.agents/skills/hatos-hid-injector/scripts/hid.py`
- Modify: `.agents/skills/hatos-hardware-bench/SKILL.md`, `docs/kernel-build.md`, `worklog.md` (append only).

**Interfaces:**
- Produces: `hid.py` with usage `hid.py [--port PATH] [--timeout S] <line>...` that opens the port (default the by-id path above), sends each line, prints each reply, and exits non-zero if any reply starts with `ERR` or no reply arrives within the timeout. `-` as an argument reads lines from stdin.

- [ ] **Step 1: Write a failing test** for the helper's reply handling: a `pyserial` loopback (`serial.serial_for_url("loop://")`) test in `scripts/test_hid.py` that checks a reply of `OK` returns exit 0 and `ERR bad number` returns exit 1. Run `python3 -I -m unittest`. Expected: FAIL.
- [ ] **Step 2: Implement** `hid.py`; run the test. Expected: PASS.
- [ ] **Step 3: Test on the bench**: `hid.py PING STATUS`, and `hid.py "TYPE hello"` with the Pi connected, then grab the Flint HDMI image with `hatos-hardware-bench`'s `bench.sh hdmi` and record whether anything visible changed. Record untested items (the Pi has no HID driver yet) as such.
- [ ] **Step 4: Write `SKILL.md`** for `hatos-hid-injector`: wiring, the by-id port, protocol table, helper usage, how to flash (`just flash-hid-injector`), expected results, and the limits. Update `hatos-hardware-bench` to link it and describe the type-then-capture flow. Add a link in `docs/kernel-build.md` and append a worklog entry.
- [ ] **Step 5: Commit** `docs: add HID injector skill, helper script, and worklog`.
