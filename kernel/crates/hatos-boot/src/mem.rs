//! U-Boot-style memory display (`md`) and write (`mw`) command parsing and safety checks.

/// Maximum number of elements allowed in a single `md` or `mw` command.
pub const MAX_MEM_COUNT: usize = 256;
/// End of usable Raspberry Pi 3 B RAM (960 MiB).
pub const RAM_END: u64 = 0x3c00_0000;
/// Start of BCM2837 peripheral MMIO window.
pub const MMIO_START: u64 = 0x3f00_0000;
/// End of ARM Local peripheral MMIO window.
pub const MMIO_END: u64 = 0x4100_0000;
/// Start of `hatos-boot`'s own relocated image (protected against `mw` overwrite).
pub const BOOTLOADER_RESERVED_START: u64 = 0x0400_0000;
/// End of `hatos-boot`'s own relocated image (2 MiB window).
pub const BOOTLOADER_RESERVED_END: u64 = 0x0420_0000;

/// Element access width for `md[.b|.w|.l|.q]` and `mw[.b|.w|.l|.q]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessWidth {
    /// 8-bit byte (`.b`).
    Byte = 1,
    /// 16-bit halfword (`.w`).
    Word16 = 2,
    /// 32-bit word (`.l`, U-Boot default).
    Long32 = 4,
    /// 64-bit doubleword (`.q`).
    Quad64 = 8,
}

impl AccessWidth {
    /// Width in bytes.
    #[must_use]
    pub const fn bytes(self) -> u64 {
        self as u64
    }

    /// Maximum value representable in this width.
    #[must_use]
    pub const fn max_value(self) -> u64 {
        match self {
            Self::Byte => u8::MAX as u64,
            Self::Word16 => u16::MAX as u64,
            Self::Long32 => u32::MAX as u64,
            Self::Quad64 => u64::MAX,
        }
    }
}

/// Errors returned while validating `md` or `mw` requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemError {
    /// Missing or invalid arguments.
    InvalidUsage,
    /// Address is not aligned to the requested access width.
    Misaligned,
    /// Requested count is zero or exceeds [`MAX_MEM_COUNT`].
    InvalidCount,
    /// Value does not fit in the requested access width.
    ValueOutOfRange,
    /// Address range falls outside RAM/MMIO or overlaps `hatos-boot` on write.
    OutOfBounds,
}

/// Validated memory display (`md`) request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MdRequest {
    /// Starting physical address (aligned to `width`).
    pub addr: u64,
    /// Element width.
    pub width: AccessWidth,
    /// Number of elements to display.
    pub count: usize,
}

/// Validated memory write (`mw`) request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MwRequest {
    /// Starting physical address (aligned to `width`).
    pub addr: u64,
    /// Element width.
    pub width: AccessWidth,
    /// Value to write.
    pub value: u64,
    /// Number of elements to write.
    pub count: usize,
}

use crate::cmd::parse_hex_or_dec;

/// Parse the access width suffix from `md`/`mw` command names.
#[must_use]
pub fn parse_width(cmd_name: &str) -> Option<AccessWidth> {
    match cmd_name {
        "md" | "mw" | "md.l" | "mw.l" => Some(AccessWidth::Long32),
        "md.b" | "mw.b" => Some(AccessWidth::Byte),
        "md.w" | "mw.w" => Some(AccessWidth::Word16),
        "md.q" | "mw.q" => Some(AccessWidth::Quad64),
        _ => None,
    }
}

fn validate_range(
    addr: u64,
    width: AccessWidth,
    count: usize,
    write: bool,
) -> Result<(), MemError> {
    if count == 0 || count > MAX_MEM_COUNT {
        return Err(MemError::InvalidCount);
    }
    let elem_bytes = width.bytes();
    if !addr.is_multiple_of(elem_bytes) {
        return Err(MemError::Misaligned);
    }
    let total_bytes = elem_bytes
        .checked_mul(count as u64)
        .ok_or(MemError::OutOfBounds)?;
    let end = addr.checked_add(total_bytes).ok_or(MemError::OutOfBounds)?;

    let in_ram = end <= RAM_END;
    let in_mmio = addr >= MMIO_START && end <= MMIO_END;
    if !in_ram && !in_mmio {
        return Err(MemError::OutOfBounds);
    }
    if write && addr < BOOTLOADER_RESERVED_END && end > BOOTLOADER_RESERVED_START {
        return Err(MemError::OutOfBounds);
    }
    Ok(())
}

