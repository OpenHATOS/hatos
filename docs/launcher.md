# Launcher and multiple apps

[Wiki home](README.md) · [User guide](user-guide.md) · [GUI and Wayland](gui-wayland.md)

## Start and switch apps

Run `just gui` on the host. HATOS starts at Applications, a two-column grid
with app names and vector icons. Scroll vertically with the mouse wheel or by
dragging the grid. The scroll indicator shows the remaining content. Click a
tile to launch its app. You can also select with arrow keys and press Enter
or Space. Keyboard navigation scrolls the selected row into view.

Press **Super / Windows** while an app is active to return to Applications.
The compositor consumes this shortcut; it is not delivered to the app. The
on-screen **Apps** control provides the same return path. If Fedora intercepts
Super, use QEMU's input grab or the Apps control. Ctrl+Alt+G releases a QEMU grab.

Press **F2** or click **Accessibility** in the Launcher header to open the
compact Accessibility panel (preserving the six-app catalog). From there you can
cycle between four theme presets (**Dark**, **Light**, **High Contrast Dark**,
**High Contrast Light**), step text scale from **100%** to **200%**, and toggle
**Reduced motion** (suppressing blinking caret redraw timers). Press **Tab** /
**Shift+Tab** to move visible high-contrast focus rings across controls, and
**Shift+Tab** in Console to move focus to **< Apps** without interfering with
shell **Tab** completion. Launcher tiles and System Monitor gauges include
explicit text status tags alongside color cues.

A tile marked `Running / PID ...` resumes that existing process. Clicking it
again never intentionally creates a second instance. Background apps retain
their view, terminal session, and in-memory state. Hidden periodic updates and rendering
are paused until the compositor activates the app again. Only the active app receives normal
keyboard and pointer events. The launcher retains its own scroll position.

## Included app roles

| App | Behavior |
| --- | --- |
| Console | Interactive Brush terminal |
| System Monitor | Live temperature, CPU, RAM, and runtime-filesystem readings |
| Notes | Editable multiline scratchpad; contents stay in the app process |
| Uptime Clock | Hours, minutes, and seconds since the VM booted; not wall-clock time |
| Files | Read-only directory listing and FFF fuzzy file search |
| About HATOS | Kernel and session information |

Each role is a separate `/bin/hatos-ui` process with a different `HATOS_APP_ID`.
They share one executable and renderer implementation; they are not tabs in a
single process, and they are not yet separately packaged application crates.
Each gets its own Wayland connection, surface, backing buffer, Iced state,
and PID. All current apps run with the same guest privileges.

Notes are temporary. They survive switching apps, not app exit, compositor
session replacement, or VM shutdown. Files shows up to sixteen directory entries or ranked search matches
and has no file editor or delete operation. Console keeps its Brush
session when you switch apps. See the [user guide](user-guide.md).

## What runs where

```text
hatos-init (PID 1)
  hatos-compositor
    hatos-ui [launcher]
    hatos-ui [console]
    hatos-ui [notes]
    hatos-ui [monitor]
    ...one process for each launched role
```

The compositor accepts Wayland connections associated with the PIDs it launched.
Protocol state is keyed by client ID. Each client has separate pending buffer,
configure state, callbacks, keyboard/pointer resources, and a cached frame.
Any pending background frame updates only that client's cache. The client
then sleeps without rendering until its toplevel is activated again. Focus changes present the cached frame immediately, then later updates
continue normally.

When focus changes, the old client's keyboard/pointer leave events are sent,
the new client gets enter events, and held keyboard keys are suppressed across
the transition until released. Both Super keys are global launcher shortcuts.
The client tracks left and right Shift and Ctrl independently, keeping each modifier active until both keys are released. It clears modifier state on keyboard focus changes.

The compositor draws a small software cursor over the selected cached frame,
restoring only the old cursor rectangle and drawing the new one.
It owns the framebuffer and evdev devices. Apps receive events through Wayland;
they do not read the device files themselves in this mode.

## Launch catalog and control endpoints

