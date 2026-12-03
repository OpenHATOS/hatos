# Getting started

[Wiki home](README.md) · Next: [User guide](user-guide.md)

## What you need

The documented workstation is Fedora x86-64 with a graphical session. QEMU
emulates an ARM64 Raspberry Pi 3 B with four CPU cores and 1 GiB RAM. The build
uses a cross-compiler; the guest does not run x86-64 binaries. A first build
needs network access to obtain Rust components, crates, and the Linux submodule.
Allow several GiB of free space for the kernel checkout and build artifacts.

There is no installable disk image, package manager, or downloadable release
bundle in this workflow. You build the kernel and embedded userspace together.
See [kernel and image build](kernel-build.md).

## Prepare Fedora

Install these host packages:

```sh
sudo dnf install just make gcc clang openssh-clients \
  gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu \
  flex bison bc dtc qemu-system-aarch64 python3 \
  sqlite sqlite-devel pkgconf-pkg-config openssl
```

Install Rust using rustup if it is not already available. Follow the
[official installation instructions](https://www.rust-lang.org/tools/install).
The repository's [rust-toolchain.toml](../rust-toolchain.toml) selects Rust
1.100.0, rustfmt, Clippy, and the `aarch64-unknown-linux-musl` target. Running
Cargo from the checkout lets rustup obtain those components.

Check your host tools:

```sh
just --version
rustup --version
aarch64-linux-gnu-gcc --version
qemu-system-aarch64 -machine help | rg raspi3b
fdtput --version
python3 --version
```

The `rg` check uses ripgrep; if it is not installed, inspect
`qemu-system-aarch64 -machine help` directly. You should find a `raspi3b` entry.
The GTK display backend is needed for the interactive GUI; inspect available
backends with `qemu-system-aarch64 -display help`.

The guest build caches a pinned, checksum-verified Zig toolchain under
`build/toolchains/` on Linux x86-64 and ARM64. Zig provides the target musl
headers for FFF's vendored C dependencies. The first build downloads the
toolchain from ziglang.org. To skip the download, set `HATOS_ZIG` to the
absolute path of an existing Zig executable.

## Obtain the source

```sh
git clone --recurse-submodules https://github.com/kerryhatcher/hatos.git
cd hatos
git submodule status
```

For a clone made without `--recurse-submodules`:

```sh
git submodule update --init --recursive
```

The Linux submodule is pinned to v7.3.7. Use that pin for reproducible work;
do not switch it to a moving upstream branch. See [kernel updates](kernel-build.md).

## Build and open the GUI

From the repository root on the **host**:

```sh
just gui
```

This compiles the Rust workspace for ARM64, embeds the applications in an
initramfs, builds Linux and device trees, and opens a QEMU window. The window
continues running after the command returns. You should see the scrollable Applications grid. Click Console, type `help`,
and press Enter. Press Super/Windows (or click Apps) to return and launch another
app. See the [launcher guide](launcher.md).

If your workstation needs a different GTK backend, try:

```sh
GDK_BACKEND=x11 just gui
```

To build without opening a window, use `just build`. To start the existing
build without rebuilding, use `just boot-gui`. Either GUI launch recipe
replaces this checkout’s running GUI VM.

## Headless mode and verification

```sh
just run
```

This starts the text shell through the host terminal. Exit QEMU with **Ctrl+A,
then X**. This chord belongs to the headless QEMU terminal, not the graphical
application.

Run automated checks separately:

```sh
just check
just smoke
just smoke-wayland
just smoke-launcher
just smoke-ssh
just smoke-services
```

See [testing](testing.md) for what these prove and where their logs go.
For build errors or a blank display, use [troubleshooting](troubleshooting.md).

## Update an existing checkout

Commit or otherwise preserve your local changes before incorporating upstream
work. Then update the parent repository and its pinned kernel:

```sh
git pull --ff-only
git submodule update --init --recursive
just build
```

A new kernel or userspace executable does not replace code in an already-running
VM. Run `just boot-gui` to replace a GUI VM with the rebuilt image. For a
headless VM, stop it and run `just boot`.

Related: [command reference](commands.md) · [development workflow](development.md)

## Connect over SSH

With the new VM running, use `just ssh` in another host terminal. See
[networking and SSH](networking-ssh.md) for keys and port configuration.

The GUI and console are separate services managed by Rust PID 1. Use
`/bin/hatosctl status` inside the guest. See [services and targets](services.md).
