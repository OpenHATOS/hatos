# Standards, Compliance, and Certifications

This document maps operating system, Rust safety-critical, security, and
protocol standards to **HATOS** (a bare-metal AArch64 Linux-ABI Rust kernel,
statically linked musl userspace, custom Wayland compositor, and Slint GUI).

It separates **current repository posture** from **applicable standards and
potential targets** so engineering decisions stay grounded in what is actually
implemented and tested.

## Current HATOS Posture

HATOS is a focused research OS and hardware bring-up platform; it does **not**
currently hold any formal third-party certifications. What is implemented and
verified today:

- **Rust Edition 2024** (`1.100.0` pinned in `rust-toolchain.toml` and
  `kernel/rust-toolchain.toml`), shared workspace lints, and `just check`
  (userspace + kernel checks and unit tests).
- **C-free guest packages** enforced by `just check-no-c` across HATOS guest
  crates (userspace links statically against musl for the Linux AArch64 ABI).
- **Dual-kernel ABI parity**: unmodified `aarch64-unknown-linux-musl` binaries
  run on both the default Rust kernel (`HATOS_KERNEL=rust`) and the pinned
  upstream Linux v7.3.7 fallback (`HATOS_KERNEL=linux`).
- **Automated CI gates**: `just check`, CodeRabbit PR review, and SonarCloud
  analysis (Clippy + `cargo llvm-cov nextest` LCOV coverage, 80% new-code
  coverage gate, A ratings for reliability/security/maintainability, and
  security hotspot review).
- **Basic kernel privilege model**: `setuid`/`setgid`/DAC/capability checks
  enforced in the kernel once a process drops privileges (default service units
  currently launch as `UID = 0`).

---

## 1. OS Interface, ABI, and Portability Standards

### POSIX.1-2024 (IEEE Std 1003.1-2024 / Open Group Base Specifications Issue 8)

- **Scope:** Source-level application portability across four volumes: Base
  Definitions (`XBD`), System Interfaces (`XSH`), Shell and Utilities (`XCU`),
  and Rationale (`XRAT`). Explicitly excludes binary ABI, kernel internals,
  boot mechanisms, and graphical windowing systems.
- **Conformance testing:** The Open Group's official **VSX-PCTS** (System
  Interfaces) and **VSC-PCTS** (Shell and Utilities) test suites are available
  under a **free 12-month license for open-source projects** (or a free 180-day
  license when submitting for formal certification).
- **Fit for HATOS:** High technical value on `XSH` (system interfaces via the
  musl + Linux-ABI syscall layer). Full `XCU` shell/utilities compliance is
  secondary for an embedded graphical OS.

### POSIX.13 Real-Time Profiles (IEEE Std 1003.13)

POSIX.13 defines four embedded subsets instead of requiring full POSIX:

| Profile | Name | Key Capabilities |
| :--- | :--- | :--- |
| **PSE51** | Minimal Realtime System | Single process, threads, semaphores, minimal I/O |
| **PSE52** | Realtime Controller | Adds real-time signals, clocks/timers, basic filesystems |
| **PSE53** | Dedicated Realtime System | Multi-process with memory protection, no full filesystem/shell |
| **PSE54** | Multi-Purpose Realtime System | Multi-process, filesystems, networking, POSIX services |

- **Fit for HATOS:** **PSE52** and **PSE54** are the most practical incremental
  POSIX targets for HATOS's multi-process Rust kernel and musl userspace.

### Single UNIX Specification & UNIX® Brand (The Open Group)

- **Scope:** **SUSv4 (UNIX V7)** and **SUSv5 (Issue 8 / POSIX.1-2024 + X/Open
  Curses)** govern the registered **UNIX®** trademark.
- **Requirements:** Passing official test suites with zero unresolved failures
  (TET journals), a formal Conformance Statement, a hosted C compilation
  environment and POSIX utilities, a Trademark License Agreement (TMLA), and
  recurring revenue-scaled corporate brand fees (historically ~$25k–$300k+/year
  for commercial vendors plus registration fees).
- **Fit for HATOS:** Commercial/legal trademark program; not practical for an
  open-source research OS. Running POSIX/Linux-ABI conformance suites delivers
  the engineering benefit without trademark licensing costs.

