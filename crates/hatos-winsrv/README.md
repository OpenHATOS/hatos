# hatos-winsrv

The server component of the HATOS Windows compatibility work. It manages handles and synchronization objects and provides a hierarchical registry through in-process calls or framed Unix-socket IPC.

The `hatos-winsrv` binary listens on `/tmp/hatos-winsrv.sock` by default; use `--socket PATH` to choose another socket. The [Windows compatibility guide](../../docs/wincompat.md) describes its relationship with the `hatos-win` runtime and the implementation's current limits.

## Test

From the repository root, run `cargo test -p hatos-winsrv`. The crate forbids unsafe Rust; tests of its server do not imply that arbitrary Windows programs are supported.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
