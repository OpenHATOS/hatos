# Development workflow

[Documentation home](README.md) · [Architecture](architecture.md) · [Creating crates](creating-crates.md)

## Repository conventions

Read [AGENTS.md](../AGENTS.md) before changing the project. Work on a topic branch. Make changes concrete, verify that they build and
run, update affected documentation, and commit the completed work. Pushing is a
separate operation; local commits do not automatically publish to GitHub.

The root [Cargo.toml](../Cargo.toml) is a virtual workspace with `crates/*`
membership and resolver 3. Crates inherit version, Edition 2024, minimum Rust
version, license, repository URL, and lint configuration. Keep `Cargo.lock`
committed. Existing build and verification recipes use `--locked`. New
HATOS-owned crates must set `publish = false`.

Run `just check-licenses` to check dependencies against [deny.toml](../deny.toml);
it is also part of `just check` and requires `cargo-deny`. The allow-list covers
GPLv2, MIT, Apache, BSD, and other listed permissive or weak-copyleft licences.
The licence policy excludes the GPLv3 family. Cargo-deny exempts private
HATOS crates (`publish = false`).

The userspace workspace and the standalone firmware tools (`tools/`) are
`MIT OR Apache-2.0`; the kernel workspace (`kernel/Cargo.toml`) is
`GPL-2.0-or-later`. New userspace crates should inherit the workspace licence
(`license.workspace = true`) rather than set their own. Vendored forks keep
their upstream licence and say so in their `Cargo.toml`.

The release profile defaults to size optimization, LTO, one codegen unit, symbol
stripping, overflow checks, and abort-on-panic. The UI, compositor, and Iced tiny-skia
software renderer override optimization to level 3 for latency. A guest panic is not a recovery
strategy: report expected errors and preserve PID 1's ability to supervise.

## Spec Kit in worktrees

