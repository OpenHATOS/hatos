# hatos-syslog

Shared TLS configuration and octet-counted syslog framing for HATOS log transport. It supplies helpers used by the guest and collector rather than running a daemon itself.

The TLS helpers load a CA and role-specific certificate and private key from a directory and use the pure-Rust `rustls-rustcrypto` provider. The server configuration requires client authentication. Framing follows RFC 5425, with a maximum frame size of 8192 bytes. The library also formats and recognizes the per-boot hostname used in syslog messages.

## Test

From the repository root, run `cargo test -p hatos-syslog`. See the [architecture guide](../../docs/architecture.md) and [project README](../../README.md) for the surrounding logging system.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
