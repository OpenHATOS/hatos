//! BCM2835/BCM2837 DMA controller driver (`0x3f00_7000`).
//!
//! Provides scatter-gather DMA control blocks and channel management for paced peripheral
//! streaming (starting with BCM2835 PWM analog audio on DREQ 5).
#![expect(
    unsafe_code,
    reason = "BCM2835 DMA engine uses volatile MMIO registers and cache-coherently flushed control blocks"
)]

use crate::{arch, drivers::mailbox, mm};

const DMA_PA: u64 = 0x3f00_7000;
const DMA_ENABLE: usize = 0xff0;
const CH_STRIDE: usize = 0x100;

const CH_CS: usize = 0x00;
const CH_CONBLK_AD: usize = 0x04;
const CH_TI: usize = 0x08;
const CH_SOURCE_AD: usize = 0x0c;
const CH_DEST_AD: usize = 0x10;
const CH_TXFR_LEN: usize = 0x14;
const CH_NEXTCONBK: usize = 0x1c;
const CH_DEBUG: usize = 0x20;

const CS_ACTIVE: u32 = 1 << 0;
const CS_END: u32 = 1 << 1;
const CS_INT: u32 = 1 << 2;
const CS_WAIT_FOR_OUTSTANDING: u32 = 1 << 28;
const CS_ABORT: u32 = 1 << 30;
const CS_RESET: u32 = 1 << 31;

/// Uncached L2-bypassing `VideoCore` bus alias for ARM physical RAM.
pub const VC_BUS_UNCACHED_BASE: u32 = 0xc000_0000;

/// DMA Transfer Information (`TI`) flag bits.
pub mod ti {
    pub const WAIT_RESP: u32 = 1 << 3;
    pub const DEST_DREQ: u32 = 1 << 6;
    pub const SRC_INC: u32 = 1 << 8;
    pub const fn permap(dreq: u32) -> u32 {
        (dreq & 0x1f) << 16
    }
}

/// 32-byte-aligned BCM2835 DMA Control Block (`CB`).
#[repr(C, align(32))]
#[derive(Debug, Clone, Copy, Default)]
pub struct DmaControlBlock {
    pub ti: u32,
    pub source_ad: u32,
    pub dest_ad: u32,
    pub txfr_len: u32,
    pub stride: u32,
    pub nextconbk: u32,
    pub reserved: [u32; 2],
}

fn base() -> usize {
    mm::phys_to_virt(DMA_PA)
}

fn read_u32(offset: usize) -> u32 {
    // SAFETY: `DMA_PA + offset` is inside the mapped BCM2835 DMA MMIO region.
    unsafe { ((base() + offset) as *const u32).read_volatile() }
}

fn write_u32(offset: usize, val: u32) {
    // SAFETY: `DMA_PA + offset` is inside the mapped BCM2835 DMA MMIO region.
    unsafe { ((base() + offset) as *mut u32).write_volatile(val) }
}

/// Convert a kernel higher-half virtual address into its uncached `VideoCore` bus address.
#[must_use]
pub fn virt_to_bus(va: usize) -> u32 {
    let pa = mm::virt_to_phys(va as u64);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "BCM2837 ARM RAM resides within the lower 1 GiB (32-bit physical address space)"
    )]
    let pa32 = pa as u32;
    pa32 | VC_BUS_UNCACHED_BASE
}

/// Pick an ARM-available full (non-lite) BCM2835 DMA channel (preferring channel 5).
#[must_use]
pub fn pick_audio_channel() -> usize {
    let mask = mailbox::get_dma_channels().unwrap_or(1 << 5);
    for ch in [5usize, 4, 6, 2, 1] {
        if (mask & (1u32 << ch)) != 0 {
            return ch;
        }
    }
    5
}

/// Enable, reset, and start DMA `channel` executing the linked control block at `first_cb_bus`.
pub fn start_channel(channel: usize, first_cb_bus: u32) {
    let ch_off = channel * CH_STRIDE;
    let en = read_u32(DMA_ENABLE);
    write_u32(DMA_ENABLE, en | (1u32 << channel));
    arch::dsb_sy();

    write_u32(ch_off + CH_CS, CS_RESET);
    for _ in 0..10_000 {
        if (read_u32(ch_off + CH_CS) & CS_RESET) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    write_u32(ch_off + CH_DEBUG, 0x7); // clear READ_ERROR / FIFO_ERROR / READ_LAST_NOT_SET
    write_u32(ch_off + CH_CS, CS_END | CS_INT);
    write_u32(ch_off + CH_CONBLK_AD, first_cb_bus);
    arch::dsb_sy();
    write_u32(ch_off + CH_CS, CS_WAIT_FOR_OUTSTANDING | CS_ACTIVE);
    arch::dsb_sy();
}

/// Read the `VideoCore` bus address of the currently executing control block (`CONBLK_AD`).
#[must_use]
pub fn current_cb_bus(channel: usize) -> u32 {
    read_u32(channel * CH_STRIDE + CH_CONBLK_AD)
}

/// Snapshot of hardware DMA channel registers for diagnostics.
#[derive(Debug, Clone, Copy)]
pub struct DmaChannelSnapshot {
    pub enable: u32,
    pub cs: u32,
    pub conblk_ad: u32,
    pub ti: u32,
    pub source_ad: u32,
    pub dest_ad: u32,
    pub txfr_len: u32,
    pub nextconbk: u32,
    pub debug: u32,
}

/// Read a diagnostic snapshot of DMA `channel` registers.
#[must_use]
pub fn channel_snapshot(channel: usize) -> DmaChannelSnapshot {
    let ch_off = channel * CH_STRIDE;
    DmaChannelSnapshot {
        enable: read_u32(DMA_ENABLE),
        cs: read_u32(ch_off + CH_CS),
        conblk_ad: read_u32(ch_off + CH_CONBLK_AD),
        ti: read_u32(ch_off + CH_TI),
        source_ad: read_u32(ch_off + CH_SOURCE_AD),
        dest_ad: read_u32(ch_off + CH_DEST_AD),
        txfr_len: read_u32(ch_off + CH_TXFR_LEN),
        nextconbk: read_u32(ch_off + CH_NEXTCONBK),
        debug: read_u32(ch_off + CH_DEBUG),
    }
}

/// Abort and reset DMA `channel`.
#[allow(dead_code)]
pub fn stop_channel(channel: usize) {
    let ch_off = channel * CH_STRIDE;
    write_u32(ch_off + CH_CS, CS_ABORT);
    for _ in 0..10_000 {
        if (read_u32(ch_off + CH_CS) & CS_ACTIVE) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    write_u32(ch_off + CH_CS, CS_RESET);
    arch::dsb_sy();
}
