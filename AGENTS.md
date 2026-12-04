# Project instructions

## Intent

HATOS is a Raspberry Pi 3 B operating system written in Rust from the bare-metal
AArch64 Linux-ABI kernel (`kernel/`) up through PID 1, system services, a custom
Wayland compositor, and a multi-app Slint GUI. Open-source crates and statically
linked native libraries (including musl) are acceptable. The bare-metal Rust
kernel is the default (`HATOS_KERNEL=rust`); the pinned upstream Linux submodule
(`linux/`) remains clean and ready to swap back in at any time via
`HATOS_KERNEL=linux` or the `just *-linux` recipes.

The core runtime targets both QEMU `raspi3b` and physical Raspberry Pi 3 Model B
Rev 1.2 hardware. Keep UI, application logic, Wayland protocol handling, and
display/input access separate. This is a small purpose-built OS and compositor,
not a full desktop environment.

Keep PID 1 focused on core mounts and system service/target management. Put
ordinary startup policy in `config/units/`, GUI/session policy in the compositor
and session crates, and use readiness notifications for daemon dependencies.

## Documentation must accompany code

Always keep README.md and all other affected documentation updated whenever
code, configuration, commands, interfaces, dependencies, or behavior change.
Make documentation changes in the same task and commit as the code changes.
Describe the actual tested implementation separately from planned capabilities;
remove stale instructions and document material limitations. Before finishing,
check that documented build, test, and launch commands match the implementation.

## Worklog (append-only engineering journal)

Keep [worklog.md](worklog.md) updated as we go with discoveries, hardware/QEMU
bugs, root causes, actions taken, measurements, and ideas (it serves as raw
material for a future blog series).

- **Strictly append-only:** Never rewrite, edit, or delete prior entries in
  `worklog.md`. If new evidence contradicts or refines an earlier note, append a
  new dated entry explaining the correction and referencing the earlier entry.
- Append new entries alongside code/hardware milestones and include `worklog.md`
  in the corresponding commit.

## Development

- Use Cargo workspaces with Rust Edition 2024 and shared package/lint settings
  (`Cargo.toml` for userspace, `kernel/Cargo.toml` for the bare-metal kernel).
- Build guest userspace for `aarch64-unknown-linux-musl` and the default kernel
  for `aarch64-unknown-none-softfloat`; keep build outputs under `build/`.
- Expose reproducible build and verification commands through `just` (defaulting
  to the Rust kernel, with `HATOS_KERNEL=linux` / `just *-linux` for the Linux
  fallback).
- Run `just check` (userspace + kernel checks) and the appropriate QEMU or
  physical Pi 3 B verification checks after relevant changes.
- Keep the `linux/` submodule checkout clean; use config fragments and generated
  device trees for the Linux fallback path.
- Commit completed changes once the relevant checks establish that the project
  is ready to build and run. Include affected documentation in that commit.

- Stay on main and commit verified changes there until the user requests otherwise.
