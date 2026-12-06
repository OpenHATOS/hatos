//! `AArch64` identity-mapped MMU descriptor builder for BCM2837 / Raspberry Pi 3 B.
//!
//! Builds 3-level 39-bit VA (`T0SZ = 25`, 4 KiB granule, 2 MiB L2 blocks)
//! identity-mapped page tables so `hatos-boot` can enable D-cache and I-cache
//! for fast SD/ext4 reads while keeping MMIO strictly Device-nGnRnE.

/// `MAIR_EL1`:
/// - Attr0 (`0xff`): Normal, Inner/Outer Write-Back Write-Allocate
/// - Attr1 (`0x00`): Device-nGnRnE
/// - Attr2 (`0x44`): Normal, Inner/Outer Non-Cacheable
pub const MAIR_EL1_VALUE: u64 = 0x0000_0000_0044_00ff;

/// `TCR_EL1` for 39-bit TTBR0 identity map (`T0SZ = 25`, 4 KiB granule (`TG0 = 0b00`),
/// ISH WB-WA, 36-bit IPS = 64 GiB, TTBR1 walks disabled via `EPD1 = 1`).
pub const TCR_EL1_IDENTITY: u64 = 0x0019 // T0SZ = 25 (512 GiB VA)
    | (0b01 << 8) // IRGN0 = WB-WA
    | (0b01 << 10) // ORGN0 = WB-WA
    | (0b11 << 12) // SH0 = Inner Shareable
    | (1 << 23) // EPD1 = 1 (disable TTBR1 walks)
    | (0b001 << 32); // IPS = 36-bit PA (64 GiB)

/// 2 MiB block size covered by each L2 entry.
pub const L2_BLOCK_SIZE: u64 = 0x0020_0000;

/// Descriptor bits for Normal-WB-WA RAM (Attr0, ISH, AF=1, UXN=1, PXN=0, Block, Valid).
const L2_RAM_ATTRS: u64 = 0x0040_0000_0000_0701;
/// Descriptor bits for VideoCore/FB Normal-NC (Attr2, ISH, AF=1, PXN=1, UXN=1, Block, Valid).
const L2_FB_ATTRS: u64 = 0x0060_0000_0000_0709;
/// Descriptor bits for Device-nGnRnE MMIO (Attr1, OSH, AF=1, PXN=1, UXN=1, Block, Valid).
const L2_MMIO_ATTRS: u64 = 0x0060_0000_0000_0605;

/// Build an L1 table descriptor pointing to a 4 KiB-aligned L2 table.
#[must_use]
pub const fn l1_table_entry(l2_phys: u64) -> u64 {
    (l2_phys & !0xfff) | 0b11
}

/// Build an L2 2 MiB block descriptor for the given 2 MiB-aligned physical address.
#[must_use]
pub const fn l2_block_entry(phys: u64) -> u64 {
    let base = phys & !0x001f_ffff;
    if base < 0x3c00_0000 {
        base | L2_RAM_ATTRS
    } else if base < 0x3f00_0000 {
        base | L2_FB_ATTRS
    } else if base < 0x4100_0000 {
        base | L2_MMIO_ATTRS
    } else {
        0
    }
}

/// Populate `l2_0` (`0x0000_0000..0x4000_0000`) and `l2_1` (`0x4000_0000..0x8000_0000`).
pub fn populate_identity_l2(l2_0: &mut [u64; 512], l2_1: &mut [u64; 512]) {
    for (idx, slot) in l2_0.iter_mut().enumerate() {
        *slot = l2_block_entry((idx as u64) * L2_BLOCK_SIZE);
    }
    for (idx, slot) in l2_1.iter_mut().enumerate() {
        *slot = l2_block_entry(0x4000_0000 + (idx as u64) * L2_BLOCK_SIZE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_l1_table_descriptor() {
        let desc = l1_table_entry(0x0401_0000);
        assert_eq!(desc & 0b11, 0b11); // Valid + Table
        assert_eq!(desc & !0xfff, 0x0401_0000);
    }

    #[test]
    fn classifies_ram_videocore_and_mmio_l2_blocks() {
        let mut l2_0 = [0u64; 512];
        let mut l2_1 = [0u64; 512];
        populate_identity_l2(&mut l2_0, &mut l2_1);

        // 0x0000_0000 (RAM): Valid block, Attr0 (Normal WB-WA), ISH, AF=1, executable (PXN=0).
        let ram = l2_0[0];
        assert_eq!(ram & 0b11, 0b01);
        assert_eq!((ram >> 2) & 0b111, 0);
        assert_eq!((ram >> 8) & 0b11, 0b11); // ISH
        assert_ne!(ram & (1 << 10), 0); // AF
        assert_eq!(ram & (1 << 53), 0); // PXN=0 so relocated code in RAM can execute

        // 0x3c00_0000 (index 480, VideoCore/FB): Attr2 (Normal-NC), PXN=1, UXN=1.
        let fb = l2_0[480];
        assert_eq!(fb & 0b11, 0b01);
        assert_eq!((fb >> 2) & 0b111, 2);
        assert_ne!(fb & (1 << 53), 0); // PXN
        assert_ne!(fb & (1 << 54), 0); // UXN

        // 0x3f20_0000 (index 505, PL011 MMIO): Attr1 (Device-nGnRnE), OSH, PXN=1, UXN=1.
        let mmio = l2_0[505];
        assert_eq!(mmio & 0b11, 0b01);
        assert_eq!((mmio >> 2) & 0b111, 1);
        assert_eq!((mmio >> 8) & 0b11, 0b10); // OSH
        assert_ne!(mmio & (1 << 53), 0);

        // 0x4000_0000 (l2_1[0], ARM Local MMIO): Attr1 (Device-nGnRnE).
        let local = l2_1[0];
        assert_eq!(local & 0b11, 0b01);
        assert_eq!((local >> 2) & 0b111, 1);
        assert_eq!(local & 0x0000_ffff_ffe0_0000, 0x4000_0000);

        // 0x4100_0000 (l2_1[8], unmapped): 0.
        assert_eq!(l2_1[8], 0);
    }
}
