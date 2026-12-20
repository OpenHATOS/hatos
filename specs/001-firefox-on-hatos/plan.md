# Implementation Plan: Firefox on HATOS

**Branch**: `001-firefox-on-hatos` | **Date**: 2026-12-15 | **Spec**: [spec.md](./spec.md)

**Note**: The spec directory is `specs/001-firefox-on-hatos`. No branch of that name
exists yet; the work so far is on `x86-64-installable-desktop`. Create the topic branch
from current `origin/main` before implementation starts.

## Summary

Make the stock Linux Firefox ESR install and run on the HATOS x86-64 Rust kernel under
the COSMIC desktop on the mini PC, make a browser failure harmless to the rest of the
system, and afterwards make HATOS able to build Firefox itself.

The feature is delivered in **two increments** (spec, Clarifications 2026-12-15):

- **Increment 1, run and install** (Stories 1, 2, 3 and 5). Delivered on its own.
- **Increment 2, build on HATOS** (Story 4). Follows; does not hold Increment 1 back.

Decisions that shape the plan, all from the maintainer on 2026-12-15:

| Decision | Effect on the plan | Research |
|---|---|---|
| Linux compatibility before C and C++ reduction | Gaps are closed in HATOS; stock programs are not patched or replaced. | R9 |
| Firefox is installed outside the atomic base image | Delivered as a Hat Rack package with its own libraries; shared file mappings become a start blocker. | R14, R4 |
| Publish Alpine's unmodified, Firefox-branded binary | No host build pipeline in Increment 1; the package build verifies the binary's checksum. HATOS-built builds are unbranded. | R8 |
| Updates within 14 days of Alpine, manual procedure | A documented runbook, no automation. | R7 |
| Install from a terminal; launcher entry required | Rack publishes a desktop entry for COSMIC. The graphical store (#356) is not a dependency. | R14 |
| Sound on the mini PC through the front USB jack (HDMI deferred to #560, 2026-12-18) | Isochronous transfers in the xHCI driver with the existing USB Audio Class logic reused, and HDMI audio made audible on hardware, both in Increment 1. | R16 |
| Every success criterion is measured on the mini PC | Mini PC sound, the size of its data volume and a hardware validation run per milestone are in scope. QEMU is for regression. | R15, R16 |
| No content sandbox in this feature | Recorded as a limitation. | R13 |

The approach for Increment 1:

1. **Measure first** (R1): run the unmodified Alpine `firefox-esr` with kernel
   diagnostics on, and produce a gap list, with the Linux fallback kernel as control.
   Build the self-contained package once and measure it.
2. **Fix the kernel foundations**: process faults become signals (R2), the fixed
   768 MiB window becomes a sparse address space (R3), files are mapped shared and on
   demand (R4), shared memory works through a read-only memfd reopen (R5). Everything
   else is driven by the gap list (R6).
3. **Package and install** (R14): a Hat Rack package with a static launcher, HATOS
   defaults in a preferences file (R7), an audio bridge (R10), and a launcher entry.
4. **Validate on the mini PC** (R15, R16), including sound.

Increment 2 adds a pinned developer bundle outside the base and proves the build in
seven stages from "compile a C file" to "build the browser" (R11).

Most of Increment 1 is kernel work that other features also need.

**Footprint against the project's scope** (constitution, "small purpose-built OS"): the
base image gains no Firefox file and no toolchain file. A system that does not install
the package pays nothing in image size, memory or start-up time. The kernel changes
(fault delivery, sparse address space, shared file mappings) are general Linux-ABI work
that every large application needs, and the sound drivers serve every application.

## Technical Context

**Language/Version**: Rust, Edition 2024, with the toolchains pinned by the workspace
(`Cargo.toml`, `kernel/Cargo.toml`). Python 3 for build and smoke scripts. C for one
alsa-lib plug-in built in the payload container, the same way as the existing
`gst-hatos-pcm.c`. Firefox itself (C++ and Rust) is third-party and is not built by the
HATOS workspace.

**Primary Dependencies**: Firefox ESR 153 from Alpine Linux 3.25 (`firefox-esr`) with
its complete private library set; Hat Rack (`rack`, `scripts/rack-pack.py`,
`scripts/rack-catalog.py`) as the installer; cosmic-comp 1.0.15 and the existing COSMIC
payload as the desktop; for Increment 2, Alpine's clang, lld, Rust, cargo, cbindgen, Python,
Node.js and WASI sysroot. No new Rust crate dependency is planned for the kernel.

**Storage**: Firefox is installed in the Hat Rack store on the persistent data volume
(`/var/lib/hatos/rack`), never in the base image or the boot archive. The browser
profile is in the user's home on the same volume. The installer creates an 8 GiB
`hatos-data` partition and leaves the rest of the 512 GB drive unallocated
([docs/x86-mini-pc.md](../../docs/x86-mini-pc.md)). 8 GiB is expected to hold Increment 1
(package, one retained earlier generation, profile); the figure is confirmed once the
package is measured. It cannot hold Increment 2 (Mozilla states 30 GB for a build), so
Increment 2 includes a larger data volume.

**Testing**: `cargo nextest` on the host for `kernel-core` logic; `cargo-fuzz` for the
new address-space region map and the gap-list log parser; x86 UEFI fixtures run by
`just smoke-x86-rust-uefi`; new QEMU desktop smokes (see
[contracts/commands.md](./contracts/commands.md)); pytest for script logic. These are
regression checks. **Acceptance is a recorded manual run on the mini PC** for every
success criterion ([quickstart.md](./quickstart.md), section 7), using the HDMI capture
and USB input bench where it helps. See [research.md R12 and R15](./research.md).

**Target Platform**: The x86-64 mini PC (Ryzen 5 5600U, 12 hardware threads, firmware
reports 16 GiB), installed to NVMe, on the HATOS Rust kernel with the COSMIC payload.
This is the acceptance target. QEMU x86-64 with OVMF is the development and regression
target. The Linux fallback kernel is a control, not a deliverable. AArch64 and the
Pi 3 B are out of scope.

**Project Type**: Operating system feature: kernel capabilities, a payload package, and
verification tooling.

**Performance Goals**: From the spec: first start to a loaded page under 60 seconds and
later starts under 20 seconds (SC-001); at least ten visible updates per second while
scrolling text (SC-005); on-device build within 24 hours (SC-007). SC-005 and SC-007 are
provisional and are confirmed or revised after the first measurements. Kernel hot paths
touched here (page-fault handler, `mmap`, context switch) must not regress the recorded
COSMIC baselines.

**Constraints**: Software rendering only, with three CPU passes per frame. Threads of
one process run in parallel, but separate processes do not run at the same time. 64
process slots, 512 queued tasks and 512 descriptors per process today. Files outside
the boot archive are copied whole into each process on `mmap` today, and Firefox lives
outside it, so shared file mappings are a start blocker. No content sandbox in this
feature. Defensive work only.

**Mini PC state today** (from [docs/x86-mini-pc.md](../../docs/x86-mini-pc.md), R16):
the installed Rust-kernel system reaches the COSMIC greeter at 1920x1080, mounts the
base read-only and `hatos-data` at `/data`, keeps files across a cold power cycle, and
gets an Ethernet lease. **Audible sound is not verified**: the native HD Audio driver
covers AMD HDMI, the bench's HDMI capture sink carries no audio, and the front jack is
a USB audio device that the x86 kernel does not drive (#390). Both outputs are to be
made to work in Increment 1 (R16). The first login took about four
minutes for the panel to appear (#424).

**Scale/Scope**: One user, one machine. The Firefox package is at least 268 MB (its own
directory) plus a complete private library set; its real size and file count are **not
yet measured**, and exceed Hat Rack v1's 256 MiB and 64 MiB limits. The developer bundle
size is also not yet measured. Kernel scope: five
foundation items plus a gap-driven list. Firefox is about 30 GB of build tree.

**Unknowns**: None block planning. Those that remain each have an owner step; see the
table at the end of [research.md](./research.md). The two that could change the shape
of Increment 1 are the measured size of the self-contained package and whether HDMI
carries audio without a native GPU driver.

## Constitution Check

*GATE: Must pass before Phase 0 research. Re-check after Phase 1 design.*

| Principle | Assessment | Status |
|---|---|---|
| I. Code Quality | Kernel changes follow the workspace lints. New `unsafe` is limited to IDT stubs, user-stack writes and page-table updates in `x86_64/`, each with a `// SAFETY:` comment. Pure logic moves to `kernel-core`. `x86_64/user.rs` is already over 5,000 lines; new signal and address-space code goes in new modules rather than growing it. | Pass |
| II. Testing Discipline | Every kernel behaviour in [contracts/kernel-abi.md](./contracts/kernel-abi.md) has a host unit test for its logic and a UEFI fixture. The region map and the log parser get fuzz targets. The 80% new-line coverage gate applies to `kernel-core` and script logic. | Pass |
| III. Validation on Real Targets | QEMU smokes for the Rust kernel are defined. By maintainer decision every success criterion is accepted on the physical mini PC, which is stricter than the principle requires; QEMU and hardware results are reported separately. New x86 syscall behaviour is checked against Linux by running each fixture on the fallback kernel. `just abi-reference-check` is run in the final check; the pinned ABI reference is arm64 today and x86-64 coverage is #321. | Pass, with the #321 gap noted |
| IV. Security by Construction | Fault delivery removes a whole-system denial of service. User pointers in the new signal-frame and `mmap` paths are validated. Firefox runs without its sandbox: a recorded limitation by maintainer decision. Firefox, its libraries and its toolchain are third-party C and C++, permitted by constitution v1.2.0 for optional applications and their developer toolchain outside the base, with an ADR and a tracking issue (R9); the amendment lands in this feature's first pull request; HATOS's own code stays Rust and `check-no-c` is unchanged. No exploit work. | Pass with one justified item (sandbox) |
| V. Performance Budgets | The principle's numbers target the Pi 3 B. This feature targets the mini PC and records its own baselines in `docs/baselines/`, measured on the hardware. Demand paging reduces copies. The idle rule applies to the audio plug-in and the PCM device queries. | Pass |
| VI. Compliance and Provenance | Each shipped package gets a `config/licenses/` entry. Unmodified binaries keep their name; a HATOS-built or modified Firefox is unbranded and renamed. The package is pinned and built reproducibly, and is signed like other Hat Rack packages. Alpine's branded binary is published unmodified under the Firefox name by maintainer decision (R8), with a checksum check in the package build. | Pass |
| VII. Documentation Accompanies Code | New `docs/firefox.md`; updates to `docs/kernel-build.md`, `docs/x86-mini-pc.md`, `docs/testing.md`, `docs/commands.md`, `docs/user-guide.md`, `README.md` limits, and the wiki page after merge. Five decisions need ADRs (below). | Pass, conditional on the ADRs |

**ADRs this feature must create** (none exists yet; each lands in the pull request that
implements the decision, and this plan is updated with the link):

1. x86-64 fault delivery and the Linux signal-frame ABI (research R2). Written as
   [ADR 0003](../../docs/adr/0003-x86-64-fault-delivery-and-the-linux-signal-frame-abi.md)
   (accepted). "ADR 1" in this list and in `tasks.md` is the working name for that record;
   `adrs` numbers it 0003. The pure mapping and frame code is in `kernel-core`; the kernel
   glue is not written yet.
2. Sparse per-process address space replacing the fixed window (R3). Written as
   [ADR 0005](../../docs/adr/0005-sparse-per-process-address-space.md) (accepted). "ADR 2" in
   `tasks.md` is the working name for that record.
3. Linux compatibility before C and C++ reduction for third-party payload, with naming
   and provenance (R8, R9). Written as
   [ADR 0002](../../docs/adr/0002-linux-compatibility-before-c-and-c-reduction-naming-and-provenance.md).
4. Developer bundle for on-device builds, outside the base (R11).
5. Firefox as a Hat Rack package outside the atomic base, with the Hat Rack format and
   scope changes it needs (R14). Written as
   [ADR 0004](../../docs/adr/0004-firefox-as-a-hat-rack-package-outside-the-atomic-base.md).
   (The working numbers 3 and 5 in this list map to 0002 and 0004; ADR 4, the developer
   bundle, is not written yet.)

**Gate result (pre-research)**: Pass. **Re-check after Phase 1 design**: Pass. The design
artifacts add no new violation. The two conditions are carried into tasks: the ADRs must
be written with their changes, and the plan must then link them instead of the research
notes.

## Project Structure

### Documentation (this feature)

```text
specs/001-firefox-on-hatos/
├── plan.md              # This file
├── spec.md              # Feature specification
├── research.md          # Phase 0: decisions R1 to R16
├── data-model.md        # Phase 1: records and their rules
├── quickstart.md        # Phase 1: validation guide
├── contracts/
│   ├── kernel-abi.md    # Kernel behaviour Firefox depends on (K1 to K8)
│   └── commands.md      # Recipes, payload lists, log and file formats
├── checklists/
│   └── requirements.md  # Spec quality checklist
└── tasks.md             # Phase 2 (/speckit-tasks; not created here)
```

### Source Code (repository root)

```text
kernel/crates/kernel-core/src/        # host-testable logic
├── sigframe.rs                       # add the x86-64 rt_sigframe layout beside AArch64
├── fault.rs                          # NEW: exception → signal mapping, default actions
├── vmspace.rs                        # NEW: address-space regions and accounting
├── procfs.rs                         # extend: per-process text generators
└── resource.rs                       # reuse for limits and getrusage on x86

kernel/crates/hatos-kernel/src/x86_64/
├── user.rs                           # dispatcher, mmap, sigaction: call into new modules
├── signal.rs                         # NEW: frame push, sigreturn, fault entry
├── vm.rs                             # NEW: page tables for the sparse address space
├── fs.rs                             # procfs nodes, memfd reopen
├── memfd.rs                          # read-only descriptions
├── lazy.rs                           # shared, demand-paged file pages
├── pcm.rs                            # delay and space queries; output selection
├── xhci.rs                           # isochronous endpoints
├── hda.rs                            # HDMI audio on hardware
├── usb_audio.rs                      # NEW: xHCI transport for the shared class logic
└── (drivers/usb_audio.rs)            # controller-independent logic moved behind a trait

fuzz/                                 # existing fuzz directory
└── vmspace region map target         # NEW

tests/                                # x86 UEFI fixtures (static test programs)
└── x86-*.rs                          # NEW: one per contract clause K1 to K8

config/firefox/                       # NEW: the Firefox package, separate from the base payload
├── Containerfile                     # pinned Alpine stage: firefox-esr, its library set, the ALSA plug-in
├── packages.lock                     # exact package versions and checksums
├── launcher.rs                       # static entry point: sets paths, starts the private runtime
├── alsa-hatos-pcm.c                  # alsa-lib I/O plug-in, shipped inside the package
├── hatos-prefs.js                    # HATOS defaults, each with a reason
├── manifest.json.in                  # Hat Rack manifest template
├── UPDATING.md                       # the manual 14-day update procedure (FR-017)
├── mozconfig                         # on-device build settings (Increment 2)
├── dev-packages.lock                 # developer bundle pins (Increment 2)
└── README.md                         # origin, version, changes, licences

config/cosmic-vm/                     # base desktop payload: gains NO Firefox files
└── (only what COSMIC needs to list and start installed Rack applications)

crates/hatos-rack/                    # existing manager and library
└── raise package limits; allow third-party packages; publish and withdraw desktop entries

docs/hat-rack-format.md               # format changes

config/licenses/                      # one entry per added package

scripts/
├── build-firefox-package.sh          # NEW: container build → rack-pack → signed catalog
├── rack-pack.py, rack-catalog.py     # limits and checks for large packages
├── smoke-x86-firefox.py              # NEW: start, load, crash, build-stage scenarios
├── firefox_gaps.py                   # NEW: serial log → gap list (with unit tests)
└── smoke-x86-rust-uefi.py            # run the new fixtures

justfile                              # new recipes from contracts/commands.md

docs/
├── firefox.md                        # NEW
├── adr/                              # five new ADRs
├── baselines/                        # Firefox start and scrolling baselines
└── kernel-build.md, x86-mini-pc.md, testing.md, commands.md, user-guide.md
```

**Structure Decision**: No new crate. Kernel logic that can run on the host goes into
the existing `kernel-core` crate; hardware- and syscall-bound code goes into new modules
under `kernel/crates/hatos-kernel/src/x86_64/` so that `user.rs` and `fs.rs` shrink
rather than grow. Firefox is **not** part of the base payload tree. Its recipe lives in a new
`config/firefox/` directory and is built into a Hat Rack package by the existing host
packaging tools; the base image and `config/cosmic-vm/alpine-files.list` gain no Firefox
files. Hat Rack changes go in the existing `crates/hatos-rack` crate and its host scripts. Paths marked NEW are
proposals; the fuzz and fixture locations follow whatever the repository already uses
when the task is done.

## Delivery order

Each milestone is independently demonstrable. Tasks are generated by `/speckit-tasks`.
From M2 on, a milestone is complete only when its mini PC run is recorded.

### Increment 1: run and install

| Milestone | Delivers | Spec coverage | Depends on |
|---|---|---|---|
| M0. Measured gaps | Diagnostic logging (K8); throwaway Firefox image (never shipped); gap list on both kernels; a first self-contained package built and measured; the relocated package run on the Linux kernel; front-jack USB descriptors read and HDMI audio tested on an audio-capable sink (R16) | FR-014 | none |
| M1. Faults are survivable | K1, K2, K5, K7; failure records; ADR 1 | Story 2; FR-011, FR-012 | none |
| M2. Firefox starts from a package | K3 ([ADR 0005](../../docs/adr/0005-sparse-per-process-address-space.md)), K4, K6, shared file mappings (#409); gap-driven calls; Hat Rack limits and third-party scope (ADR 5); Firefox installed with `rack` and started; `smoke-x86-firefox` and `-crash` | Story 1; FR-001 to FR-004, FR-013, FR-024, FR-024a, FR-028 | M0, M1 |
| M3. Everyday use | Fonts, file chooser, profile durability, audio bridge, limits raised | Story 3; FR-005 to FR-008, FR-010 | M2; #410, #411 |
| M3a. Mini PC sound | Isochronous transfers in the xHCI driver; USB Audio Class playback for the front jack; HDMI audio audible on hardware; output selection; ADR if the PCM interface changes | FR-026b | M0 findings; independent of Firefox, can start with M1 |
| M4. Installable and published | COSMIC launcher entry; signed reproducible package with checksum check of the binary; update, rollback, remove, base-update survival; lifecycle smoke; licences; update runbook; `docs/firefox.md`; limitation issues; ADR 3 | Story 5; FR-009, FR-009a, FR-015 to FR-018, FR-024b, FR-024c, FR-025, FR-026, FR-027 | M2 |
| M4a. Increment 1 acceptance | Every criterion except SC-007 measured on the mini PC and recorded; wiki and README updated after merge | SC-001 to SC-006, SC-008 to SC-010 | M3, M3a, M4 |

M1 does not depend on Firefox and can start immediately. M0 and M1 run in parallel. M3
and M4 run in parallel after M2.

### Increment 2: build on HATOS

| Milestone | Delivers | Spec coverage | Depends on |
|---|---|---|---|
| M5. Build environment | Developer bundle outside the base and its delivery decision (ADR 4); a larger data volume; build stages 1 to 5 (C, Rust, cargo, script runtimes, `configure`) | FR-019, FR-020 | Increment 1; #410, #412 |
| M6. Build the browser | Separate processes run in parallel; stages 6 and 7 (JavaScript shell, full browser); the unbranded, HATOS-named result installed as a local package; measured minimums; SC-007 on the mini PC | Story 4; FR-021 to FR-023, FR-025a; SC-007 | M5 |

## Complexity Tracking

| Violation | Why Needed | Simpler Alternative Rejected Because |
|-----------|------------|-------------------------------------|
| Principle IV, security: the browser ships without its content sandbox. | Maintainer decision on 2026-12-15 (spec FR-015). The kernel support is a separate project of one to two months at the least. | Requiring the sandbox first would delay any running browser by that long. Mitigated by FR-016: documented limitation, usage advice, tracking issue. |
| Principle VII, "plans MUST link to the ADRs that record their key decisions": this plan links research notes instead. | The ADRs must land in the same pull request as the change they record, and no change exists yet. | Writing five ADRs as "accepted" before any implementation would record decisions that the M0 measurements may overturn. The plan is updated with links as each ADR lands. |
| Principle III asks for QEMU checks plus hardware runs for hardware claims; this plan gates delivery on hardware for every criterion. | Maintainer decision on 2026-12-15. Not a violation: it is stricter than the principle. Listed because it adds cost. | Emulator acceptance with a mini PC core-path check was offered and declined. The cost is that mini PC sound (#390) blocks Increment 1. |
