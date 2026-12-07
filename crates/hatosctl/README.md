# hatosctl

The HATOS command-line client for local service control, journal queries, and power management. It also includes a `play` command for H.264 video and PCM audio on supported guest hardware.

Inside a running guest, `/bin/hatosctl status` queries the system manager and `/bin/hatosctl logs [UNIT] [OPTIONS]` reads its journal. Service requests use the shared [hatos-service](../hatos-service/README.md) protocol; a queued change may require a later status query to confirm completion.

See the [services guide](../../docs/services.md) for commands and journal options and the [project README](../../README.md) for media examples and hardware limitations.

## Test

From the repository root, run `cargo test -p hatosctl`. These host tests do not replace a running guest or physical media playback checks.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
