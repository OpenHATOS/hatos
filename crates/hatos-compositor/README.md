# hatos-compositor

The fullscreen Wayland compositor and graphical-session supervisor for HATOS. It owns display and input access, starts the launcher and allowed application processes, manages focus, and presents their surfaces to the framebuffer.

The shared [application catalog](../hatos-apps/README.md) defines launchable IDs; [hatos-ui](../hatos-ui/README.md) implements the launcher and application views. Clients communicate over the compositor's Wayland socket using shared-memory buffers. Super returns focus to the launcher. This is a purpose-built session, not a general desktop compositor: its current display is a single 1024 × 768 RGB565 framebuffer with one fullscreen surface per app.

## Build and verify

From the repository root:

```sh
cargo nextest run --locked -p hatos-compositor
just gui
```

`just gui` builds and runs the complete guest in QEMU; host tests alone do not validate framebuffer and input hardware. The [architecture](../../docs/architecture.md) and [testing](../../docs/testing.md) guides describe the protocol, session, and smoke tests. See the [project limits](../../README.md#limits) for current constraints.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
