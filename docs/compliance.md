# Standards, Compliance, and Certifications

This document maps operating system, Rust safety-critical, security, and
protocol standards to **HATOS** (a bare-metal AArch64 Linux-ABI Rust kernel,
statically linked musl userspace, custom Wayland compositor, and Iced 0.14 GUI).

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
- **Split open-source licensing & license gate**: userspace and host tools are
  dual-licensed **`MIT OR Apache-2.0`** (`LICENSE-MIT`, `LICENSE-APACHE`), the
  kernel is **`GPL-2.0-or-later`** (`LICENSE`), and `deny.toml` (`cargo-deny`
  in CI) enforces the license policy and excludes the GPLv3 family.
- **Automated CI gates & workflow hardening**: `just check`, SHA-pinned GitHub
  Actions with `persist-credentials: false`, CodeRabbit PR review, **Aikido
  Security** SAST/Deep Review, and SonarCloud analysis (Clippy + `cargo
  llvm-cov nextest` LCOV coverage, 80% new-code coverage gate, A ratings for
  reliability/security/maintainability, and security hotspot review).
- **Basic kernel privilege & storage model**: `setuid`/`setgid`/DAC/capability
  checks enforced in the kernel once a process drops privileges (default
  service units currently launch as `UID = 0`); pure-Rust `ext4` + `jbd2`
  journaling/recovery, SD-card root boot, and `hatos-image` disk tooling.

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
| **PSE52** | Realtime Controller | Adds real-time signals, clocks/timers, basic filesystems (e.g., QNX target) |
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

## 2. Rust-Specific Safety, Coding Standards, and Qualified Toolchains

Regulated Rust environments rely on three distinct layers: a **coding
standard** (proving safe source code), a **language specification** (formally
defining syntax and semantics), and a **qualified toolchain** (proving the
compiler translates source to machine code without silently introducing
defects).

### Coding Standards and Mappings

- **SAE JA1020** (`SAE JA1020_202603`, published March 2026 — *Safety and
  Cybersecurity Recommendations for the Use of the Rust Language in Critical
  Systems*):
  - Developed by the SAE Functional Safety Committee with aerospace/RTCA and
    automotive input. Explicitly targets **Rust 2021 and 2024 editions**.
  - Closest formal Rust equivalent to JSF C++ for avionics and automotive;
    maps Rust usage to **ISO 26262** and **RTCA DO-178C / DO-332** alongside
    cybersecurity practices.
- **MISRA C:2025 Addendum 6** (*Applicability of MISRA C:2025 to the Rust
  Programming Language*, March 2025):
  - Official MISRA Consortium mapping dividing rules into **Safe Rust** (where
    ownership, borrow checking, and the type system satisfy or obsolete many C
    rules) vs. **Unsafe Rust / FFI** (where manual memory-safety invariants
    still apply—directly relevant to HATOS's EL1 kernel, page tables, MMIO/DMA,
    inline assembly, and musl/syscall boundary).
- **MISRust** (Molz et al., `arXiv:2605.23490`, SAFECOMP 2026):
  - Systematic audit of all **179 MISRA C++:2023 rules** against Rust:
    **47.75%** are satisfied automatically by safe Rust; **69 rules** remain
    relevant; **36 rules** satisfied by safe Rust become active again inside
    `unsafe` blocks.
- **Safety-Critical Rust Consortium (SCRC) Coding Guidelines & FLS:**
  - **SCRC** (Rust Foundation) maintains open-source Rust coding guidelines
    with RFC 2119 requirement levels, compliant/non-compliant examples, and
    cross-references to MISRA C:2025 and CERT-C.
  - **Ferrocene Language Specification (FLS):** Formal paragraph-indexed
    specification (`:fls:` tags), originally written by Ferrous Systems and
    AdaCore and donated to the Rust Project's `t-spec` team. SCRC rules trace
    directly to FLS paragraphs.
- **Engineering & Security References:**
  - **ANSSI Secure Rust Guidelines** (French Cybersecurity Agency) —
    prescriptive `must`/`recommended` security rules for Rust (focuses on
    cybersecurity rather than DO-178C/ISO 26262).
  - **ISO/IEC 24772-1:2024** — language-independent catalog of software
    vulnerabilities and mitigations.
  - **High Assurance Rust** (`highassurance.rs`), **Microsoft Pragmatic Rust
    Guidelines** (`microsoft/rust-guidelines`), and the **Google Rust Style
    Guide** — practical engineering and style references (not formal safety
    certification standards).