Git tracks the [constitution](../.specify/memory/constitution.md), [feature specs](../specs/),
shared scripts, templates, workflows, manifests and agent skills. These files come from
[GitHub Spec Kit](https://github.com/github/spec-kit) under its [MIT license](../.specify/LICENSE).
A fresh worktree needs no `specify init`. Install the CLI once per machine with
[uv](https://docs.astral.sh/uv/), using the repository pin. The recipes also use
Bash, Git, jq, Python 3 and just.

```sh
uv tool install "specify-cli==$(jq -r .speckit_version .specify/init-options.json)"
just speckit-check
```

Start a new agent session in the worktree to discover the skills. To create a feature,
use `/speckit-specify` in Claude or `$speckit-specify` in Codex. To resume an existing
feature, pass its directory name under `specs/`. For example, to resume Firefox and
check that its plan and tasks exist, run

```sh
just speckit-feature 001-firefox-on-hatos
.specify/scripts/bash/check-prerequisites.sh --json --require-tasks
```

Selection writes only the ignored `.specify/feature.json` in this checkout. It persists
across branch switches here. Leave `SPECIFY_FEATURE_DIRECTORY` and `SPECIFY_INIT_DIR`
unset when using the local selection. If an older worktree has untracked Spec Kit files,
back them up outside the checkout before pulling and compare local edits afterward.

Claude is the default integration. Keep its generated skills in `.claude/skills/`
and Codex's in `.agents/skills/`. Oh My Pi (`omp`) installs its commands in
`.omp/commands/` (invoke them with `speckit.<name>`). Their command syntax differs.
Do not install Antigravity (`agy`): Spec Kit does not declare it multi-install safe,
and it overwrites Codex's files in `.agents/skills/`. For each new
`hatos-*` skill, add a relative link from `.claude/skills/<name>` to
`../../.agents/skills/<name>`. Linking the entire directory would let the two
installers overwrite each other's files.

To upgrade, install a chosen CLI release with `uv tool install --force "specify-cli==VERSION"`
and run `just speckit-upgrade VERSION` in a clean topic worktree. Replace `VERSION`
with the same release number in both commands. Review the generated diff, including
the pin, license and manifests. Preserve the HATOS constitution and existing specs.
Run `just speckit-check` in a fresh worktree of the resulting commit before merging.
The regular `just check` tests file hashes, skill links and feature selection without
requiring the Specify CLI.

## Host and guest are different targets

`cargo nextest run` builds and tests native host code. The guest build targets
`aarch64-unknown-linux-musl` and uses `aarch64-linux-gnu-gcc` as its linker.
The target is explicitly passed by the build script, not configured as Cargo's
universal default. Never run an ARM64 executable directly on the Fedora
x86-64 host and mistake an executable-format error for an application bug.

Static musl executables remove the need to package a guest dynamic loader and
shared libraries. Dependencies with native build scripts can still require
cross-compiled libraries and target-specific pkg-config configuration. Adding a
crate to Cargo.lock does not solve those cross-compilation requirements.
Prefer a small dependency set and confirm the ARM64 build early. The host-only
`hatos-logd` crate links against native SQLite with FTS5 and is excluded from
the ARM64 guest build. Host workspace checks need SQLite development files and
`pkg-config` (Fedora packages `sqlite-devel` and `pkgconf-pkg-config`).

The host-only `hatos-image` crate builds the SD image and shells out to the
host's `e2fsprogs` 1.47.x (`mke2fs`, `debugfs`, `e2fsck`, `tune2fs`); its tests
also call `mkfs.fat`/`fsck.fat` (`dosfstools`) and `mkswap` (`util-linux`).
Install `e2fsprogs` and `dosfstools` (CI installs them and logs `mke2fs -V` and
the package versions). `hatos-image` is excluded from the ARM64 guest build
(the guest builders specify which workspace packages to build); its dependency
`hatos-fsprobe` has no dependencies and is part of `just check-no-c`, as is `hatos-mount` (the guest fstab mounter; its tests use `mke2fs`/`debugfs` and write under `target/`). Its tests
write fixtures under `build/fixtures/`, never `/tmp` and never a block device.

## Work on the smallest relevant layer

| Change | Typical starting point |
| --- | --- |
| New command | `hatos-shell`, or a standalone packaged binary |
| Reusable Linux measurement | `hatos-telemetry` or another library crate |
| Launcher entries and app IDs | `hatos-apps`, UI roles, compositor launch handling |
| Layout or view properties | Iced view in `hatos-ui/src/ui/view.rs` and state transitions in `ui/state.rs` |
| Display/input transport | UI Wayland adapter and compositor |
| Add a service or change boot grouping | `config/units/`; [services guide](services.md) |
| System-manager policy or core mounts | `hatos-init` and `hatos-service` |
| Missing device or syscall | Rust kernel under `kernel/` (or `config/qemu-pi3.config` for the Linux fallback) |

See [GUI development](gui-wayland.md), [telemetry](telemetry.md), and
[kernel configuration](kernel-build.md) for the matching contracts.

## Normal edit loop

1. Inspect the relevant implementation and its tests.
2. Update the code and affected repository documentation. Review the live wiki and draft any affected updates with the pull request.
3. Run `cargo fmt` and `just check`.
4. Run the cross-build and the VM check appropriate to the change.
5. Inspect a rendered screenshot for GUI changes.
6. Review the diff, confirm the Linux checkout is clean, and commit on a topic branch, then open a pull request against `main` (direct pushes to `main` are blocked).

For a guest-facing change (default Rust kernel):

```sh
cargo fmt
cargo fmt --manifest-path kernel/Cargo.toml
just check
just build
just smoke
just smoke-gui
just smoke-hid
just smoke-ssh
just smoke-audio
just smoke-storage
just smoke-video
git diff --check
git status --short
```

To also cross-verify on the optional Linux fallback:

```sh
just smoke-linux
just smoke-wayland
just smoke-launcher
just smoke-ssh-linux
just smoke-services
```

Do not rerun every VM test for an ordinary documentation-only edit. Validate its
links, source references, commands, and examples instead. [Testing](testing.md)
explains evidence required at each layer.

## Live GitHub Wiki

Use the [HATOS GitHub Wiki](https://github.com/kerryhatcher/hatos/wiki) to
check whether a change affects published plans, research, or instructions.
Keep proposed edits in the topic branch or PR and identify the pages in
the PR description. Record when the review finds no affected pages.

After a PR merges into `main`, the merger checks the current wiki against
the merged revision, publishes any changes in the separate wiki repository,
and verifies the rendered pages and links. Record the published page or
revision in the merged PR, or record that the review found no changes.
If publication is blocked, record the outstanding pages and blocker in
the merged PR for follow-up.

## Architecture decision records

Record each significant architecture decision as an ADR in
[docs/adr/](adr/README.md). A decision is significant when it is hard to
reverse or constrains other work: a kernel or ABI design choice, a crate or
layer boundary, an on-disk or wire format, a new dependency family, a
supported target, or a process or tooling policy. Routine implementation
choices do not need one.

ADRs use [MADR 4.0.0](https://adr.github.io/madr/) with YAML front matter. The
[`adrs`](https://github.com/joshrotenberg/adrs) CLI manages them; install it with
`cargo install adrs`. The repository-root [adrs.toml](../adrs.toml) selects the
`docs/adr` directory, the MADR template, front-matter mode, and non-interactive
creation, so run `adrs` from anywhere in the checkout.

| Task | Command |
| --- | --- |
| Create an ADR (status `proposed`) and update the index | `just adr-new "Use X for Y"` |
| Create an ADR that supersedes ADR 3 | `just adr-new "Use Z for Y" --supersedes 3` |
| Read or list ADRs | `just adr-list`, `adrs search TEXT`, or open the file |
| Edit an ADR | Edit `docs/adr/NNNN-*.md` directly (or `adrs edit N`) |
| Change status | `adrs status N accepted` (or `deprecated`, `superseded`) |
| Link related ADRs | `adrs link 4 Amends 2` |
| Check records | `just adr-doctor` |
| Check records and index freshness, as CI does | `just check-adr` |
| Regenerate the index | `just adr-toc` |

`just check-adr` is part of `just check`, so the required CI `check` job fails
when `adrs doctor` reports a problem (warnings count, including template
placeholder text left in a section) or when `docs/adr/README.md` is stale.
CI installs `adrs` 0.13.1 with `taiki-e/install-action`. Fill in every section
of a new ADR, or delete the optional sections you do not use, before you
push.

Do not delete an accepted ADR. Mark it `deprecated` or supersede it so its
history stays visible. Commit the ADR in the same pull request as the change
it records, with the status set to `accepted` once the decision is agreed.
Design specs in [superpowers/specs/](superpowers/specs/) and Spec Kit plans
under `specs/` hold detailed designs; link them to the ADR rather than
repeating its rationale.

## Unsafe and error handling

Workspace lint settings deny unsafe code and require documented unsafe blocks.
For unavoidable FFI or low-level access, isolate it behind a small safe API;
use a scoped `#[expect(unsafe_code, reason = "...")]` and a `// SAFETY:` comment
that explains the actual invariants. Existing examples include init's mount
boundary, the compositor's console ioctl wrapper, and telemetry's `statvfs`.
Do not disable the lint across an entire new crate to avoid that review.

Use ordinary error returns for missing devices, malformed input, and failed
reads. Telemetry treats missing sources as unavailable; buffer validation rejects
invalid client memory before reading. Mirror that behavior in new components.

## Dependencies and API documentation

A local path dependency belongs in the consuming crate, for example:

```toml
[dependencies]
hatos-telemetry = { path = "../hatos-telemetry" }
```

When changing dependencies, let Cargo update the lockfile intentionally, then
return to `--locked` builds. Check the pinned Iced crates together, and keep
the guest Wayland client on its Rust backend. The renderer loads embedded fonts.

The CI workflow runs `just check` with `NEXTEST_PROFILE=ci` on pull requests
and pushes to `main`. The separate `snyk` workflow runs `just snyk` (dependency
SBOM and code scan with a reviewed gate) and needs the `SNYK_TOKEN` secret. It
is not a required check for merging; see
[Snyk dependency and code scan](testing.md#snyk-dependency-and-code-scan). The
separate `qemu-smoke` job is advisory. `just check` generates Rust API documentation under `target/doc/`. That API
reference complements this wiki; it does not replace setup, packaging, boot,
and user-facing explanations.

Related: [crate tutorial](creating-crates.md) · [testing](testing.md) · [troubleshooting](troubleshooting.md)

The SSH server uses `hatos-russh`, the HATOS build of the `russh` crate with pure
Rust ciphers, so it compiles no C. `.cargo/config.toml` still names Clang as the
ARM64 musl C compiler for any third-party crate that needs one; GCC remains the
final linker and kernel compiler. Install `clang` on Fedora.
See [networking and SSH](networking-ssh.md) for service integration and keys.
