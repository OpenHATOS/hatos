# HATOS Constitution

## Core Principles

### I. Code Quality

- All Rust code MUST use Edition 2024 and inherit the shared workspace package and lint
  settings (`Cargo.toml` for userspace, `kernel/Cargo.toml` for the bare-metal kernel).
- Code MUST pass `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` with
  the workspace `clippy::all` and `clippy::pedantic` groups enabled. A lint MAY be allowed
  only at the narrowest scope, with a comment that states why.
- `unsafe_code` is denied by default. Where `unsafe` is unavoidable (kernel, FFI, MMIO),
  it MUST be confined to the smallest module that needs it, and every `unsafe` block MUST
  carry a `// SAFETY:` comment (`clippy::undocumented_unsafe_blocks` is denied).
- Responsibilities MUST stay separated: UI, application logic, Wayland protocol handling,
  and display/input access live in distinct layers; board-specific code stays behind
  board boundaries; PID 1 stays limited to core mounts and service/target management.
- Changes MUST keep the SonarCloud quality gate green: A ratings for reliability,
  security, and maintainability, and at most 3% duplication on new lines.

Rationale: HATOS spans a kernel, PID 1, services, a compositor, and apps. Uniform lints
and strict layering keep that breadth reviewable by a small team.

### II. Testing Discipline

- Every behavior change MUST ship with automated tests in the same change. New lines
  MUST reach at least 80% coverage as measured by `just coverage` (cargo-llvm-cov).
- Host-testable logic MUST be factored out of hardware- and syscall-bound code so it can
  run under `cargo nextest` on the host; kernel logic belongs in `kernel-core` where it
  can be unit tested.
- Bug fixes MUST include a regression test that fails before the fix.
- Parsers of untrusted or external input (ELF, CPIO, PE, filesystems, IPC frames,
  syslog) MUST have unit tests and a `cargo-fuzz` target exercised by `just fuzz`.
- Crates with `unsafe` or tricky memory handling SHOULD be covered by `just miri`.
- Flaky tests MUST be fixed or quarantined with a tracking issue; they MUST NOT be
  silently retried into passing.

Rationale: an OS has few safe places to observe failures; host tests catch most
defects cheaply before emulator or hardware time is spent.

### III. Validation on Real Targets

- Changes that affect boot, the kernel, drivers, init, services, storage, networking,
  or the GUI MUST be validated with the relevant `just smoke-*` recipe in QEMU for the
  default Rust kernel (`HATOS_KERNEL=rust`).
- Changes touching code shared with the Linux fallback MUST also be validated with
  `HATOS_KERNEL=linux`; the `linux/` submodule MUST stay clean and be customized only
  through config fragments and generated device trees.
- Hardware-specific behavior MUST be verified on the physical target it claims to
  support (Raspberry Pi 3 Model B Rev 1.2, or the x86-64 mini PC) before it is
  documented as working on that hardware. Results only seen in QEMU MUST be labeled
  as such.
- Linux ABI behavior MUST match the pinned reference; `just abi-reference-check` MUST
  pass when ABI tables change.
- Before a push, the full local CI-equivalent suite (`just check` plus the relevant
  smoke and coverage checks) MUST pass, unless no code changed since the last passing run.

Rationale: emulators and real boards diverge; a claim of support is only as good as the
target it was tested on.

### IV. Security by Construction

- Memory safety is the primary defense: prefer safe Rust, minimize `unsafe`, and track
  unsafe usage with `just geiger`.
- Guest userspace MUST NOT compile C code except through explicitly approved, statically
  linked native libraries; `just check-no-c` MUST pass for guest tools.
- That rule governs HATOS's own guest code. Linux application compatibility is a
  separate project intention: an optional third-party application, or the developer
  toolchain needed to build one, installed outside the base image MAY be unmodified C or
  C++ software, together with the small glue its
  stock interfaces require, when an ADR records the decision and the added C and C++ is
  listed in a tracking issue. Such software MUST NOT enter the base image, MUST NOT
  change the scope of `just check-no-c`, and MUST have its licences recorded.
