# GUI and Wayland development

[Wiki home](README.md) · [Architecture](architecture.md) · [Creating crates](creating-crates.md)

## Files to know

| File | Purpose |
| --- | --- |
| [main.slint](../crates/hatos-ui/ui/main.slint) | Window, command field, transcript, reusable gauge view |
| [UI main](../crates/hatos-ui/src/main.rs) | Slint setup, callbacks, telemetry timer, direct-rendering fallback |
| [UI Wayland adapter](../crates/hatos-ui/src/wayland.rs) | Registry binding, configure/ack, shared buffer, keyboard dispatch |
| [UI display adapter](../crates/hatos-ui/src/display.rs) | US key mapping and old direct-console setup |
| [UI build script](../crates/hatos-ui/build.rs) | Slint compilation and embedded font resources |
| [compositor](../crates/hatos-compositor/src/main.rs) | Server globals, protocol dispatch, validation, presentation, client lifecycle |
| [console wrapper](../crates/hatos-compositor/src/console.rs) | Console graphics mode and keyboard mode ioctls |

## Boot contract

PID 1 launches `/bin/hatos-compositor` when the kernel command line contains
`hatos.gui=1`. The compositor switches `/dev/tty1` to graphics mode and disables
its text keyboard processing. It creates a private runtime directory and
Wayland socket, opens `/dev/fb0`, and launches `/bin/hatos-ui` with:

```text
XDG_RUNTIME_DIR=/run/hatos
WAYLAND_DISPLAY=wayland-0
HATOS_UI_BACKEND=wayland
```

These variables are supplied to that child process by Rust's `Command`. Merely
setting `WAYLAND_DISPLAY` on Fedora does not move rendering into the guest.
The adapter is selected by `HATOS_UI_BACKEND`; without `wayland`, the UI uses
its old direct framebuffer path. That fallback still expects guest device
interfaces, so `cargo run -p hatos-ui` is not a normal Fedora desktop preview.

## Protocol surface

The server advertises `wl_compositor` version 4, `wl_shm` version 1,
`wl_seat` version 7, and `xdg_wm_base` version 1. It is a limited implementation
for HATOS's adapter, not a declaration of full conformance for every request in
those interfaces.

The client creates a `wl_surface`, assigns an xdg-shell toplevel role, and
commits without a buffer. The compositor configures a 1024×768 surface. The
client acknowledges the configuration before attaching its first pixel buffer.
The server rejects a buffer commit before that acknowledgment.

Pixels travel in a regular file passed by descriptor through `wl_shm`; the
client unlinks its temporary filename after opening it. The buffer and pool
keep the open file alive. Both sides retain the backing file as needed even
after the pool protocol object is destroyed.

Current accepted buffers have:

| Property | Required value |
| --- | --- |
| Width / height | 1024 / 768 pixels |
| Format | XRGB8888 or ARGB8888 |
| Stride | 4096 bytes |
| Bytes per frame | 3,145,728 |
| Pool size | Positive and at most 16 MiB |

The server validates format, dimensions, offset, and pool bounds before reading.
It copies the frame and converts it to RGB565; alpha is treated as opaque. It
then releases the client buffer. The client waits for release before reusing
that buffer. Pool resizing is rejected. Damage optimization and hardware
acceleration are not implemented.

The display device-tree entry, kernel framebuffer driver, QEMU display dimensions,
server buffer validation, and client rendering dimensions must agree. Change
all relevant layers together; see [kernel display setup](kernel-build.md).

## Input contract

The compositor reads evdev records from `/dev/input/event*` and forwards keyboard
keys over `wl_keyboard`. The seat advertises keyboard capability only. It uses
`NoKeymap`; HATOS's client maps the key codes with its own basic US table.
This is not a complete XKB implementation. International layouts, full modifier
and repeat behavior, pointer input, touch, and clipboard protocols are absent.

The client dispatches mapped press/release events to Slint. Do not deliver the
same key to both the text console and the GUI: graphics/keyboard console mode
is owned by the compositor in this path.

## Editing the Slint view

`build.rs` compiles the view with `EmbedForSoftwareRenderer`, bundling fonts and
raster resources. `slint` and `slint-build` are pinned to 1.19.1. Runtime features
avoid native system font discovery and desktop backends. The embedded DejaVu
font's license accompanies the font in `assets/`.

Preserve the lifetime of timers used by the UI: the telemetry timer is retained
until `app.run()` returns. Run UI callbacks on the event-loop thread; the Slint
configuration uses `unsafe-single-threaded`. Do not introduce cross-thread Slint
access without deliberately changing that contract.

Dynamic text can require glyphs not included by the embedded font build.
Verify the actual ARM64 screenshot when adding units, symbols, or new languages;
use supported glyphs or extend font embedding, rather than accepting blank units.

The command callback starts a shell synchronously. Long-running work needs a
new asynchronous result/lifecycle design before it belongs in that callback.
The transcript currently retains ten lines to leave room for the gauges.

## Limits and next extensions

There is one accepted client per compositor session and one fullscreen surface
workflow. Multiple windows, popups, arbitrary client compatibility, output
negotiation, scaling, window management, and privilege isolation are not present.
Do not silently grow protocol globals without implementing the behavior they
advertise and adding tests.

A future extension might add XKB, output metadata, or multi-client focus policy.
Each is separate from rendering Slint widgets; keep the transport and UI concerns
separate as those features grow.

## Verify a graphics change

Run `just check` and `just smoke-wayland`. Inspect `build/wayland-smoke.ppm` for
layout, units, gauge fill direction, and command output. The smoke test exercises
input through QMP into a virtual USB keyboard; it is stronger evidence than
calling the UI's submit callback directly. See [testing](testing.md).

Protocol definitions are available in the checked dependency source and the
[Wayland protocol reference](https://wayland.freedesktop.org/docs/html/).
The code linked above is the authority for HATOS's supported subset.
