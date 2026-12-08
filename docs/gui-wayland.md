# GUI and Wayland development

[Wiki home](README.md) · [Architecture](architecture.md) · [Creating crates](creating-crates.md) · [Launcher lifecycle](launcher.md)

## Files to know

| File | Purpose |
| --- | --- |
| [Iced views](../crates/hatos-ui/src/ui/view.rs) | Launcher and application layouts, terminal screen and gauges |
| [App catalog](../crates/hatos-apps/src/lib.rs) | Allowed app IDs and metadata |
| [App roles](../crates/hatos-ui/src/apps.rs) | Launcher requests, running badges, role behavior |
| [Presentation](../crates/hatos-compositor/src/output.rs) | Damage reads, mapped framebuffer, cursor restoration |
| [Shared graphics](../crates/hatos-graphics/src/lib.rs) | Clipped rectangle geometry and descriptor waits |
| [Input dispatcher](../crates/hatos-compositor/src/input.rs) | USB tablet events, keyboard routing, Super, cursor |
| [UI main](../crates/hatos-ui/src/main.rs) | Backend selection and direct framebuffer loop |
| [UI Wayland adapter](../crates/hatos-ui/src/wayland.rs) | Registry binding, configure/ack, shared buffer, keyboard dispatch |
| [UI display adapter](../crates/hatos-ui/src/display.rs) | US key mapping and old direct-console setup |
| [UI shell](../crates/hatos-ui/src/shell.rs) | Iced event dispatch, state transitions, effects and damage |
| [compositor](../crates/hatos-compositor/src/main.rs) | Server globals, protocol dispatch, validation, presentation, client lifecycle |
| [console wrapper](../crates/hatos-compositor/src/console.rs) | Console graphics mode and keyboard mode ioctls |

## Boot contract

PID 1 launches `/bin/hatos-compositor` when the kernel command line contains
`hatos.target=graphical.target` (legacy `hatos.gui=1` is also accepted). The compositor switches `/dev/tty1` to graphics mode and disables
its text keyboard processing. It creates a private runtime directory and
Wayland socket, opens `/dev/fb0`, and launches the launcher role of `/bin/hatos-ui` with:

```text
XDG_RUNTIME_DIR=/run/user/0
WAYLAND_DISPLAY=wayland-0
XDG_CONFIG_HOME=/root/.config
XDG_DATA_HOME=/root/.local/share
XDG_STATE_HOME=/root/.local/state
XDG_CACHE_HOME=/root/.cache
XDG_CONFIG_DIRS=/etc/xdg
XDG_DATA_DIRS=/usr/local/share:/usr/share
HATOS_UI_BACKEND=wayland
HATOS_APP_ID=launcher
```

(When `/root` is absent, such as in minimal initramfs boots, `HOME` defaults to `/`.)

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
Native clients render into a persistent RGB565 buffer and submit Iced’s damage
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
`wl_pointer`; the client maps those into Iced events.

Keyboard input uses `NoKeymap` and the client's basic US mapping. Only the
foreground client receives normal input. Super is consumed by the compositor
to focus the launcher. Keyboard and pointer focus enter/leave events accompany
switching, and held keyboard keys are suppressed across transitions. XKB,
international layouts, touch and complete modifier/repeat support remain
outside the protocol. Notes and Files keep their clipboard in the app process
for cut, copy and paste. Clipboard contents do not cross app processes.

The compositor draws its own cursor on the framebuffer without changing the
client's cached frame. Cursor movement restores only the old/new small rectangles. The text console stays in graphics mode with its keyboard
processing disabled to prevent double input delivery.

## Visual accessibility and magnification

`hatos-compositor` provides software screen magnification (`1.0x`, `1.5x`, `2.0x`,
`3.0x`, `4.0x`) over the active client's 1024×768 RGB565 cache:

- `Ctrl+Alt+=` zooms in, `Ctrl+Alt+-` zooms out, and `Ctrl+Alt+0` resets to `1.0x`.
  The compositor consumes these key edges so they are not delivered to apps.
- While zoomed in, USB tablet motion pans proportionally across the full 1024×768
  logical display, keeping the cursor drawn at the exact magnified pixel matching
  the logical `wl_pointer` coordinates delivered to the active client.
- Active `hatos-ui` processes write their current keyboard focus rectangle to
  `/run/hatos/focus`, which the compositor reads to pan the magnified viewport
  to keep focused controls and the Console cursor in view.
- Shared visual preferences (theme preset, `100%`–`200%` text scale, and reduced
  motion) are stored atomically in `/run/hatos/accessibility` (and persisted
  best-effort under `/etc/local/hatos/accessibility` when writable) without a
  separate settings daemon or custom Wayland protocol.

## Editing the Iced views

The UI embeds DejaVu Sans and Liberation Mono from `crates/hatos-ui/assets/`.
Their licences accompany the font files. The tiny-skia renderer draws widget
layers and converts damaged pixels to RGB565. Check ARM64 screenshots when
adding symbols or text in a new language.

The title uses 29 px outside Console and 18 px in Console. The 29 px size
matches the pre-migration mint glyph coverage with Iced's text rasterizer,
while the header keeps its 48 px height outside Console.

The compositor sends xdg toplevel Activated states when focus changes. The
client allows one bootstrap frame before activation, then skips rendering and
periodic updates while hidden. The shell resumes from retained state and resets
the CPU sampler on activation so that readings exclude the hidden interval.
Visible clients wait on the Wayland socket, the Console PTY if present, or the
next telemetry or Files polling deadline. Idle passes skip Iced layout and
drawing when no event or visible state change needs a frame.

The Console opens a local PTY with a persistent Brush shell. Its event loop
watches the PTY alongside the Wayland socket. The VT parser tracks the screen
and cursor as output arrives, including while Console is hidden. The compositor
continues to route keyboard input only to the active app.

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

Run `just check`, `just smoke-wayland`, and `just smoke-launcher`. Inspect `build/wayland-smoke.ppm` for terminal layout and output, and
`build/wayland-monitor-smoke.ppm` for gauge labels, units, and fill direction. The smoke test exercises
input through QMP into a virtual USB keyboard and checks the shell through its
PTY. See [testing](testing.md).

Protocol definitions are available in the checked dependency source and the
[Wayland protocol reference](https://wayland.freedesktop.org/docs/html/).
The code linked above is the authority for HATOS's supported subset.