[hatos-apps](../crates/hatos-apps/src/lib.rs) defines the six allowed IDs, names,
and descriptions, and [desktop.rs](../crates/hatos-apps/src/desktop.rs) discovers
visible `.desktop` entries from `$XDG_DATA_HOME/applications` and
`$XDG_DATA_DIRS/applications` (built-in entries in `config/applications/` are
staged into `/usr/share/applications/` and `hatos-*.svg` icons into
`/usr/share/icons/hicolor/scalable/apps/`, with `hicolor` icon theme fallback).
Launcher requests are app IDs, not shell commands or paths.
The compositor resolves them through the catalog before launching. `launcher`
is an internal return target, not a normal tile.

| Guest path | Contract |
| --- | --- |
| `$XDG_RUNTIME_DIR/wayland-0` (`/run/user/0/wayland-0`) | Wayland display socket |
| `$XDG_RUNTIME_DIR/launch` (`/run/user/0/launch`) | Private Unix datagram endpoint; one allowed ID per request |
| `$XDG_RUNTIME_DIR/running` (`/run/user/0/running`) | Atomic status snapshot: `APP_ID PID` per line |
| `$XDG_RUNTIME_DIR/accessibility` (`/run/user/0/accessibility`) | Atomic visual accessibility preferences (`theme`, `text_scale`, `reduced_motion`) |
| `$XDG_RUNTIME_DIR/focus` (`/run/user/0/focus`) | Active app PID and logical focus rectangle for compositor panning |

The runtime directory has mode 0700. There is no per-app authentication or
privilege boundary beyond this trusted-guest POC; the control endpoint and PID
association are not a desktop security model. Invalid IDs are rejected and
cannot request arbitrary executable paths.

The compositor writes a new status snapshot when apps start or exit. The
launcher refreshes its badges on its one-second timer. A successful request may
briefly say `Opening ...` while a new client connects and draws its first frame.
The old foreground remains visible until that frame is ready. Existing ready
apps are focused directly.

## Lifecycle and failures

The compositor retains child handles and reaps app exits. An exited app loses
its cached state; a later tile click launches a fresh process. If the foreground
app exits, focus returns to the launcher. If the launcher exits, it is restarted; if the respawn fails, the compositor logs `APP REJECT` once and retries about once a second. When an app cannot be started, the compositor writes its id to `$XDG_RUNTIME_DIR/rejected` (`/run/user/0/rejected`) and the launcher status line reads "Could not open <id>" until a later launch succeeds.
Ordinary compositor error cleanup stops its owned app processes. PID 1 manages
`compositor.service`, cleans up its process group, and restarts it within its
configured start limit. It also reaps adopted children. See
[service lifecycle](services.md).

There is no user-facing close/task-manager control yet. Return to Applications
to switch apps, or close QEMU to stop the VM. The catalog bounds the number of
normal app instances. `/run` is now a 64 MiB tmpfs so the launcher plus six
1.5 MiB native client buffers fit; background apps also consume ordinary guest RAM.
See [telemetry](telemetry.md).

## Adding an app

For another built-in role, update the shared catalog, add an SVG icon, implement
the role in the Iced view and Rust app module. Grid rows and keyboard bounds
follow the catalog size. The current layout is intentionally fixed to
six apps in two columns.

For a separately compiled executable, follow [creating crates](creating-crates.md),
package it into the initramfs, and extend the allowlisted launch metadata and
spawn implementation. The current spawn function always launches `hatos-ui`;
adding a crate or copying a binary does not automatically register an app.
Keep one fullscreen surface and the supported Wayland formats until the
compositor protocol contract is extended and tested.

## Verify the POC

```sh
just smoke-launcher
```

The test uses actual QEMU USB tablet clicks and wheel events, not direct widget
callback calls. It launches every role, switches with Super, checks the Apps
control, verifies distinct PIDs and one launch per app, and compares the Notes
editor before and after switching. It also checks that background Notes does
not receive keys sent to Monitor.

See [testing](testing.md) for logs and screenshots, and
[troubleshooting](troubleshooting.md) for host key grabs or input failures.

The launcher status reports the number of applications in the catalog and the
number of running entries other than the launcher.


## Hat Rack packages

On a base publishing an app API level, the launcher reads Wayland
registrations from the effective Hat Rack generation when it refreshes the
application list. The compositor resolves the requested ID and starts the
registered executable using its normal Wayland session. Package instances are
tracked by payload digest so an upgrade can open the new version while the old
process remains running. See the [Hat Rack format and commands](hat-rack-format.md).
Packaged GUI rendering in the x86-64 guest is still under verification.