### What Safety-Critical Rust Subsets Restrict

Where C/C++ safety profiles restrict pointers and exceptions, safety-critical
Rust profiles restrict what the borrow checker does **not** prevent:

- **Runtime panics:** Eliminate panicking paths (`.unwrap()`, `.expect()`,
  divide-by-zero, unchecked indexing, overflow) in favor of explicit `Result`
  and checked arithmetic.
- **Dynamic allocation & determinism:** Prefer `#![no_std]` without `alloc` (or
  zero post-init heap allocation) and bounded loops on kernel/IPC paths.
- **`unsafe` and FFI isolation:** Confine `unsafe` blocks and C FFI to small,
  reviewed modules with documented `// SAFETY:` invariants.
- **Synchronous vs. async Rust:** Certified safety-critical systems currently
  rely on **synchronous Rust**; async runtimes are generally not yet qualified
  for higher criticality levels.

### Qualified Toolchains and Formal Verification

Vanilla `rustc` is not pre-qualified for formal functional safety certification.

| Toolchain / Verifier | Qualification / Capability | Notes |
| :--- | :--- | :--- |
| **Ferrocene** (Ferrous Systems) | **ISO 26262** (ASIL D compiler / ASIL B `core`), **IEC 61508** (SIL 3 / SIL 2 `core`), **IEC 62304** (Class C), **EN 50716:2023** (class T3 railway), **DO-178C** (DAL C support) | Downstream of upstream `rustc`; supports bare-metal Arm/x86-64, Linux, QNX, and RHIVOS |
| **GNAT Pro for Rust 26** (AdaCore) | Industrial LTS Rust toolchain with **MC/DC coverage** (GNAT Dynamic Analysis Suite) | Targets DO-178C DAL A and ISO 26262 ASIL D workflows, including cross-compiled targets (e.g., QNX) |
| **HighTec Rust** | **ISO 26262 ASIL D** qualified LLVM-based Rust compiler | Targets automotive/industrial MCUs (Infineon AURIX, Arm Stellar) and hybrid C/C++/Rust stacks |
| **Kani** | Bounded model checker for Rust | Verifies panic-freedom, UB absence, and contracts on critical crates |
| **Verus** | SMT-based formal verifier for Rust | Proves functional correctness and memory safety alongside systems code |
| **μRust + Isabelle/HOL** | Interactive theorem proving | Used by AWS to formally verify the Nitro Isolation Engine |

---

## 3. Functional Safety and High-Integrity OS Standards

Most life-safety standards are language-agnostic. Commercial RTOSes like QNX
achieve multi-industry adoption by certifying a tiny microkernel as a **Safety
Element out of Context (SEooC)** under **ISO 26262 Part 10** or as a compliant
item under **IEC 61508**, while supplying reusable evidence packages for
end-product standards (**IEC 62304** and **DO-178C** certify only the final
system, not a standalone OS; in avionics, **FAA AC 20-148** governs Reusable
Software Components).

### Core Functional Safety Standards

| Standard | Domain | Target Tier | Focus for an OS / Microkernel |
| :--- | :--- | :--- | :--- |
| **IEC 61508 (Part 3)** | Industrial / umbrella | SIL 1–4 | Foundational functional safety; permits standalone OS certification |
| **ISO 26262 (Parts 6, 8, 10)** | Automotive | ASIL A–D | Software lifecycle (Pt 6), tool qualification (Pt 8), SEooC (Pt 10), Freedom from Interference (Pts 6 & 9) |
| **ISO/PAS 8926:2024** | Automotive | — | Safe integration of pre-existing software architectural elements (PSAE) under ISO 26262 |
| **ISO 21448 (SOTIF)** | Automotive / autonomy | — | Safety of the intended functionality (sensor/autonomy edge cases) |
| **RTCA DO-178C / ED-12C** | Airborne / avionics | DAL A–E | Paired with **DO-330** (tools), **DO-332** (OO), **DO-333** (formal methods), **FAA AC 20-148** (RSC) |
| **IEC 62304 / ISO 14971** | Medical devices | Class A–C | Medical software lifecycle and risk management |
| **EN 50128 / EN 50716** | Railway | SIL 3–4 / T3 | Railway control and protection software |
| **NASA NPR 7150.2 / ECSS-E-ST-40C** | Space (US / ESA) | Class / Cat A–D | Flight software engineering and assurance (e.g., ESA `libCSP` Rust case study) |
| **ISO 13849-1 / ISO 25119** | Machinery / robotics | PL e / AgPL e | Safety-related control systems for machinery and industrial vehicles |
| **IEC 61513 / IEC 60880** | Nuclear | Category A | Nuclear instrumentation and control software |
| **MIL-STD-882E / DEF STAN 00-55 & 00-56** | Defense | — | System safety and high-integrity defense software |

