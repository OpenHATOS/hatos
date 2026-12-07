//! ARM64 Linux `Image` header parsing and load-range validation (`booti`).
//!
//! Follows `Documentation/arch/arm64/booting.rst` and U-Boot's `booti_setup()`
//! rules: 64-byte little-endian header, `"ARM\x64"` magic at offset `0x38`,
//! 2 MiB-aligned base + `text_offset`, and non-overlapping RAM range checks.

/// Size of the standard ARM64 Linux `Image` header in bytes.
pub const ARM64_IMAGE_HEADER_SIZE: usize = 64;

/// Magic value `"ARM\x64"` (`0x644d_5241` little-endian) at header offset `0x38`.
pub const ARM64_IMAGE_MAGIC: u32 = 0x644d_5241;

/// Required base alignment for ARM64 kernel placement (2 MiB).
pub const ARM64_BASE_ALIGN: u64 = 0x0020_0000;

/// Errors returned while validating an ARM64 Linux `Image` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageError {
    /// Input buffer is shorter than 64 bytes.
    TooShort,
    /// Header magic does not equal `"ARM\x64"`.
    BadMagic(u32),
    /// Header specifies big-endian kernel (unsupported by HATOS).
    BigEndianUnsupported,
    /// `image_size` is zero or overflows the load address.
    InvalidSize,
    /// Resulting kernel range falls outside usable RAM or overlaps a reserved range.
    OutOfBounds,
}

/// Parsed ARM64 Linux `Image` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arm64ImageHeader {
    /// Executable instruction word 0.
    pub code0: u32,
    /// Executable instruction word 1.
    pub code1: u32,
    /// Image load offset from a 2 MiB-aligned base address (typically `0x80000`).
    pub text_offset: u64,
    /// Effective in-memory image size including `.bss` (0 for pre-3.17 kernels).
    pub image_size: u64,
    /// Kernel flags (bit 0 = endianness, bits 1..=2 = page size, bit 3 = physical placement).
    pub flags: u64,
    /// Magic value (`0x644d_5241`).
    pub magic: u32,
}

impl Arm64ImageHeader {
    /// Parse and validate a 64-byte ARM64 Linux `Image` header.
    ///
    /// # Errors
    ///
    /// Returns [`ImageError::TooShort`], [`ImageError::BadMagic`], or
    /// [`ImageError::BigEndianUnsupported`] when the header is invalid.
    pub fn parse(bytes: &[u8]) -> Result<Self, ImageError> {
        if bytes.len() < ARM64_IMAGE_HEADER_SIZE {
            return Err(ImageError::TooShort);
        }

        let code0 = read_u32_le(bytes, 0x00);
        let code1 = read_u32_le(bytes, 0x04);
        let text_offset = read_u64_le(bytes, 0x08);
        let image_size = read_u64_le(bytes, 0x10);
        let flags = read_u64_le(bytes, 0x18);
        let magic = read_u32_le(bytes, 0x38);

        if magic != ARM64_IMAGE_MAGIC {
            return Err(ImageError::BadMagic(magic));
        }
        if (flags & 1) != 0 {
            return Err(ImageError::BigEndianUnsupported);
        }

        Ok(Self {
            code0,
            code1,
            text_offset,
            image_size,
            flags,
            magic,
        })
    }

    /// Return the effective text offset (`0x80000` when `image_size == 0` per ARM64 spec).
    #[must_use]
    pub const fn effective_text_offset(&self) -> u64 {
        if self.image_size == 0 {
            0x80000
        } else {
            self.text_offset
        }
    }

    /// Return whether the kernel declares `flags` bit 3 (can be placed anywhere in RAM).
    #[must_use]
    pub const fn place_anywhere(&self) -> bool {
        (self.flags & (1 << 3)) != 0
    }

