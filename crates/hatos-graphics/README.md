# hatos-graphics

Shared fixed-display damage geometry and event waiting for HATOS graphics code.

## What it provides

- `Rect::clip` clips a signed wire-protocol rectangle to the 1024 × 768 display and rejects empty or off-screen results.
- `Rect::union` and `Rect::intersects` combine and compare rectangles.
- `wait_for_input` uses `poll` to wait for borrowed file descriptors or a timeout; it does not close those descriptors. Interrupted waits return successfully.
- Display constants describe a 1024 × 768 framebuffer with a two-byte pixel stride.

The dimensions are fixed in this crate; they are not a general display discovery API. `Rect` has public fields, so callers constructing it directly must maintain valid geometry.

## Development

From the repository root, run `cargo test -p hatos-graphics`. Tests cover clipping, rectangle operations, and waits using Unix sockets. See the [project README](../../README.md) for workspace and guest build instructions.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
