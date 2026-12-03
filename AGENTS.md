# Project instructions

## Intent

HATOS is a Linux-based system whose userspace applications and services are
written in Rust, starting at PID 1. Open-source crates and statically linked
native libraries (including musl) are acceptable. Linux remains the kernel;
keep its upstream submodule unchanged unless a kernel source change is necessary.

The current goal is a custom Rust Wayland compositor running a multi-app Slint launcher and GUI
on the QEMU Raspberry Pi 3 B framebuffer. The first direct-framebuffer Slint
proof of concept is the baseline. Keep UI, application logic, Wayland protocol
handling, and Linux display/input access separate. This is a small compositor,
not a full desktop environment. Physical Raspberry Pi deployment follows QEMU.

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

## Vendored and modified upstream code

When an upstream project must be copied into this repository so HATOS can
customize it (for example to remove C dependencies), follow this pattern:

- Give the vendored package a new HATOS name. Never ship a modified copy under
  the upstream name, crate name, or binary name.
- Keep upstream's license text and copyright notices, and add the license to
  `config/licenses/` when the binary ships in the guest.
- Link and name the original project, its version or commit, and its license in
  the package's `Cargo.toml` description, the crate-level docs or top-of-file
  comments, and the package `README.md`.
- Mark every change from upstream. Keep a `HATOS-CHANGES.md` in the package that
  lists each modification and why, and comment modified code with `HATOS:`.
- Document the package in the top-level README, `docs/`, and the licenses/credits
  section, saying plainly that it is based on upstream but modified.
- Keep the diff from upstream small so upstream updates can be merged.

## Development

- Use a Cargo workspace with Rust Edition 2024 and shared package/lint settings.
- Build the guest for aarch64-unknown-linux-musl; keep kernel outputs under build/.
- Expose reproducible build and verification commands through just.
- Run Rust checks and the appropriate QEMU boot/input checks after relevant changes.
- Keep Linux's source checkout clean; use config fragments and generated device trees.
- Commit completed changes once the relevant checks establish that the project
  is ready to build and run. Include affected documentation in that commit.

- Do not create or switch branches or worktrees without the user's direction. Commit verified changes on the current branch; if you start in a worktree or branch, stay there.

## Pull request workflow

`main` is protected by a repository ruleset. Nothing is pushed to `main` directly.

- Work lands through a pull request from a branch. Push the branch and open the
  pull request only when the user asks; never merge one unless the user asks.
- The ruleset requires a pull request (no approving review is required) and these
  status checks to pass before it merges: the CI `check` job (`just check`), the
  SonarCloud `scan` job, the `SonarCloud Code Analysis` quality gate, and the
  `CodeRabbit` check. It also blocks force pushes and deletion of `main`, and has no
  bypass actors. The `scan` job is skipped on fork pull requests, so a passing
  check there does not prove it ran. Run `just check` and the relevant smoke
  recipes locally first; see [docs/testing.md](docs/testing.md).
- The SonarCloud gate judges each pull request's own new lines: at least 80%
  coverage, at most 3% duplication, A ratings for reliability, security and
  maintainability, and every security hotspot reviewed. Add tests with the code.
  Suppress a finding only by rule and file in `sonar-project.properties`, with a
  comment saying why.
- Record known limits and deferred work as GitHub issues (labels `limitation`,
  `testing`, `hgit`, `hatosctl`), and keep the README "Limits" text in step.
