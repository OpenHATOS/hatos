# hatos-ui

The Iced launcher and guest applications for HATOS. The same binary serves the launcher and individual app roles, rendering in software with tiny-skia and communicating with the [Wayland compositor](../hatos-compositor/README.md).

The built-in [application catalog](../hatos-apps/README.md) includes Console, System Monitor, Notes, Uptime Clock, Files, and About HATOS. App processes and display/input ownership are managed by the compositor; telemetry readings come from [hatos-telemetry](../hatos-telemetry/README.md).

## Build and verify

From the repository root:

```sh
cargo nextest run --locked -p hatos-ui
just gui
```

The first command exercises host tests; `just gui` builds and starts the graphical guest in QEMU. `just ui-snapshots` exports optional frames for visual inspection. See [testing](../../docs/testing.md) for GUI smoke checks and the [project README](../../README.md#limits) for display limitations.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
