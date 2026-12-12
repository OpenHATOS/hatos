# Contributing to HATOS

Thank you for helping. HATOS is a small Linux system with Rust userspace,
so changes stay small, tested, and documented. Please read the
[code of conduct](CODE_OF_CONDUCT.md) first.

## Set up

1. Install Rust with [rustup](https://rustup.rs). `rust-toolchain.toml` pins
   Rust 1.100.0 and the `aarch64-unknown-linux-musl` target.
2. Install the host tools (Fedora):

   ```sh
   sudo dnf install just make gcc clang openssh-clients \
     gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu \
     flex bison bc dtc qemu-system-aarch64 python3
   ```

3. Install nextest and cargo-deny for `just check`:

   ```sh
   cargo install cargo-nextest --locked
   cargo install cargo-deny --locked
   ```

4. Clone with the kernel submodule:

   ```sh
   git clone --recurse-submodules https://github.com/kerryhatcher/hatos.git
   cd hatos
   ```

## Build and test

| Command | Purpose |
| --- | --- |
| `just build` | Build apps, initramfs, kernel, and device trees |
| `just check` | Formatting, clippy, tests, rustdoc, and dependency licence checks |
| `just check-licenses` | Check dependency licences and GPL fixtures |
| `just smoke` | Headless boot, CPUs, and memory |
| `just smoke-wayland` | Wayland rendering and keyboard input |
| `just smoke-launcher` | Launcher clicks, Super key, retained app state |
| `just smoke-services` | Verify service lifecycle and target switching |
| `just smoke-ssh` | SSH login, exec, PTY, and TCP/UDP |
| `just gui` | Build and open the graphical VM |

CI runs `just check` on every pull request, so run it locally first. Also run the smoke test that
matches your change. For dependency or Python script changes, run `just snyk` after `snyk auth`.
The required checks are `check`, `scan`, `snyk`, `SonarCloud Code Analysis` and
`CodeRabbit`. The Aikido checks (`Aikido Security: check code` and `Aikido Security: Deep
Review`) and the `qemu-smoke` job are advisory. See [docs/testing.md](docs/testing.md).

## Code rules

- Use the Cargo workspace with Rust Edition 2024 and the shared lints.
- `unsafe_code` is denied. Every `unsafe` block needs a `SAFETY` comment.
- Keep UI, app logic, Wayland protocol, and Linux display/input access
  in separate layers.
- Build guest code for `aarch64-unknown-linux-musl`. Keep kernel output
  under `build/`.
- Keep the `linux/` submodule unchanged. Use config fragments and
  generated device trees instead.
- New HATOS crates must set `publish = false`; cargo-deny exempts these private
  crates from dependency licence checks. The allow-list in [deny.toml](deny.toml)
  permits GPLv2, MIT, Apache, BSD and other listed licences, and excludes the
  GPLv3 family by owner policy. Open-source crates and static native libraries are fine
  when they satisfy this policy.

## Documentation goes with code

Update `README.md` and every affected page in [docs/](docs/README.md) in the
same pull request when code, commands, interfaces, dependencies, or
behavior change. Describe what you tested separately from what is planned.
Remove stale instructions. Check that documented commands still work.

Review the [GitHub Wiki](https://github.com/kerryhatcher/hatos/wiki) during
development and record affected pages in the pull request. Publish and verify
the updates after the pull request merges into `main`. Follow the
[wiki workflow](docs/development.md#live-github-wiki).

## Pull requests

1. Open an issue first for large changes.
2. Branch from `main`. Keep each pull request focused.
3. Make sure `just check` and the relevant smoke tests pass.
4. Describe what changed, why, and how you tested it.
5. Expect review comments. Small follow-up commits are fine.

`main` is protected by a repository ruleset: changes arrive only through a pull
request (no approving review is required), and it cannot merge until the CI `check`
job, the SonarCloud `scan` job, the Snyk `snyk` job, the `SonarCloud Code Analysis`
quality-gate check and the `CodeRabbit` check have passed. The Aikido checks are
advisory and do not block a merge. The `scan`
and `snyk` jobs are skipped on pull requests from forks, so a passing check there does not
prove it ran. The SonarCloud gate looks at
the lines your pull request adds, so include tests: at least 80% new-code coverage, at most
3% duplication, A ratings for reliability, security and maintainability, and every security
hotspot reviewed.

## Find something to work on

Browse the [open issues](https://github.com/kerryhatcher/hatos/issues).
The "Limits" section of the [README](README.md) lists known gaps,
such as key repeat, international layouts, and physical-board support.