### High-Integrity OS Architecture, Partitioning, and Process Standards

- **ARINC 653 (APEX):** Avionics strict **time and space partitioning** for
  mixed-criticality applications on shared hardware.
- **The Open Group FACE Technical Standard:** Modular Open Systems Approach
  (MOSA) for military avionics; its Operating System Segment (OSS) profiles
  combine **POSIX (PSE52–PSE54)** with **ARINC 653**.
- **CAST-32A / EASA AMC 20-193 (FAA AC 20-193):** Multi-core processor
  certification guidance addressing shared cache, bus, memory controller, and
  DMA interference channels.
- **AUTOSAR Adaptive:** POSIX (PSE51/PSE54)-based automotive OS architecture
  for high-compute ECUs.
- **Process & QMS:** **ASPICE 4.0** (automotive process maturity), **ISO 9001**,
  **ISO 13485** (medical), and **AS9100** (aerospace).

### Adjacent Rust Safety-Critical OS Ecosystem

- **Eclipse S-CORE:** Open-source automotive middleware (dual C++/Rust,
  Ferrocene integration) aligned with ISO 26262, ISO/SAE 21434, and ASPICE 4.0.
- **OxidOS & Veecle:** Rust-native automotive OS/framework efforts (SCRC
  participants; OxidOS builds on Tock microkernel isolation).
- **seL4 Microkit + HAMR:** Pairing the formally verified seL4 microkernel with
  Rust userland components generated from AADL/SysMLv2 models.
- **ELISA Project (Linux Foundation):** Safety argumentation and isolation
  metrics for mixed-criticality Linux systems.

---

## 4. Security, Cryptography, and Supply-Chain Standards

Directly relevant to HATOS's custom kernel, networking stack (Ethernet and
WPA2-PSK Wi-Fi), SSH server (`hatos-sshd`), and TLS syslog forwarding:

- **Common Criteria (ISO/IEC 15408), NIAP OSPP, EUCC, and SKPP:**
  - **NIAP OSPP (Operating System Protection Profile):** Strong engineering
    checklist for W^X memory protection, KASLR/ASLR, privilege separation
    (dropping `UID = 0` on services), audit logging, and verified boot/updates.
  - **SKPP (Separation Kernel Protection Profile):** High-robustness isolation
    profile for separation kernels and Type-1 hypervisors.
  - **EUCC:** EU Cybersecurity Certification Scheme on Common Criteria, which
    connects to **EU CRA** conformity for critical products.
- **FIPS 140-3 (ISO/IEC 19790):** Cryptographic module validation for TLS, SSH,
  and Wi-Fi crypto when targeting US government or regulated deployments.
- **Sector Cybersecurity & Resilience:** **ISO/SAE 21434** (automotive),
  **IEC 62443 (Parts 4-1 & 4-2)** (industrial), **DO-326A / ED-202A**
  (airworthiness cybersecurity), **EU Cyber Resilience Act (CRA)**, and
  **NIST SP 800-193 / SP 800-218 (SSDF)**.
- **SLSA & OpenSSF Best Practices:** Practical, free supply-chain standards for
  open-source projects—reproducible builds, signed release provenance,
  `cargo-deny` / `cargo-audit`, and automated **SPDX / CycloneDX SBOM**
  generation.

---

## 5. Protocol Standards in the HATOS Stack

- **Wayland Core Protocol & `wayland-protocols`** (`xdg-shell`, `linux-dmabuf`):
  Interoperability baseline for `hatos-compositor` and Iced clients.
