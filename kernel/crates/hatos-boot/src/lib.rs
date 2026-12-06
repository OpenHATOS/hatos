//! Pure-Rust `AArch64` second-stage bootloader core for HATOS.
//!
//! `hatos-boot` is a clean-room Rust reimplementation of the U-Boot subsystems
//! needed by HATOS on Raspberry Pi 3 B and QEMU `raspi3b`:
//!
//! - [`image`]: ARM64 Linux `Image` header parsing and load-range validation (`booti`)
//! - [`mod@env`]: U-Boot-compatible CRC32 environment blocks with redundant A/B selection
//! - [`cmd`]: Interactive U-Boot-style command tokenizer, variable expansion, and dispatch
//! - [`boot`]: Two-slot A/B boot state machine with trial consumption and watchdog policy
//! - [`dtb`]: `FDT_NOP`-safe Flattened Device Tree parser re-exported from `kernel-core`
//!
//! All modules in this library are `#![no_std]`, zero-`unsafe`, and host-testable
//! on `x86_64-unknown-linux-gnu`.
#![cfg_attr(not(test), no_std)]

pub mod autoboot;
pub mod boot;
pub mod cmd;
pub mod env;
pub mod fdt_edit;
pub mod fit;
pub mod fs;
pub mod hbt;
pub mod image;
pub mod mem;
pub mod mmc_env;
pub mod mmu;
pub mod wdt;

pub use kernel_core::dtb;

/// Human-readable bootloader banner printed on early serial startup.
pub const BANNER: &str = "hatos-boot 0.1.0 (aarch64-rust)";