### Linux AArch64 ABI, Filesystem, and Boot Standards

- **Linux AArch64 Syscall ABI & ELF/AAPCS64:** HATOS's primary binary contract
  allowing unmodified musl binaries to run identically on `HATOS_KERNEL=rust`
  and `HATOS_KERNEL=linux`. Best validated in CI with **musl `libc-test`**, a
  curated **LTP (Linux Test Project)** syscall subset, and **gVisor syscall
  tests**.
- **FHS 3.0 (Filesystem Hierarchy Standard) & XDG Base Directory Spec:**
  Lightweight conventions for `/etc`, `/dev`, `/proc`, `/run`, `/var`, and
  `XDG_RUNTIME_DIR` (used by Wayland sockets and session services).
- **Arm EBBR / Arm SystemReady:** Standardized UEFI + Devicetree/ACPI boot
  handoff; relevant only if expanding beyond Raspberry Pi 3 B firmware.

---

## 2. Rust-Specific Safety and Coding Standards

Because HATOS is written in **Rust Edition 2024** from EL1 to userspace, modern
Rust safety-critical standards apply directly:

### SAE JA1020

*Safety and Cybersecurity Recommendations for the Use of the Rust Language in
Critical Systems* (SAE Functional Safety Committee, with aerospace/RTCA and
automotive input).

- Explicitly targets **Rust 2021 and 2024 editions**.
- Provides consensus guidance for building safety and cybersecurity arguments in
  Rust under **ISO 26262** and **RTCA DO-178C / DO-332**.
- Addresses toolchain considerations, coding discipline, `unsafe` governance,
  and verification practices.

### MISRA C:2025 Addendum 6

*Applicability of MISRA C:2025 to the Rust Programming Language* (MISRA
Consortium, March 2025).

- Evaluates each MISRA C:2025 guideline against Rust and divides guidance into:
  1. **Safe Rust:** Guidelines automatically satisfied or rendered obsolete by
     Rust's ownership model, borrow checker, and type system.
  2. **Unsafe Rust / FFI:** Guidelines that remain necessary wherever manual
     memory-safety invariants apply.
- **Fit for HATOS:** Serves as a baseline audit checklist for HATOS's `unsafe`
  surface—specifically EL1 kernel code, page tables, MMIO/DMA drivers, inline
  assembly, and the musl/syscall boundary.

### Safety-Critical Rust Consortium (SCRC) Guidelines & FLS

- **SCRC Coding Guidelines** (Rust Foundation): Community effort building a
  dedicated MISRA-equivalent rulebook for Rust with RFC 2119 requirement levels,
  compliant/non-compliant examples, and focus on `unsafe` isolation,
  panic-freedom (checked arithmetic/indexing), determinism, and bounded
  allocation.
- **Ferrocene Language Specification (FLS):** Formal paragraph-indexed language
  specification (`:fls:` tags), originally developed by Ferrous Systems and
  AdaCore and donated to the Rust Project's `t-spec` team. SCRC rules trace back
  to FLS paragraphs.

### Ferrocene (Qualified Rust Toolchain)

- Vanilla `rustc` is not pre-qualified for formal functional safety
  certifications.
- **Ferrocene** provides a TÜV SÜD-qualified Rust compiler and certified `core`
  library subsets for **ISO 26262** (ASIL D compiler / ASIL B `core`),
  **IEC 61508** (SIL 3 compiler / SIL 2 `core`), **IEC 62304** (Class C), and
  **DO-178C** (DAL C support).

---

## 3. Functional Safety and High-Integrity OS Standards

Relevant only if HATOS's kernel/core runtime were ever positioned for regulated
embedded sectors (these generally apply to a minimal `no_std` kernel/runtime,
not a general-purpose GUI stack):

