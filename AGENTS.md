# Project instructions

## Intent

HATOS is a general-purpose operating system written in Rust from the bare-metal
AArch64 Linux-ABI kernel (`kernel/`) up through PID 1, system services, a custom
Wayland compositor, and a multi-app Iced GUI. Open-source crates and statically
linked native libraries (including musl) are acceptable. The bare-metal Rust
kernel is the default (`HATOS_KERNEL=rust`); the pinned upstream Linux submodule
(`linux/`) remains clean and ready to swap back in at any time via
`HATOS_KERNEL=linux` or the `just *-linux` recipes.

The Raspberry Pi 3 Model B is the first supported board, not the only intended
one. The core runtime currently targets both QEMU `raspi3b` and physical
Raspberry Pi 3 Model B Rev 1.2 hardware; keep board-specific code behind board
boundaries so more hardware can be added. Keep UI, application logic, Wayland protocol handling, and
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

### Live GitHub Wiki

- Review the [HATOS GitHub Wiki](https://github.com/kerryhatcher/hatos/wiki)
  while working on a change. Identify pages and links affected by the work.
  Draft any edits in the topic branch or pull request, and list the affected
  pages and planned updates in the PR description. If no pages need changes,
  record that result in the PR.
- Keep drafts off the live wiki while the PR is open. After every PR merge
  into `main`, the person or agent completing the merge must check the merged
  changes against the current wiki. Publish any affected updates promptly in
  the separate wiki repository, using the merged revision as the source.
- Verify the published pages and links, and record the wiki page or revision
  in the merged PR. If no update is needed, record the review result. If
  publishing is blocked, record the outstanding pages and the blocker in the
  merged PR so a maintainer can finish the update.

## Architecture decision records

Record significant architecture decisions (hard to reverse, or constraining
other work) as MADR 4.0.0 ADRs in `docs/adr/`. Manage them with the `adrs` CLI
configured by `adrs.toml` (`just adr-new "Title"`, `adrs status`, `adrs link`,
`just adr-doctor`, `just adr-toc`). `just check` and CI run `just check-adr`,
which fails on `adrs doctor` warnings or a stale `docs/adr/README.md`. Supersede or deprecate an accepted ADR
instead of deleting it. See [docs/development.md](docs/development.md#architecture-decision-records).

## Engineering journal (retired)

`worklog.md` was removed; it remains in git history (`git log --follow -- worklog.md`).
Do not recreate it or append journal entries. Record discoveries, root causes and
measurements in the relevant `docs/` page, the commit message, or a GitHub issue.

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

## Backlog selection

Use the [HATOS backlog skill](.agents/skills/hatos-backlog/SKILL.md) for
backlog campaigns and one-issue-at-a-time work.

- Read the issue, its acceptance criteria, and its open blockers before
  claiming it. Choose product features, accessibility, documentation,
  packaging, or routine functional tests with a clear non-security scope.
- Skip issues that call for cybersecurity research. This includes
  investigating whether a vulnerability is exploitable, reproducing an
  exploit, writing a proof of concept for an attack, or testing intrusion
  or evasion techniques. Apply this rule to local and emulated targets too.
- When a task's scope is ambiguous, choose a different issue. If work
  shifts into cybersecurity research, stop that work. Preserve eligible
  changes in a linked draft PR, record the progress and stated hold reason
  on the issue, and reassess the backlog.
- Leave issues held for ChatGPT Daybreak approval and their draft PRs on
  hold until the maintainer confirms approval and asks to resume.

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
- When the user asks to run all tests locally, run at least all of the same
  checks and tests that GitHub Actions runs (`.github/workflows/ci.yml`,
  `.github/workflows/qemu-smoke.yml`, and local equivalents of
  `.github/workflows/sonarcloud.yml`, such as `just check` and relevant
  smoke/coverage checks).
- Run that same full local CI-equivalent test suite before pushing to GitHub.
  If no code has changed since the last passing local test run, do not rerun it
  before pushing.
- Keep the `linux/` submodule checkout clean; use config fragments and generated
  device trees for the Linux fallback path.
- Keep topic branches current during development. Run `git fetch origin main`
  when starting or resuming work and at least once an hour during active work.
  Check `git log HEAD..origin/main`. If new commits are present, merge or rebase
  them at the next safe checkpoint, resolve conflicts, and rerun affected
  checks. Preserve uncommitted work and reassess any plans the new commits
  affect.
- Commit completed changes once the relevant checks establish that the project
  is ready to build and run. Include affected documentation in that commit.
- Fetch `origin/main` regularly during active work, including between milestones
  on long-running tasks. When upstream has advanced, merge or rebase it into the
  topic branch, resolve any conflicts, and rerun the checks affected by the
  upstream changes.
- After committing locally, run `git fetch origin main` and check
  `git log HEAD..origin/main` for changes on remote `main`. If there are any,
  merge or rebase them into the topic branch and rerun the relevant checks
  before pushing. Reassess plans or work in progress affected by the new commits.

- The `qemu-smoke` CI job is advisory; run relevant smoke tests for the change.
- Before committing, run `git fetch origin` and check `git log HEAD..origin/main`
  for upstream changes. If `main` has moved, merge or rebase it into your branch,
  resolve conflicts, and rerun the relevant checks before you commit and push.
- `main` is protected: changes land through pull requests with passing status checks. Commit verified changes on a topic branch, push it, open a pull request, and merge it once checks pass. Do not push to `main` directly.

## Pull request workflow

`main` is protected by a repository ruleset (see the bullet above).

- The ruleset requires a pull request (no approving review is required) and these
  status checks to pass before it merges: the CI `check` job (`just check`), the
  SonarCloud `scan` job, the `SonarCloud Code Analysis` quality gate, and the
  `CodeRabbit` check. The `snyk` job and the Snyk app's `code/snyk` check are
  optional: the Snyk plan's test limit can fail them without a code problem.
  The Aikido checks (`Aikido Security: check code` and `Aikido Security: Deep
  Review`) are also optional and do not block a merge. It also blocks force pushes and deletion of `main`. Repository admins can
  bypass the ruleset when merging a pull request, and only then; use that only when
  the maintainer asks for it. The `scan` job is skipped on fork pull requests, so a passing
  check there does not prove it ran. Run `just check` and the relevant smoke
  recipes locally first; see [docs/testing.md](docs/testing.md).
- The SonarCloud gate judges each pull request's own new lines: at least 80%
  coverage, at most 3% duplication, A ratings for reliability, security and
  maintainability, and every security hotspot reviewed. Add tests with the code.
  Suppress a finding only by rule and file in `sonar-project.properties`, with a
  comment saying why.
- Record known limits and deferred work as GitHub issues (labels `limitation`,
  `testing`, `hgit`, `hatosctl`), and keep the README "Limits" text in step.
