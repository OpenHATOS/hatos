//! Zero-allocation ELF64 program header parser for Linux executables.

const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_AARCH64: u16 = 183;
const EM_X86_64: u16 = 62;
const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

/// Default load base for static PIE (`ET_DYN`) images.
pub const PIE_LOAD_BASE: u64 = 0x0000_0000_4000_0000;

/// Maximum number of `PT_LOAD` segments supported in a single static binary.
pub const MAX_LOAD_SEGMENTS: usize = 16;

/// Maximum eagerly backed `PT_LOAD` memory per image, including page alignment overhead.
pub const MAX_LOAD_BYTES: u64 = 128 * 1024 * 1024;
/// Exclusive upper bound of the 39-bit user address space.
const USER_VA_LIMIT: u64 = 0x0000_0080_0000_0000;
const PAGE_SIZE: u64 = 4096;

/// A validated `PT_LOAD` segment ready to map into a user `VmSpace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoadSegment {
    pub vaddr: u64,
    pub offset: usize,
    pub filesz: usize,
    pub memsz: usize,
    pub read: bool,
    pub write: bool,
    pub exec: bool,
}

/// The userspace instruction set expected by a kernel's ELF loader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum Machine {
    Aarch64 = EM_AARCH64,
    X86_64 = EM_X86_64,
}

/// Parsed static ELF64 metadata and `PT_LOAD` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElfImage {
    pub entry: u64,
    pub load_bias: u64,
    pub phdr_vaddr: u64,
    pub phentsize: u16,
    pub phnum: u16,
    pub highest_vaddr: u64,
    interpreter: Option<(usize, usize)>,
    segments: [LoadSegment; MAX_LOAD_SEGMENTS],
    segment_count: usize,
}

impl ElfImage {
    /// Return the raw interpreter path, including its terminating NUL.
    #[must_use]
    pub fn interpreter<'a>(&self, bytes: &'a [u8]) -> Option<&'a [u8]> {
        self.interpreter
            .and_then(|(start, end)| bytes.get(start..end))
    }

    /// Slice of all `PT_LOAD` segments in program-header order.
    #[must_use]
    pub fn segments(&self) -> &[LoadSegment] {
        &self.segments[..self.segment_count]
    }
}

/// Errors returned while validating an ELF64 executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElfError {
    Truncated,
    BadMagic,
    UnsupportedFormat,
    TooManySegments,
    InvalidSegment,
}

fn at(base: usize, add: usize) -> Result<usize, ElfError> {
    base.checked_add(add).ok_or(ElfError::Truncated)
}

