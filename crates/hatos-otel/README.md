# hatos-otel

OpenTelemetry latency export for HATOS guest processes (compositor, UI).

- Export is **off** unless the kernel command line contains `hatos.otel=IP:PORT`.
  Disabled means no thread is started and every call is a no-op.
- Keys: `hatos.otel=IP:PORT`, `hatos.run=interactive|smoke|bench`,
  `hatos.board=qemu|pi3`, `hatos.kernel=rust|linux`, `hatos.instance=NAME`
  (1-32 of `a-z0-9-`; otherwise `unnamed` with one warning).
- `COMMIT` is the build's git description (`HATOS_BUILD_COMMIT`).
- Uses the OpenTelemetry Rust crates (Apache-2.0).
- No typed characters, note text or file names ever enter a span or label.

## Development

From the repository root, run `cargo nextest run --locked -p hatos-otel`. The [telemetry guide](../../docs/telemetry.md) explains guest configuration, the host gateway, and end-to-end checks. Host unit tests do not demonstrate delivery to an OpenObserve instance.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
