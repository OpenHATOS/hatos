# hatos-sshd

The HATOS SSH server provides public-key authentication and supports command execution and PTY sessions. It uses the HATOS SSH library and runs as a managed guest service.

`hatos-sshd --keygen DIRECTORY` generates key material in the specified directory. Normal server startup, authorized keys, networking, and provisioning are described in the [services guide](../../docs/services.md) and [project README](../../README.md). Consult the README's limits before relying on large output streams under QEMU.

## Test

From the repository root, run `cargo test -p hatos-sshd`. The [testing guide](../../docs/testing.md) describes the SSH smoke test; host tests do not establish guest network or hardware behavior.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
