# Creating crates for HATOS

[Wiki home](README.md) · Prerequisites: [setup](getting-started.md), [development workflow](development.md)

## Three distinct integration steps

A new crate can participate at three levels:

1. **Workspace membership:** Cargo builds it because its directory matches `crates/*`.
2. **Guest packaging:** the initramfs manifest explicitly installs its executable.
3. **Startup:** existing Rust code explicitly launches or calls it.

These are separate. `cargo new` does not add a binary to `/bin` in the VM, and
putting a file in `/bin` does not start a service. There is no plugin discovery
or service-registration mechanism yet. See [architecture](architecture.md).

## Tutorial: a small guest command

Run these examples on the **host**, from the repository root. `hatos-hello` is
an example name; the crate is not included in the default checkout.

Create it without a nested Git repository:

```sh
cargo new --bin --vcs none crates/hatos-hello
```

Replace `crates/hatos-hello/Cargo.toml` with:

```toml
[package]
name = "hatos-hello"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
license.workspace = true
repository.workspace = true
description = "Example HATOS guest command"
publish = false

[lints]
workspace = true
```

The `publish = false` setting is required for new HATOS-owned crates and exempts
them from the dependency licence gate. The root's wildcard membership discovers this directory. Confirm it with
`cargo metadata --no-deps --format-version 1`; do not add a second `[workspace]`
table to the new crate.

Use this `src/main.rs`:

```rust
fn main() {
    println!("Hello from HATOS!");
}
```

Run the native version first, then cross-compile:

```sh
cargo run -p hatos-hello
cargo build --locked --release --target aarch64-unknown-linux-musl -p hatos-hello
```

The first Cargo invocation may update Cargo.lock to register the new workspace
package. Review and commit that lockfile update. Subsequent `--locked` builds
must succeed. The guest artifact is:

```text
target/aarch64-unknown-linux-musl/release/hatos-hello
```

### Put the command in the image

Edit the generated-manifest heredoc in
[scripts/build-qemu.sh](../scripts/build-qemu.sh), adding this line beside the
other `/bin` entries:

```text
file /bin/hatos-hello $root/target/aarch64-unknown-linux-musl/release/hatos-hello 755 0 0
```

This line belongs in the script's heredoc. `$root` expands when the build script
runs. Do not paste it into the guest shell, and do not edit only
`build/initramfs.list`: that generated file is overwritten on every build.

The script already runs Cargo with `--workspace`, so an ordinary single-binary
crate needs no extra build command. If you add several binary targets or require
Cargo features, explicitly verify which artifacts the script produces before
referencing them in the manifest.

Build and boot:

```sh
just build
just boot-gui
```

Close an older GUI VM before launching the rebuilt one. In the **guest** input
field, run:

```text
ls /bin
/bin/hatos-hello
```

Expected output includes `Hello from HATOS!`. This is the point at which you
have verified installation and execution in the guest, not merely compilation.

For a deterministic future check, extend the QEMU smoke test to invoke the
new command and assert its response. See [testing](testing.md).

## Tutorial: a reusable library

Use a library when another Rust component needs parsing, data collection, or
policy without introducing another process:

```sh
cargo new --lib --vcs none crates/hatos-example-core
```

Use the same inherited manifest settings, with an appropriate package name and
description. A library needs no initramfs entry. Reference it from another crate:

```toml
[dependencies]
hatos-example-core = { path = "../hatos-example-core" }
```

Run `cargo check -p hatos-example-core` without `--locked` so `Cargo.lock` records the
new package and this dependency. Review and commit that update before you run the
`--locked` commands below.

Keep the public API small. For example:

```rust
/// Format a label shared by guest applications.
#[must_use]
pub fn greeting(name: &str) -> String {
    format!("Hello, {name}!")
}

#[cfg(test)]
mod tests {
    use super::greeting;

    #[test]
    fn preserves_the_requested_name() {
        assert_eq!(greeting("HATOS"), "Hello, HATOS!");
    }
}
```

Use `cargo nextest run --locked -p hatos-example-core` for host logic tests. A caller
must still be cross-built and run in QEMU before claiming guest compatibility.
[hatos-telemetry](../crates/hatos-telemetry/src/lib.rs) is an existing example of
a library consumed by the UI.

## Adding startup behavior

Package the executable and add a declarative `.service` file under `config/units/`.
Add it to the appropriate target's `requires` list. Use one-shot completion,
simple exec readiness, or the Rust notify helper as appropriate. Follow the
[service tutorial](services.md#add-a-service) for the complete schema and lifecycle
rules. Adding an ordinary service does not require editing PID 1's Rust code.

The compositor separately starts and monitors the launcher and app processes.
Keep system services under PID 1 and app/session behavior in the compositor.

Never let a new application replace or exit PID 1 by accident. The normal
`/init` remains `hatos-init`.

## Adding a GUI application

The compositor supports one fullscreen surface per registered app process. The
launcher resumes one instance per app ID. Its current catalog lives in
`hatos-apps`; built-ins are roles of `hatos-ui`, not separate executable paths.

To add another built-in role, extend the shared catalog, supply its icon,
implement the Slint view and Rust behavior, and update grid row count/keyboard
bounds if the catalog grows. Run `just smoke-launcher` to verify focus and
retention. The current grid geometry assumes six entries in two columns.

To launch a separate executable crate graphically, first package it, then extend
the catalog/launch implementation to associate an allowed ID with that binary.
The compositor currently always spawns `/bin/hatos-ui` with `HATOS_APP_ID`.
A packaged binary alone is not a graphical launcher entry. It must implement
the supported Wayland contract and remain associated with its launched PID.
Arbitrary desktop Wayland applications are not automatically compatible.

Follow [GUI and Wayland development](gui-wayland.md) for renderer features,
fonts, protocol requirements, and input limits. Keep device access in the
compositor. Read [the launcher guide](launcher.md) for process lifecycle and
control endpoints.

## Complete the contribution

Run the checks relevant to your crate, rebuild and exercise the guest integration,
update [the architecture map](architecture.md) and applicable user documentation,
then commit the source, manifest, Cargo.lock, packaging changes, and docs together.
Keep generated `target/` and `build/` files out of Git. See [development workflow](development.md).
