# hatos-service

Shared service definitions and local control types for the HATOS system manager. The model is inspired by systemd but does not claim configuration compatibility.

The library loads and validates units, defines control requests, status responses and journal pages, and provides `ready()` for daemon readiness. When `HATOS_NOTIFY_SOCKET` is set, `ready()` sends `READY=1` to that Unix datagram socket; without the variable it is a no-op. A control request queues a state change, so clients should inspect status for completion.

Service policy belongs in [config/units](../../config/units); PID 1 and the client are implemented by `hatos-init` and `hatosctl` respectively. See the [architecture guide](../../docs/architecture.md) for their roles.

## Test

From the repository root, run `cargo test -p hatos-service`. See the [project README](../../README.md) for system builds and testing.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