- **IETF RFCs:** TCP/IP, DHCPv4 (RFC 2131), SSHv2 (RFC 4251–4254), and Syslog
  over TLS (RFC 5424 / RFC 5425).

---

## 6. Potential Target Domain Profiles (Planned / Exploratory)

If HATOS is later adapted beyond Raspberry Pi 3 B research into specific
product domains, each domain imposes distinct regulatory profiles:

- **Educational desktop / ChromeOS replacement:** Focuses on privacy, fleet
  management, and accessibility rather than functional safety—**FERPA**,
  **COPPA**, **CIPA** (district content filtering), **Section 508 / WCAG 2.1
  AA**, **NIST SP 800-171**, verified boot, and immutable rootfs. See the
  detailed [Chromebook / ChromeOS gap-analysis report](chromebook-gap-report.md).
- **Unmanned systems (UAV / USV / UGV):** Hard real-time determinism and
  hardware watchdogs—**FAA Part 107**, **Part 89** (Remote ID), proposed **FAA
  Part 108** BVLOS rules (§108.860 software dependability, §108.875
  cybersecurity), **ASTM F3201** (UAS software) & **F3269** (run-time
  assurance), **COLREGs / IEC 61162** (marine), and **ISO 3691-4 / ANSI/RIA
  R15.08** (ground robots).
- **Automotive ECU + infotainment:** Requires **ISO 26262 Freedom from
  Interference** (physical MCU/SoC split or static Type-1 virtualization),
  **ISO/SAE 21434**, and **SAE J1979 / ISO 15765** (OBD-II / UDS over CAN).

---

## Architectural Guardrails and Practical Roadmap for HATOS

### Architectural Principles (Avoid Early Certification Traps)

1. **Keep the kernel TCB small:** Keep drivers, filesystems, and networking
   isolated so non-critical defects do not expand the kernel's trust boundary.
2. **Avoid nightly-only Rust features in `kernel/`:** Qualified toolchains
   (Ferrocene, AdaCore, HighTec) track stable upstream Rust.
3. **Maintain deterministic kernel paths:** Minimize post-init allocation,
   bound syscall/IPC loops, eliminate panicking paths, and document every
   `unsafe` block with `// SAFETY:` invariants.
4. **Track assumptions and traceability if targeting safety:** An SEooC
   `SAFETY_MANUAL.md` (Assumptions of Use) and git-native traceability tools
   (`strictdoc`, `sphinx-needs`, or `doorstop`) are far cheaper to adopt early
   than to retrofit.

### Tiered Roadmap

- **Tier 1 — High ROI, Achievable Now (OSS-Friendly):**
  1. Run **musl `libc-test`** and a curated **LTP / Open POSIX Test Suite**
     subset against both `HATOS_KERNEL=rust` and `HATOS_KERNEL=linux`, tracking
     parity toward **POSIX.13 PSE54** and **POSIX.1-2024 `XSH`**.
  2. Apply **SAE JA1020 / MISRA C:2025 Addendum 6 / MISRust / SCRC** discipline
     (`// SAFETY:` invariants, panic-free kernel paths, strict Clippy lints,
     `Miri` / `Kani` on `kernel-core` and parsers).
  3. Add **SPDX/CycloneDX SBOM** generation, `cargo-deny` / `cargo-audit` in
     CI, and target **OpenSSF Best Practices** + **SLSA** provenance.
- **Tier 2 — Formal Alignment (Zero or Low License Cost):**
  1. Apply for The Open Group's **free 12-month open-source license** for
     **VSX-PCTS** to measure formal POSIX conformance.
  2. Use **NIAP OSPP** controls as a kernel hardening checklist (W^X,
     ASLR/KASLR, non-root service units, audit trail, signed boot artifacts).
- **Tier 3 — Formal Third-Party Certification (Only If Commercially Required):**
  - **Ferrocene / AdaCore / HighTec** + **ISO 26262 / IEC 61508 / DO-178C**
    (kernel/core subset), **Common Criteria (NIAP/EUCC/SKPP)**, **FIPS 140-3**,
    or **Open Group UNIX®** branding.

---

[Documentation index](README.md) · [Architecture](architecture.md) · [Testing](testing.md) · [Project overview](../README.md)
