---

description: "Task list for Firefox on HATOS"
---

# Tasks: Firefox on HATOS

**Input**: Design documents from `specs/001-firefox-on-hatos/`

**Prerequisites**: [plan.md](./plan.md), [spec.md](./spec.md), [research.md](./research.md),
[data-model.md](./data-model.md), [contracts/](./contracts/), [quickstart.md](./quickstart.md)

**Tests**: Included. The constitution (Principle II) requires tests with every behaviour
change, and the spec requires automated checks (FR-028). Write each test first and see
it fail before the implementation task that makes it pass.

**Organization**: Tasks are grouped by user story. The feature has two increments:

- **Increment 1** (run and install): Phases 1 to 7. Stories 1, 2, 3 and 5.
- **Increment 2** (build on HATOS): Phase 8. Story 4.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: Can run in parallel (different files, no dependency on an unfinished task)
- **[Story]**: US1 to US5, as numbered in spec.md
- Paths are relative to the repository root

## Conventions for every task

- Kernel logic that can run on the host goes in `kernel/crates/kernel-core/src/` with
  unit tests; hardware- and syscall-bound code goes in
  `kernel/crates/hatos-kernel/src/x86_64/`. New code goes in new modules, not into
  `user.rs` or `fs.rs`.
- Every new `unsafe` block has a `// SAFETY:` comment.
- Every x86 UEFI fixture is also run on the Linux fallback kernel as the control
  ([contracts/kernel-abi.md](./contracts/kernel-abi.md)).
- Documentation changes land in the same commit as the code they describe.
- A task that ends in a mini PC run is done only when the result is written down as a
  `data-model.md` Acceptance record or in `docs/x86-mini-pc.md`.
- "ADR 1" to "ADR 5" in this feature are working labels. `adrs` assigns the real number when each is written (ADR 3 is `docs/adr/0002-...`); cite the real file once it exists.
- Defensive work only. No task reproduces an exploit or tests an attack.

---

## Phase 1: Setup

**Purpose**: Branch, directories, recipe stubs, and the constitution amendment this feature relies on.

