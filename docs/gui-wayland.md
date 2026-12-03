# GUI and Wayland development

[Wiki home](README.md) · [Architecture](architecture.md) · [Creating crates](creating-crates.md) · [Launcher lifecycle](launcher.md)

## Files to know

| File | Purpose |
| --- | --- |
| [main.slint](../crates/hatos-ui/ui/main.slint) | Window, command field, transcript, reusable gauge view |
| [App catalog](../crates/hatos-apps/src/lib.rs) | Allowed app IDs and metadata |
| [App roles](../crates/hatos-ui/src/apps.rs) | Launcher requests, running badges, role behavior |
| [Presentation](../crates/hatos-compositor/src/output.rs) | Damage reads, mapped framebuffer, cursor restoration |
| [Shared graphics](../crates/hatos-graphics/src/lib.rs) | Clipped rectangle geometry and descriptor waits |
| [Input dispatcher](../crates/hatos-compositor/src/input.rs) | USB tablet events, keyboard routing, Super, cursor |
| [UI main](../crates/hatos-ui/src/main.rs) | Slint setup, callbacks, telemetry timer, direct-rendering fallback |
| [UI Wayland adapter](../crates/hatos-ui/src/wayland.rs) | Registry binding, configure/ack, shared buffer, keyboard dispatch |
| [UI display adapter](../crates/hatos-ui/src/display.rs) | US key mapping and old direct-console setup |
| [UI build script](../crates/hatos-ui/build.rs) | Slint compilation and embedded font resources |
| [compositor](../crates/hatos-compositor/src/main.rs) | Server globals, protocol dispatch, validation, presentation, client lifecycle |
| [console wrapper](../crates/hatos-compositor/src/console.rs) | Console graphics mode and keyboard mode ioctls |

## Boot contract

PID 1 launches `/bin/hatos-compositor` when the kernel command line contains
`hatos.target=graphical.target` (legacy `hatos.gui=1` is also accepted). The compositor switches `/dev/tty1` to graphics mode and disables
its text keyboard processing. It creates a private runtime directory and
Wayland socket, opens `/dev/fb0`, and launches the launcher role of `/bin/hatos-ui` with:

```text
XDG_RUNTIME_DIR=/run/hatos
WAYLAND_DISPLAY=wayland-0
HATOS_UI_BACKEND=wayland
HATOS_APP_ID=launcher
```

These variables are supplied to that child process by Rust's `Command`. Merely
setting `WAYLAND_DISPLAY` on Fedora does not move rendering into the guest.
Each launched app receives the same display settings and its own `HATOS_APP_ID`.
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
| Format | Native RGB565; XRGB8888/ARGB8888 compatibility |
| Stride | 2048 bytes native; 4096 bytes compatibility |
| Bytes per frame | 1,572,864 native; 3,145,728 compatibility |
| Pool size | Positive and at most 16 MiB |

The server validates format, dimensions, offset, and pool bounds before reading.
Native clients render into a persistent RGB565 buffer and submit Slint's damage
rectangles. The client transfers contiguous damaged row spans in bulk rather
than converting and writing an entire RGBA image. The compositor updates its
cache in place and copies only damaged display pixels into a retained framebuffer
mapping. No full-screen clone is needed for pointer motion. XRGB/ARGB8888 remains
a compatibility path with conversion; alpha is treated as opaque.

The server releases a buffer after copying its committed data. The client waits
for release before reuse. Pool resizing is rejected. Damage coordinates are
clipped before indexing. New buffers are fully read once; subsequent commits
update damaged regions. See [performance](performance.md) for copy boundaries.

The display device-tree entry, kernel framebuffer driver, QEMU display dimensions,
server buffer validation, and client rendering dimensions must agree. Change
all relevant layers together; see [kernel display setup](kernel-build.md).

## Input contract

The compositor reads evdev records from all discovered `/dev/input/event*`
devices, rescanning periodically so the later-enumerating USB tablet is found.
The seat advertises keyboard and pointer capabilities. The tablet is QEMU's
absolute-position USB device, with coordinates scaled from 0–32767 to the fixed
display. Motion, left button, and vertical wheel events are forwarded over
`wl_pointer`; the client maps those into Slint events.

Keyboard input uses `NoKeymap` and the client's basic US mapping. Only the
foreground client receives normal input. Super is consumed by the compositor
to focus the launcher. Keyboard and pointer focus enter/leave events accompany
switching, and held keyboard keys are suppressed across transitions. XKB,
international layouts, touch, complete modifier/repeat support, and clipboard
protocols remain absent.

The compositor draws its own cursor on the framebuffer without changing the
client's cached frame. Cursor movement restores only the old/new small rectangles. The text console stays in graphics mode with its keyboard
processing disabled to prevent double input delivery.

## Editing the Slint view

`build.rs` compiles the view with `EmbedForSoftwareRenderer`, bundling fonts and
raster resources. `slint` and `slint-build` are pinned to 1.19.1. Runtime features
avoid native system font discovery and desktop backends. The embedded DejaVu
font's license accompanies the font in `assets/`.

The compositor sends xdg toplevel Activated states when focus changes. The client
allows one bootstrap frame before activation, then skips rendering and timer
advancement while hidden. On activation it resumes from retained state. Visible
apps service timers and animations; idle waits use socket polling with the next
Slint timer deadline. Background sockets can sleep until activation or disconnect.

Preserve the lifetime of timers used by the UI. Only roles requiring periodic
updates start the application sampling timer. CPU sampling resets after activation
to avoid averaging an extended hidden interval. Run callbacks on the event-loop
thread; the Slint configuration uses `unsafe-single-threaded`.

Dynamic text can require glyphs not included by the embedded font build.
Verify the actual ARM64 screenshot when adding units, symbols, or new languages;
use supported glyphs or extend font embedding, rather than accepting blank units.

The Console callback starts a shell synchronously. Long-running work blocks
that app; Super remains responsive because the compositor is independent. A
new asynchronous result/lifecycle design is still needed for cancellable jobs.
The transcript currently retains ten lines to leave room for the gauges.

## Limits and next extensions

The compositor now accepts multiple registered app clients, with one fullscreen
surface workflow per app. Pending commits, configuration, callbacks, input
resources, and frame caches are isolated by client ID. The active client is the
only one presented; background commits still release buffers and refresh their
own cache. See [launcher lifecycle](launcher.md).

This is not general-purpose Wayland compatibility. Multiple surfaces per app,
popups, output negotiation, resizing, window decorations, GPU acceleration,
and privilege isolation are still absent. Adding protocol globals requires
implementing their behavior and appropriate tests.

## Verify a graphics change

Run `just check`, `just smoke-wayland`, and `just smoke-launcher`. Inspect `build/wayland-smoke.ppm` for
layout, units, gauge fill direction, and command output. The smoke test exercises
input through QMP into a virtual USB keyboard; it is stronger evidence than
calling the UI's submit callback directly. See [testing](testing.md).

Protocol definitions are available in the checked dependency source and the
[Wayland protocol reference](https://wayland.freedesktop.org/docs/html/).
The code linked above is the authority for HATOS's supported subset.