- All input crossing a trust boundary (syscall arguments, user pointers, files, network
  data, IPC) MUST be validated and bounds-checked before use; failures MUST return errors,
  not panic or corrupt state.
- Secrets MUST NOT be committed; `just secrets` (gitleaks) MUST stay clean. Workflows MUST
  pass `just lint-workflows` (zizmor), and code MUST pass `just semgrep`.
- Dependencies MUST pass `just audit` (RustSec) and `just vet` (cargo-vet). New
  exemptions MUST be justified in the commit.
- Every SonarCloud security hotspot MUST be reviewed. Suppressions MUST be scoped by rule
  and file in `sonar-project.properties` with a comment explaining why.
- Project security work is defensive hardening only. Exploit research, proofs of
  concept for attacks, and intrusion or evasion testing are out of scope, including on
  local and emulated targets.

Rationale: a from-scratch kernel and network stack present a large attack surface;
safe-by-default code and automated gates are cheaper than after-the-fact fixes.

### V. Performance Budgets

- HATOS targets constrained hardware (Pi 3 B, 1 GiB RAM) and software-rendered QEMU TCG.
  Code on hot paths (rendering, compositing, input, scheduling, I/O) MUST avoid
  unnecessary allocations, copies, full-frame redraws, syscalls, and wakeups.
- Idle work MUST sleep until input or the next required timer; busy-polling is
  prohibited outside bounded hardware wait loops.
- Rendering MUST propagate damage and update only changed regions; hidden clients MUST
  NOT keep rendering.
- Changes that may affect latency, memory, or frame cost MUST be measured against the
  recorded baselines in `docs/baselines/` and `docs/performance.md`; a regression MUST
  be justified in the PR or fixed.
- Release builds keep size-oriented settings (`opt-level = "s"`, LTO, one codegen
  unit, `panic = "abort"`) unless a measured exception is documented.

Rationale: emulation magnifies every wasted pixel and syscall; budgets keep the system
usable on the first supported board.

### VI. Compliance and Provenance

- Every dependency MUST satisfy the license policy in `deny.toml`; `just check-licenses`
  MUST pass. Licenses of software shipped in the guest MUST be recorded in
  `config/licenses/`.
- Vendored and modified upstream code MUST be renamed with a HATOS name, keep upstream
  license and copyright notices, name the upstream project, version or commit, and
  license in `Cargo.toml`, crate docs, and the package README, list every change in
  `HATOS-CHANGES.md`, and mark modified code with `HATOS:` comments. Diffs from upstream
  MUST stay small.
- Builds MUST be reproducible through `just` recipes with `--locked` dependency
  resolution and outputs under `build/`.
- `main` is protected: all changes MUST land through pull requests with the required
  status checks passing (CI `check`, SonarCloud `scan` and quality gate, CodeRabbit).

Rationale: an OS redistributes many third-party works; provenance and license accuracy
are legal obligations, not optional hygiene.

### VII. Documentation Accompanies Code

- Any change to code, configuration, commands, interfaces, dependencies, or behavior
  MUST update `README.md` and every affected `docs/` page in the same commit.
- Documentation MUST describe the tested implementation separately from planned
  capabilities, state material limitations, and remove stale instructions.
- Documented build, test, and launch commands MUST match the `justfile` before a change
  is finished.
- Public Rust items MUST have rustdoc; `cargo doc` MUST build with `-D warnings`.
- Known limits and deferred work MUST be recorded as GitHub issues (labels such as
  `limitation`, `testing`) and kept in step with the README "Limits" section.