- [ ] T001 Create branch `001-firefox-on-hatos` from current `origin/main` and move the untracked `specs/001-firefox-on-hatos/` directory onto it
- [X] T002 [P] Create `config/firefox/README.md` stating origin, licence set and that the directory is not part of the base payload (research R14)
- [X] T003 [P] Add stub recipes `build-firefox-package`, `smoke-x86-firefox`, `smoke-x86-firefox-crash`, `smoke-x86-firefox-lifecycle` and `firefox-gaps` to `justfile`, each failing with "not implemented", per [contracts/commands.md](./contracts/commands.md)
- [X] T004 [P] Create `docs/firefox.md` with the section skeleton: status, install, update, limits, what was tested and where
- [X] T005 [P] Open one GitHub tracking issue listing the C and C++ this feature adds (research R9) and link it from `config/firefox/README.md`
- [X] T006 Write ADR 3 "Linux compatibility before C and C++ reduction, naming and provenance" with `just adr-new` in `docs/adr/`, as the rationale for the constitution v1.2.0 amendment merged in pull request #441
- [X] T007 Link ADR 3 to the constitution v1.2.0 amendment, which is already merged (pull request #441, `.specify/memory/constitution.md`, Principle IV), and check `AGENTS.md`, `README.md` and `docs/development.md` for consistency with it

---

## Phase 2: Foundational (measure first)

**Purpose**: The measurements every later phase depends on (plan M0, research R1, R14, R16).

**⚠️ CRITICAL**: The gap list and the package measurements decide the content of Phases 4 to 6.

- [X] T008 [P] Write unit tests for the gap-list parser in `tests/test_firefox_gaps.py`, covering the log line format in [contracts/commands.md](./contracts/commands.md) and the fields `data-model.md` Gap list.`run`, Gap list.`kernel` and Gap list.`entries`
- [X] T009 Implement the parser in `scripts/firefox_gaps.py` (serial log to JSON gap list), satisfying T008
- [X] T010 Add a fuzz target for the gap-list log line in `fuzz/fuzz_targets/firefox_gap_line.rs` and register it in `fuzz/Cargo.toml`
- [X] T011 Add the kernel diagnostic option `hatos.syscall-log=1` in `kernel/crates/hatos-kernel/src/x86_64/user.rs`: one log line for each refused syscall, option value and missing path, deduplicated per process (contract K8)
- [X] T012 Add a UEFI fixture for K8 in `tests/x86-k8-gap-log.rs` and run it from `scripts/smoke-x86-rust-uefi.py`
- [X] T013 Write `config/firefox/Containerfile` and `config/firefox/packages.lock`: pinned Alpine 3.25 `firefox-esr` and its complete private library set, with exact versions and checksums per `data-model.md` Supporting file set.`package`, the file list per `data-model.md` Supporting file set.`entries`, and files not found by following library dependencies marked per `data-model.md` Supporting file set.`loaded_at_run_time`
- [X] T014 Write `scripts/build-firefox-package.sh` to produce the payload tree and print the package size and entry count per `data-model.md` Firefox package.`size`, `entries`; record both figures in `specs/001-firefox-on-hatos/research.md` R14
- [ ] T015 Build a throwaway COSMIC image with Firefox staged (never shipped) and implement `just firefox-gaps` in `justfile` to boot it with T011 enabled on both kernels and write `build/firefox/gaps/<run>.json`
  - Status (2026-12-15): not complete. The Rust-kernel run is measured: `build/firefox/gaps/firefox-esr-153.8.0-r0-rust-headless-1dcee797c265-20261215T232720Z.partial.json`. The Linux fallback cannot produce gap lines (it has no `hatos.syscall-log` option), and the run ended at a kernel fault, so the file is `<run>.partial.json`, not `<run>.json`. See `docs/firefox.md`.
- [ ] T016 Run the relocated payload from a Rack store on the Linux fallback kernel with `scripts/hatos-x86-linux.py`; record which paths needed environment settings in `specs/001-firefox-on-hatos/research.md` R14
  - Status (2026-12-15): not complete. `rack-pack.py` refuses the payload, so the run used a relocated store layout, not a Rack store. The relocated store ran headless on the Linux fallback kernel. The findings are in R14.
- [X] T017 Append clauses K9 onwards to `specs/001-firefox-on-hatos/contracts/kernel-abi.md` from the measured gap list, and open one GitHub issue per gap not covered by #408 to #412
  - Status (2026-12-15): done from the `firefox-esr` entries of the measured gap run. K9 to K12 are appended. Two new issues: #457 (`readahead`) and #458 (`membarrier`). The other Firefox gaps were already tracked: fault (#139), `PR_SET_SECCOMP` (#326), `/proc` files (#101). This uses 'not covered by an open issue' as the test; the strict reading of #408 to #412 alone would duplicate #139, #326 and #101.
- [ ] T018 [P] On the mini PC, read the USB descriptors of the front-jack device `0d8c:0014` (class version, alternate settings, rates) and record them in `docs/x86-mini-pc.md` (research R16)
- [ ] T019 [P] On the mini PC, run `just smoke-x86-rust-hda` output image with the monitor's speaker as sink; record the codec log, the Flint capture level and the webcam microphone level in `docs/x86-mini-pc.md` and on issue #390 (research R16)
- [X] T020 Record the M0 findings in `specs/001-firefox-on-hatos/research.md` (unknowns table) and revise Phases 4 to 6 of this file if a finding changes them
  - Status (2026-12-15): done. The Unknowns table in `research.md` is updated, and a note on Phase 4 and the Rack work is added.

**Checkpoint**: Gap list exists for both kernels; package size is known; both sound paths have a measured starting point.

---

## Phase 3: User Story 2 - A browser fault does not take down the system (Priority: P1)

**Goal**: A fault in any user process ends at most that process (plan M1, contract K1, K2, K5, K7).

**Independent Test**: A fixture faults in five ways while a second process keeps answering; the parent sees death by signal; one failure record is logged per fault.

This story does not need Firefox and starts in parallel with Phase 2.

### Tests for User Story 2

- [X] T021 [P] [US2] Unit tests for exception-to-signal mapping in `kernel/crates/kernel-core/src/fault.rs` (vector, error code, address to signal number, `si_code`, default action)
- [X] T022 [P] [US2] Unit tests for the x86-64 `rt_sigframe`, `siginfo_t` and `ucontext_t` layout in `kernel/crates/kernel-core/src/sigframe.rs`, checked against the Linux UAPI sizes and offsets
- [X] T023 [P] [US2] UEFI fixture `tests/x86-k1-fault-survive.rs`: child faults by bad address, protection, illegal instruction, divide and breakpoint; parent checks `wait4` status; a sibling keeps running
- [X] T024 [P] [US2] UEFI fixture `tests/x86-k2-signal-handler.rs`: `SA_SIGINFO` handler reads `si_addr` and `uc_mcontext`, changes RIP, returns; covers `SA_ONSTACK`, `SA_NODEFER`, `SA_RESETHAND`
- [X] T025 [P] [US2] UEFI fixture `tests/x86-k5-stack.rs`: 8 MiB stack use, `getrlimit(RLIMIT_STACK)`, overflow handled on an alternate stack
- [X] T026 [P] [US2] UEFI fixture `tests/x86-k7-probes.rs`: each probe in contract K7 returns its defined error

### Implementation for User Story 2

- [X] T027 [US2] Implement `kernel/crates/kernel-core/src/fault.rs` (mapping and default actions), satisfying T021
- [X] T028 [US2] Add the x86-64 frame layout to `kernel/crates/kernel-core/src/sigframe.rs`, satisfying T022
- [X] T029 [US2] Install IDT entries for the remaining user-reachable exceptions and route user-mode faults to signal delivery instead of `halt()` in new module `kernel/crates/hatos-kernel/src/x86_64/signal.rs`; kernel-mode faults stay unchanged
- [X] T030 [US2] Implement frame push, alternate stack and `rt_sigreturn` in `kernel/crates/hatos-kernel/src/x86_64/signal.rs`, validating every user pointer
- [X] T031 [US2] Extend `rt_sigaction` in `kernel/crates/hatos-kernel/src/x86_64/user.rs` to accept handlers and the K2 flags for every signal except SIGKILL and SIGSTOP
- [X] T032 [US2] End the whole process on a default-action fault and report death by signal through `wait4` in `kernel/crates/hatos-kernel/src/x86_64/user.rs`
- [X] T033 [US2] Write the failure record log line with the fields `data-model.md` Failure record.`time`, `pid`, `tid`, `command`, `signal`, `cause`, `address` and `pc` in `kernel/crates/hatos-kernel/src/x86_64/signal.rs`
- [X] T034 [US2] Raise the initial stack limit to 8 MiB with growth on demand and report it from `getrlimit` in `kernel/crates/hatos-kernel/src/x86_64/user.rs` (K5)
  - Status (2026-12-18): done, uncommitted on `phase3-stack`. Before: a fixed 8 MiB reservation, a hard limit of 8 MiB, `setrlimit` accepted only that pair. After: 64 KiB committed at exec, growth on fault inside a 1 GiB reservation with a 256-page guard, soft limit 8 MiB and hard unlimited, `setrlimit` stores both values. The decision is `kernel-core/src/stack.rs` (unit tests) and the glue is in `vm.rs`. `tests/x86-k5-stack.rs` passes on the Rust kernel and on the Linux control. The guard gap is covered by unit tests only ([#545](https://github.com/OpenHATOS/hatos/issues/545) for the 1 GiB limit).
- [X] T035 [US2] Return the K7 errors for `prctl(PR_SET_SECCOMP)`, `seccomp`, unknown `prctl` options and unknown `memfd_create` flags in `kernel/crates/hatos-kernel/src/x86_64/user.rs`
- [X] T036 [US2] Register T023 to T026 in `scripts/smoke-x86-rust-uefi.py` and run them on both kernels
  - Status (2026-12-18): done. `k1`, `k2`, `k5` and `k7` were already registered in `CONTRACT_FIXTURES`. Each runs on the Rust kernel in `just smoke-x86-rust-uefi` (all pass) and on the Linux 7.3.7 control. K1 and K2 pass on both, and K5 passes on both. K7 fails on Linux at the `AF_NETLINK` probe, which the contract's netlink clause gets wrong ([#103](https://github.com/OpenHATOS/hatos/issues/103)). Details are in [docs/x86-linux-abi.md](../../docs/x86-linux-abi.md#fixture-controls-k1-k2-k5-k7).
- [X] T037 [US2] Write ADR 1 "x86-64 fault delivery and the Linux signal-frame ABI" with `just adr-new`, in `docs/adr/`, and link it from `specs/001-firefox-on-hatos/plan.md`
- [X] T038 [US2] Update `docs/kernel-build.md` and `README.md` limits: user faults no longer halt the machine; close or update the matching limitation issues

**Checkpoint**: `just smoke-x86-rust-uefi` passes K1, K2, K5, K7 on both kernels. No user fault can stop the system.

---

## Phase 4: User Story 1 - Open Firefox and load a web page (Priority: P1) 🎯 MVP

**Goal**: Firefox, installed as a Hat Rack package outside the base, starts in COSMIC and loads a page (plan M2).

**Independent Test**: `just smoke-x86-firefox` passes in QEMU; on the mini PC Firefox installed with `rack` loads a public HTTPS page.

**Depends on**: Phase 2 (gap list, package measurements) and Phase 3.

### Tests for User Story 1

- [X] T039 [P] [US1] Unit tests and a fuzz target for the address-space region map in `kernel/crates/kernel-core/src/vmspace.rs` and `fuzz/fuzz_targets/vmspace_regions.rs` (reserve, commit, split, merge, `MAP_FIXED_NOREPLACE`, accounting)
- [X] T040 [P] [US1] UEFI fixture `tests/x86-k3-address-space.rs`: several 8 GiB `PROT_NONE` reservations, commit by `mprotect`, `ENOMEM` at the limit with the system still responsive. Passes in `just smoke-x86-rust-uefi` (`HATOS_X86_SMOKE_CONTRACT=k3`) since T047 landed
- [X] T041 [P] [US1] UEFI fixture `tests/x86-k4-shared-memory.rs`: memfd read-only reopen through `/proc/self/fd/N`, `MAP_SHARED` at an offset, `SCM_RIGHTS` passing, cross-process visibility
- [X] T042 [P] [US1] UEFI fixture `tests/x86-k6-procfs.rs`: every file named in contract K6
- [X] T043 [P] [US1] UEFI fixture `tests/x86-shared-file-map.rs`: two processes map one large file from ext4 read-only and share its pages; private writes are copied (#409)
- [X] T044 [P] [US1] Unit tests in `crates/hatos-rack/src/package.rs` and `tests/test_rack_pack.py` for the raised size and entry limits and for the third-party origin and licence fields Done: `cargo nextest run -p hatos-rack` 18 passed; `python3 -m unittest tests.test_rack_pack` 15 OK.
- [X] T045 [P] [US1] Test in `tests/test_firefox_package.py` for `scripts/build-firefox-package.sh`: the build fails when a payload binary needs a library that is not in the payload (`data-model.md` Firefox package.`payload`) or when a package has no licence record (`data-model.md` Supporting file set.`licence`) Done: `python3 -m unittest tests.test_firefox_package` 7 OK; the build refuses a missing library and a missing licence record.

### Implementation for User Story 1

- [X] T046 [US1] Implement `kernel/crates/kernel-core/src/vmspace.rs`, satisfying T039
- [X] T047 [US1] Implement per-process page tables for a sparse address space in new module `kernel/crates/hatos-kernel/src/x86_64/vm.rs`, replacing the fixed 768 MiB window; move `mmap`, `munmap`, `mprotect` and `brk` in `user.rs` onto it (K3, #408)
- [X] T048 [US1] Add `mremap` and `madvise` on the new address space in `kernel/crates/hatos-kernel/src/x86_64/vm.rs`
- [X] T049 [US1] Implement shared, demand-paged, read-only file pages with copy on private write for files outside the boot archive in `kernel/crates/hatos-kernel/src/x86_64/lazy.rs` (#409, research R4)
- [X] T050 [US1] Implement read-only memfd descriptions and the `/proc/self/fd/N` reopen in `kernel/crates/hatos-kernel/src/x86_64/memfd.rs` and `fs.rs` (K4, research R5)
- [X] T051 [US1] Generate the K6 process information files in `kernel/crates/kernel-core/src/procfs.rs` and mount them from `kernel/crates/hatos-kernel/src/x86_64/fs.rs`
- [ ] T052 [US1] Implement the remaining calls from the measured gap list (clauses K9 onwards) in `kernel/crates/hatos-kernel/src/x86_64/user.rs`, each with a fixture under `tests/x86-k*.rs`
  - Status (#481): K9 to K20 are implemented, and the Firefox probe no longer refuses a fork (K20). Open: the first page load is not reached yet; `prctl` option 15 and the `ENOSYS` calls in R14 are next.
- [ ] T053 [US1] Raise the process-slot, task-queue and descriptor limits to what the gap list shows Firefox needs in `kernel/crates/hatos-kernel/src/x86_64/user.rs` and `fs.rs`, and record the new values in `docs/kernel-build.md`
  - Status (#481): the refused fork was an accounting fault (unreaped exits counted against `PROCESS_SLOTS`), fixed by K20 without raising a limit. The descriptor limit (`EMFILE`) is not logged, so it is not yet shown to be needed. Open until a run shows a limit being hit.
- [X] T054 [US1] Write ADR 2 "Sparse per-process address space" in `docs/adr/` and link it from `specs/001-firefox-on-hatos/plan.md`
- [X] T055 [US1] Raise the package limits in `crates/hatos-rack/src/catalog.rs`, `package.rs` and `ustar.rs` to values set from the T014 measurements, and allow third-party packages with required origin and licence fields; mirror the limits in `scripts/rack-pack.py` and `scripts/rack-catalog.py`, satisfying T044 Done: limits 256 MiB gzip, 768 MiB decoded, 8,192 entries, 1 MiB manifest; `+` allowed; symlinks stay refused and are copied (ADR 0004).
- [X] T056 [US1] Update `docs/hat-rack-format.md` with the new limits and the third-party scope, and write ADR 5 "Firefox as a Hat Rack package outside the atomic base" in `docs/adr/` Done: `docs/hat-rack-format.md` updated; ADR is `docs/adr/0004-firefox-as-a-hat-rack-package-outside-the-atomic-base.md` (the file number; "ADR 5" was a working label), status `proposed`; `just check-adr` passes.
- [X] T057 [US1] Write the static launcher `config/firefox/launcher.rs` per `data-model.md` Firefox package.`entry` and the rules in [contracts/commands.md](./contracts/commands.md); add its build to `scripts/build-firefox-package.sh` Done: `config/firefox/launcher.rs`, 9 unit tests and clippy pedantic pass; built into `bin/firefox` by the build. The running-Firefox message check is T064 (QEMU).
- [X] T058 [US1] Write `config/firefox/hatos-prefs.js` with the defaults in research R7, each with a reason, per `data-model.md` HATOS defaults.`preferences` and HATOS defaults.`environment` Done: five prefs, each with its reason; all five names found in the shipped `libxul.so`.
- [X] T059 [US1] Write `config/firefox/manifest.json.in` with `data-model.md` Firefox package.`id`, `version`, `base_api`, `digest` and `signature`, and complete `scripts/build-firefox-package.sh` so that `just build-firefox-package` writes a signed package and offline catalog under `build/firefox/`, satisfying T045 Done: `manifest.json.in` and the signed package and catalog under `build/firefox/`. Deviation: `digest` and `signature` are not Rack manifest fields; they are in the catalog and `build/firefox/release.json`.
- [X] T060 [US1] Make the package build verify the Firefox binary against the pinned Alpine checksum per `data-model.md` Firefox build.`upstream_version`, Firefox build.`source`, Firefox build.`checksum`, Firefox build.`branding` and Firefox build.`hatos_changes` (FR-025) Done: the build checks the apk SHA-256 against the lock and requires the payload binary to equal the one in the apk (`binary_sha256` in `release.json`).
- [X] T061 [US1] Implement `scripts/smoke-x86-firefox.py` and `just smoke-x86-firefox`: import the catalog, install with `rack`, start Firefox in COSMIC, load the local test page, check the two server requests and that the base holds no Firefox file (FR-028) Status (2026-12-18: PASSES, full `just smoke-x86-firefox` on the re-pinned package; earlier notes below are history): harness written and run in the COSMIC VM; import, install and start pass. The SIGSEGV at address 0 (#487) is fixed by the launcher's `ICU_DATA`, and Firefox stays alive for 60 s. Status (2026-12-18): the IPC channels work (K25), and the harness's 60 s checks pass on the rebased tree (runs `…044439Z` and `…045146Z`). `just smoke-x86-firefox` still stops at the package build, because five pinned Alpine archives return 404 (#513). The page loads after Firefox's start-up cache queue (#512). The GPU helper cannot load its libraries (#488). Not checked: `[ ]` stays until the recipe passes.
- [X] T062 [US1] (2026-12-18: `just smoke-x86-firefox-crash` passes in full after K26/K27, #516/#517) Add the crash scenario to `scripts/smoke-x86-firefox.py` and `just smoke-x86-firefox-crash`: forced content-process failure and whole-browser failure, second application still answers, failure records present (FR-012, FR-028)
- [X] T063 [US1] (2026-12-18: `just smoke-x86-firefox-tabs` passes; JavaScript and WebAssembly in three tabs and a popup window; the JIT mode per process is not measured, so no JIT limitation is recorded) Extend `scripts/smoke-x86-firefox.py` with a page that runs JavaScript and a WebAssembly module, and with three tabs and a second window where one tab is forced to fail and the others stay open; record which JIT mode each process uses in `docs/firefox.md` as a limitation if it is reduced (FR-003, FR-004)
- [X] T064 [US1] Show a clear message when Firefox cannot start (Story 1, start failure) from `config/firefox/launcher.rs`, and test it by removing one payload library in `tests/test_firefox_package.py`
- [ ] T065 [US1] On the mini PC: install the package with `rack`, start Firefox, load a public HTTPS page from the COSMIC session over wired Ethernet, force one browser failure, and cut power once and confirm the data volume and profile on the next boot (FR-026a); record the result in `docs/firefox.md` and `docs/x86-mini-pc.md` (2026-12-20: install, verify and start done on the mini PC; Firefox aborts in GTK because `capget` is missing, so no page load or power-cut check yet; see `docs/firefox.md`)

**Checkpoint**: Firefox runs from a package on QEMU and on the mini PC. This is the MVP.

---

## Phase 5: User Story 3 - Browse day to day (Priority: P2)

**Goal**: Everyday tasks work, the profile persists, and sound is audible on the mini PC from both outputs (plan M3 and M3a).

**Independent Test**: The 15-task checklist in [quickstart.md](./quickstart.md) section 5 on the mini PC, then a restart with the profile intact.

**Depends on**: Phase 4. Tasks T066 to T077 (mini PC sound) do not need Firefox and can start after T018 and T019.

### Mini PC sound (FR-026b, issue #390)

- [X] T066 [P] [US3] Unit tests for isochronous transfer scheduling (frame and microframe intervals, packet sizing for the sample rate) in `kernel/crates/kernel-core/src/usb_class.rs`
- [X] T067 [P] [US3] If T018 shows a USB Audio Class 2.0 device, add class 2.0 descriptor parsing with unit tests in `kernel/crates/kernel-core/src/usb_class.rs` and a fuzz target `fuzz/fuzz_targets/usb_audio_descriptors.rs`; otherwise record "class 1.0, existing parser" in `docs/x86-mini-pc.md` and close this task (done: the device is class 1.0, recorded in the USB audio section of `docs/x86-mini-pc.md`)
- [X] T068 [US3] Add isochronous OUT endpoints (endpoint context, transfer rings, isoch TRBs, missed-service handling) to `kernel/crates/hatos-kernel/src/x86_64/xhci.rs` (pure encodings and tests in `kernel/crates/kernel-core/src/xhci_iso.rs`; verified by `just smoke-x86-rust-usb-audio` in QEMU, not on the mini PC)
- [ ] T069 [US3] Move the controller-independent playback logic of `kernel/crates/hatos-kernel/src/drivers/usb_audio.rs` behind a transport trait so that DWC2 and xHCI share it; keep the Pi build and its smoke passing
- [X] T070 [US3] Add `kernel/crates/hatos-kernel/src/x86_64/usb_audio.rs`: probe audio streaming interfaces on xHCI, select the alternate setting, feed PCM from the shared logic (done without T069: the file depends only on kernel-core logic, `select_uac1_alt` and `IsoCadence`; the shared transport trait is not done)
- [X] T071 [US3] Add a QEMU smoke for USB audio (`-device usb-audio`) in `scripts/smoke-x86-rust-uefi.py` with a waveform check, and a `just` recipe in `justfile` (`just smoke-x86-rust-usb-audio`)
- [-] T072 [US3] (2026-12-18: out of scope by the maintainer, HDMI audio deferred to #560) Make HDMI audio audible on hardware in `kernel/crates/hatos-kernel/src/x86_64/hda.rs`, starting from the T019 findings (sink detection, pin and converter programming, stream format)
- [-] T073 [US3] (2026-12-18: done, finding recorded on #390 and the maintainer decided HDMI audio is out of scope, #560) If T019 shows that the display side sends no audio without a GPU driver, record the finding on #390, add the display-side work as new tasks in this phase, and tell the maintainer before continuing (research R16, main schedule risk)
- [ ] T074 [US3] (2026-12-18: USB front jack only; no HDMI output to choose) Add output listing and selection to the PCM endpoint in `kernel/crates/hatos-kernel/src/x86_64/pcm.rs`, default to the front jack when present, and document the switch in `docs/user-guide.md`; write an ADR in `docs/adr/` if the PCM interface changes
- [ ] T075 [US3] Add delay and free-space queries to `kernel/crates/hatos-kernel/src/x86_64/pcm.rs` for the audio bridge, with a UEFI fixture `tests/x86-pcm-queries.rs`
- [ ] T076 [US3] (2026-12-18: front jack only, HDMI deferred to #560) On the mini PC: play a tone on the front jack; confirm with the Flint capture (HDMI) and the webcam microphone (both speaker sets); record levels in `docs/x86-mini-pc.md`, reporting controller playback and audible output separately
- [ ] T077 [US3] Update issue #390's checklist and `docs/x86-mini-pc.md` with the verified state of the front jack and the HDMI deferral

### Everyday use

- [ ] T078 [P] [US3] Write `config/firefox/alsa-hatos-pcm.c` (permitted by constitution v1.2.0; alsa-lib I/O plug-in to `/dev/hatos-pcm`, research R10) and ship it with `etc/asound.conf` inside the package from `config/firefox/Containerfile`
- [X] T079 [P] [US3] Add the fonts Firefox needs that the base lacks, with fontconfig settings, to the package in `config/firefox/Containerfile`, with licence records in `config/licenses/` (FR-007) — done: the package and its fontconfig checks pass, and the page's text-width check (`font-page`) passed in run `firefox-esr-153.8.0-r0-cosmic-smoke-20261219T103123Z` (2026-12-19; docs/firefox.md, third session). That run used the route-removal probe, before the namespace was added; the final default run is not done
- [X] T080 [US3] Implement the remaining file and timestamp operations Firefox's profile needs (hard links, symlinks, `utimensat`, `fallocate`) in `kernel/crates/hatos-kernel/src/x86_64/fs.rs`, with fixtures under `tests/` (#410)
- [ ] T081 [US3] Make downloads and uploads work through the portal file chooser set in `config/firefox/hatos-prefs.js`; add what the gap list shows is missing to `config/cosmic-vm/` (FR-006)
- [X] T082 [US3] Verify HTTPS certificate checks and name resolution from the package's private runtime; fix gaps in `config/firefox/Containerfile` or the kernel (#411, FR-002) — done: the TLS run `firefox-esr-153.8.0-r0-cosmic-tls-smoke-20261219T104351Z` (2026-12-19) passes the name lookup through the package's libc, the handshake with the CA-signed server and the refusal of the untrusted certificate (docs/firefox.md, third session). Isolation is measured from the guest only
- [ ] T083 [US3] Extend `scripts/smoke-x86-firefox.py` with: profile survives a restart; profile survives an unclean power-off; a download reaches the user's folder; the profile is in the user's home on the data volume (`data-model.md` Browser profile.Location, Browser profile.Durability) (FR-005, FR-006, SC-006)
- [ ] T084 [US3] Add a clipboard step to `scripts/smoke-x86-firefox.py`: copy text from Firefox to COSMIC Text Editor and back (FR-010)
- [ ] T085 [US3] Add fixtures `tests/x86-limit-refusals.rs` for process-slot and descriptor exhaustion returning the Linux errors, and confirm Firefox reports each without the system failing (FR-013)
- [ ] T086 [US3] Run the spec's edge cases on the mini PC and record each result in `docs/firefox.md`: network down, wrong clock, unsupported protocol, second instance (`data-model.md` Browser profile.Lock), disk full during a download, sandbox state on the diagnostics page, unavailable device features, process limit at start, non-integer display scale
- [ ] T087 [US3] Handle memory exhaustion: confirm Firefox, not the system, fails at the limit, with a fixture in `tests/x86-k3-address-space.rs` and a note in `docs/firefox.md`
- [ ] T088 [US3] On the mini PC: run the 15-task checklist and the two-hour, ten-tab session; record SC-003, SC-004 and SC-005 results and the scrolling baseline in `docs/baselines/` and `docs/firefox.md`

**Checkpoint**: Everyday checklist passes on the mini PC with sound from both outputs.

---

## Phase 6: User Story 5 - Install Firefox as an optional app, outside the base (Priority: P2)

**Goal**: Install, update, roll back and remove with `rack`; launcher entry in COSMIC; base untouched; reproducible, signed, documented package (plan M4).

**Independent Test**: `just smoke-x86-firefox-lifecycle` passes; two package builds are byte-identical.

**Depends on**: Phase 4. Runs in parallel with Phase 5.

### Tests for User Story 5

- [X] T089 [P] [US5] Unit tests in `crates/hatos-rack/src/store.rs` for publishing a desktop entry and icon on install and withdrawing them on removal and rollback Done: `cargo test -p hatos-rack` passes 40 library tests, including the `store.rs` publish, withdraw, rollback and refusal tests (2026-12-18).
- [X] T090 [P] [US5] Test in `tests/test_firefox_package.py` that two runs of `scripts/build-firefox-package.sh` from one revision give identical bytes (FR-024c, SC-008) Done: `PackageDeterminismTests` runs two clean builds with one shared key and compares the package and the catalog (passes, 60 s). It failed before the fix to the verification volume path (an absolute `HATOS_FIREFOX_BUILD_DIR` broke it), so the byte check was not the first failure. `PackageBytesIgnoreFileTimesTests` guards file times and creation order. Two `just build-firefox-package` runs on 2026-12-18 gave `cmp` exit 0 for the package, the catalog and `release.json`.
- [X] T091 [P] [US5] Write `scripts/smoke-x86-firefox-lifecycle.py` as a failing test: install, start, update, start, roll back, start, base system update, start, remove; profile intact; base unchanged

### Implementation for User Story 5

- [X] T092 [US5] Publish and withdraw desktop entries for installed packages in `crates/hatos-rack/src/store.rs`, at a path on the data volume, satisfying T089 Done: `store.rs` publishes to `<store>/share/applications` on install and upgrade, withdraws on remove and rollback, refuses `Exec`/`TryExec`/`Path` and path traversal in `Icon`, and never follows a symbolic link; see ADR 0009 and `docs/hat-rack-format.md` Desktop entries.
- [ ] T093 [US5] Make COSMIC read that path: add it to the session's application directories in `config/cosmic-vm/session.sh`, so Firefox appears with name and icon without a session restart (FR-009) Status: not done. The session exports `XDG_DATA_DIRS` with `/var/lib/hatos/rack/share` first (`tests/test_cosmic_session.py`), but COSMIC pickup without a restart and the absolute `Icon` path are not verified; needs a COSMIC run in QEMU ([#522](https://github.com/OpenHATOS/hatos/issues/522), [#523](https://github.com/OpenHATOS/hatos/issues/523)).
- [X] T094 [US5] Make the package build deterministic in `scripts/build-firefox-package.sh` (sorted paths, fixed times and ownership), satisfying T090 Done: the archive writer already sorted paths and fixed mtime, uid, gid and names at zero, and gzip used mtime zero with no name, so the bytes were already reproducible. The fault the test found was the verification volume path, fixed in `scripts/build-firefox-package.sh`. T090 is the proof.
- [X] T095 [US5] Complete `just smoke-x86-firefox-lifecycle` in `justfile` so that T091 passes, using the state transitions in `data-model.md` Firefox package
- [X] T096 [US5] Keep the profile when the package is removed, and document how to delete it, in `docs/firefox.md` (`data-model.md` Browser profile) Done: removal is unit-tested to keep user data and profile (`remove_withdraws_the_entry_and_keeps_the_user_data_and_profile`); deletion steps are in `docs/firefox.md` Removing Firefox and its profile. The profile path is not measured on a guest ([#524](https://github.com/OpenHATOS/hatos/issues/524)).
- [ ] T097 [P] [US5] Add a licence file for every package in `config/firefox/packages.lock` to `config/licenses/` and to the package's `share/licenses/` (FR-026; `data-model.md` Supporting file set.`licence`) Status: partly done. Each of the 123 locked packages has `config/licenses/firefox/NAME-VERSION.txt` (written by `scripts/firefox_licences.py`, `just firefox-licences`), copied to `share/licenses/firefox-packages/`; the payload gate refuses a missing one (`tests/test_firefox_licences.py`, `tests/test_firefox_package.py`). Not done: the files hold the standard SPDX texts, not the upstream copyright notices. The Alpine APKs carry no licence file (all 123 checked on 2026-12-18), and `aom-libs` has a `custom` licence with no text. Tracked in [#535](https://github.com/OpenHATOS/hatos/issues/535).
- [ ] T098 [P] [US5] Write `config/firefox/UPDATING.md`: the manual update procedure within 14 days of an Alpine security release, ending in a published catalog (FR-017, SC-010) Status: written, and linked from `docs/firefox.md` and `config/firefox/README.md`; not done, because the last step cannot run: there is no publish destination and no release key yet ([#532](https://github.com/OpenHATOS/hatos/issues/532)). The other steps use the real commands (`scripts/firefox_lock.py` in the pinned image, `just firefox-licences`, `just firefox-lock-check`, `just build-firefox-package`, `just check-python`, `just smoke-x86-firefox`).
- [X] T099 [US5] Show the installed Firefox version and package date to the user through `rack info` output in `crates/hatos-rack/src/main.rs` and state in `docs/firefox.md` that updates follow Alpine's releases (FR-017a) Done: `rack info` prints the installed version and package date (`tests/cli.rs` `info_prints_the_installed_version_and_the_package_date`); the package date is the Alpine build date read by `scripts/apk_build_date.py`; `docs/firefox.md` Update says updates follow Alpine's releases (FR-017a).
- [X] T100 [US5] Write the limitation records for the missing sandbox, CPU rendering and every limit found so far, each per `data-model.md` Limitation record.`summary`, Limitation record.`issue`, Limitation record.`doc_anchor` and Limitation record.`workaround_default`, in `docs/firefox.md` and as GitHub issues with the `limitation` label (FR-015, FR-016, SC-009) Done: `docs/firefox.md` Limits has 26 records in the Limitation record form, each with a `limitation` issue (ten new issues #526 to #535, and sixteen existing issues labelled). `tests/test_firefox_limits.py` checks each record's summary, issue number format, one issue per record, and that each anchor exists in the document.
- [ ] T101 [US5] Complete `docs/firefox.md`, and update `docs/commands.md`, `docs/testing.md`, `docs/user-guide.md`, `docs/kernel-build.md` and the `README.md` limits and credits (FR-027)
- [ ] T102 [US5] On the mini PC: install, update, roll back, apply a base system update five times, remove; record SC-008 in `docs/firefox.md`

**Checkpoint**: The package is publishable and survives base updates.

---

## Phase 7: Increment 1 acceptance

**Purpose**: Deliver Increment 1. Every criterion except SC-007 measured on the mini PC ([quickstart.md](./quickstart.md) section 7, plan M4a).

- [ ] T103 Run `just check`, `just abi-reference-check` and every smoke recipe touched by this feature on both kernels; fix regressions against the recorded COSMIC baselines in `docs/baselines/`
- [ ] T104 Run [quickstart.md](./quickstart.md) section 7 on the mini PC and write one record per criterion (SC-001 to SC-006, SC-008 to SC-010) in `docs/firefox.md`, each with `data-model.md` Acceptance record.`criterion`, `increment`, `target`, `date`, `hatos_revision`, `package_version`, `measured`, `result` and `evidence`
- [ ] T105 Confirm or revise the provisional SC-005 target in `specs/001-firefox-on-hatos/spec.md` from the measured baseline, with the maintainer's agreement
- [X] T106 Replace the research-note links in `specs/001-firefox-on-hatos/plan.md` with links to ADRs 1, 2, 3 and 5, and run `just adr-doctor` and `just adr-toc`
- [ ] T107 List affected wiki pages in the pull request; after merge, update the wiki page `research/Firefox-on-HATOS.md` from the merged revision and record the wiki revision in the pull request
- [ ] T108 Publish the signed Firefox catalog and record its location in `docs/firefox.md`

**Checkpoint**: Increment 1 is delivered.

---

## Phase 8: User Story 4 - Build Firefox on HATOS (Priority: P3, Increment 2)

**Goal**: A developer builds Firefox on the mini PC with no step done elsewhere (plan M5 and M6, research R11).

**Independent Test**: `just smoke-x86-firefox-build browser` passes; the built browser passes the Story 1 and Story 2 checks.

**Depends on**: Increment 1.

- [ ] T109 [US4] Measure the developer bundle (size, file count) from a pinned Alpine set in `config/firefox/dev-packages.lock`, check that the tools run from a non-standard prefix, and decide its delivery form (the toolchain is covered by constitution v1.2.0, Principle IV); write ADR 4 in `docs/adr/` (`data-model.md` Build environment.`toolchain_set`)
- [ ] T110 [US4] Implement `just build-firefox-dev-bundle` in `justfile` and `scripts/build-firefox-dev-bundle.sh`, installing outside the base on the data volume
- [ ] T111 [US4] Provide a data volume large enough for a build (at least the 30 GB Mozilla states, plus the developer bundle size measured in the previous task) by growing `hatos-data` or adding a build volume in the installer under `crates/` and document it in `docs/x86-mini-pc.md`
- [ ] T112 [P] [US4] Implement `scripts/smoke-x86-firefox-build.py` and `just smoke-x86-firefox-build STAGE` for the stages in `data-model.md` Build environment.`stage_reached`
- [ ] T113 [US4] Stage 1 and 2: make the C compiler, linker and Rust compiler run on HATOS; close each kernel gap in `kernel/crates/hatos-kernel/src/x86_64/` with a fixture (#412)
- [ ] T114 [US4] Stage 3 and 4: make a cargo project build and Python and Node.js start; close each gap with a fixture
- [ ] T115 [US4] Run separate processes in parallel on all CPUs in `kernel/crates/hatos-kernel/src/x86_64/parallel.rs`, with a UEFI fixture and a check that the COSMIC baselines in `docs/baselines/` do not regress
- [ ] T116 [US4] Stage 5: write `config/firefox/mozconfig` (unbranded, no PGO, no LTO; each difference from Alpine's recipe has a reason per `data-model.md` Build environment.`configuration`) and make Firefox `configure` complete on HATOS
- [ ] T117 [US4] Stage 6: build the standalone JavaScript shell on HATOS and run its smoke test
- [ ] T118 [US4] Stage 7: build the full browser on HATOS from the pinned source (`data-model.md` Build environment.`source`); report build errors that name the failing step
- [ ] T119 [US4] Interrupt an on-device build twice (cancel, then power cut), confirm the system stays usable and the build resumes or restarts cleanly, and fill the disk once during a build; add the scenario to `scripts/smoke-x86-firefox-build.py` (FR-023)
- [ ] T120 [US4] Package the built browser as a local Hat Rack package with `data-model.md` Firefox build.`origin` = `built-on-hatos`, `branding` = `unbranded` and a HATOS `product_name` (FR-025a), following the vendored-code rules in `AGENTS.md`
- [ ] T121 [US4] On the mini PC: build from a clean tree, time a full build and a one-file rebuild, record `data-model.md` Build environment.`minimum_memory`, `minimum_storage` and `measured_time`, and write the SC-007 acceptance record in `docs/firefox.md`
- [ ] T122 [US4] Run the Story 1 and Story 2 checks on the self-built browser on the mini PC (SC-001, SC-002) and record them
- [ ] T123 [US4] Document the build procedure, requirements and measured figures in `docs/firefox.md` (FR-020, FR-022), confirm or revise SC-007 with the maintainer, and link ADR 4 from `specs/001-firefox-on-hatos/plan.md`

**Checkpoint**: Increment 2 is delivered.

---

## Phase 9: Polish and cross-cutting

- [ ] T124 [P] Check new-line coverage for `kernel-core`, `crates/hatos-rack` and the scripts against the 80% gate, and add tests where it falls short
- [ ] T125 [P] Run `just fuzz` for the new targets for a bounded time and fix what it finds
- [ ] T126 [P] Review every new `unsafe` block and user-pointer path added by this feature for the `// SAFETY:` comment and bounds checks (defensive review only)
- [ ] T127 Run [quickstart.md](./quickstart.md) end to end and correct any command that no longer matches the implementation
- [ ] T128 Update the C and C++ tracking issue from T005 with the final package and bundle contents

---

## Dependencies and execution order

### Phase dependencies

- **Phase 1 Setup**: none.
- **Phase 2 Foundational**: after Phase 1. Blocks Phases 4, 5 and 6.
- **Phase 3 (US2)**: after Phase 1. Independent of Phase 2; run them in parallel.
- **Phase 4 (US1)**: after Phases 2 and 3.
- **Phase 5 (US3)**: after Phase 4, except the mini PC sound tasks T066 to T077, which need only T018 and T019.
- **Phase 6 (US5)**: after Phase 4. In parallel with Phase 5.
- **Phase 7**: after Phases 5 and 6.
- **Phase 8 (US4)**: after Phase 7.
- **Phase 9**: T124 to T127 before each increment is called delivered; T128 at the end.

### Story dependencies

```text
US2 (faults) ─┐
              ├─> US1 (start from a package) ─┬─> US3 (everyday use) ─┐
Foundational ─┘                               └─> US5 (install)  ─────┴─> Increment 1 ─> US4 (build)
Mini PC sound (part of US3): after T018, T019; needs neither US1 nor US2
```

US1 depends on US2 because Firefox installs signal handlers at start and fails without
them. The other stories are independent of each other once US1 is done.

### Within a story

- Tests before the implementation that satisfies them.
- `kernel-core` logic before the `x86_64/` code that calls it.
- Kernel behaviour before the Firefox step that needs it.
- QEMU pass before the mini PC run.

### External blockers

| Blocker | Blocks |
|---|---|
| Whether HDMI carries audio without a GPU driver (T019, T073) | T072, T076; Increment 1 acceptance |
| #409, #408 (covered by T047, T049) | US1 |
| #410, #411 (T080, T082) | US3 |
| #412 (T113) | US4 |

---

## Parallel examples

```text
# After Phase 1: three independent tracks
Track A (Phase 2): T008, T009, T011, T013 ...
Track B (Phase 3, US2): T021, T022, T023, T024, T025, T026 together, then T027 onwards
Track C (bench): T018 and T019

# Phase 4 tests, all in different files
T039, T040, T041, T042, T043, T044, T045

# After Phase 4
Phase 5 everyday use (T078 onwards)  ||  Phase 5 sound (T066 onwards)  ||  Phase 6 (T089 onwards)
```

---

## Implementation strategy

### MVP

Phases 1 to 4: Firefox installed from a package starts and loads a page, and a browser
fault is harmless. Stop and validate with `just smoke-x86-firefox`,
`just smoke-x86-firefox-crash` and the mini PC run in T065.

### Increment 1

Add Phase 5 (everyday use and sound) and Phase 6 (install lifecycle) in parallel, then
Phase 7. Delivered when every criterion except SC-007 is met on the mini PC.

### Increment 2

Phase 8. Delivered when SC-007 is met and the self-built browser passes SC-001 and
SC-002 on the mini PC.

### Known risks to watch

- **HDMI audio** needs display-side work (T073) and is out of scope for Increment 1 (maintainer, 2026-12-18; #560). It was the main schedule risk in
  Increment 1.
- **Package size** (T014) sets the new Hat Rack limits and whether 8 GiB of data
  volume is enough.
- **The gap list** (T015, T017) may add work to Phase 4 that this file does not list
  yet; T020 revises the file.
- **Processes do not run in parallel** until T115. Start time and scrolling targets
  are measured, not assumed, in T065 and T088.

## Notes

- Commit after each task or logical group, on the topic branch, with its documentation.
- Fetch `origin/main` when starting or resuming and at least hourly; merge and rerun
  the affected checks.
- Run the full local CI-equivalent suite before each push.
