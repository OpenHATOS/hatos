# hatos-telemetry

Guest-side sampling and interpretation of thermal, CPU, memory, and runtime-filesystem measurements for HATOS applications.

A `Reading` carries display text, a normalized fraction, and an availability flag. Missing measurements are represented as unavailable rather than being presented as zero. CPU utilization is derived from changes between samples. This library reads guest interfaces; it is not a host monitoring agent.

## Test

From the repository root, run `cargo test -p hatos-telemetry`. See the [architecture guide](../../docs/architecture.md) for its place in the graphical session and the [project README](../../README.md) for full-system testing.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
