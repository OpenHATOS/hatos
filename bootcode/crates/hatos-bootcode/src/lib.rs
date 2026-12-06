//! HATOS open boot firmware for the Raspberry Pi 3 B: host tooling and the
//! `VideoCore` IV register map.
//!
//! The Raspberry Pi 3 B boots in stages: the on-chip Boot ROM loads
//! `bootcode.bin` onto the `VideoCore` IV VPU (at `0x8000_0000`, entering at
//! `0x8000_0200`), which brings up the clocks, UART and SDRAM, then loads and
//! starts the ARM (`start.elf`, `armstub8`, the kernel). HATOS replaces the
//! closed VPU stages with its own code.
//!
//! # Why the VPU image is not Rust
//!
//! `rustc` and LLVM have no `VideoCore` IV backend, so the VPU stage-1 image
//! itself cannot be written in Rust today; it is C/assembly built with the
//! `vc4-elf-gcc` cross toolchain (see `vc4/`). This crate is the Rust half:
//!
//! - [`regs`] is the single source of truth for the register map and emits the
//!   C header the VPU code compiles against ([`regs::write_c_header`]).
//! - [`image`] describes the boot image layout and reads ELF entry points.
//!
//! The ARM-side stage-2 loader (a `no_std` `aarch64` crate) is the next piece
//! of Rust in this directory.

pub mod clock;
pub mod image;
pub mod regs;
