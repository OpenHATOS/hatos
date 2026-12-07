# hatos-console

The HATOS text-console session entry point. It restores `/dev/tty1` to text mode and translated keyboard input, then replaces itself with `/bin/hatos-shell`. If console setup or the shell exec fails, it reports an error and exits unsuccessfully.

This is a guest session component, not a terminal emulator or service manager. Startup policy is configured in [config/units](../../config/units); see the [architecture guide](../../docs/architecture.md).

## Test

From the repository root, run `cargo test -p hatos-console`. Console mode changes need a suitable guest virtual terminal; see the [testing guide](../../docs/testing.md) for system-level checks.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
