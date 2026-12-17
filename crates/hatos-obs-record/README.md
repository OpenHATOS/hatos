# hatos-obs-record

`no_std`, dependency-free codec for `HATOS1` observability records: one header line
`HATOS1 kind=<kind> sev=<sev> cpu=<n> pid=<n> tid=<n> t=<mono_ns> comm=<comm>` and
body lines, with non-printable bytes written as `\xNN` and at most 1200 bytes per
record (a cut record ends with `\n...truncated\n`).

- `encode` never allocates; the Rust kernels use it (through the re-export
  `kernel_core::obs::record`) for the panic record, the event ring and panic datagrams.
- `decode` and `DecodedRecord` need the `alloc` feature (default). The host telemetry
  gateway (`hatos-otel-gateway`) uses them to decode panic datagrams.

Licensed MIT OR Apache-2.0 (the userland workspace licence) so host tools can link it
without linking the GPL-2.0-or-later `kernel-core`. Tests: `cargo test -p hatos-obs-record`.
