# Project instructions

## Intent

HATOS is a Linux-based system whose userspace applications and services are
written in Rust, starting at PID 1. Open-source crates and statically linked
native libraries (including musl) are acceptable. Linux remains the kernel;
keep its upstream submodule unchanged unless a kernel source change is necessary.

The immediate goal is a Slint GUI proof of concept running directly on the
QEMU Raspberry Pi 3 B framebuffer, without Wayland, X11, or a desktop environment.
A later phase will introduce a custom Rust Wayland compositor. Keep the UI,
application logic, and platform backend separate to support that transition.
Physical Raspberry Pi 3 B deployment follows the QEMU proof of concept.

## Documentation must accompany code

Always keep README.md and all other affected documentation updated whenever
code, configuration, commands, interfaces, dependencies, or behavior change.
Make documentation changes in the same task and commit as the code changes.
Describe the actual tested implementation separately from planned capabilities;
remove stale instructions and document material limitations. Before finishing,
check that documented build, test, and launch commands match the implementation.

## Development

- Use a Cargo workspace with Rust Edition 2024 and shared package/lint settings.
- Build the guest for aarch64-unknown-linux-musl; keep kernel outputs under build/.
- Expose reproducible build and verification commands through just.
- Run Rust checks and the appropriate QEMU boot/input checks after relevant changes.
- Keep Linux's source checkout clean; use config fragments and generated device trees.
- Commit completed changes once the relevant checks establish that the project
  is ready to build and run. Include affected documentation in that commit.
