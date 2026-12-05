# HATOS Gap-Analysis Report: Compliant Chromebook / ChromeOS Replacement

**Target Profile:** Educational & Managed Desktop (ChromeOS Replacement — Profile A in [compliance.md](compliance.md))  
**Baseline Analyzed:** `hatos` repository (`compliance` branch merged with `origin/main` at `485680f`, Rust 1.100 / Edition 2024)  
**Scope:** Gap analysis and required repository changes only (no code modified).

---

## 1. Executive Summary

HATOS already has a strong engineering foundation—Rust Edition 2024 across both workspaces, `unsafe_code = "deny"` with `clippy::undocumented_unsafe_blocks = "deny"`, `overflow-checks = true`, `panic = "abort"`, a clean license split (**`MIT OR Apache-2.0`** userspace/tools + **`GPL-2.0-or-later`** kernel, gated by `deny.toml` in CI), **Iced 0.14** (`tiny-skia` + `softbuffer`) replacing GPLv3 Slint, C-free guest crates (`just check-no-c`), kernel DAC/capability primitives (`kernel-core/src/cred.rs`), pure-Rust `ext4` + `jbd2` journaling and `hatos-image` SD-card root tooling, TLS syslog forwarding (`hatos-syslog`), peer-credential Wayland client admission (`hatos-compositor`), SHA-pinned CI workflows with Aikido SAST + SonarCloud, and a one-command Linux kernel fallback (`HATOS_KERNEL=linux`).

However, turning HATOS into a **compliant Chromebook / ChromeOS replacement** for schools or managed fleets shifts the primary compliance burden from *functional safety* (ISO 26262 / DO-178C) to **student privacy (FERPA, COPPA), content filtering (CIPA), accessibility (Section 508 / WCAG 2.1 AA), platform security (Verified Boot, disk encryption, sandboxing, NIAP OSPP / NIST SP 800-171), fleet management (MDM), and a modern sandboxed web browser**.

The single most important architectural decision is **how to host a modern web browser and laptop hardware**:
- **Near-term / pragmatic path:** Use HATOS's existing `HATOS_KERNEL=linux` fallback (or a thin Rust microkernel/hypervisor boundary) on x86_64/ARM64 laptop hardware to support a sandboxed Chromium/Servo browser, GPU acceleration, TPM 2.0, and UEFI Secure Boot while retaining HATOS's Rust PID 1, service manager, compositor, MDM, and security controls.
- **Long-term pure-Rust kernel path:** Keep evolving `kernel/crates/hatos-kernel` toward full Linux AArch64/x86_64 ABI parity (`futex`, `epoll`, `memfd`, namespaces, seccomp, DRM/KMS, UEFI/TPM) and verify parity continuously via `libc-test` and LTP.

---

## 2. Current HATOS Strengths vs. Target Baseline