fn read_u16(bytes: &[u8], off: usize) -> Result<u16, ElfError> {
    let s = bytes
        .get(off..off.checked_add(2).ok_or(ElfError::Truncated)?)
        .ok_or(ElfError::Truncated)?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32(bytes: &[u8], off: usize) -> Result<u32, ElfError> {
    let s = bytes
        .get(off..off.checked_add(4).ok_or(ElfError::Truncated)?)
        .ok_or(ElfError::Truncated)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64(bytes: &[u8], off: usize) -> Result<u64, ElfError> {
    let s = bytes
        .get(off..off.checked_add(8).ok_or(ElfError::Truncated)?)
        .ok_or(ElfError::Truncated)?;
    Ok(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

fn checked_load_bytes(
    start: u64,
    end: u64,
    memsz: usize,
    total: u64,
    va_limit: u64,
) -> Result<u64, ElfError> {
    if end > va_limit || start >= va_limit {
        return Err(ElfError::InvalidSegment);
    }
    if memsz == 0 {
        return Ok(total);
    }
    // Overlapping segments are counted separately to conservatively bound work.
    let aligned_start = start & !(PAGE_SIZE - 1);
    let aligned_end = end
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or(ElfError::InvalidSegment)?;
    let total = total
        .checked_add(aligned_end - aligned_start)
        .ok_or(ElfError::InvalidSegment)?;
    if total > MAX_LOAD_BYTES {
        return Err(ElfError::InvalidSegment);
    }
    Ok(total)
}

/// Parse and validate a static `AArch64` ELF64 image from `bytes`.
///
/// # Errors
/// Returns [`ElfError`] if the ELF header or `PT_LOAD` segments are invalid or unsupported.
pub fn parse(bytes: &[u8]) -> Result<ElfImage, ElfError> {
    parse_for_machine(bytes, Machine::Aarch64)
}

/// Parse and validate a static ELF64 image for the selected machine.
///
/// # Errors
/// Returns [`ElfError`] for an unsupported header or invalid load segment.
pub fn parse_for_machine(bytes: &[u8], machine: Machine) -> Result<ElfImage, ElfError> {
    parse_with_bias(bytes, machine, PIE_LOAD_BASE)
}

fn interpreter_path(bytes: &[u8], header: usize) -> Result<(usize, usize), ElfError> {
    let offset =
        usize::try_from(read_u64(bytes, at(header, 8)?)?).map_err(|_| ElfError::InvalidSegment)?;
    let size =
        usize::try_from(read_u64(bytes, at(header, 32)?)?).map_err(|_| ElfError::InvalidSegment)?;
    let end = offset.checked_add(size).ok_or(ElfError::InvalidSegment)?;
    let path = bytes.get(offset..end).ok_or(ElfError::Truncated)?;
    let name = path.strip_suffix(&[0]).ok_or(ElfError::InvalidSegment)?;
    if !name.starts_with(b"/") || name.contains(&0) {
        return Err(ElfError::InvalidSegment);
    }
    Ok((offset, end))
}

fn image_bias(bytes: &[u8], machine: Machine, bias: u64) -> Result<u64, ElfError> {
    if bytes.len() < 64 {
        return Err(ElfError::Truncated);
    }
    if bytes[0..4] != ELF_MAGIC {
        return Err(ElfError::BadMagic);
    }
    if bytes[4] != ELFCLASS64 || bytes[5] != ELFDATA2LSB {
        return Err(ElfError::UnsupportedFormat);
    }
    let e_type = read_u16(bytes, 16)?;
    let e_machine = read_u16(bytes, 18)?;
    if (e_type != ET_EXEC && e_type != ET_DYN) || e_machine != machine as u16 {
        return Err(ElfError::UnsupportedFormat);
    }
    Ok(if e_type == ET_DYN { bias } else { 0 })
}

/// Parse ELF64 with a caller-selected load bias for position-independent images.
///
/// # Errors
/// Returns [`ElfError`] if the ELF headers or segment ranges are invalid.
pub fn parse_with_bias(bytes: &[u8], machine: Machine, bias: u64) -> Result<ElfImage, ElfError> {
    parse_with_bias_below(bytes, machine, bias, USER_VA_LIMIT)
}

/// As [`parse_with_bias`], but every segment must end below `va_limit`. The x86-64 kernel's
/// user window lies above the shared `USER_VA_LIMIT` bring-up bound, so it names its own limit.
///
/// # Errors
/// Returns [`ElfError`] if the ELF header or `PT_LOAD` segments are invalid or unsupported.
pub fn parse_with_bias_below(
    bytes: &[u8],
    machine: Machine,
    bias: u64,
    va_limit: u64,
) -> Result<ElfImage, ElfError> {
    let load_bias = image_bias(bytes, machine, bias)?;
    let e_entry = read_u64(bytes, 24)?
        .checked_add(load_bias)
        .ok_or(ElfError::InvalidSegment)?;
    let e_phoff = usize::try_from(read_u64(bytes, 32)?).map_err(|_| ElfError::Truncated)?;
    let e_phentsize = read_u16(bytes, 54)?;
    let e_phnum = read_u16(bytes, 56)?;
    if usize::from(e_phentsize) < 56 {
        return Err(ElfError::UnsupportedFormat);
    }

    let mut interpreter = None;
    let mut segments = [LoadSegment::default(); MAX_LOAD_SEGMENTS];
    let mut segment_count = 0usize;
    let mut phdr_vaddr = 0u64;
    let mut highest_vaddr = 0u64;
    let mut load_bytes = 0u64;

    for idx in 0..usize::from(e_phnum) {
        let ph_off = e_phoff
            .checked_add(
                idx.checked_mul(usize::from(e_phentsize))
                    .ok_or(ElfError::Truncated)?,
            )
            .ok_or(ElfError::Truncated)?;
        let p_type = read_u32(bytes, ph_off)?;
        if p_type == PT_INTERP {
            if interpreter
                .replace(interpreter_path(bytes, ph_off)?)
                .is_some()
            {
                return Err(ElfError::InvalidSegment);
            }
            continue;
        }
        if p_type != PT_LOAD {
            continue;
        }
        if segment_count >= MAX_LOAD_SEGMENTS {
            return Err(ElfError::TooManySegments);
        }
        let p_flags = read_u32(bytes, at(ph_off, 4)?)?;
        let p_offset = usize::try_from(read_u64(bytes, at(ph_off, 8)?)?)
            .map_err(|_| ElfError::InvalidSegment)?;
        let p_vaddr = read_u64(bytes, at(ph_off, 16)?)?
            .checked_add(load_bias)
            .ok_or(ElfError::InvalidSegment)?;
        let p_filesz = usize::try_from(read_u64(bytes, at(ph_off, 32)?)?)
            .map_err(|_| ElfError::InvalidSegment)?;
        let p_memsz = usize::try_from(read_u64(bytes, at(ph_off, 40)?)?)
            .map_err(|_| ElfError::InvalidSegment)?;

        if p_filesz > p_memsz {
            return Err(ElfError::InvalidSegment);
        }
        let file_end = p_offset
            .checked_add(p_filesz)
            .ok_or(ElfError::InvalidSegment)?;
        if file_end > bytes.len() {
            return Err(ElfError::Truncated);
        }
        if p_offset <= e_phoff && e_phoff < file_end {
            phdr_vaddr = p_vaddr
                .checked_add((e_phoff - p_offset) as u64)
                .ok_or(ElfError::InvalidSegment)?;
        }
        let seg_end = p_vaddr
            .checked_add(p_memsz as u64)
            .ok_or(ElfError::InvalidSegment)?;
        load_bytes = checked_load_bytes(p_vaddr, seg_end, p_memsz, load_bytes, va_limit)?;
        highest_vaddr = highest_vaddr.max(seg_end);

        segments[segment_count] = LoadSegment {
            vaddr: p_vaddr,
            offset: p_offset,
            filesz: p_filesz,
            memsz: p_memsz,
            read: (p_flags & PF_R) != 0,
            write: (p_flags & PF_W) != 0,
            exec: (p_flags & PF_X) != 0,
        };
        segment_count += 1;
    }

    if segment_count == 0 {
        return Err(ElfError::InvalidSegment);
    }

    Ok(ElfImage {
        entry: e_entry,
        load_bias,
        phdr_vaddr,
        phentsize: e_phentsize,
        phnum: e_phnum,
        highest_vaddr,
        interpreter,
        segments,
        segment_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_static_elf64_for_the_selected_machine() {
        let mut buf = vec![0u8; 256];
        buf[0..4].copy_from_slice(&ELF_MAGIC);
        buf[4] = ELFCLASS64;
        buf[5] = ELFDATA2LSB;
        buf[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        buf[24..32].copy_from_slice(&0x40_1000u64.to_le_bytes()); // entry
        buf[32..40].copy_from_slice(&64u64.to_le_bytes()); // phoff
        buf[54..56].copy_from_slice(&56u16.to_le_bytes()); // phentsize
        buf[56..58].copy_from_slice(&1u16.to_le_bytes()); // phnum

        // PT_LOAD at offset 64
        buf[64..68].copy_from_slice(&PT_LOAD.to_le_bytes());
        buf[68..72].copy_from_slice(&(PF_R | PF_X).to_le_bytes());
        buf[72..80].copy_from_slice(&0u64.to_le_bytes()); // p_offset
        buf[80..88].copy_from_slice(&0x40_0000u64.to_le_bytes()); // p_vaddr
        buf[96..104].copy_from_slice(&200u64.to_le_bytes()); // p_filesz
        buf[104..112].copy_from_slice(&0x2000u64.to_le_bytes()); // p_memsz

        for (machine, other) in [
            (Machine::Aarch64, Machine::X86_64),
            (Machine::X86_64, Machine::Aarch64),
        ] {
            buf[18..20].copy_from_slice(&(machine as u16).to_le_bytes());
            let image = parse_for_machine(&buf, machine).expect("valid elf64");
            assert_eq!(image.entry, 0x40_1000);
            assert_eq!(image.phdr_vaddr, 0x40_0040);
            assert_eq!(image.highest_vaddr, 0x40_2000);
            assert_eq!(image.segments().len(), 1);
            assert!(image.segments()[0].exec);
            assert!(!image.segments()[0].write);
            assert_eq!(
                parse_for_machine(&buf, other),
                Err(ElfError::UnsupportedFormat)
            );
        }
        assert_eq!(parse(&buf), Err(ElfError::UnsupportedFormat));
    }

    #[test]
    fn rejects_oversized_and_out_of_range_loads() {
        let mut buf = vec![0u8; 120];
        buf[0..4].copy_from_slice(&ELF_MAGIC);
        buf[4] = ELFCLASS64;
        buf[5] = ELFDATA2LSB;
        buf[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        buf[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
        buf[32..40].copy_from_slice(&64u64.to_le_bytes());
        buf[54..56].copy_from_slice(&56u16.to_le_bytes());
        buf[56..58].copy_from_slice(&1u16.to_le_bytes());
        buf[64..68].copy_from_slice(&PT_LOAD.to_le_bytes());
        buf[80..88].copy_from_slice(&0x1000u64.to_le_bytes());
        buf[104..112].copy_from_slice(&(MAX_LOAD_BYTES + 1).to_le_bytes());
        assert_eq!(parse(&buf), Err(ElfError::InvalidSegment));
        buf[80..88].copy_from_slice(&(USER_VA_LIMIT - 1).to_le_bytes());
        buf[104..112].copy_from_slice(&2u64.to_le_bytes());
        assert_eq!(parse(&buf), Err(ElfError::InvalidSegment));
        buf[80..88].copy_from_slice(&0x1000u64.to_le_bytes());
        buf[104..112].copy_from_slice(&MAX_LOAD_BYTES.to_le_bytes());
        assert!(parse(&buf).is_ok());
    }

    #[test]
    fn rejects_bad_magic() {
        let buf = [0u8; 64];
        assert_eq!(parse(&buf), Err(ElfError::BadMagic));
    }

    #[test]
    fn huge_phoff_returns_truncated_without_panic() {
        let mut buf = vec![0u8; 64];
        buf[0..4].copy_from_slice(&ELF_MAGIC);
        buf[4] = ELFCLASS64;
        buf[5] = ELFDATA2LSB;
        buf[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        buf[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
        buf[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        buf[54..56].copy_from_slice(&56u16.to_le_bytes());
        buf[56..58].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(parse(&buf), Err(ElfError::Truncated));
    }

    #[test]
    fn near_max_phoff_with_many_headers_does_not_overflow() {
        let mut buf = vec![0u8; 64];
        buf[0..4].copy_from_slice(&ELF_MAGIC);
        buf[4] = ELFCLASS64;
        buf[5] = ELFDATA2LSB;
        buf[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        buf[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
        buf[32..40].copy_from_slice(&(u64::MAX - 60).to_le_bytes());
        buf[54..56].copy_from_slice(&u16::MAX.to_le_bytes());
        buf[56..58].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(parse(&buf), Err(ElfError::Truncated));
    }
}