    /// Compute the validated target `[start, end)` physical address range for `booti`.
    ///
    /// Aligns `base` up to 2 MiB (`ARM64_BASE_ALIGN`), adds [`Self::effective_text_offset`],
    /// and verifies the image fits within `[ram_start, ram_end)` without overlapping
    /// `[reserved_start, reserved_end)` (for example, `hatos-boot`'s own relocated image).
    ///
    /// # Errors
    ///
    /// Returns [`ImageError::InvalidSize`] or [`ImageError::OutOfBounds`].
    pub fn compute_load_range(
        &self,
        base: u64,
        fallback_size: u64,
        ram_start: u64,
        ram_end: u64,
        reserved_start: u64,
        reserved_end: u64,
    ) -> Result<(u64, u64), ImageError> {
        let size = if self.image_size != 0 {
            self.image_size
        } else {
            fallback_size
        };
        if size == 0 {
            return Err(ImageError::InvalidSize);
        }

        let aligned_base = base
            .checked_add(ARM64_BASE_ALIGN - 1)
            .map(|v| v & !(ARM64_BASE_ALIGN - 1))
            .ok_or(ImageError::OutOfBounds)?;
        let start = aligned_base
            .checked_add(self.effective_text_offset())
            .ok_or(ImageError::OutOfBounds)?;
        let end = start.checked_add(size).ok_or(ImageError::InvalidSize)?;

        if start < ram_start || end > ram_end {
            return Err(ImageError::OutOfBounds);
        }
        if start < reserved_end && end > reserved_start {
            return Err(ImageError::OutOfBounds);
        }

        Ok((start, end))
    }
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    let mut buf = [0u8; 4];
    buf.copy_from_slice(&bytes[offset..offset + 4]);
    u32::from_le_bytes(buf)
}

fn read_u64_le(bytes: &[u8], offset: usize) -> u64 {
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_le_bytes(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_header(text_offset: u64, image_size: u64, flags: u64) -> [u8; 64] {
        let mut buf = [0u8; 64];
        buf[0..4].copy_from_slice(&0x1400_0010u32.to_le_bytes());
        buf[8..16].copy_from_slice(&text_offset.to_le_bytes());
        buf[16..24].copy_from_slice(&image_size.to_le_bytes());
        buf[24..32].copy_from_slice(&flags.to_le_bytes());
        buf[56..60].copy_from_slice(&ARM64_IMAGE_MAGIC.to_le_bytes());
        buf
    }

    #[test]
    fn parses_valid_arm64_header() {
        let raw = sample_header(0x80000, 0x01e0_0000, 0x0a);
        let hdr = Arm64ImageHeader::parse(&raw).expect("valid header");
        assert_eq!(hdr.text_offset, 0x80000);
        assert_eq!(hdr.image_size, 0x01e0_0000);
        assert!(hdr.place_anywhere());
        assert_eq!(hdr.effective_text_offset(), 0x80000);
    }

    #[test]
    fn rejects_short_and_bad_magic_and_big_endian() {
        assert_eq!(
            Arm64ImageHeader::parse(&[0u8; 63]),
            Err(ImageError::TooShort)
        );

        let mut bad_magic = sample_header(0x80000, 0x1000, 0x0a);
        bad_magic[56..60].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        assert_eq!(
            Arm64ImageHeader::parse(&bad_magic),
            Err(ImageError::BadMagic(0xdead_beef))
        );

        let big_endian = sample_header(0x80000, 0x1000, 0x01);
        assert_eq!(
            Arm64ImageHeader::parse(&big_endian),
            Err(ImageError::BigEndianUnsupported)
        );
    }

    #[test]
    fn computes_load_range_and_detects_reserved_overlap() {
        let raw = sample_header(0x80000, 0x01e0_0000, 0x0a);
        let hdr = Arm64ImageHeader::parse(&raw).expect("valid header");

        let range = hdr
            .compute_load_range(0, 0, 0, 0x3c00_0000, 0x0400_0000, 0x0410_0000)
            .expect("fits below bootloader");
        assert_eq!(range, (0x80000, 0x01e8_0000));

        // Image large enough to collide with bootloader at 0x0400_0000 must fail.
        let huge = Arm64ImageHeader::parse(&sample_header(0x80000, 0x0400_0000, 0x0a))
            .expect("valid header");
        assert_eq!(
            huge.compute_load_range(0, 0, 0, 0x3c00_0000, 0x0400_0000, 0x0410_0000),
            Err(ImageError::OutOfBounds)
        );
    }
}