| Area | Current State in Repo | Gap Severity for ChromeOS Target |
| :--- | :--- | :--- |
| **Rust safety lints & licensing** | `Cargo.toml` (`MIT OR Apache-2.0`) & `kernel/Cargo.toml` (`GPL-2.0-or-later`): `edition = "2024"`, `unsafe_code = "deny"`, `undocumented_unsafe_blocks = "deny"`, `overflow-checks = true`, `panic = "abort"`, `deny.toml` license gate | **Low** (already strong; GPLv3 anti-Tivoization blocker resolved) |
| **Kernel privilege & storage primitives** | `kernel-core/src/cred.rs` enforces `setuid`/`setgid`/DAC/capabilities; pure-Rust `ext4` + `jbd2` journaling/recovery and `hatos-image` SD-card root | **Medium** (primitives exist; services still run as `UID = 0`) |
| **Service privilege model** | `config/units/*.service` launch all services as `UID = 0`; no login manager or multi-user sessions | **Critical** (blocks FERPA & OSPP) |
| **Boot & storage integrity** | Pi 3 B SD/UART boot (`ext4`+`jbd2` root); no Verified Boot, no TPM 2.0, no `dm-verity` read-only rootfs, no disk encryption, no A/B OTA | **Critical** (blocks FERPA, NIST SP 800-171, ChromeOS security model) |
| **Display, input & browser** | Iced 0.14 (`tiny-skia`) on 1024×768 RGB565 single-fullscreen `/dev/fb0`; US keymap; no browser engine or GPU acceleration | **Critical** (toolkit done; compositor & browser remain) |
| **Privacy & filtering (FERPA/COPPA/CIPA)** | Static `config/resolv.conf`; `sshd.service` enabled; no proxy/DNS policy lock; no audit/wipe | **High** |
| **Accessibility (Section 508 / WCAG 2.1 AA)** | Iced 0.14 GUI without screen reader, AccessKit bridge, magnification, or high-contrast mode | **High** (legally mandatory for US public schools) |
| **Fleet management (MDM)** | None | **High** (required for Chromebook deployments) |
| **CI & supply chain** | SHA-pinned Actions, `persist-credentials: false`, `cargo-deny` licenses, Aikido SAST + SonarCloud; missing `deny.toml` advisories/bans/sources, `zizmor`, `dependabot.yml`, `CODEOWNERS`, SBOM, SLSA | **Low–Medium** (solid baseline; remaining L2/L3 items are quick wins) |

---

## 3. Detailed Repository Changes Needed

### A. Platform Hardware, Verified Boot, and Immutable Storage
*Standards: ChromeOS Security Model, NIST SP 800-171, CIS Benchmarks, Arm EBBR / UEFI, FERPA (encryption at rest)*

1. **Target Hardware & Boot Abstraction (`kernel/`, `config/`, `justfile`):**
   - Raspberry Pi 3 B (1 GB RAM, no TPM 2.0, no UEFI Secure Boot) cannot run a modern educational browser workload or hardware-backed verified boot.
   - Add a second board/platform profile (e.g., `x86_64` or `aarch64` UEFI + TPM 2.0 laptop/VM target using OVMF + `swtpm` in QEMU) alongside `raspi3b`, leveraging `HATOS_KERNEL=linux` first for hardware/GPU/Wi-Fi/TPM driver coverage.
2. **Verified Boot & Immutable Rootfs (`hatos-init`, build/image scripts):**
   - Sign kernel + initramfs for **UEFI Secure Boot** and measure boot stages into **TPM 2.0 PCRs**.
   - Move root filesystem to a read-only, hash-verified image (`dm-verity` over `squashfs`/`erofs`) so neither users nor compromised apps can tamper with `/bin` or `/etc`.
   - Implement **A/B root partitions** with automatic boot-failure rollback (`hatos-updater` crate).
3. **Encrypted User Data (`hatos-init`, `kernel-core/src/ext2.rs` or `dm-crypt`):**
   - Encrypt `/data` / per-user home directories (LUKS2 / `fscrypt` / XTS-AES) with keys sealed to TPM 2.0 + user authentication so lost/stolen devices do not expose student FERPA data.

---

### B. Multi-User Identity, Privilege Separation, and Process Sandboxing
*Standards: FERPA (RBAC & data isolation), NIAP OSPP, CIS Benchmarks*

1. **Non-Root Service Units (`crates/hatos-service`, `crates/hatos-init`, `config/units/*.service`):**
   - Extend unit schemas in `hatos-service` to support `user`, `group`, `supplementary_groups`, `capabilities`, and `read_only_paths`.
   - Drop `UID = 0` on `compositor.service`, `network.service`, `sshd.service`, and all user apps.
   - Disable `sshd.service` by default in the managed/student target (only enable in developer/admin profiles).