- Significant architecture decisions (hard to reverse, or constraining other work:
  kernel and ABI design, crate and layer boundaries, on-disk and wire formats,
  dependency families, supported targets, and process or tooling policy) MUST be
  recorded as an ADR in `docs/adr/` in MADR 4.0.0 format, in the same pull request as
  the change. ADRs MUST be created and maintained with the `adrs` CLI as configured by
  `adrs.toml`, MUST pass `just check-adr` (part of `just check` and CI), and MUST be listed in the index regenerated
  by `just adr-toc`. An accepted ADR MUST NOT be deleted; it is deprecated or superseded.
- Design specs (`docs/superpowers/specs/`) and Spec Kit plans (`specs/`) MUST link to the
  ADRs that record their key decisions rather than restating the rationale.
- Discoveries, root causes, and measurements belong in `docs/`, commit messages, or
  GitHub issues; the retired `worklog.md` MUST NOT be recreated.
- Each PR MUST record which GitHub Wiki pages it affects (or that none are affected);
  after merge, affected wiki pages MUST be published from the merged revision.

Rationale: an OS built by a small team and AI agents depends on accurate written
context; stale documentation is a defect.

## Platform and Architecture Constraints

- Guest userspace targets `aarch64-unknown-linux-musl` (and `x86_64-unknown-linux-musl`
  for the x86-64 port); the default kernel targets `aarch64-unknown-none-softfloat`.
- The bare-metal Rust kernel is the default; the pinned upstream Linux submodule MUST
  remain a working fallback selectable with `HATOS_KERNEL=linux` or `just *-linux`.
- The Raspberry Pi 3 Model B is the first supported board, not the only one. New boards
  MUST be added behind board abstractions without board conditionals leaking into
  shared code.
- Startup policy lives in `config/units/`; GUI and session policy live in the compositor
  and session crates; daemon dependencies use readiness notifications.
- HATOS is a small purpose-built OS and compositor, not a full desktop environment.
  Features MUST justify their footprint against that scope.

## Development Workflow and Quality Gates

- Work happens on topic branches. Contributors MUST fetch `origin/main` when starting or
  resuming work, at least hourly during active work, and before committing and pushing,
  and MUST merge or rebase upstream changes and rerun affected checks.
- A change is ready to commit only when `just check` (format, clippy, nextest, doctests,
  rustdoc, kernel checks, license checks, Python tests) and the relevant smoke recipes
  pass, and its documentation is updated.
- Pull requests MUST pass the required checks: CI `check`, SonarCloud `scan` and quality
  gate (≥80% new-line coverage, ≤3% duplication, A ratings, hotspots reviewed), and
  CodeRabbit. Snyk, Aikido, and `qemu-smoke` are advisory but their findings MUST be
  triaged.
- Reviews MUST check compliance with Principles I–VII, including that significant
  architecture decisions have an ADR. Any deviation MUST be justified in the PR
  description, and recorded as a GitHub issue when it defers work.
- Backlog work follows the HATOS backlog skill; issues requiring cybersecurity research
  are skipped, and held issues stay on hold until the maintainer resumes them.

## Governance

- This constitution supersedes conflicting practices in specs, plans, and task lists.
  `AGENTS.md` provides runtime development guidance and MUST stay consistent with it;
  where they conflict, the conflict MUST be resolved by amending one or the other in
  the same pull request.
- Amendments are made by pull request that edits `.specify/memory/constitution.md`,
  states the rationale (with an ADR when the amendment records an architecture or
  process decision), updates the version and Last Amended date, and updates any
  dependent templates, `AGENTS.md`, and docs in the same change. The maintainer approves
  amendments.
- Versioning follows semantic versioning: MAJOR for removing or redefining a principle
  in a backward-incompatible way; MINOR for adding a principle or section or materially
  expanding guidance; PATCH for clarifications and wording fixes.
- Compliance is reviewed on every pull request and at each `/speckit-plan` Constitution
  Check. Complexity or exceptions MUST be justified in writing.

**Version**: 1.2.0 | **Ratified**: 2026-12-15 | **Last Amended**: 2026-12-15
