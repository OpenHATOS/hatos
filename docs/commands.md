# Command reference

[Wiki home](README.md) · [User guide](user-guide.md)

## Host recipes

Run these from the repository root. The [justfile](../justfile) is authoritative;
`just --list` lists the recipes available in your checkout.

| Command | Builds first? | Result |
| --- | --- | --- |
| `just smoke-x86-abi` | Yes | Compare the same x86-64 archive on Linux and Rust against the [release matrix](x86-linux-abi.md) |
| `just build` | Yes | Builds the selected kernel and updates the persistent SD image. The default is Rust |
| `just gui` | Yes | Builds and replaces the graphical QEMU session for the active kernel |
| `just boot-gui` | No | Replaces the graphical QEMU session using the existing SD image for the active kernel |
| `just run` | Yes | Starts interactive headless serial shell for the active kernel |
| `just boot` | No | Starts serial shell using the existing SD image for the active kernel |
| `just sd-image` / `just sd-image-rust` / `just sd-image-linux` | Yes | Updates the SD image for the selected kernel and preserves the data partition |
| `just sd-image-pi` | Yes | Packages a Pi 3 B boot partition using firmware from `HATOS_PI_BOOT_DIR`. `HATOS_PI_LAYOUT=ab1` builds the A/B layout with `hatos-boot` as `kernel8.img` (see [storage](storage.md#the-ab-ab1-layout)) |
| `just sd-flash-plan DEVICE` | No | Checks the removable disk, its fingerprint and current use, and prints a token if ready |
| `just sd-flash DEVICE TOKEN` | No | Writes the staged Pi image to the approved card and verifies the result |
| `just sd-verify DEVICE [IMAGE]` | No | Checks a released card against the recorded fingerprint and source image |
| `just adr-new TITLE [ARGS]` / `just adr-list` / `just adr-doctor` / `just adr-toc` / `just check-adr` | No | Creates, lists, checks, and indexes MADR architecture decision records in `docs/adr/` with the `adrs` CLI (see [development](development.md#architecture-decision-records)) |
| `just imager-targets` / `just imager-catalog` / `just imager-devices` | No | Runs the `hatos-imager` CLI to list supported targets, images, and safe removable destinations |
| `just check-imager` | No | Formats, lints, tests, documents, and runs the Iced GUI self-check across `hatos-imager-{core,cli,gui}` |
| `just imager-package-rpm` / `just imager-package-dnf` | Yes (release) | Builds an `.rpm` under `build/packages/` (and a local DNF repo with `createrepo_c`) |
| `just imager-package-deb` | Yes (release) | Builds a Debian/Ubuntu `.deb` under `build/packages/` (uses `dpkg-deb`, or `ar` + `tar` fallback) |
| `just imager-package-appimage` / `just imager-package-flatpak` | Yes (release) | Stages and builds `.AppImage` (`appimagetool`) or `.flatpak` (`flatpak-builder`) bundles under `build/packages/` (supports `--stage-only`) |
| `just imager-package-windows` / `just imager-package-macos-arm` | Yes (release) | Builds Windows x86_64 (`.zip` + `.msi` via WiX v4) and macOS ARM64 (`.app` + `.tar.gz` + `.dmg`) packages |
| `just imager-publish-rpm` | No (uses built RPM) | Mirrors, signs (`kudzu-fedora`), and atomically publishes the RPM to `https://rpm.kerryhatcher.com` (supports `--dry-run`) |
| `just build-firefox-package` | No (needs `podman`; fetches the pinned Alpine archive on first run, then reuses it from `build/firefox/apk/`) | Builds the Firefox ESR payload from `config/firefox/packages.lock`, the Hat Rack package with its launcher entry and `origin.built`, and a signed offline catalog under `build/firefox/`, then imports, installs and verifies the package in the pinned Alpine container. Prints the sizes and entry count. It is a development-key build unless `HATOS_FIREFOX_PIV_SLOT` with `HATOS_FIREFOX_PIV_CERTIFICATE`, or `HATOS_FIREFOX_SIGNING_KEY`, is set (see [firefox](firefox.md#release-signing)) |
| `just firefox-lock-check` | No (sends one HTTP HEAD request per pinned archive; needs network) | Checks that every archive in `config/firefox/packages.lock` is still served, and exits 1 on any 404 or failed request (issue #513). See [config/firefox/README.md](../config/firefox/README.md#check-that-the-pins-are-served) |
| `just build-firefox-throwaway` | No (needs `build/firefox/payload`, `openssl`, `mkfs.fat`, `mcopy`, `mmd`, and the COSMIC payload at `HATOS_COSMIC_ROOT`) | Builds `build/x86-cosmic/boot-firefox-throwaway.efi`: a THROWAWAY COSMIC image with the payload under `/usr`, `hatos.syscall-log=1` and a 60 s headless probe service. Never ship it. See [firefox](firefox.md#measured-gap-list-t015-rust-kernel) |
| `just firefox-gaps` | No (boots QEMU with KVM and OVMF; builds the throwaway image first) | Boots that image on the Rust kernel, waits for the probe, and writes `build/firefox/gaps/<run>.json`, or `<run>.partial.json` when the probe did not end. Exits 0 only if the probe ended and no kernel exception was logged |
| `just build-firefox-smoke-image` | No (needs `openssl`, `mkfs.fat`, `mcopy`, `mmd`, the COSMIC payload at `HATOS_COSMIC_ROOT`, and the Linux guest tools that `build-x86-cosmic` builds) | Builds `build/x86-cosmic/boot-data-firefox-smoke.efi`: a COSMIC VM image with the data volume, the Firefox smoke probe and `hatos.syscall-log=1`, and no Firefox file. The package is only on the data volume at run time. Never ship it. See [firefox](firefox.md#guest-smoke-t061) |
| `just smoke-x86-firefox` | No (boots QEMU with KVM and OVMF; builds the package and the smoke image first) | Imports the signed catalog from the data volume, installs Firefox with `rack`, starts it headless against a page the host serves, and checks the base, the two requests, that Firefox is alive after 120 s and the kernel log. Writes `build/firefox/smoke/<run>/`. Exits 0 only if every check passes. It passed in run `…103123Z` (2026-12-19) before the namespace was added; the final configuration has not been run (see [firefox](firefox.md#third-session-of-2026-12-19-the-gateway-the-namespace-and-the-tls-pass)). `python3 scripts/smoke-x86-firefox.py --url about:blank` is a diagnostic run that fails by design |
| `just smoke-x86-firefox-tls` | No (boots QEMU with KVM and OVMF; builds the package and the smoke image first) | Runs the smoke with `--scenario tls` (T082): Firefox loads the page over HTTPS from a server with a certificate signed by a test CA (`https://hatos-smoke.test:8443/`), and must refuse a second server with a self-signed certificate (`https://hatos-untrusted.test:8444/`). The servers are on the host's loopback at `10.0.2.2`, in a new user and network namespace (`unshare -rn`) with no route out. Writes `build/firefox/smoke/<run>/tls.log`. It passed in run `…104351Z` (2026-12-19; see [firefox](firefox.md#third-session-of-2026-12-19-the-gateway-the-namespace-and-the-tls-pass)) |
| `just build-firefox-smoke-base-image` | No (same inputs as `build-firefox-smoke-image`) | Builds `build/x86-cosmic/boot-data-firefox-smoke-base2.efi`: the same smoke image with `/etc/hatos/base-generation` set to `2`, which the lifecycle smoke boots as its base update. Never ship it. See [firefox](firefox.md#lifecycle-smoke-t091-t095) |
| `just smoke-x86-firefox-lifecycle` | No (boots QEMU twice with KVM and OVMF; builds the package and both smoke images first) | Runs install A, start, update to B (a repack of the payload), start, roll back to A, start, base update (generation 2 image), start, remove, in the COSMIC VM on the Rust kernel. Writes `build/firefox/smoke/<run>/`. Exits 0 only if every check passes. It passed on 2026-12-19 (22 of 22 checks, one run). See [firefox](firefox.md#lifecycle-smoke-t091-t095) |
| `just firefox-relocate-linux` | No (boots the Linux fallback guest with KVM; needs `build/x86-linux`, the payload and `debugfs`) | Runs the payload from a store layout on the Linux fallback kernel and writes `build/firefox/relocate/<run>.json`. It is not a Rack package: `rack-pack.py` refuses the payload. See [firefox](firefox.md#relocation-on-the-linux-fallback-kernel-t016) |
| `just check-imager-packaging` | Yes (release) | Validates `.desktop`, AppStream `.metainfo.xml`, Polkit/WiX/Info.plist XML, builds `.deb`, and stages AppImage/Flatpak payloads |
| `hatos-image recover-card --device DEVICE --image IMAGE --token TOKEN` | No | Verifies and records an interrupted first flash using its original attachment token |
| `hatos-image release keygen` / `hatos-image release build ...` | No | Creates the update signing key under `build/update-keys/` and builds a signed release bundle from a slot image; see [system updates](system-updates.md#release-format-and-installer-track-c-host-tested) |
| `just sd-flash-selftest` | Yes (fixture) | Runs the guarded flash and full verification on disposable loop devices in CI, for the single and `ab1` layouts |
| `just smoke-ab-update` | Yes (`ab1` card) | Boots the real kernel from slot A through `hatos-boot`, rejects a truncated and a badly signed bundle, stages a signed release into slot B over SSH, checks the bytes on the card, then runs a trial that falls back to slot A. Needs an `ab1` image (`HATOS_PI_LAYOUT=ab1 just sd-image-pi`) and `hatos-image release keygen`; takes about 15 minutes |
| `just smoke-ab1` | Yes (`hatos-boot`) | Builds an `ab1` card image with `hatos-image` and boots slot A, a slot B trial and the rollback through `hatos-boot` in QEMU with a test kernel |
| `just smoke-ab-update-fixture` | Yes (QEMU) | Build a disposable card and test signed release staging and fallback |
| `just sd-fsck-check` | No | Checks the data partition without writing |
| `just sd-fsck` / `just sd-fsck-rollback` | No | Repairs the data filesystem offline or restores the preceding repair image until a later build or reset retires it |
| `just sd-reset` | Yes | Recreates the image and discards its saved data |
| `just check` | No guest image | Rust format, Clippy, nextest workspace tests, doctests, rustdoc, `kernel/` checks, and dependency licence checks, Python tests, and ADR checks (needs `cargo-nextest`, `cargo-deny`, and `adrs`; CI selects profile `ci`) |
| `just check-licenses` | No guest image | Checks locked dependency licences and policy fixtures with `cargo-deny` |
| `just check-no-c` | No | Fails if the listed C-free guest packages or crates.io guest tools (`brush`, `coreutils`, `diffutils`) compile any C code |
| `just abi-reference` / `just abi-reference-check` | No | Regenerates or verifies [docs/baselines/linux-7.3.7-arm64-abi.json](baselines/linux-7.3.7-arm64-abi.json) from `config/qemu-pi3.config` and `HATOS_LINUX_SRC` |
| `just coverage` | No guest image | Writes LCOV coverage to `build/sonar/lcov.info` (needs `cargo-nextest`, `cargo-llvm-cov`, `llvm-tools-preview`) |
| `just smoke` | Yes | Boots and verifies the headless guest (`HATOS_KERNEL=rust` default, or `linux`) |
| `just smoke-rust-pselect6` | Yes | Verifies `pselect6`/`select` validation, fd sets, timeout writeback, and atomic sigmask/`EINTR` in a disposable QEMU guest |
| `just smoke-rust-epoll-et` | Yes | Verifies edge-triggered `epoll` eventfd wakeups and SIGCHLD-driven async child-exit wakeups in a disposable QEMU guest |
| `just smoke-rust-siglongjmp` | Yes | Verifies stateless AArch64 `rt_sigreturn` across 80 distinct `siglongjmp` frames and `SIGSEGV` rejection of a misaligned frame in QEMU |
| `just smoke-rust-sigframe` | Yes | Verifies the AArch64 Linux signal frame, FP/NEON restore and `SIGSEGV` rejection of forged `rt_sigreturn` frames in QEMU |
| `just smoke-gui` | Yes | Verifies `graphical.target` + Iced rendering (`smoke-rust-gui` default, or `smoke-wayland` on Linux) |
| `just smoke-hid` | Yes | Verifies Rust kernel DWC2 USB HID keyboard -> evdev -> compositor in QEMU |
| `just smoke-ssh` | Yes | Verifies SSH/brush/coreutils (`smoke-rust-ssh` default, or `smoke-ssh-linux` on Linux) |
| `just smoke-posix-utilities` | Yes | Verifies packaged `diffutils` (`diff`, `cmp`), `coreutils --list`, and Brush builtins in Rust-kernel QEMU |
| `just smoke-audio` | Yes | Verifies `/dev/audio` + `/proc/audio` in QEMU |
| `just smoke-storage` | Yes | Checks Rust SDHOST block nodes, HATOS card detection, and legacy FAT32/ext2 persistence |
| `just smoke-rust-mounts` | Yes | Checks Rust mount operations, busy and detached mounts, and root pivot in a drive-less QEMU guest |
| `just smoke-rust-ext4-ro` | Yes | Checks read-only ext4, access checks, execution, and partition lifetime on the Rust kernel |
| `just smoke-sd-launch` | Yes (both kernels) | Checks the standard boot recipes, generation checks, clean poweroff and data kept across kernel switches |
| `just smoke-sdroot-ssh` | Yes (headless Rust) | Checks that persistent SSH credentials take precedence after an SD root rebuild |
| `just smoke-image-lock` | Yes | Checks mutual lock refusal between QEMU and the image builder for writable and snapshot drives |
| `just smoke-sdroot-faults` | Yes | Checks degraded console boots and offline p4 repair for the selected kernel |
| `just smoke-sdroot-degraded-gui` | Yes | Uses virtual USB keyboard input in the graphical session after the selected kernel refuses p4 |
| `just smoke-sdroot-preflight` | Yes | Checks the recovery console after the selected kernel refuses a malformed SD root |
| `just smoke-sdroot-interchange` | Yes (both kernels) | Checks Rust replay of a Linux-volume revoke and Linux replay of an outstanding Rust commit |
| `just smoke-rust-sd` | Yes | Checks Rust ext4 writes and persistence across a hard stop, image rebuild, and guest reboot |
| `just smoke-rust-update-nodes` | Yes | Checks `/dev/watchdog`, inactive-slot writes with running-slot refusal, and `/dev/hatos-bootenv` in a QEMU guest |
| `just smoke-rust-swap` | Yes | Checks swap paging, remap, fork, and swapoff under memory pressure |
| `just smoke-rust-file-mmap` | Yes | Checks regular-file `MAP_PRIVATE` `mmap`, `SIGBUS` past EOF, `PROT_EXEC`, and validation errors |
| `just smoke-forwarding-sdroot` | Yes (Linux) | Checks forwarded SD root preflight and clean teardown before reboot and poweroff |
| `just smoke-linux-sd` | Yes (Linux) | Checks SDHOST, FAT32, journaled ext4, and active swap on a disposable QEMU HATOS card |
| `just smoke-linux-root-handoff` | Yes (Linux) | Checks read-only SD root handoff and recovery console after failed preflight |
| `just smoke-linux-sd-persistence` | Yes (Linux) | Checks journal recovery after a hard stop, data across image rebuild, and a graphical session without data |
| `just smoke-video` | Yes | Verifies VCHIQ/MMAL clean degradation in QEMU |
| `just build-linux` | Yes | Builds the pinned upstream Linux kernel and guest artifacts |
| `just gui-linux` / `just run-linux` | Yes | Builds and boots the SD image with the Linux fallback |
| `just smoke-wayland` / `just smoke-launcher` / `just smoke-services` / `just smoke-hgit` / `just bench-ui` | Yes (Linux) | Linux QEMU Wayland, launcher, service lifecycle, `hgit` HTTP, and UI benchmark suites |
| `just deploy-pi3-sdroot` | No | Uploads the staged SD-root kernel to the Pi 3 B using an uartboot card |
| `just deploy-pi3` / `just smoke-pi3-*` / `just ssh-pi3` | Varies | Physical Raspberry Pi 3 B UART/HTTP deploy, bench smoke suites, and OpenSSH |

Set `HATOS_KERNEL=linux` to swap `build`, `run`, `boot`, `gui`, `boot-gui`,
`smoke`, `smoke-gui`, and `smoke-ssh` back to the pinned Linux submodule at any
time. For Linux fallback builds, `JOBS=8 just build-linux` limits kernel make
parallelism. `CROSS_COMPILE=aarch64-linux-gnu-` selects the kernel tool prefix.
Cargo uses the linker from [.cargo/config.toml](../.cargo/config.toml). See the
[storage guide](storage.md) for SD image selection and recovery.

The GUI recipes require a graphical host session. Headless tests use QEMU's
`-display none`; they do not need a host display server. The GUI PID is written
to `build/qemu-gui.pid`. Both GUI recipes stop the QEMU process that owns this
checkout’s PID file before launching a replacement. Guest state in RAM is lost
on replacement. See [troubleshooting](troubleshooting.md).

## Fuzzy file search with `hff`

Console and SSH include `hff QUERY [DIRECTORY]`, a one-shot CLI built on
[hatos-ff-search](../crates/hatos-ff-search/README.md), the HATOS build of the
[FFF search engine](https://github.com/dmtrKovalenko/fff). It is based on
upstream `fff-search` 0.11.1-nightly.f9760ac but modified: renamed, and built
without libgit2, LMDB and zlib so the guest stays C-free. The
[change list](../crates/hatos-ff-search/HATOS-CHANGES.md) has the details. For
example:

```sh
hff hatos /bin
cd /etc
hff resolv
```

Matches are ranked and printed as paths relative to the search directory, up to
100 per invocation. Quote a query containing spaces. The directory defaults to
the current directory. From the initial guest prompt at `/`, supply a narrower
directory explicitly. The CLI scans on each run and does not keep a background
index or history. Inside a Git repository, changed files rank higher (status and recent
commits are read with pure Rust gitoxide). History is not kept. The command
was `fff` before the engine was vendored.

## Git with `hgit`

Console and SSH include `hgit`, a small Git client written for HATOS on pure
Rust [gitoxide](https://github.com/GitoxideLabs/gitoxide). It is not `git`. It
supports `init`, `status`, `add`, `commit`, `log`, `diff`, `show`, `restore`,
`rm`, `mv`, `tag`, `branch`, `checkout`, and anonymous `clone`, `remote` and `fetch`
over HTTP(S), with no pull or push. Set the commit identity with `user.name` and
`user.email` in the repository's `.git/config`, or with the `GIT_AUTHOR_NAME`,
`GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_NAME` and `GIT_COMMITTER_EMAIL` variables.

`hgit checkout` treats tree entries as untrusted. It refuses a commit whose
tree has an empty, absolute, `.`, `..` or backslash component, or a component
that names `.git` (case-insensitive, so `.git/hooks` cannot be planted). It
checks the whole tree before any file changes. Checkout and restore walk parent
directories using no-follow directory handles for worktree writes and removals;
symbolic-link parents are refused, including when an ancestor is replaced before
it is opened. On the Linux fallback, an already-open directory can be renamed
elsewhere by a concurrent process and operations using its handle continue on
that directory. On the Rust kernel, directory handles retain pathnames, so a
rename is not followed for path-relative operations. Directory `fchmod` and
`fstat` use the retained MemFs inode instead. These commands therefore require worktree parent directories to remain under the
worktree while they run. Pruning can also act on a replacement directory at an
old name if another process renames directories concurrently. `hgit mv` uses
no-follow directory handles for both rename endpoints. Concurrent writers inside
the worktree are outside the supported trust boundary, including changes to
staging names between identity checks and rename or cleanup. Directory walks
require read permission on each parent as well as search permission; the Rust
kernel does not implement search-only `O_PATH` handles. Symlink targets must be
nonempty UTF-8, contain no NUL, and be shorter than 4096 bytes.
Checkout and worktree restore validate selected symlink targets before removing
worktree paths. Staging uses
random names when entropy is available and a process ID, counter, and time
otherwise. Safety relies on exclusive creation and identity checks, not secrecy
of the staging name.

```sh
cd /tmp && hgit init demo && cd demo
echo hello > a.txt
hgit add . && hgit commit -m first
echo more >> a.txt && hgit add a.txt && hgit commit -m second
hgit diff HEAD~1
hgit tag v1
hgit show v1
hgit restore a.txt
```

```sh
hgit clone https://example.org/project.git && cd project
hgit remote -v
hgit fetch
```

Guest HTTPS needs a correct clock (`hatos.clock_unix=` or a synced clock) and
DNS from `hatos-net`. Without these, use an HTTP IP address such as
`http://10.0.2.2` for the QEMU host.

The [package README](../crates/hatos-git/README.md) lists the exact scope and limits.

## Content search with `hrg`

Console and SSH include `hrg`, the HATOS build of
[ripgrep](https://github.com/BurntSushi/ripgrep). It is based on ripgrep 16.0.0
but modified: renamed, and built without the jemalloc C allocator so the guest
stays C-free. It accepts ripgrep's flags:

```sh
hrg -n address /run/network.ready
hrg --files --sort path /etc/hatos/units
hrg --version
```

PCRE2 (`-P`) is not available. See
[hatos-rg](../crates/hatos-rg/README.md) and its
[change list](../crates/hatos-rg/HATOS-CHANGES.md).

The graphical [Files app](user-guide.md#files-search) uses the same FFF engine.

## Serial diagnostic commands

For the graphical Brush terminal, see the [user guide](user-guide.md). For SSH
and the bundled utilities, see [networking and SSH](networking-ssh.md).

The diagnostic interpreter implementation is [hatos-shell](../crates/hatos-shell/src/main.rs).

| Command | Behavior |
| --- | --- |
| `help` | Lists built-ins and basic limitations |
| `uname` | Prints `/proc/version`; it does not accept ordinary GNU uname flags |
| `cpuinfo` | Prints `/proc/cpuinfo` |
| `meminfo` | Prints `/proc/meminfo` |
| `pid` | Prints this shell process's PID |
| `pwd` | Prints the process's working directory |
| `cd PATH` | Changes that process's working directory; defaults to `/` |
| `ls PATH` | Lists sorted paths in one directory; defaults to `.` |
| `cat PATH` | Reads a UTF-8 text file; no multi-file or binary mode |
| `echo WORDS` | Prints whitespace-separated words joined by spaces |
| `exit` | Exits an interactive non-PID-1 shell; init then restarts it |
| `reboot`, `poweroff` | Refused unless this shell is PID 1; unavailable in normal boot |
| `/bin/PROGRAM ARGS` | Spawns and waits for an embedded executable |

These built-ins are intentionally small, not GNU coreutils replacements.
Unsupported flags are not interpreted as they would be on Fedora. Use one
command per line. There is no `sh`, Bash, BusyBox, Cargo, or compiler in the
default guest image.

## One-command mode

Run `/bin/hatos-shell --command "echo hello"` to invoke the diagnostic
interpreter for a single command. The surrounding quotes pass the command as
one process argument.

In a host terminal you can exercise the native executable with:

```sh
cargo run --locked -p hatos-shell -- --command 'echo hello'
```

This is a host process: `uname`, memory, and filesystem reads refer to the host
when run this way. It is not evidence about the VM.

One-command mode reports execution errors on stderr and returns a failure
status. The diagnostic interpreter handles `exit` only in its interactive loop.

Related: [testing](testing.md) · [crate tutorial](creating-crates.md)

## SSH commands (host)

- `just ssh-pi3`: log into the live physical Raspberry Pi 3 B (`192.168.1.91`) over OpenSSH.
- `just ssh`: log into a running QEMU VM (Rust or Linux) over forwarded localhost port `2222`.
- `HATOS_SSH_PORT=2223 just gui-linux`: forward an alternative localhost port on Linux QEMU.
- `HATOS_SSH_PORT=2223 just ssh`: connect to that QEMU port.
- `just smoke-ssh` / `just smoke-ssh-linux` / `just smoke-pi3-ssh`: run SSH verification suites.

See [networking and SSH](networking-ssh.md) for remote command syntax.

## System administration & media playback (guest)

Use `/bin/hatosctl status [UNIT]`, `start UNIT`, `stop UNIT`, `restart UNIT`, or
`isolate TARGET`. Commands queue changes; inspect status for completion.
Use `/bin/hatosctl logs [UNIT] [OPTIONS]` to read, filter, or follow the current
boot’s service journal. Run `/bin/hatosctl update check` and `/bin/hatosctl update fetch` for signed HTTPS releases, or use `stage [FILE|-]` with a signed local bundle. Use `status`, `trial`, `confirm`, and `rollback` to manage the boot state. See [system updates](system-updates.md). To install an offline-root signing policy, use `/bin/hatosctl update trust FILE`. Run `/bin/hatosctl poweroff` or `/bin/hatosctl reboot` to
shut down or reboot cleanly. On a physical Pi 3 B, run `/bin/hatosctl play --video
<path-or-http-url> [--audio <path-or-http-url>] [--fps 30]` to stream Annex-B
H.264 to `/dev/video0` in sync with 48 kHz stereo PCM on `/dev/audio`.
For OTLP logs, metrics, and traces, see [guest collector setup](telemetry.md#guest-otlp-collector).
On the host, `just journal-install` installs the systemd user collector, and
`just run-forwarding` or `just gui-forwarding` opts a Linux QEMU guest into TLS
syslog. See [services and targets](services.md#read-the-service-journal) for
retention, dependencies, and shutdown effects. `just smoke-services` on the host
verifies the lifecycle in an isolated Linux QEMU VM.
