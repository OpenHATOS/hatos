//! Boot image layout and ELF entry extraction.
//!
//! The Boot ROM loads `bootcode.bin` to [`LOAD_BASE`] (the L2 cache is used as
//! RAM before SDRAM is up) and enters at [`ENTRY`]. The first
//! [`ENTRY_OFFSET`] bytes of the image are zero.

/// Base address the Boot ROM loads `bootcode.bin` to.
pub const LOAD_BASE: u32 = 0x8000_0000;

/// Offset of the entry point within the image.
pub const ENTRY_OFFSET: u32 = 0x200;

/// Absolute entry address (`LOAD_BASE + ENTRY_OFFSET`).
pub const ENTRY: u32 = LOAD_BASE + ENTRY_OFFSET;

/// Size of the VPU L2/SRAM window the image must fit in (128 KiB).
pub const SRAM_LEN: u32 = 0x0002_0000;

const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];
const EI_CLASS: usize = 4;
const ELFCLASS32: u8 = 1;
const E_MACHINE: usize = 0x12;
const E_ENTRY: usize = 0x18;

/// Whether `bytes` starts with an ELF header.
#[must_use]
pub fn is_elf(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[0..4] == ELF_MAGIC
}

/// Read the entry address from a 32-bit little-endian ELF header.
///
/// Returns `None` when the input is not a 32-bit ELF or is too short.
#[must_use]
pub fn elf_entry(bytes: &[u8]) -> Option<u32> {
    if !is_elf(bytes) || bytes.len() < E_ENTRY + 4 || bytes[EI_CLASS] != ELFCLASS32 {
        return None;
    }
    let raw = bytes[E_ENTRY..E_ENTRY + 4].try_into().ok()?;
    Some(u32::from_le_bytes(raw))
}

/// Read the ELF machine id (for example the `vc4` machine), if present.
#[must_use]
pub fn elf_machine(bytes: &[u8]) -> Option<u16> {
    if !is_elf(bytes) || bytes.len() < E_MACHINE + 2 {
        return None;
    }
    let raw = bytes[E_MACHINE..E_MACHINE + 2].try_into().ok()?;
    Some(u16::from_le_bytes(raw))
}

/// The entry address of a boot image: the ELF entry for an ELF, otherwise the
/// fixed `bootcode.bin` entry.
#[must_use]
pub fn entry(bytes: &[u8]) -> u32 {
    elf_entry(bytes).unwrap_or(ENTRY)
}

/// Number of leading zero bytes (the `bootcode.bin` entry gap is `0x200`).
#[must_use]
pub fn leading_zeros(bytes: &[u8]) -> usize {
    bytes.iter().take_while(|&&b| b == 0).count()
}

/// A summary of a boot image, as printed by `info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Image size in bytes.
    pub size: usize,
    /// Load address.
    pub load_base: u32,
    /// Entry address.
    pub entry: u32,
    /// Leading zero bytes.
    pub leading_zeros: usize,
    /// Whether the image is an ELF.
    pub is_elf: bool,
}

impl Layout {
    /// Summarise `bytes` as a boot image.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            size: bytes.len(),
            load_base: LOAD_BASE,
            entry: entry(bytes),
            leading_zeros: leading_zeros(bytes),
            is_elf: is_elf(bytes),
        }
    }

    /// Whether the image fits in the VPU L2/SRAM window.
    #[must_use]
    pub fn fits_sram(&self) -> bool {
        self.size as u64 <= u64::from(SRAM_LEN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_elf(entry: u32) -> Vec<u8> {
        let mut v = vec![0u8; 0x40];
        v[0..4].copy_from_slice(&ELF_MAGIC);
        v[EI_CLASS] = ELFCLASS32;
        v[E_MACHINE..E_MACHINE + 2].copy_from_slice(&0x00ab_u16.to_le_bytes());
        v[E_ENTRY..E_ENTRY + 4].copy_from_slice(&entry.to_le_bytes());
        v
    }

    #[test]
    fn raw_image_uses_fixed_entry() {
        let raw = vec![0u8; 0x300];
        assert!(!is_elf(&raw));
        assert_eq!(entry(&raw), ENTRY);
        assert_eq!(leading_zeros(&raw), 0x300);
    }

    #[test]
    fn elf_entry_is_read() {
        let elf = fake_elf(0x0ec0_0200);
        assert!(is_elf(&elf));
        assert_eq!(elf_entry(&elf), Some(0x0ec0_0200));
        assert_eq!(entry(&elf), 0x0ec0_0200);
        assert_eq!(elf_machine(&elf), Some(0x00ab));
    }

    #[test]
    fn layout_reports_size_and_sram_fit() {
        let layout = Layout::of(&vec![0u8; 0x1000]);
        assert_eq!(layout.size, 0x1000);
        assert_eq!(layout.load_base, LOAD_BASE);
        assert_eq!(layout.entry, ENTRY);
        assert!(layout.fits_sram());
        assert!(!Layout::of(&vec![0u8; (SRAM_LEN as usize) + 1]).fits_sram());
    }
}
