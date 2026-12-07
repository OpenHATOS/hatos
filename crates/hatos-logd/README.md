# hatos-logd

The host-side HATOS log collector. It receives authenticated syslog over TLS, stores records in SQLite with full-text search, and maintains compressed archives. It can also forward logs to OpenObserve.

The transport and certificate helpers are shared with [hatos-syslog](../hatos-syslog/README.md). This collector runs on the development host; it is separate from the guest's service manager and journal. See the [architecture guide](../../docs/architecture.md) for the logging path and the [testing guide](../../docs/testing.md) for integration checks.

## Test

From the repository root, run `cargo test -p hatos-logd`. A complete deployment also needs the collector configuration and TLS identities described in the project documentation.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
