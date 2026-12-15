---
number: 2
title: Linux compatibility before C and C++ reduction, naming and provenance
status: accepted
date: 2026-12-15
---

# Linux compatibility before C and C++ reduction, naming and provenance

## Context and Problem Statement

HATOS has two intentions that compete. The first is to keep C and C++ to a minimum: HATOS's own code is Rust, `just check-no-c` enforces that for the guest crates, and Principle IV of the constitution says guest userspace must not compile C except through approved, statically linked native libraries. The second is to run Linux applications. The feature "Firefox on HATOS" needs the stock Linux Firefox ESR, its stock libraries and its stock build toolchain. Firefox, GTK, NSS, ICU, the compilers, Python and Node.js are C or C++. Without a patched or replaced copy of that code, Firefox cannot run on HATOS, and a patched copy would need its own name and its own maintenance.

Which intention comes first? Where may third-party C and C++ live, and how must such binaries be named and recorded?

## Decision Drivers

* Stock Linux applications should run on HATOS without modification (research R9).
* HATOS's own guest code stays C-free, and the scope of `just check-no-c` does not change.
* Third-party binaries that contain C or C++ stay outside the base image.
* Provenance and licences are recorded for every binary HATOS ships.
* A name on a binary must not claim a build that HATOS did not make (research R8).

## Considered Options

* Linux compatibility first; C and C++ reduction is later, separate work, and third-party C and C++ is allowed outside the base under recorded conditions
* Reduce C and C++ first: replace or patch Firefox and its libraries before any port
* Keep the strict reading of Principle IV: no third-party C or C++ in guest userspace at all

## Decision Outcome

Chosen option: "Linux compatibility first; C and C++ reduction is later, separate work", because it is the only option that runs the stock Firefox without weakening HATOS's own guest code or widening its scope. Reduction is not dropped. It becomes a follow-on effort that starts from a recorded list.

The rules that follow:

1. **Compatibility is fixed in HATOS, not in the program.** When Firefox or one of its tools needs something, the fix goes in the kernel, the generated process files or the payload. A change to a third-party program's source is a last resort and needs its own justification.
2. **Unmodified third-party C and C++ may ship in optional packages outside the base image.** This covers Firefox, its private libraries and the developer toolchain used to build a browser. The small C glue that a stock interface requires is included. The ALSA plug-in is one example (research R10).
3. **Conditions for each such package.** This ADR records the decision. The added C and C++ is listed in tracking issue #452. The package stays out of the base image, does not change the scope of `just check-no-c`, and has its licences recorded in `config/licenses/`.
4. **HATOS's own code stays Rust.** `just check-no-c` keeps its current scope.
5. **Naming and provenance.** HATOS publishes Alpine Linux's Firefox-branded binary unmodified, under the Firefox name. The distributor, exact version and checksum are recorded. The package build checks the binary against the pinned Alpine package, so an accidental change cannot be published under the Firefox name. Any Firefox that HATOS builds or modifies, including the on-device build, is built without official branding and under a HATOS name, following the project's rules for modified upstream code (`AGENTS.md`, "Vendored and modified upstream code").

The maintainer accepts responsibility for the reading of Mozilla's trademark terms that rule 5 depends on. This record does not include a legal assessment of that reading.

### Consequences

* Good, because the stock Linux Firefox can run on HATOS, and each gap it reveals is closed in HATOS, where other Linux applications benefit too.
* Good, because HATOS's own code and the `just check-no-c` guard are unchanged, so the Rust-only guest code is still verified.
* Good, because tracking issue #452 gives the later reduction effort a starting list.
* Good, because the unmodified binary and its recorded checksum make a silent change visible.
* Bad, because the optional packages contain C and C++ that HATOS does not audit line by line. They rely on the upstream security record and on a documented update procedure, within 14 days of an Alpine security update (research R7).
* Bad, because HATOS follows Alpine's build of Firefox, not Mozilla's, and that build can lag upstream ESR.
* Bad, because `just check-no-c` does not cover the optional packages, so the guard does not see the C and C++ they add.
* Neutral, because the developer bundle for on-device builds (research R11) follows the same route.

### Confirmation

* `just check-no-c` keeps passing with its scope unchanged. This is checked by CI through `just check`.
* The Firefox package build, which is not implemented yet (`just build-firefox-package`, task T060), is to fail when a package has no licence record or when the Firefox binary's checksum does not match the pinned Alpine package.
* Pull request review checks that any new third-party C or C++ package has an ADR and is listed in #452.

## Pros and Cons of the Options

### Linux compatibility first; C and C++ reduction later

Allow unmodified third-party C and C++ outside the base image, under the conditions in this record. Constitution v1.2.0 (pull request #441) states the amendment.

* Good, because it runs stock software with the smallest change to HATOS.
* Good, because the C-free rule for guest code and its check stay as they are.
* Bad, because third-party C and C++ is part of the optional payload and HATOS does not audit it.

### Reduce C and C++ first

Replace or patch Firefox and its libraries with Rust before porting them.

* Good, because it moves toward the C-free goal directly.
* Bad, because no Rust replacement for Firefox exists that HATOS can use, and such a port is a separate project of unknown size.
* Bad, because a patched Firefox needs a HATOS name and its own maintenance, and the browser would not run until that work finished.

### Keep the strict reading of Principle IV

Allow no third-party C or C++ in guest userspace.

* Good, because it is the simplest rule to check.
* Bad, because it excludes every stock Linux application that depends on C, and it makes a browser impossible without a rewrite.

## More Information

* Constitution v1.2.0, Principle IV (`.specify/memory/constitution.md`), merged in pull request #441. The amendment is the basis for rule 2 and rule 3.
* Feature specification: `specs/001-firefox-on-hatos/` (research R8, R9, R10, R11 and R14; plan, Complexity Tracking).
* Tracking issue for the C and C++ this feature adds: [#452](https://github.com/OpenHATOS/hatos/issues/452).
* Revisit this record when the C and C++ reduction effort starts, or if a package stops meeting the conditions in rule 3.
* Related: [ADR 0001, Record architecture decisions](0001-record-architecture-decisions.md).