2. **Multi-User Login & RBAC (`crates/hatos-auth` — new crate, `crates/hatos-ui`):**
   - Add a login/lock screen supporting **Role-Based Access Control** (Student, Teacher/Staff, District Admin, Ephemeral Guest).
   - Support federated school identity (OIDC / SAML / Google Workspace / Entra ID) with cached offline login and automatic session timeout/lock.
   - Wipe ephemeral guest sessions completely on logout.
3. **Kernel & App Sandboxing (`kernel/crates/hatos-kernel`, `crates/hatos-compositor`, `crates/hatos-init`):**
   - Enforce **W^X** page tables and **ASLR/KASLR** in `hatos-kernel/src/mm/`.
   - Add process confinement (seccomp-bpf, Landlock, mount/PID/network namespaces on Linux; capability-scoped VFS/IPC isolation on `hatos-kernel`) so every app and browser tab runs in a least-privilege sandbox.
   - Keep `hatos-compositor`'s peer-credential client admission and extend it to enforce per-user session boundaries.

---

### C. Browser Runtime, Wayland Compositor, and Peripheral Permissions
*Core ChromeOS Replacement Requirement*

1. **Wayland Compositor Upgrade (`crates/hatos-compositor`, `crates/hatos-graphics`):**
   - Upgrade from single fullscreen 1024×768 RGB565 `/dev/fb0` to full **`xdg-shell`**, multi-window/popup support, clipboard/selection, fractional/HiDPI scaling, and hardware-accelerated **DRM/KMS + `linux-dmabuf`**.
   - Replace the basic US keymap with full keyboard layouts (`xkbcommon`) and touchpad gestures.
