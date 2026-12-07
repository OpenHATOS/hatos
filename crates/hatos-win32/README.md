# hatos-win32

A host-first Windows compatibility runtime and the `hatos-win` runner for x86-64 PE executables. It includes a PE loader, Windows API and CRT shims, process structures, and exception handling; it can use [hatos-winsrv](../hatos-winsrv/README.md) for shared objects and registry state.

This is an incomplete compatibility implementation, not a general Windows environment. The [Windows compatibility guide](../../docs/wincompat.md) documents tested examples, build commands, missing GUI support, and the remaining HATOS kernel dependencies.

## Test

From the repository root, run `cargo nextest run --locked -p hatos-win32`. Nextest isolates tests in separate processes. On the reviewed host, `cargo test -p hatos-win32` failed the environment-variable assertion in `tests_extra::kernel32_file_heap_tls_sync_time_and_strings` even with one test thread. Consult the compatibility guide for integration testing and platform requirements.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