/// Parse and validate an `md[.b|.w|.l|.q] <addr> [count]` command.
///
/// # Errors
///
/// Returns [`MemError`] if arguments, alignment, count, or bounds are invalid.
pub fn parse_md(cmd_name: &str, args: &[&str]) -> Result<MdRequest, MemError> {
    let width = parse_width(cmd_name).ok_or(MemError::InvalidUsage)?;
    if args.is_empty() || args.len() > 2 {
        return Err(MemError::InvalidUsage);
    }
    let addr = parse_hex_or_dec(args[0]).ok_or(MemError::InvalidUsage)?;
    let count = if args.len() == 2 {
        usize::try_from(parse_hex_or_dec(args[1]).ok_or(MemError::InvalidCount)?)
            .map_err(|_| MemError::InvalidCount)?
    } else {
        16
    };
    validate_range(addr, width, count, false)?;
    Ok(MdRequest { addr, width, count })
}

/// Parse and validate an `mw[.b|.w|.l|.q] <addr> <value> [count]` command.
///
/// # Errors
///
/// Returns [`MemError`] if arguments, alignment, value width, count, or bounds are invalid.
pub fn parse_mw(cmd_name: &str, args: &[&str]) -> Result<MwRequest, MemError> {
    let width = parse_width(cmd_name).ok_or(MemError::InvalidUsage)?;
    if args.len() < 2 || args.len() > 3 {
        return Err(MemError::InvalidUsage);
    }
    let addr = parse_hex_or_dec(args[0]).ok_or(MemError::InvalidUsage)?;
    let value = parse_hex_or_dec(args[1]).ok_or(MemError::InvalidUsage)?;
    if value > width.max_value() {
        return Err(MemError::ValueOutOfRange);
    }
    let count = if args.len() == 3 {
        usize::try_from(parse_hex_or_dec(args[2]).ok_or(MemError::InvalidCount)?)
            .map_err(|_| MemError::InvalidCount)?
    } else {
        1
    };
    validate_range(addr, width, count, true)?;
    Ok(MwRequest {
        addr,
        width,
        value,
        count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_access_widths() {
        assert_eq!(parse_width("md"), Some(AccessWidth::Long32));
        assert_eq!(parse_width("md.b"), Some(AccessWidth::Byte));
        assert_eq!(parse_width("md.w"), Some(AccessWidth::Word16));
        assert_eq!(parse_width("md.l"), Some(AccessWidth::Long32));
        assert_eq!(parse_width("md.q"), Some(AccessWidth::Quad64));
        assert_eq!(parse_width("mw"), Some(AccessWidth::Long32));
        assert_eq!(parse_width("mw.q"), Some(AccessWidth::Quad64));
        assert_eq!(parse_width("md.x"), None);
    }

    #[test]
    fn parses_valid_md_and_rejects_misaligned_or_unmapped() {
        let req = parse_md("md.l", &["0x00100000", "4"]).expect("valid md");
        assert_eq!(
            req,
            MdRequest {
                addr: 0x0010_0000,
                width: AccessWidth::Long32,
                count: 4,
            }
        );

        // Default count is 16 for md.
        let default_req = parse_md("md", &["0x3f201000"]).expect("mmio readable");
        assert_eq!(default_req.count, 16);

        // Misaligned 32-bit read must fail.
        assert_eq!(
            parse_md("md.l", &["0x00100002", "1"]),
            Err(MemError::Misaligned)
        );
        // Unmapped hole between RAM and MMIO must fail.
        assert_eq!(
            parse_md("md.l", &["0x3e000000", "1"]),
            Err(MemError::OutOfBounds)
        );
        // Excessive count must fail.
        assert_eq!(
            parse_md("md.l", &["0x00100000", "512"]),
            Err(MemError::InvalidCount)
        );
    }

    #[test]
    fn parses_valid_mw_and_protects_bootloader_image() {
        let req = parse_mw("mw.l", &["0x00200000", "0xdeadbeef"]).expect("valid mw");
        assert_eq!(
            req,
            MwRequest {
                addr: 0x0020_0000,
                width: AccessWidth::Long32,
                value: 0xdead_beef,
                count: 1,
            }
        );

        // Writing into hatos-boot's own relocated memory at 0x0400_0000 must fail.
        assert_eq!(
            parse_mw("mw.l", &["0x04000000", "0"]),
            Err(MemError::OutOfBounds)
        );
        // Byte value overflow must fail.
        assert_eq!(
            parse_mw("mw.b", &["0x00200000", "0x100"]),
            Err(MemError::ValueOutOfRange)
        );
    }
}
