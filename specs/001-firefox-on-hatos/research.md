# Phase 0 Research: Firefox on HATOS

**Date**: 2026-12-15 | **Spec**: [spec.md](./spec.md) | **Plan**: [plan.md](./plan.md)

The source-level findings behind these decisions are in the audited wiki page
[Firefox on HATOS: requirements](https://github.com/OpenHATOS/hatos/wiki/Firefox-on-HATOS).
That page pins HATOS `main` at `5a0f9bb`, Firefox ESR 153.8.0 and Alpine 3.25, and links
every source. This file records the decisions that follow from it. It does not repeat the
evidence.

**Status of the evidence.** Nothing has been run on HATOS. Each decision below that rests
on a prediction says so, and decision R1 exists to replace predictions with measurements
before the expensive work starts.

Each decision marked **ADR** is significant under Constitution VII and must be recorded
in `docs/adr/` in the pull request that implements it. No ADR for this feature exists yet.

---

## R1. Start with an instrumented bring-up, not with kernel work

- **Decision**: The first deliverable is a measured gap list. Stage the unmodified Alpine
  `firefox-esr` package into a throwaway COSMIC image (never shipped; see R14), boot it in QEMU on the Rust
  kernel, and capture the serial log. Run the same image on the Linux fallback kernel as
  a control. Before that, make the kernel log *every* refused request Firefox makes, not
  only those that reach the current fallback path.
- **Rationale**: The work order in the wiki is a prediction. The first run will halt at
  the first fault, so the run must be repeated after each fix; each repetition is cheap.
  The Linux control separates "HATOS kernel gap" from "payload or configuration gap",
  which would otherwise be confused.
- **Alternatives considered**: Implement the predicted four blockers first. Rejected:
  an unmeasured list risks a month of work on the wrong item.
- **Open point**: Whether the COSMIC payload boots on the Linux fallback kernel in QEMU
  with the same file set is documented for the mini PC ("Linux COSMIC wireless RAM
  boot") but was not re-checked here.

## R2. Deliver process faults as Linux-compatible signals on x86-64 (ADR)

- **Decision**: A user-mode #PF, #GP, #UD, #DE or other CPU exception that the kernel
  cannot resolve becomes a signal to the faulting thread: SIGSEGV, SIGBUS, SIGILL,
  SIGFPE or SIGTRAP, with Linux `siginfo` and a Linux x86-64 `rt_sigframe`
  (`ucontext` with full `gregs` and FP state). With no handler, only that process ends,
  with a death-by-signal wait status and a log line. `rt_sigreturn` honours a changed
  instruction pointer. Handlers are accepted for every catchable signal.
- **Rationale**: Spec Story 2 and FR-011. It is also the precondition for debugging
  everything else: without it each defect freezes the machine. Firefox installs SIGSEGV
  and SIGILL handlers when the first JS runtime is created and aborts if that fails.
- **Layering**: The frame layout, the exception-to-signal mapping and the default-action
  table are pure logic and go in `kernel-core` (next to `sigframe.rs`, which today
  describes the AArch64 frame) with host unit tests. The IDT stubs and the user-stack
  write stay in `hatos-kernel/src/x86_64/`.
- **Alternatives considered**: (a) Kill the process on any fault but deliver no
  signals. Rejected: Firefox's wasm and crash handling need real delivery, and it
  aborts when it cannot install handlers. (b) Extend the existing 440-byte private
  frame. Rejected: Firefox reads the standard `ucontext` offsets.
- **Relation to issues**: #139 and #140 describe this for AArch64. File an x86-64 issue
  that links them.

## R3. Replace the fixed 768 MiB window with a sparse per-process address space (ADR)

- **Decision**: Implement #408 properly: a per-process virtual address space of at
  least 128 GiB in which a mapping consumes memory only when a page is first touched,
  and a `PROT_NONE` or `MAP_NORESERVE` reservation consumes none. Memory is charged per
  resident page against a per-process and a system limit, and exhaustion returns
  `ENOMEM` or ends the offending process (FR-013).
- **Rationale**: Three independent needs converge on this. Firefox reserves 2044 MiB
  for JIT code in every process. WebAssembly reserves about 6 GiB per memory. And the
  on-device build (Story 4) needs it regardless: the wiki's own measurement for rustc
  shows single compiler runs above 800 MB, and linking the main Firefox library needs
  several GiB. An interim workaround would be thrown away.
- **Alternatives considered**:
  - *JIT-disable pref.* Works for the parent process only in ESR 153 and turns off
    WebAssembly, which FR-003 requires. Kept as a **bring-up aid only** (R1).
  - *HATOS-patched Firefox with a smaller JIT reservation.* Rejected as the product
    path: it runs a modified program instead of making HATOS compatible (R9), forces a
    HATOS name (R8), and does not help the on-device build.
  - *A larger fixed window.* Rejected: the docs say the window's backing is accounted
    per process, so a multi-GiB window per process does not scale to a multi-process
    browser on a 16 GiB machine. **Not verified** how much of today's window is
    populated lazily; check before design.
- **Layering**: Region bookkeeping (insert, split, merge, protect, account) goes in a
  new `kernel-core` module with host unit tests and a fuzz target. Page-table writes
  stay in `x86_64/`.

## R4. Shared, demand-paged file mappings and a page cache (existing #409)

- **Decision**: Treat #409 as a **start blocker**, in the same milestone as the address
  space (R3). A file mapped by several processes is read once and shared read-only;
  private writable pages are copied on write.
- **Rationale**: Firefox is installed outside the base image (R14), so its files are
  never in the boot archive, which is the only place the kernel maps in place today.
  Every other file is copied whole into each process on `mmap`. Without this change
  every Firefox process would copy a 158 MB library and archives of 43 MB and 54 MB.
  The on-device build has the same need for every compiler run.
- **Alternatives considered**: Put Firefox in the boot archive as an interim step. This
  was the earlier plan. Rejected: it contradicts R14, and it would only postpone the
  work. A throwaway boot-archive image is still allowed for the M0 measurement (R1),
  because that image is never shipped.

## R5. Shared memory for Firefox IPC: read-only reopen of memfd through `/proc/self/fd`

- **Decision**: Make `open("/proc/self/fd/N", O_RDONLY)` return a second, read-only
  description of the same memfd, and let `mmap` share a memfd read-only and at a hinted
  address. Generate `/proc/self/fd` as a real directory.
- **Rationale**: This is Firefox's preferred path and the smallest change. The fallback
  (`/dev/shm` plus `fallocate`) needs more kernel surface.
- **Alternatives considered**: Provide `/dev/shm` as tmpfs and `fallocate`. Deferred:
  useful later, not needed first.

## R6. A generated procfs and the small-syscall set are driven by the gap list

- **Decision**: Do not implement the predicted list of missing calls up front.
  Implement what the R1 gap list shows Firefox, GTK, GLib and Mesa actually request,
  in the order the bring-up reaches them. Reuse `kernel-core::resource` (limits,
  `getrusage`) and `kernel-core::procfs`, which already exist for AArch64, instead of
  writing x86-only copies. Known in advance and cheap, so done first: a main-thread
  stack of 8 MiB with a truthful `RLIMIT_STACK`, and `EINVAL` (not `ENOSYS`) for
  `prctl(PR_SET_SECCOMP)`.
- **Rationale**: The wiki lists these gaps as "not verified which ones Firefox calls
  at startup". The 256 KiB stack is the exception: Firefox assumes at least 1 MiB.
- **Constraint**: New x86 syscall behaviour must match the pinned Linux reference
  (Constitution III; #321 tracks the x86-64 matrix).

## R7. Use the unmodified Alpine `firefox-esr` build for Stories 1 to 3

- **Decision**: The Firefox that HATOS installs first is Alpine's `firefox-esr` binary
  package and its library closure, pinned by exact version and checksum, repackaged as
  an optional application (R14). HATOS defaults are applied through a preferences file
  in the application's defaults directory, not by rebuilding.
- **Rationale**: It is the only musl build that exists, it is unmodified, and it
  separates "does Firefox run on HATOS" from "can HATOS build Firefox".
- **Pinning**: Because the package carries its own libraries (R14), its package set is
  pinned independently of the desktop payload. It no longer has to wait for #433, but
  it uses the same pinning method so the two do not diverge.
- **Defaults to set** (all verified to exist in ESR 153.8.0): software rendering
  only (`widget.dmabuf.enabled=false`, `media.hardware-video-decoding.enabled=false`),
  portal file chooser (`widget.use-xdg-desktop-portal.file-picker=1`), WebAssembly
  huge memory off until R3 lands (`javascript.options.wasm_disable_huge_memory=true`),
  HTTP/3 off until `sendmmsg`/`recvmmsg` exist (`network.http.http3.enable=false`).
  Crash reporter disabled by environment (`MOZ_CRASHREPORTER_DISABLE=1`).
- **Alternatives considered**: Build on the host from source first. Rejected as the
  first step: it adds a build pipeline before anything is known to run. It remains the
  fallback if Alpine's package cannot be pinned or lags too far (FR-017, SC-010).
- **Update cadence** (maintainer, 2026-12-15): a new package within 14 days of
  Alpine publishing a security update, by a documented manual procedure (FR-017).
  HATOS follows Alpine, not Mozilla: Alpine 3.25 was one ESR release behind upstream on
  2026-12-15, and that lag is outside this commitment. The documentation says so.

## R8. Naming and provenance (ADR)

- **Decision** (maintainer, 2026-12-15): HATOS publishes the Firefox-branded binary
  that Alpine Linux distributes, byte-for-byte unmodified, under the Firefox name, with
  its distributor, exact version and checksum recorded. The maintainer accepts
  responsibility for that reading of Mozilla's trademark terms; this research did not
  assess it. Any Firefox that HATOS builds or modifies, including the on-device build,
  is built **without official branding** and under a HATOS name, following the
  project's rules for modified upstream code.
- **Consequence**: HATOS settings are applied only through files beside the binary
  (the preferences file and the launcher's environment). The package build verifies
  the binary's checksum against the pinned Alpine package, so an accidental change
  cannot be published under the Firefox name.
- **Licences**: Alpine records the package as
  `GPL-3.0-only AND LGPL-2.1-only AND LGPL-3.0-only AND MPL-2.0`. Each library in the
  package's private set needs its own entry in `config/licenses/`.

## R9. Linux application compatibility comes first; reducing C and C++ is follow-on work (ADR)

- **Decision** (maintainer, 2026-12-15): HATOS has two intentions that compete here:
  keeping C and C++ to a minimum, and running Linux applications. **This feature serves
  Linux compatibility.** The goal is that the stock Linux Firefox, its stock libraries
  and its stock build toolchain run on HATOS unchanged. Replacing or removing the C and
  C++ they bring is a separate, future effort and is not a requirement, a gate or a
  success criterion of this feature.
- **Consequences for this plan**:
  - When Firefox or one of its tools needs something, the fix goes in HATOS (kernel,
    procfs, payload), not in a patched or substituted program. A HATOS change to
    Firefox's source is a last resort and needs its own justification.
  - C and C++ third-party binaries in the optional payload are accepted without
    case-by-case justification: Firefox, GTK, NSS, ICU, the compilers, Python and
    Node.js. So is the small C glue that stock interfaces require (R10).
  - Kernel behaviour is judged against Linux: each contract clause is run on the Linux
    fallback kernel as the reference.
- **What does not change**: HATOS's own code stays Rust. `just check-no-c` keeps its
  current scope (HATOS guest crates and tools) and must keep passing. Licences and
  provenance for everything shipped are still recorded (R8).
- **Follow-on**: record the C and C++ this feature adds (packages and the plug-in) in
  one tracking issue, so the later reduction effort starts from a list.
- **Constitution impact**: Principle IV says guest userspace must not compile C except
  through approved, statically linked native libraries. That wording does not state
  the compatibility intention or the optional third-party payload. The ADR records this
  decision; the maintainer may also want a constitution amendment so that later
  features do not have to re-argue it. Tracked in the plan's Complexity Tracking table.

## R10. Audio: an ALSA plug-in that writes to the HATOS PCM device

- **Decision**: Add a small alsa-lib I/O plug-in and an `asound.conf` that make the
  default ALSA device write to `/dev/hatos-pcm`, built in the payload container the
  same way as the existing GStreamer sink (`gst-hatos-pcm.c`). Add the delay and
  writable-space queries the plug-in needs to the PCM device.
- **Rationale**: Alpine's Firefox is built with the PulseAudio and ALSA backends.
  ALSA needs one library that Firefox already requires (`libasound.so.2`); PulseAudio
  would need a daemon.
- **Alternatives considered**: A PulseAudio-protocol shim. Rejected: larger, and a new
  daemon. A Rust-only audio path. Rejected under R9: it would need a modified Firefox.
- **Scope note**: Sound output on the mini PC itself is not verified today (#390).
  Per the 2026-12-15 clarification, delivery is measured on the mini PC, so #390 is a
  blocker for Increment 1, not a follow-up.
  FR-008 applies only "where HATOS audio output is verified", so this item is tested in
  QEMU first and labelled so.

## R11. On-device build: a pinned developer bundle outside the base, staged progressively (ADR)

- **Decision**:
  1. The build tools come from a second, optional, checksum-pinned Alpine file set
     ("developer bundle": clang, lld, Rust, cargo, cbindgen, Python, Node.js, the WASI
     sysroot, make, and the development headers Firefox needs). Like Firefox, it is
     **not** part of the base image (R14, by inference). It is installed on the
     persistent data volume. The Firefox source tree and build output live there too.
  2. The build uses Alpine's recipe as the reference with PGO, LTO, debug symbols and
     tests off, and without official branding (R8).
  3. Capability is proven in steps, each with its own check, so that a failure names
     one tool: C compile and link; Rust compile; a cargo project; Python and Node.js
     start; Firefox `configure`; the standalone JavaScript shell; the full browser.
  4. The browser a developer builds is installed the same way as the prebuilt one: as
     a local package outside the base.
- **Rationale**: FR-019 requires every build tool to run on HATOS, and FR-020 requires
  a documented, repeatable way to obtain them. The stepwise proof follows R1.
- **Open design point**: how the bundle is delivered. A toolchain is several GiB and
  tens of thousands of files, far beyond Hat Rack v1's limits even after R14 raises
  them for Firefox, and compilers expect fixed paths for headers and libraries. The
  two candidates are a Hat Rack package class for large developer bundles, or a signed
  archive unpacked to a fixed prefix on the data volume with the tools pointed at it by
  a sysroot setting. **Not decided**: it needs the bundle's size and file count
  measured, and a check that the tools run from a non-standard prefix. Decide in M5.
- **Alternatives considered**:
  - *Put the tools in a developer variant of the base image.* This was the earlier
    plan. Rejected: it contradicts R14.
  - *Run a package manager on HATOS against the root.* Rejected: the root is an
    atomic image.
  - *Cross-build on the host and call it done.* Rejected: it does not meet the request.
- **Known requirements beyond Stories 1 to 3** (predictions, to be measured):
  R3 and R4 at full strength; hard links, symlinks and timestamps (#410); far more
  process slots and descriptors than 64 and 512; the on-device Rust toolchain work in
  #412; and a JIT-capable runtime for Node.js, which has the same fault, signal and
  address-space needs as Firefox.
- **Largest unknown**: build time. Threads of one process run in parallel, but
  separate processes do not run at the same time today. A Firefox build is thousands of separate compiler processes, so on
  one effective CPU the 24-hour target in SC-007 may not be reachable. Concurrent
  scheduling of separate processes is therefore planned as part of Story 4, and SC-007
  is confirmed or revised after the first measured partial build.
- **Resources**: Mozilla states 4 GB of memory minimum, 8 GB recommended, and 30 GB of
  disk. The mini PC's firmware reports 16 GiB.

## R12. Verification strategy

- **Decision**: Three layers, matching Constitution II and III.
  1. **Host unit tests** in `kernel-core` for all new pure logic (signal frames, fault
     mapping, address-space regions, procfs text, limits), with fuzz targets for the
     parsers and the region map.
  2. **x86 UEFI fixtures**: small static test programs run by the existing
     `smoke-x86-rust-uefi` harness, one per kernel capability, each also run on Linux
     as a control.
  3. **Desktop smokes**: `smoke-x86-firefox` starts Firefox in the COSMIC session in
     QEMU and passes when a local test server in the guest has received both the page
     request and a second request made by a script on that page; `smoke-x86-firefox-crash`
     sends a fatal signal to a content process and then to the parent and checks that
     the desktop and a second application survive (FR-028).
  Mini PC results are recorded separately and only after a run on the hardware.
- **Rationale**: A request made by page script proves the network, TLS-free page load,
  layout and JavaScript in one observable event, without depending on screenshots.
- **Alternatives considered**: Screenshot comparison. Kept as supporting evidence only;
  software rendering makes pixel comparison brittle.
- **Not verified**: Firefox's built-in crash-trigger pages in ESR 153. The smoke uses
  signals, which do not depend on them.

## R13. Sandbox: out of scope, recorded as a limitation

- **Decision**: Per the maintainer's answer on 2026-12-15, the first delivery runs
  without the content sandbox. Firefox detects this itself. File a `limitation` issue
  that links #326, #324 and #104, state it in the user documentation with usage advice,
  and add the `EINVAL` fix from R6 so that non-release builds also start.
- **Rationale**: FR-015 and FR-016.

## R14. Firefox is installed outside the atomic base image, as a Hat Rack package (ADR)

- **Decision** (maintainer, 2026-12-15, for the "outside the base" part): Firefox is
  not in the base image or the boot archive. It is an optional application installed on
  the persistent data volume. The mechanism is **Hat Rack**, the project's existing
  optional-application manager: signed packages, a store under `/var/lib/hatos/rack`,
  generations with rollback, launcher entries, and a base that stays read-only
  ([docs/hat-rack-format.md](../../docs/hat-rack-format.md)).
- **How Firefox fits the format**: Hat Rack already defines the pattern this needs:
  "An app that needs shared libraries can supply a static entry point that starts its
  private runtime from the payload. The package must include that runtime's complete
  library set and any app-specific trust material it needs." The packaged RustyWX uses
  it with private Wayland, XKB and libc libraries. The Firefox package is therefore a
  small static launcher plus Alpine's Firefox directory and its complete library set,
  with the launcher setting the library, schema, font and data paths to the payload.
- **Changes Hat Rack needs** (each is a format or policy change, so each belongs in the
  ADR and in `docs/hat-rack-format.md`):
  1. *Size limits.* V1 allows 64 MiB compressed, 256 MiB decoded and 4,096 entries per
     package. Firefox's own directory is 268 MB before any library. The limits must be
     raised, or a large-package class added. The package's real size and entry count
     were **measured on 2026-12-15** (see the measured block below). The earlier estimate of
     38 extra libraries assumed the desktop's libraries could be shared; a complete private
     set is larger.
  2. *Scope.* V1 "handles optional first-party applications". Firefox is third-party.
  3. *Desktop integration.* Rack's launcher integration is verified with the HATOS
     compositor. Listing and starting Rack applications from the COSMIC launcher is
     open work. Per the 2026-12-15 clarification, this feature delivers only the
     launcher entry (FR-009): Rack publishes a desktop entry and icon for an installed
     application where COSMIC looks for them, and withdraws them on removal. Install
     stays a terminal command (FR-009a). The graphical store is #356 and is not a
     dependency.
- **Measured, 2026-12-15** (T013 and T014; `just build-firefox-package`; the lock is
  `config/firefox/packages.lock`, generated by `scripts/firefox_lock.py` in the Alpine 3.25.0
  base image pinned by digest):
  - *Closure.* `firefox-esr` 153.8.0-r0 from Alpine's community repository. With its
    dependencies, 123 packages, including `musl`, `busybox` and `ssl_client`, which an empty
    root pulls in.
  - *Source tree.* 997 regular files (445,875,798 bytes), 221 symbolic links and one link to
    a directory (`xkeyboard-config-2`). Hat Rack v1 rejects links, so the payload stores each
    link as a copy of its target, and the directory link as copies of the 74 files beneath it.
  - *Payload, re-measured 2026-12-18 after the #513 re-pin.* 1,518 files and 228 directories, so
    **1,746 entries** (limit 4,096). 563,021,576 file bytes (536.9 MiB). **564,305,920 bytes as an
    uncompressed ustar archive (538.2 MiB; limit 256 MiB). 214,764,929 bytes gzipped (204.8 MiB;
    limit 64 MiB).** On 2026-12-15 these were 1,739 entries, 563,128,320 and 213,121,172 bytes; the five
    files the build adds account for the difference, and the 123 locked packages total the same size. The
    copies of links and of the linked directory add 115,972,953 bytes.
  - *Link closure.* Entries reached by following DT_NEEDED from the launcher, from
    `libxul.so` (the launcher `dlopen`s it: it imports `dlopen` and names the file) and from
    the musl loader: 88 files, 211,018,688 bytes. The other 909 regular files (234,857,110
    bytes) are `runtime=yes`. Some are loaded with dlopen (for example `libsoftokn3.so`, GDK
    pixbuf loaders, Mesa drivers and FFmpeg). Some are read as data, and some are unused by
    Firefox (for example `pkgconfig` and `aclocal`). Each `runtime=yes` entry needs a decision
    before the set is pruned.
  - *Path characters.* Six paths contain `+`: `lib/libstdc++.so.6` (two files) and the glycin
    loaders under `2+/`. Hat Rack v1 accepts only letters, digits, dots, underscores and
    hyphens, so the format must allow `+` or the upstream names must change.
  - *Conclusion.* The package exceeds both v1 byte limits: 2.1 times the decoded limit and
    3.2 times the gzip limit, before the manifest. The limits must be raised (T055), or the
    set pruned. The link closure alone is 211 MB decoded, which fits the decoded limit. Its
    gzip size is not measured yet.
  - *Fixture controls, measured 2026-12-18 (T036).* K1 and K2 pass on the Rust kernel and on the
    Linux 7.3.7 control. K5 passes on both after the stack change in T034. K7 passes on the Rust
    kernel and fails on Linux at `AF_NETLINK` ([#103](https://github.com/OpenHATOS/hatos/issues/103)).
    Details are in [docs/x86-linux-abi.md](../../../docs/x86-linux-abi.md#fixture-controls-k1-k2-k5-k7).
  - *Not measured.* That two builds are byte-identical (T090). A Rack store was not built:
    `rack-pack.py` refuses the payload (below).
  - *Relocation, measured 2026-12-15 (T016; `scripts/firefox_relocate_linux.py`, Linux fallback
    kernel).* The payload was hard-linked into a store layout: Alpine's `/usr/lib` became `lib/`
    and `/usr/lib/firefox-esr` became `lib/firefox-esr/`. The store was written into a test-only
    1 GiB copy of the data volume with `debugfs`, and two files were read back at their exact
    sizes. The shipped volume (256 MiB) is unchanged. The record is
    `build/firefox/relocate/firefox-esr-153.8.0-r0-linux-relocated-20261215T233242Z.json`.
    1. *Rack refusal.* `rack-pack.py` exits 1: `invalid payload path: libexec/glycin-loaders/2+`.
    2. *Launcher.* `bin/firefox-esr` is Alpine's `/bin/sh` wrapper, which execs
       `/usr/lib/firefox-esr/firefox-esr`. It fails with `Exec format error`, because the Linux
       guest has no `/bin/sh`. The shipped launcher cannot be used. R14's "small static launcher"
       is therefore a requirement, not a description of the current payload.
    3. *Direct exec and `/lib/ld-musl-x86_64.so.1`.* `readelf` shows that `firefox-esr` and
       `glxtest` both request `/lib/ld-musl-x86_64.so.1` as their interpreter. The Linux guest
       has no file there. Direct exec returns status 127, and Firefox's spawn of `glxtest` fails
       with `ENOENT`. Either the base image provides that loader, or the package runs its ELFs
       through its own loader. This is not decided.
    4. *Loader in `lib/`.* Running the store's loader with `--library-path` prints
       `Couldn't load XPCOM.` and exits 255. Firefox finds `libxul.so` through `/proc/self/exe`,
       which under a loader is the loader, so the search starts in `lib/`. Required layout: a
       copy of `ld-musl-x86_64.so.1` in `lib/firefox-esr/`, beside `libxul.so`. This is a layout
       change, not an environment setting.
    5. *With the loader beside `libxul.so`.* `firefox-esr --version` prints
       `Mozilla Firefox 153.8.0esr` and exits 0.
    6. *Environment settings, headless runs.* `FONTCONFIG_FILE=<store>/etc/fonts/fonts.conf`
       **is needed**: without it fontconfig prints `Cannot load default config file: File not
       found`, and with it that line is absent. The file is in the payload. `XDG_DATA_DIRS` and
       `GSETTINGS_SCHEMA_DIR` were set in the environment variant but **not tested separately**,
       and the run shows no output that depends on them. The `glxtest` `ENOENT` in item 3 is
       the only other path that fails.
    7. *Stop step.* The guest's shell returns an empty pid for a background job, so the runner's
       `kill` did nothing. The headless runs continued until the guest powered off. Their output
       is taken from the log, not from a clean exit.
    8. *Not verified.* The Rack store; GTK, pixbuf and NSS settings; child-process and GUI
       behaviour beyond the headless start.
- **Consequences elsewhere in this plan**:
  - R4 (shared file mappings) becomes a start blocker; the boot-archive interim is gone.
  - The package carries its own libraries, so it is pinned independently of the
    desktop payload (R7), and a base update cannot silently change what Firefox links
    against (FR-024a).
  - Hat Rack's base-API check is the place where a base that is too old or too new for
    the Firefox package is detected (FR-024a).
  - Fonts: the package carries the fonts Firefox needs that the base lacks, or the base
    gains them. Undecided; FR-007 is met either way.
  - The ALSA plug-in (R10) ships inside the Firefox package's private runtime, because
    the private alsa-lib is the one that loads it. The PCM device change stays in the
    kernel.
- **Not verified, partly answered**: that a relocated Firefox finds everything through
  environment settings alone. The measured relocation (above) shows that the loader must
  sit beside `libxul.so`, which is a layout change, and that `/lib/ld-musl-x86_64.so.1` is
  needed by two ELFs. Fontconfig is the only environment setting measured so far. Still
  open: GTK settings schemas, NSS modules, pixbuf loaders and Firefox's own child-process
  launches. Alpine builds it for fixed system paths. This is checked first on the Linux
  fallback kernel, where Rack is already verified, so a relocation problem is not mistaken
  for a kernel gap.
- **Alternatives considered**:
  - *Unpack a tree under `/usr/local`, which system updates preserve.* Rejected: no
    signature, no rollback, no launcher integration, and it would be a second
    installer beside Hat Rack.
  - *Depend on the desktop payload's libraries to keep the package small.* Rejected:
    Hat Rack packages "do not supply ... shared runtime dependencies" and do not
    consume unversioned ones; a base update could then break Firefox (FR-024a).
  - *A separate system-extension image.* Rejected: a new mechanism for one application.

### Re-measurement after the K8 to K15 work (T015, T052, T053)

Headless `just firefox-gaps` on the x86-64 Rust kernel, at HEAD `f1ec262` plus the
uncommitted changes of branch `phase4-gaps2`. Each run rebuilt the throwaway image.
Counts come from `build/firefox/gaps/<run>.json`, taking entries whose `process` is
`firefox-esr`. An entry is one distinct key, so the count is the number of keys.

| Run | Kernel state | `firefox-esr` keys | Where Firefox stops |
|---|---|---|---|
| `...f1ec262c002b-20261216T031604Z` | HEAD, cap 128 | 128 (cap reached) | SIGSEGV at address 0, `pc=0x100175a36da` in libxul (`MOZ_CRASH` after the socketpair check) |
| `...f1ec262c002b-20261216T032152Z` | cap 1024, fault map | 243 | same `pc` and region |
| `...f1ec262c002b-20261216T034722Z` | final (K10, K13, K14, K15 refusal logged) | 736 | SIGSEGV at address 0, `pc=0x10000036909` in `firefox-esr` (`mozalloc_abort`) |
| `...b77c933b6c57-20261216T050706Z` | HEAD `b77c933` (K10 to K14) plus K15 (`ARCH_SET_GS`, `ARCH_GET_GS`) | 1025 | no abort. The probe did not reach its end marker in 601.9 s (`outcome timeout`). Two child SIGSEGVs, see below |

The run IDs are the image's commit (`f1ec262` for the first three runs, `b77c933` for the last),
not the working tree. The image was built from the working tree each time, so the run includes
the changes.

What changed for Firefox between the first and last run:

- The socketpair crash is gone. The first run's `pc` was `MOZ_CRASH("can't create crash
  reporter socketpair()")`. The cause was `setsockopt(SO_PASSCRED)` on AF_UNIX returning
  `ENOTSOCK` (K13). The last run does not reach it.
- `readahead` (187) and `membarrier` (324) are no longer refused (K10). Neither appears in
  the last run.
- The last run stops in a WebAssembly runtime abort. The runtime calls
  `arch_prctl(ARCH_SET_GS)`, which the kernel refuses with `EINVAL` (`kind=option
  name=158:0:4097`). The runtime then prints `wasm_rt_syscall_set_segue_base error: Invalid
  argument` and `Redirecting call to abort() to mozalloc_abort`, which writes to address 0.
  This was K15. K15 is now implemented (`ARCH_SET_GS` and `ARCH_GET_GS`, with a per-thread GS
  base). The run `...b77c933b6c57` no longer logs `158:0:4097`, and it no longer stops in the
  WebAssembly abort.
- A child process, `firefox-esr` pid 142, also took SIGSEGV earlier in that run, at address
  0x18 in libxul (`pc=0x10015e99932`). It was not triaged. The main process (pid 11) was
  the one that aborted.

Refusals measured in the last run (not implemented, see K16 and K17): `prctl` option 15
(`PR_SET_NAME`) 178 times and `PR_SET_VMA` 61 times; `/proc/<pid>/statm`, `smaps`,
`oom_score_adj`, `/proc/self/cgroup`, `/dev/urandom`, several `/sys` paths and some `/etc`
files as `ENOENT`; `ENOSYS` for syscalls 7, 24, 60, 86, 88, 93, 95, 99, 140, 202, 229 and 328.
`/proc/self/stat` and `prctl` option 22 are no longer refused (K6, K7, K11).

Limits of this measurement:

- The gap log records only `ENOSYS`, `ENOENT`, prctl and setsockopt and arch_prctl refusals
  (K8). It does not record `EMFILE`, `EAGAIN`, `ENOMEM` or `ENFILE`, so the process, task
  and descriptor limits (T053) cannot be checked from this run. Their values are in
  `docs/kernel-build.md`.
- The run `...b77c933b6c57` stopped at a timeout, not at an abort. The probe's end marker did not
  appear within 601.9 s (`outcome timeout`), and the `summary.json` reports `fault lines 0`, which
  counts kernel faults only. Its partial gap list has 1822 keys, 1025 for `firefox-esr`: 1005 paths,
  17 ENOSYS syscalls and 3 options. The serial log has two child SIGSEGVs: `pid=143 tid=155` at
  address `0x1b8` (`pc=0x10015e99936`) and `pid=149` at address 0 (`pc=0x100173dbc29`). Pid 11, the
  main process, has no failure line. The serial log also repeats `syscall unimplemented=0x82`
  467,280 times, which looks like a loop. It is not triaged. The run does not show whether
  Firefox would have reached its end marker with more time.
- The application-processor path of the GS base is not proven by the K15 fixture: a wrong base
  written on an application processor was not detected. See
  [kernel build notes](../../../docs/kernel-build.md#per-thread-gs-base-contract-k15).
- Only the headless path was run. The Linux fallback kernel has no gap log, so T015 is not
  complete (it needs both kernels).

### Re-measurement after K18 and the K19 fix (T052, T053)

Headless `python3 scripts/firefox_gaps_run.py` (the body of `just firefox-gaps`) on the x86-64 Rust
kernel. The run IDs carry HEAD `b30713e`. The "before" image was built from that HEAD, and the
"after" image from HEAD plus the K19 change, which is not yet committed. Each run rebuilt the
throwaway image first, with `just build-firefox-throwaway` (about 3m45s), and took about 1m20s to 1m40s.

| Run | Kernel state | `firefox-esr` keys | Where Firefox stops |
|---|---|---|---|
| `...b30713ec49a9-20261216T072712Z` (before) | K15 and K18, no pwritev2 | 1021 | Probe ended (status 143, the probe's own `kill` after 60 s). Two child SIGSEGVs and no page. |
| `...b30713ec49a9-20261216T074332Z` (after) | as before, plus K19 | 1023 | Probe ended (status 143). One child SIGSEGV, the same `MOZ_CRASH(failed to fork)`. No page. |

What the before run showed, and what changed:

- **`rt_sigsuspend` (130) is gone.** The before run has 0 `unimplemented=0x82` lines, against
  460,629 in the older log `...b77c933b6c57-20261216T050706Z` (issue #474 quotes 467,280 for
  another run). K18 fixed this loop.
- **`pwritev2` (328) was the largest loop.** The before run refused it with `ENOSYS` 5,301 times,
  all in the main process (pid 11), from just after its `cache2/index.tmp` open. The K19 change
  takes it to 0 (contract K19). The caller was not identified, and Firefox's behaviour after the
  change is shown only by the counts above.
- **Probe end.** The probe (`config/firefox/throwaway/hatos-firefox-probe.sh`) runs
  `firefox-esr --headless --no-remote --profile /tmp/hatos-firefox-probe about:blank`, sleeps 60
  s, and sends SIGTERM. Status 143 is the normal end. The probe does reach its end marker.
- **Banner, profile and window.** The banner `*** You are running in headless mode.` prints in
  both runs. The profile directory is in use: `cache2`, `storage` and `chrome/idb` paths are
  opened, and their misses are `ENOENT`. Neither run shows a Firefox window, and both load only
  `about:blank`. A page load is not reached. The end marker and `about:blank` do not prove a window.

**The top remaining blocker: a `fork` refused in a Firefox child (resolved by K20; see the next
section).** In both runs a child
`firefox-esr` (pid 151, and pid 448 in the before run) takes SIGSEGV at address 0 with
`pc=0x100173dbc29`. The main process does not fail. Symbolised with
`build/firefox/payload/firefox-esr/libxul.so`: the mapping base is `0x10012e00000`, so the PC is
`libxul+0x45dbc29`. The instructions there store a `MOZ_CRASH` message pointer, then write the line
number `0x10e` (270) to address 0. The message is the string literal `MOZ_CRASH(failed to fork)`.
So the child's `fork` returned an error and Firefox aborted. The kernel does not log the error:
K8 records `ENOSYS`, `ENOENT`, options and some `setsockopt` results, but not `EAGAIN` or `ENOMEM`
(R14, "Limits of this measurement"). The candidates in `hatos-kernel/src/x86_64/user.rs` are:

- `fork_child` (about line 1068): `EAGAIN` when `VFORK_PARENT` is set, or when
  `process_slots_full` is true. That check counts process groups of runnable tasks against
  `PROCESS_SLOTS` (64 in the COSMIC image, because `x86-cosmic-memory` implies
  `x86-desktop-memory`), minus the exited children not yet reaped. Its runnable cap is
  `RUNNABLE_LIMIT` (512), and the runnable queue counts threads as well as processes.
- `ENOMEM` from `runnable.try_reserve`, `new_image` or `space.copy_from`.

Which one applies is not established. The next step is to log the refused `fork` with its errno
and the counts, then decide. Raising `PROCESS_SLOTS` or `RUNNABLE_LIMIT` (T053) or changing the
single global `VFORK_PARENT` gate is a design choice. It is not made here. The fault at pid 145
(address `0x1b8`, pc `0x10015e99936`, `libxul+0x3019936`, seen once, in the before run) is not
explained by this and is tracked separately.

**The throwaway measurement tool.** `scripts/firefox_gaps_run.py` exited 2 in the before run.
QEMU was stopped with its last serial line half written (`HATOS gap: kind=path na`), and
`firefox_gaps.build_gap_list` rejects that line, so no gap list was written. The `summary.json`
reports `fault lines 0` for that run, although the log has a SIGSEGV failure record. The fault
count looks only for `HATOS x86 kernel: exception vector=` lines. For the before run the gap list
was rebuilt from the same serial log with the partial final line dropped. The after run wrote its
gap list normally. Both problems are in #455.

Limits of this re-measurement:

- One run each, with `about:blank` only. The probe has no page load and no window check.
- The 1 minute probe is short, so counts after 60 s are not measured.
- `PR_SET_NAME` (option 15) is still refused: 1027 times before, 657 after. #470 tracks it.
  `PR_SET_VMA` (option `1398164801`) is refused 155 and 182 times.

### Re-measurement after the K20 fix (#481)

Issue #481 asked which limit refuses the child's `fork`. The K8 gap log now records every refused
`fork`, `clone` and `execve` with its errno and a reason class (`kind=process`, contract K8 and K20),
and a `HATOS process refusal:` line gives the counts the refusal was measured against. The first
run with that logging is the **before** run (`...k20-before-20261216T075619Z`, the tree at `5f4d242`
plus the logging, before the fix). The **after** run (`...k20-after-20261216T080306Z`) is the same
probe on the fixed tree. Each run rebuilt the throwaway image (about 3 min 45 s) and ran the probe
for 60 s (`scripts/firefox_gaps_run.py`, wall time 74.6 s and 76.9 s).

The refusal, from the before run's serial log:

```text
HATOS gap: kind=process name=57:process-slots result=EAGAIN pid=151 comm=firefox-esr
HATOS process refusal: call=57 reason=process-slots errno=EAGAIN pid=151 runnable=118 runnable_limit=512 groups=19 process_slots=64 exited=45 vfork_pending=false frames_used=106003 frames_total=1751602
HATOS gap: kind=process name=57:process-slots result=EAGAIN pid=467 comm=firefox-esr
HATOS process refusal: call=57 reason=process-slots errno=EAGAIN pid=467 runnable=122 runnable_limit=512 groups=19 process_slots=64 exited=45 vfork_pending=false frames_used=104973 frames_total=1751602
```

Reading the numbers:

- **The limit that refused it is `PROCESS_SLOTS`, through the unreaped exits.** The old check
  allowed `groups < PROCESS_SLOTS − exited`, so `64 − 45 = 19`, and the nineteenth live process
  group was refused. The live count was 19 and the limit was exactly reached. Those 45 exited
  children had not been waited for. They are not live, so they should not have counted (K20).
- **The other limits were not reached.** The runnable queue held 118 and 122 of 512 tasks. No
  vfork child was pending. The frame pool was 6 % used, so the eager copy on fork (`copy_from`) did
  not run out of frames. No fork was refused with `ENOMEM`.
- **The cause is a logic error in the accounting, not a limit to raise.** A bigger `PROCESS_SLOTS`
  would have delayed the refusal only. The fix (K20) counts live process groups only, and keeps
  an unreaped exit as one 440-byte `ChildExit` on the kernel heap. The table is no longer a static
  array of `PROCESS_SLOTS` entries, so an exit cannot fail for lack of a slot. No ADR was needed,
  because the interface and the limit values are unchanged. The memory note is in
  [kernel-build.md](../../../docs/kernel-build.md#process-task-and-descriptor-limits-t053).
- **Who held the exits is not known.** The before run did not record which parent held the 45
  exits, because the `exited_by_parent` field was added with the fix. In the after run the census
  points show 1 or 2 unreaped exits, held by parents 2 and 11 (`2:1,11:1`). Pid 1 reaps adopted
  children every 50 ms (`crates/hatos-init/src/process.rs`). The fork no longer depends on the
  answer, but a follow-up should find which live parents do not wait for their children.

Before and after (the same probe, 60 s, `x86-cosmic-memory`):

| Measure | Before (`...075619Z`, no fix) | After (`...080306Z`, K20) |
|---|---|---|
| Probe outcome and status | ended, 143 | ended, 143 |
| Kernel fault lines (`HATOS x86 kernel: exception`) | 0 | 0 |
| `HATOS failure` records (child SIGSEGV) | 2 (pid 151 and pid 467, at address 0 in libxul, `MOZ_CRASH(failed to fork)`) | 0 |
| Refused `fork` | 2, `57:process-slots` `EAGAIN` | 0 |
| `kind=process` keys | `57:process-slots` ×2, `59:load` `ENOENT` ×2 and `EUNKNOWN` (exec of `sh`, now `ENOEXEC`) | `59:load` `ENOENT` (cosmic-greeter, dbus), `ENOEXEC` (sh) |
| `firefox-esr` processes (distinct pids) | 92 (highest pid 729) | 480 (highest pid 2999) |
| `firefox-esr` keys (distinct) | 1025 | 1022 |
| Entries in the gap list | 1819 | 1925 |
| Total `ENOSYS` refusals of `firefox-esr` | 575 | 1893 |

The after-fix run is not a regression of the refusal counts: its higher `ENOSYS` total comes from
Firefox running for the whole 60 s instead of stopping at the child's abort. The remaining
`ENOSYS` list is the next work (K16, K17): `prctl` option 15 (`PR_SET_NAME`, 4,605 times), syscalls
95, 140, 247, 281, 229, 98, 93 and 202. Firefox still does not load a page: the probe loads only
`about:blank`, so the first page load (the acceptance criterion in #481) is not measured yet.

The K20 fixture reproduces the cause without Firefox: `tests/x86-k20-fork-zombies.rs` (contract
`k20`, plain x86-uefi build with 32 slots). Twenty unreaped exits leave 12 live slots, and the
thirteenth live fork was refused (`HATOS K20 fork zombies: live fork refused, index 13`) before the
fix. After it, all sixteen forks succeed.

### Re-measurement after K21 to K23 (#469, #470)

Run `firefox-esr-153.8.0-r0-rust-headless-k21-after-20261216T085637Z` (`just firefox-gaps`, probe
`--timeout 900`, Rust kernel, throwaway image sha256 `86d31eda…`). The before run is
`firefox-esr-153.8.0-r0-rust-headless-k20-after-20261216T080306Z`, the last measurement before
this change. Both are on the same image family; the throwaway image was rebuilt for this run, so the
image hash differs from the K20 run (`978359d1…`).

| Measure | Before (K20 after) | After (K21 to K23) |
|---|---|---|
| Entries in the gap list, all processes | 1925 | 1856 |
| `firefox-esr` keys (pid in the name) | 1022 | 1020 |
| `firefox-esr` keys, pids normalised | 907 | 907 |
| `firefox-esr` refusals, `option` / `syscall` / `path` | 4800 / 1893 / 8225 | 1 / 10 / 9826 |
| `firefox-esr` processes (distinct pids in the serial log) | 480 | 576 |
| `HATOS failure` / `MOZ_CRASH` lines | 0 / 0 | 0 / 0 |
| Probe outcome and wall time | ended, status 143, 76.9 s | ended, status 143, 87.5 s |

The kernel's own `syscall unimplemented=` lines (serial log, all processes) show the calls that
K21 to K23 implement:

| Syscall or prctl | Before | After |
|---|---|---|
| `prctl` (157) | 4845 | 8 |
| `umask` (95) | 597 | 0 |
| `getpriority` (140) | 381 | 0 |
| `waitid` (247) | 299 | 0 |
| `clock_getres` (229) | 209 | 0 |
| `getrusage` (98) | 66 | 0 |
| `fchown` (93) | 61 | 0 |

In the `firefox-esr` gap list, the removed keys are `prctl` option 15 (`PR_SET_NAME`, 4605 times)
and option 1398164801 (`PR_SET_VMA`, 194), syscalls 93, 95, 98, 140, 229, 247 and 281 (`epoll_pwait`,
230), and the `/dev/random` and `/dev/urandom` (`ENOENT`, 182 for urandom), `/proc/self/cgroup`,
`/proc/sys/crypto/fips_enabled` paths.

Also absent in this run, with no change made to those calls: `futex` (202, 33 times before), syscalls
24, 60 and 228 (6, 1 and 10 before). The kernel logged none of them, and no `firefox-esr` entry
remains. They are not claimed as fixed: one run can differ, and the futex refusal cause is not
triaged. A second run is needed before any claim.

Still refused for `firefox-esr` in this run (gap list):

- `prctl` option 1499557217 (`PR_SET_PTRACER`): `ENOSYS`, 1 time.
- `link` (86): `ENOSYS`, 6 times. `symlink` (88): `ENOSYS`, 2 times. `gettimeofday` (96): 1 time.
  Syscall 252: 1 time. These are not in the K21 to K23 scope and were not triaged here.
- Paths: `/.drirc` and `/dev/nvidia-caps` (230 each), font and home-directory files under `/.cache`,
  `/.config`, `/.local` and `/.fonts`, and per-pid `/proc/<pid>/statm`, `smaps`, `maps`,
  `oom_score_adj` and `stat` for pids other than the caller. These are `ENOENT`, the Linux errno for
  absent paths, and HATOS serves procfs for the calling process only (K6). Recorded as limits in K16.

The `path` count rose from 8225 to 9826. The new list has NSS database probes (`cert9.db`,
`key4.db`, `logins-backup.json`) and `/tmp/hatos-firefox-probe` profile files that the K20 list does
not, so Firefox got further into profile setup in this run. The path counts are not comparable.

Not done in this change: `fchownat` (260) is still not routed (it needs `dirfd` resolution); the
`futex` operations are not triaged (see above); `PR_SET_PTRACER`, `link`, `symlink`, `gettimeofday`
and syscall 252 are open; and the Firefox launcher still does not run Firefox on the guest (see
[docs/firefox.md](../../docs/firefox.md)).

Issues #469 (K16, paths) and #470 (K17, syscalls and prctl) are commented, not closed.

### Guest smoke T061: the SIGSEGV at address 0 (#487, 2026-12-16)

Diagnosis by measurement. Three guest runs of the rack launch crashed at the same PC before the fix
(`…091553Z`, `…092403Z` with `about:blank`, `…093219Z`). The kept data volume of the last one holds the
installed package, so the evidence below comes from those files.

1. **Argv and environment, probe against rack.** The throwaway probe runs `/usr/bin/firefox-esr`
   directly with the base loader, `--headless --no-remote --profile /tmp/hatos-firefox-probe about:blank`,
   `MOZ_HEADLESS=1 MOZ_CRASHREPORTER_DISABLE=1`, and no `HOME`. The rack launch runs the launcher, which
   execs `ld-musl-x86_64.so.1 --library-path <payload>/firefox-esr:<payload>/lib <payload>/firefox-esr/firefox-esr`
   with `FONTCONFIG_FILE`, `XDG_DATA_DIRS`, `GSETTINGS_SCHEMA_DIR` and `MOZ_CRASHREPORTER_DISABLE`, and
   the smoke also sets `HOME=/root`. `rack run` adds `HATOS_APP_DATA_DIR` and execs the launcher with its
   cwd and uid unchanged (root in both). The profile is on `/data` in the rack run and in `/tmp` in the
   probe. The `about:blank` diagnostic also crashes under rack, so the URL and the page load are not the
   trigger. The two launches differ in the loader, `/proc/self/exe`, the library set, the profile
   location and those environment settings.
2. **Symbolisation.** The fault record's PC is `0x1001719e1c7` and the address is 0. The fault map
   region starts at `0x1001553f000`, the first page of libxul's read-execute segment (VA
   `0x263f000`), so the module base is `0x10012f00000`. The PC is libxul VA `0x429e1c7`. The earlier
   note said `0x429d1c7`: that address is inside an instruction, and `0x429e1c7` is an instruction
   boundary. The instruction stores `0x7a` (122) to address 0 with `%rax` zero. That is a
   `MOZ_CRASH`: a deliberate abort. The helper at VA `0x429e2a0` is SpiderMonkey's start-up. Its
   strings are the failure messages of its steps (`js::InitDateTimeState() failed.`,
   `ICU4CLibrary::Initialize() failed`, `js::jit::InitializeJit() failed.`, `js::wasm::Init() failed.`,
   and others). It returns the failing step's message, and the caller passes it to `MOZ_CRASH`. The
   message is not printed (the crash reporter is disabled), so the failing step is not captured
   directly. libxul has no `.symtab` and no debug sections, so these names come from the strings only.
3. **Last events before the fault.** The gap log shows the ICU data lookups
   `/usr/share/icu/78.3/icudt78l/cnvalias.icu` and `/usr/share/icu/78.3/icudt78l.dat` as refused
   (serial lines 1900 and 1901; the failure record is line 1902). The package ships the file as
   `share/icu/78.3/icudt78l.dat` (icu-data-en 78.3-r0, runtime=yes in the lock), but nothing set
   `ICU_DATA`, and ICU's compiled-in data directory is `/usr/share/icu/78.3`. The probe's image has
   the payload under `/usr`, so its `icudt78l.dat` lookup succeeds (no refusal for that file in its
   log). The ICU libraries (`lib/libicuuc.so.78.3` and the rest) are in the payload and contain the
   `ICU_DATA` lookup, and `libicudata.so.78.3` is the 9040-byte stub, so the data is what is missing.
4. **Fix and three runs.** The launcher now sets `ICU_DATA=<payload>/share/icu/78.3`, the payload gate
   requires `share/icu/78.3/icudt78l.dat`, and the package was rebuilt from the same lock. In the fixed
   build, Firefox stays alive for 60 seconds with no fault line and no refusal of `icudt78l.dat`, and
   the ICU lookups go to the payload directory. Smoke runs `…095749Z` and `…102757Z` both reach
   `probe_end` status 0. A third run (`…101551Z`) timed out in `rack install` while the host load
   average was about 30 (another project's QEMU and builds were running). It was not a Firefox failure,
   and it did not reach the Firefox start. A retry after the load fell (`vm-3002848`) matched the
   runs that passed. The page is still not loaded (0 requests), for the reason in item 5.
5. **Next blocker.** Content processes do not start. Each tab fails with `Failed to launch tab
   subprocess`, and the loader prints `cannot load -contentproc`. Firefox starts children with
   `/proc/self/exe`, which under the package's loader is the loader, so the loader treats `-contentproc`
   as a program path. This is not fixed. The launcher's loader design (ADR 0004) does not yet cover
   child processes. No issue is filed yet.

**Not established.** The Linux fallback relocation runs (`…20261215T233242Z`, and `…20261216T100728Z`
on the current payload) ran Firefox headless for 60 seconds with the same missing ICU data and no
`ICU_DATA`, and did not crash. So the missing file alone does not abort Firefox on the Linux fallback.
What makes it fatal on HATOS is not measured. Also not measured: `SIGTERM` gives status 0 on Linux and
143 on HATOS, which suggests Firefox's shutdown handler is not installed or not run on HATOS.

### Guest smoke after K25: the IPC refusals are gone; the page's script is not requested (#492, 2026-12-16)

Runs are in `build/firefox/smoke/`. Each is one `just smoke-x86-firefox`.

| Run | Kernel state | Result |
|---|---|---|
| `...111644Z` | before K25 (measurement) | `getsockopt(SO_SNDBUF)` refused as `55:1:7` `ENOPROTOOPT` 67 times, with 65 `pipe error: Not supported`. The refused `sendmsg` calls passed `SOCK_SEQPACKET` descriptors (`file=seqpacket`). Page requests: 0. |
| `...112759Z` | K25 | Clean run. Base image, base guest, import, install, firefox-start (pid 69), alive for 60 s, page request **PASS**. Script request **FAIL** (0). Overall FAIL. |
| `...113916Z` | K25, plus the thread-aware gap-log check | The probe hit its 600 s timeout while the host load average was 15 to 24 (other projects' builds). Alive FAIL (no ALIVE marker), page request 1 (`/`), script request 0. It does not replace the run above. |

What the clean run (`...112759Z`) shows:

- The IPC errors are gone. The serial log has no `pipe error`, no `Unable to determine pipe buffer size`,
  no `55:1:7` and no `sendmsg` refusal. The socket buffer options and descriptor passing are the fix (K25).
- Firefox reaches the host test server. `server.log` has one request, `{"path": "/"}`.
- The page has one script, `/app.js`, and Firefox never requests it. The gap log does not show a refusal that
  explains this. The cause is not established. It is filed as [#493](https://github.com/OpenHATOS/hatos/issues/493).
- Four `Exiting due to channel error.` lines remain, after the alive check. Their cause is not established.

The `recvmsg` lines (`47:0:1073741824`) that looked like refusals in the first two runs were not this call's
results. The K8 check compared process ids, so a blocking `recvmsg` that switched threads logged another
thread's saved result. The check now compares thread ids. The third run has no such line (see K25 in
`contracts/kernel-abi.md`). The run does not show whether the saved results reached userspace.

T061 stays open. `smoke-x86-firefox` does not pass.

### Diagnosis of the missing script request (#493, 2026-12-18)

Full table and method in [docs/firefox.md](../../docs/firefox.md#guest-smoke-t061).

- The four `Exiting due to channel error.` lines come after the probe's SIGTERM, so they are shutdown
  artefacts, not a content-process death during the page load.
- The page's script is requested once the page loads. With a 150 s window the server logs `/`, then
  `/app.js`, then `/favicon.ico`. The script request is not blocked by IPC, memory or a kernel refusal.
- In a 60 s window on the K25 tree, Firefox's start-up requests queue on the cache path (`AwaitingCacheCallbacks`,
  20 s wait timer), and the test page is the sixth in that queue. Its cache callback arrived at the kill. The
  cause in the cache I/O path is not measured ([#512](https://github.com/OpenHATOS/hatos/issues/512)).
- On the rebased tree (`link` and `symlink` implemented in `2ba96a1`), the default 60 s smoke passes in
  two runs (`…044439Z`, `…045146Z`). The K25 tree logged `link` as ENOSYS ten times from the content
  processes. The correlation is recorded, not a proven mechanism.
- The package recipe was blocked by five Alpine archives that returned 404 ([#513](https://github.com/OpenHATOS/hatos/issues/513)).
  On 2026-12-18 the lock was regenerated (`scripts/firefox_lock.py`): busybox, busybox-binsh and ssl_client
  moved to 1.38.0-r13, libtasn1 to 4.21.0-r1 and sqlite-libs to 3.54.1-r1. `just build-firefox-package` passes
  again, and `just firefox-lock-check` finds all 123 archives. T061 stays unchecked until `just smoke-x86-firefox`
  passes on the re-pinned package.

### Fonts, certificates and name resolution in the guest (T079, T082, 2026-12-18)

- **Fonts (T079, verified in QEMU)**: `font-dejavu` 2.37-r6 is in the package. In the guest the package's
  fontconfig maps `sans-serif`, `serif` and `monospace` to DejaVu Sans, DejaVu Serif and DejaVu Sans Mono, each
  under the package's `share/fonts/dejavu/` (run `...161830Z`: `font-sans-serif`, `font-serif`,
  `font-monospace` PASS). The base COSMIC image has 24 DejaVu files; the package does not read them.
- **Sysroot rejected**: `FONTCONFIG_SYSROOT` moved fontconfig's cache into the read-only package, and Firefox
  segfaulted about 0.3 s after `Failed to initialize shared font list`. The launcher instead writes an
  absolute-path copy of the template into the user's cache at each start.
- **Certificates (T082, not verified)**: the TLS scenario did not reach a page load in any run, so no certificate
  decision is verified. The package's NSS has the built-in roots module `libnssckbi`, which lists about 167 roots
  (measured with `certutil` in the Alpine container, nss 3.134-r0). No CA bundle is added yet; this needs the TLS run.
- **Name resolution (T082, partly verified)**: in the container with `--network none`, the package's libc resolves
  a name written to `/etc/hosts`. In the isolated guest the package's busybox and the base busybox both fail the
  name fetch (status 2), and the resolver at `10.0.2.3` answers nothing. So a DNS lookup has not been verified.
- **Network (measured)**: the isolated network has no default route in the guest, because the VirtIO DHCP path
  installs none (#554), and the first fetches to the forwarded address stall (#555). See
  [docs/firefox.md](../../docs/firefox.md#fonts-certificates-and-name-resolution-t079-t082).
- **Background lookups (measured)**: with Firefox's own background services turned off in the test profile,
  the page channel still gets no response in the 60 s window (see #512).

## R15. Acceptance is on the physical mini PC

- **Decision** (maintainer, 2026-12-15): every success criterion of Increment 1 is
  measured on the mini PC under the Rust kernel. QEMU is for automated regression
  checks and for closing kernel gaps repeatably; a QEMU pass does not count as delivery.
- **Consequences**: mini PC hardware support that Firefox needs becomes a blocker for
  Increment 1: sound output (#390), networking, and a persistent data volume for the
  Rack store and the profile. The recorded state of the mini PC is in R16. A manual mini PC validation run is added to each milestone from M2.
- **Alternatives considered**: emulator acceptance with a mini PC core-path check.
  Offered and declined.

## R16. Mini PC readiness for acceptance (read from the project's own records)

Source: [docs/x86-mini-pc.md](../../docs/x86-mini-pc.md). Nothing here was re-run for
this plan.

| Need | State recorded in the docs | Consequence |
|---|---|---|
| Installed system on the Rust kernel | Verified 2026-12-12: boots from NVMe to the 1920x1080 COSMIC greeter; base mounted read-only; `hatos-data` at `/data`; `/home` and `/var` on it. | Sufficient. |
| Persistent storage | Verified: a file saved in `/home/cosmic` survived a cold power cycle. | Sufficient for the Rack store and profile. Unclean power-off (SC-006) is not recorded as tested. |
| Data volume size | 8 GiB partition; the rest of the 512 GB drive is unallocated. | Expected to hold Increment 1; confirm against the measured package. Too small for Increment 2. |
| Wired network | Verified: Ethernet lease in the installed system; SSH key login on 2026-12-14. | Sufficient. HTTPS to a public site from the COSMIC session is not recorded as tested. |
| Wireless network | Verified on the Linux fallback only. | Not needed: wired is enough for acceptance. |
| Sound | Native HD Audio driver covers AMD HDMI. Audible HDMI output is **Not verified**; the bench's capture sink carries no audio. The front jack is a C-Media USB audio device, which the native kernel does not drive. Issue #390 is open. | **Blocker for Increment 1** (FR-026b, SC-003). Both outputs are to be made to work. |
| CPUs | 12 hardware threads started; threads of one process run in parallel, separate processes do not. | Firefox's processes share one CPU's worth of time between them. Affects SC-001, SC-004 and SC-005; measure before judging. |
| Login time | The panel took about four minutes to appear on first login (#424). | SC-001 is timed from the launcher, so it is not directly affected. |

- **Decision** (maintainer, 2026-12-15): do both. Enable the front jack, and make HDMI
  carry audible sound. Both are part of Increment 1 (FR-026b).
- **Front jack (USB audio)**: the jack is a C-Media USB audio device (`0d8c:0014`).
  HATOS already has a USB Audio Class 1.0 playback driver for the Pi's USB controller
  (`drivers/usb_audio.rs`, with descriptor parsing in `kernel-core/src/usb_class.rs`).
  The x86 xHCI driver handles HID boot devices only and has no isochronous transfer
  code. The work is therefore isochronous endpoints in the xHCI driver, the existing
  class logic made usable from x86 (shared, not copied), and the device exposed behind
  the existing PCM endpoint. T018 measured on 2026-12-18 (see the mini PC docs): the
  device is USB Audio Class 1.0 (UAC1: AudioControl `bcdADC 1.00`; interface class 1,
  subclass 1, protocol 0), Full Speed. Playback is interface 1 alternate 1 (EP 1 OUT
  isochronous adaptive, stereo 16-bit PCM, discrete 48000/44100 Hz); capture is
  interface 2 alternate 1 (EP 2 IN isochronous synchronous, mono 16-bit PCM at the
  same rates). Alternate 0 has no endpoints, and no class 2.0 parser is needed; the
  existing UAC1 path matches. This takes #390's "USB audio is out of scope" line into
  this feature.
- **HDMI**: `x86_64/hda.rs` already routes AMD HDMI stereo, and QEMU playback is
  tested, but audible output on hardware is Not verified. Two things are unknown and
  are separated in M0: whether the existing driver already produces sound on a sink
  that accepts audio (the bench capture card does not), and whether the display side
  sends audio at all without a native GPU driver. The mini PC docs record that on the
  Linux fallback the capture sink advertised no audio and no audio stream was sent. If
  the firmware-set display mode does not carry audio, HDMI sound needs display-side
  work (enabling audio on the HDMI output and sending the audio description the sink
  expects), which is larger than a codec fix. **This is the main schedule risk in
  Increment 1.** T019 re-run on 2026-12-18 on the current monitor/Flint setup
  (`build/hda.efi`) found codec `1002:aa01`, logged `HATOS HDA: no supported playback
  route` for the controller with codec mask zero, and logged `HATOS HDA: HDMI no sink
  detected pin=0000000000000003 dac=0000000000000002`. DMA drained `0x60000` and the
  PCM userspace check passed, but Flint HDMI capture was silent (RMS -90.4 dBFS, no
  750 Hz tone) and the C920 microphone recorded no 750 Hz tone (mean -31.6 dBFS).
  HDMI audio is still not audible on the mini PC; T072/T073 must address sink
  detection and the display-side audio path.
- **Bench** (maintainer, 2026-12-15): the attached monitor has a built-in speaker and
  is the HDMI sink; a set of speakers is on the front jack; HDMI audio can be detected
  through the Flint capture card; either set of speakers can be detected through the
  webcam microphone. Earlier records (docs and #390) say the Flint advertised no audio
  and the native driver logged "no sink detected". Those predate this setup and are
  re-run in M0. Issue #390 was updated on 2026-12-15 to cover both outputs.
- **Output selection**: with two outputs, the PCM device needs a way to list and choose
  an output, and the desktop needs to show it. The smallest form is a default (front
  jack when present) plus a documented switch; the design is decided in M3.
- **Alternatives considered**: HDMI only, as recommended earlier. Overruled.

## Unknowns that remain after Phase 0

None of these blocks planning; each has an owner step.

| Unknown | Resolved by |
|---|---|
| Which missing system calls Firefox, GTK and Mesa actually make | Measured 2026-12-15 and re-measured 2026-12-16 (T015, Rust kernel, headless). First run: `firefox-esr` was refused `readahead` (#457), `membarrier` (#458) and `prctl(PR_SET_SECCOMP)` (#326, K11). Its list stopped at the 128-key cap (K8). Re-measured: the list is now 736 keys for `firefox-esr` (cap 1024). `readahead` and `membarrier` are implemented (K10). The remaining refusals are in R14, "Re-measurement". GTK and Mesa were not measured separately. |
| How much of today's per-process window is populated lazily | Reading the allocator before R3 design |
| Whether the 24-hour build target is reachable | First measured partial build (R11) |
| How #433 pins the desktop payload | #433 |
| Whether HDMI carries audio without a native GPU driver | Test on an audio-capable sink in M0 (R16) |
| USB audio class version and rates of the front-jack device | Read its descriptors in M0 (R16) |
| Whether 8 GiB of data volume holds Increment 1 | Compare with the measured package (R16) |
| Size and entry count of a self-contained Firefox package | Measured 2026-12-15 (R14, measured block) |
| Whether a relocated Firefox runs from a Rack payload | Partly. The relocated store runs headless on the Linux fallback kernel (T016, R14), with two layout changes. `rack-pack.py` refuses the payload (`+` in a path, size limits), so the Rack-payload question stays open (T055). |
| How the developer bundle is delivered | Measure it, then decide in M5 (R11) |
| Scrolling rate with three CPU passes per frame | First run on the mini PC |
| Whether the Rust kernel delivers a browser fault as a signal | Measured 2026-12-15 (T015): a write fault at address 0 in `firefox-esr` halted the machine (K9). Tracked by #139 and #445. |
| Whether the Firefox gap list is complete | Not proven. The kernel keeps up to 1024 distinct keys per process (raised from 128, #455) and drops more without a count (K8). The last run held 736 `firefox-esr` keys with no drop reported, but the kernel does not count drops, so a drop cannot be ruled out. |
| Whether the Alpine launcher and its loader layout work on HATOS | Measured (R14, T016): the `/bin/sh` launcher fails on the guest; the loader must sit beside `libxul.so`; `/lib/ld-musl-x86_64.so.1` is needed by two ELFs. Decide, before T055, whether the base provides that loader or the package carries it. |
| Which environment settings Firefox needs | Measured: `FONTCONFIG_FILE` (needed). `ICU_DATA` (one rack run: the SIGSEGV at address 0 is gone with it set; the Linux control does not need it to avoid a crash, so why it is fatal on HATOS is open, R14 "Guest smoke T061"). Not tested separately: `XDG_DATA_DIRS`, `GSETTINGS_SCHEMA_DIR` (R14). |

**Phase 4 and later, after T020.** The gap list adds two small syscall items, #457 (`readahead`) and #458 (`membarrier`), to Phase 4's kernel work. The fault is already in Phase 4 (#139). Two findings change the Rack work, not the phase order. The Rack format (T055) must accept `+` in paths, raise the size limits, and carry a static launcher and the loader layout from R14. The base-or-package choice for `/lib/ld-musl-x86_64.so.1` is a decision for the maintainer before T055 starts.