| Standard | Domain | Assurance Levels | Notes |
| :--- | :--- | :--- | :--- |
| **IEC 61508** | Industrial / generic | SIL 1–4 | Umbrella functional safety standard |
| **ISO 26262** | Automotive | ASIL A–D | Often paired with **AUTOSAR Adaptive** (POSIX PSE51/PSE54-based OS) |
| **RTCA DO-178C** | Airborne / avionics | DAL A–E | Paired with **DO-330** (tool qualification) and **DO-333** (formal methods) |
| **ARINC 653** | Avionics IMA | — | Space and time partitioning + APEX API |
| **FACE Technical Standard** | Military avionics | — | Open Group MOSA; OSS profiles combine **POSIX (PSE52–PSE54)** + **ARINC 653** |
| **IEC 62304** | Medical devices | Class A–C | Software lifecycle processes |

All of these require formal requirements traceability, hazard analysis, MC/DC
coverage, bounded memory/execution determinism, and a qualified toolchain.

---

## 4. Security, Cryptography, and Supply-Chain Standards

Directly relevant to HATOS's custom kernel, networking stack (Ethernet and
WPA2-PSK Wi-Fi), SSH server (`hatos-sshd`), and TLS syslog forwarding:

- **Common Criteria (ISO/IEC 15408) & NIAP OSPP (Operating System Protection
  Profile):** Standard framework for OS security evaluation. Even without a
  third-party lab evaluation, the **OSPP** is a strong engineering checklist for
  W^X memory protection, KASLR/ASLR, privilege separation (dropping `UID = 0` on
  services), audit logging, and verified boot/updates.
- **FIPS 140-3 (ISO/IEC 19790):** Cryptographic module validation for TLS, SSH,
  and Wi-Fi crypto if targeting US government or regulated enterprise
  deployments.
- **EU Cyber Resilience Act (CRA) / IEC 62443 / ISO/SAE 21434:** Cybersecurity
  lifecycle frameworks emphasizing secure-by-default configuration,
  vulnerability handling, and Software Bills of Materials (**SPDX** or
  **CycloneDX**).
- **SLSA & OpenSSF Best Practices:** Practical, free supply-chain standards for
  open-source projects—reproducible builds, signed release provenance,
  `cargo-deny` / `cargo-audit`, and automated SBOM generation.

---

## 5. Protocol Standards in the HATOS Stack

- **Wayland Core Protocol & `wayland-protocols`** (`xdg-shell`, `linux-dmabuf`):
  Interoperability baseline for `hatos-compositor` and Slint clients.
- **IETF RFCs:** TCP/IP, DHCPv4 (RFC 2131), SSHv2 (RFC 4251–4254), and Syslog
  over TLS (RFC 5424 / RFC 5425).

---

## Practical Roadmap for HATOS

### Tier 1 — High ROI, Achievable Now (OSS-Friendly)

1. **ABI & POSIX conformance testing:** Run **musl `libc-test`** and a curated
   **LTP / Open POSIX Test Suite** subset against both `HATOS_KERNEL=rust` and
   `HATOS_KERNEL=linux`, tracking parity toward **POSIX.13 PSE54** and
   **POSIX.1-2024 `XSH`**.
2. **Rust safety discipline (SAE JA1020 / MISRA C:2025 Addendum 6 / SCRC):**
   Require explicit `// SAFETY:` invariants on every `unsafe` block, eliminate
   unhandled panics on kernel paths, enable stricter Clippy safety lints, and
   run `Miri` (and optionally `Kani`) on pure-Rust kernel-core and parser
   crates.
3. **Supply chain & security hygiene:** Add **SPDX/CycloneDX SBOM** generation,
   `cargo-deny` / `cargo-audit` in CI, and work toward **OpenSSF Best
   Practices** and **SLSA** build provenance.

### Tier 2 — Formal Alignment (Zero or Low License Cost)

1. Apply for The Open Group's **free 12-month open-source license** for
   **VSX-PCTS** to measure formal POSIX conformance.
2. Use **NIAP OSPP** controls as a kernel hardening checklist (W^X, ASLR/KASLR,
   non-root service units, audit trail, signed boot artifacts).

### Tier 3 — Formal Third-Party Certification (Only If Commercially Required)

- **Ferrocene** + **ISO 26262 / IEC 61508 / DO-178C** (kernel/core subset),
  **Common Criteria (NIAP/EUCC)**, **FIPS 140-3**, or **Open Group UNIX®**
  branding.

---

[Documentation index](README.md) · [Architecture](architecture.md) · [Testing](testing.md) · [Project overview](../README.md)