2. **GUI Toolkit Migration — Done (Iced 0.14 in `crates/hatos-ui`):**
   - **Completed on `main` (PR #51):** `crates/hatos-ui` migrated from GPLv3 Slint to **Iced 0.14** (`iced_renderer` + `tiny-skia` + `softbuffer` KMS, `MIT`).
   - **Remaining work:** Add `wgpu` GPU rendering path for laptop hardware alongside the existing `tiny-skia` software renderer (Pi 3 B / QEMU), and wire **AccessKit** for Section 508 accessibility.
3. **Sandboxed Web Browser Integration (new `crates/hatos-browser` launcher/wrapper):**
   - Integrate a modern web engine (Chromium or Servo/WebKit) running under strict OS sandboxing, with district-managed policies (extension allowlists, incognito/devtools restrictions, safe browsing).
4. **Classroom Peripheral Controls (`crates/hatos-compositor`, `crates/hatos-ui`):**
   - Add explicit user/policy permission prompts and visible compositor status indicators for **microphone, camera, and screen sharing** (required for classroom video calls and privacy compliance).

---

### D. Education Privacy, Content Filtering, and Audit Logging
*Standards: FERPA, COPPA, CIPA (E-Rate)*

1. **CIPA Content Filtering & Network Policy Lock (`crates/hatos-net`, `config/resolv.conf`):**
   - Replace static `config/resolv.conf` with policy-controlled DNS-over-HTTPS (DoH) / DNS-over-TLS (DoT) and mandatory district HTTP(S) proxy / CA trust store configuration.
   - Prevent unprivileged users from altering DNS, proxy, or firewall rules (e.g., block direct outbound port 53/853 when district filtering is active).
   - Add **WPA2/WPA3-Enterprise (802.1X / EAP-TLS)** support in `hatos-net` (current Wi-Fi is WPA2-PSK only, which schools rarely use for student fleets).
2. **COPPA Data Minimization (`crates/hatos-telemetry`, `crates/hatos-apps`):**
   - Audit `hatos-telemetry` and all apps to guarantee **zero outbound telemetry, crash uploads, or behavioral tracking** by default. Any diagnostic forwarding must be district-opt-in and contain no student PII.
3. **FERPA Audit Trail (`crates/hatos-logd`, `crates/hatos-syslog`):**
   - Expand structured audit events (logins, failed auth, privilege changes, policy changes, USB mounts, remote wipe) forwarded over mutual-TLS RFC 5425 syslog to the district collector with tamper-evident local ring buffers.

---

### E. Accessibility Compliance
*Standards: Section 508, WCAG 2.1 AA*

1. **Assistive Technology Stack (`crates/hatos-ui`, `crates/hatos-compositor`, new `crates/hatos-a11y`):**
   - Enable **AccessKit** in **Iced** (`hatos-ui`) and expose an accessibility tree to an on-device screen reader / TTS service.
   - Add system-wide **screen magnification**, **high-contrast / dark / color-blind themes**, adjustable font scaling, sticky keys / slow keys, and on-screen keyboard support.
   - Verify 100% **keyboard-only navigation** and focus indicators across the launcher, login screen, settings, and system dialogs.

---

### F. Fleet Management (MDM) and Atomic Updates
*Standards: ChromeOS Enterprise / Education Management, NIST SP 800-171*

1. **Device Enrollment & Policy Agent (new `crates/hatos-mdm`):**
   - Mutual-TLS device enrollment tied to TPM hardware identity.
   - Signed JSON/TOML policy bundles controlling: Wi-Fi profiles, CIPA proxy/DNS, app allowlist, kiosk/standardized-testing lockdown mode, screen-lock timeout, USB storage blocking, and remote lock/wipe.
2. **Signed A/B OTA Updater (new `crates/hatos-updater`):**
   - Cryptographically signed OS images (Ed25519 / TUF-style metadata) with bandwidth-throttled background downloads, A/B slot switching, and automatic rollback on failed health check.

---

### G. CI, Supply Chain, Conformance Testing, and Licensing
*Standards: `docs/compliance.md` Tier 1, `rusty-dev` / Bessemer L1–L3, SLSA v1.2, CISA 2026 SBOM, OpenSSF, POSIX.13 PSE54*

> **Bessemer baseline (`bessemer --target-level 3`, post-`485680f`):** Currently **Level 0** (19 passed, 20 failed — 9/14 L1, 9/15 L2, 1/10 L3; up from 14/38 prior to `main` merges).

1. **CI & Workflow Hardening (`.github/workflows/ci.yml`, `qemu-smoke.yml`, `sonarcloud.yml`):**
   - **Done on `main`:** All GitHub Actions are pinned to **full 40-character commit SHAs** with `persist-credentials: false`, and **Aikido Security** SAST + Deep Review are active on PRs.
   - **Remaining:** Add **`zizmor`** workflow linting, a **weekly `schedule:`** trigger for dependency/advisory scans, and `.github/CODEOWNERS` protecting `.github/workflows/`, `deny.toml`, `SECURITY.md`, and `kernel/`.
2. **Supply-Chain Controls (`.cargo/config.toml`, `deny.toml`, `.github/dependabot.yml`):**
   - **Done on `main`:** `deny.toml` `[licenses]` gate is enforced in CI (`cargo-deny`).
   - **Remaining:** Expand **`deny.toml`** with `[advisories]`, `[bans]`, and `[sources]` (plus `cargo audit`), set **`global-min-publish-age = "7 days"`** under `[registry]` in `.cargo/config.toml` and `kernel/.cargo/config.toml`, add **`.github/dependabot.yml`** with grouped updates and `cooldown`, and optionally adopt **`cargo-vet`**.
   - Add release artifacts: **CISA 2026 SBOM** (`cargo cyclonedx`), **`cargo-auditable`** guest binaries, `SHA256SUMS`, and **SLSA build provenance** (`actions/attest-build-provenance`).
3. **Metadata, Local Dev & Bessemer Configuration:**
   - Add missing `description`/`repository` fields in `crates/hatos-fsprobe/Cargo.toml`, `crates/hatos-image/Cargo.toml`, `crates/hatos-logd/Cargo.toml`, and `crates/hatos-syslog/Cargo.toml`.
   - Add a `ci` recipe in `justfile` (running `just check` + security checks) and a `bessemer.toml` with explicit exemptions for vendored crates (`hatos-ff-search`, `hatos-rg`, `hatos-russh`) and N/A rules (`release/trusted-publishing`, `release/release-plz`, `cli/dist`, `ci/msrv-job`).
4. **Verification, Fuzzing & Conformance (`justfile`, `kernel/crates/kernel-core`, `docs/security/`):**
   - Add a `just miri` recipe running `cargo +nightly miri test` on `kernel-core` and pure-Rust parsers.
   - Add **`cargo-fuzz`** targets for untrusted parsers (`dtb.rs`, `elf.rs`, `ext4/`, `jbd2/`, `fat32.rs`, `cpio.rs`, Wayland wire decoder, `hatos-sshd`) and **`cargo-mutants`** on security boundaries (`cred.rs`, `hatos-sshd`, `hatos-compositor`).
   - Add a **`docs/security/threat-model.md`** documenting assets and trust boundaries.
   - Add a CI job running **musl `libc-test`** and a curated **LTP syscall subset** against both `HATOS_KERNEL=rust` and `HATOS_KERNEL=linux` to track POSIX/Linux-ABI parity.
5. **Licensing (`Cargo.toml`, `kernel/Cargo.toml`, `LICENSE*`):**
   - **Done on `main` (PR #41, PR #45):** Userspace and tools are **`MIT OR Apache-2.0`** (`LICENSE-MIT`, `LICENSE-APACHE`), `kernel/` is **`GPL-2.0-or-later`** (`LICENSE`), and `deny.toml` excludes the GPLv3 family—removing the GPLv3 §6 ("anti-Tivoization") blocker for Verified Boot. Keep `kernel/` audited against `Apache-2.0`-only dependencies (GPLv2-incompatible unless relying on the `or-later` GPLv3 option).

---

## 4. Suggested Phased Execution Order

| Phase | Goal | Key Repo Deliverables |
| :--- | :--- | :--- |
| **Phase 1: Repo & Security Baseline** | Close remaining CI, supply-chain, and privilege-separation gaps | Expand `deny.toml` (`advisories`/`bans`/`sources`), `zizmor`, `global-min-publish-age`, `dependabot.yml`, `CODEOWNERS`, `bessemer.toml`, SBOM, `just miri`, `threat-model.md`, non-root `config/units/*.service`, disable default `sshd` in student target *(SHA pinning, `persist-credentials: false`, Aikido SAST, and license split already done)* |
| **Phase 2: Platform & Verified Boot** | Move from Pi 3 B bring-up to a Chromebook-class target | UEFI + TPM 2.0 + `HATOS_KERNEL=linux` laptop/VM profile, read-only `dm-verity` rootfs, LUKS2 encrypted `/data`, A/B `hatos-updater` *(`ext4`+`jbd2` and `hatos-image` SD root already done)* |
| **Phase 3: Multi-User, Browser & Compositor** | Deliver the core ChromeOS user experience | `xdg-shell` + GPU DRM/KMS in `hatos-compositor`, `wgpu` path for **Iced**, `hatos-auth` (RBAC + OIDC), sandboxed browser runtime, WPA2/3-Enterprise *(Slint → Iced 0.14 migration already done)* |
| **Phase 4: School Compliance (FERPA/COPPA/CIPA/508)** | Meet K-12 legal & procurement requirements | Policy-locked CIPA DNS/proxy, `hatos-mdm` enrollment/wipe/kiosk, AccessKit + screen reader/magnifier (`hatos-a11y`), FERPA audit events |
| **Phase 5: Rust Kernel Parity (Ongoing)** | Bring `hatos-kernel` up to full browser/desktop parity | `libc-test` + LTP CI tracking, W^X + ASLR/KASLR, namespaces/seccomp equivalents, DRM/KMS & UEFI/TPM support |

---

[Compliance overview](compliance.md) · [Documentation index](README.md) · [Architecture](architecture.md) · [Project overview](../README.md)
