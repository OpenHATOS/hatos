# hatos-pe

A safe Rust PE32+ parser and unwind metadata decoder for the HATOS Windows compatibility work. It supports x86-64 and ARM64 image metadata and forbids unsafe code.

`PeImage` parses and validates images and exposes structures for sections, imports, exports, relocations, TLS, and runtime functions. The crate also decodes unwind information and can build stub PE images. Parsing an image does not execute it; the loader and compatibility runtime live in `hatos-win32`.

## Test

From the repository root, run `cargo test -p hatos-pe`. See [Windows compatibility](../../docs/wincompat.md) for the project's supported scope and current limitations.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
