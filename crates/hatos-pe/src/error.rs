use core::fmt;

/// Errors returned while parsing or validating a PE32+ image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeError {
    /// Input buffer is too small for the requested header or table.
    Truncated { context: &'static str },
    /// DOS signature (`MZ`) is missing.
    InvalidDosSignature,
    /// `e_lfanew` points outside the file or is misaligned.
    InvalidPeOffset(u32),
    /// NT signature (`PE\0\0`) is missing.
    InvalidPeSignature,
    /// Machine type is not a supported 64-bit PE architecture (AMD64 or ARM64).
    UnsupportedMachine(u16),
    /// 32-bit PE32 (`0x10b`) images are not supported yet.
    UnsupportedPe32,
    /// Optional header magic is neither PE32 nor PE32+.
    InvalidOptionalMagic(u16),
    /// Optional header size is smaller than the PE32+ standard header.
    InvalidOptionalHeaderSize(u16),
    /// `SizeOfHeaders` is zero, smaller than the headers, or exceeds the file size.
    InvalidSizeOfHeaders(u32),
    /// `SizeOfImage` is zero, misaligned, or smaller than `SizeOfHeaders`.
    InvalidSizeOfImage(u32),
    /// `SectionAlignment` or `FileAlignment` is invalid (non-power-of-two or zero).
    InvalidAlignment { section: u32, file: u32 },
    /// `AddressOfEntryPoint` is non-zero and does not fall inside an executable section.
    InvalidEntryPoint(u32),
    /// Section header count or section bounds exceed file or `SizeOfImage`.
    InvalidSectionBounds { index: usize, reason: &'static str },
    /// A section has both `IMAGE_SCN_MEM_WRITE` and `IMAGE_SCN_MEM_EXECUTE` (`W+X`).
    WritableExecutableSection { index: usize, name: String },
    /// Arithmetic overflow while computing file offsets or virtual addresses.
    AddressOverflow,
    /// An RVA does not map to any section or header in the image.
    UnmappedRva(u32),
    /// A string or table referenced by an RVA is missing a NUL terminator or exceeds bounds.
    InvalidStringTable { rva: u32 },
    /// Relocation block header or entry is out of bounds or malformed.
    InvalidRelocation { offset: usize, reason: &'static str },
    /// Import descriptor or lookup table entry is out of bounds.
    InvalidImportTable { reason: &'static str },
    /// Export directory or ordinal/name table is out of bounds.
    InvalidExportTable { reason: &'static str },
    /// Delay-load import descriptor is out of bounds.
    InvalidDelayImportTable { reason: &'static str },
    /// TLS directory is out of bounds.
    InvalidTlsDirectory { reason: &'static str },
    /// Exception directory (`.pdata`) or `UNWIND_INFO` is malformed or out of bounds.
    InvalidUnwindInfo { rva: u32, reason: &'static str },
}

impl fmt::Display for PeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { context } => write!(f, "truncated PE data while reading {context}"),
            Self::InvalidDosSignature => write!(f, "missing DOS 'MZ' signature"),
            Self::InvalidPeOffset(off) => write!(f, "invalid e_lfanew offset: {off:#x}"),
            Self::InvalidPeSignature => write!(f, "missing PE\\0\\0 signature"),
            Self::UnsupportedMachine(m) => write!(f, "unsupported COFF machine: {m:#06x}"),
            Self::UnsupportedPe32 => write!(f, "32-bit PE32 images are not supported yet"),
            Self::InvalidOptionalMagic(m) => write!(f, "invalid optional header magic: {m:#06x}"),
            Self::InvalidOptionalHeaderSize(sz) => {
                write!(f, "optional header size too small: {sz}")
            }
            Self::InvalidSizeOfHeaders(sz) => write!(f, "invalid SizeOfHeaders: {sz:#x}"),
            Self::InvalidSizeOfImage(sz) => write!(f, "invalid SizeOfImage: {sz:#x}"),
            Self::InvalidAlignment { section, file } => {
                write!(f, "invalid alignment: section={section:#x}, file={file:#x}")
            }
            Self::InvalidEntryPoint(rva) => {
                write!(
                    f,
                    "AddressOfEntryPoint {rva:#x} is not inside an executable section"
                )
            }
            Self::InvalidSectionBounds { index, reason } => {
                write!(f, "section {index} invalid bounds: {reason}")
            }
            Self::WritableExecutableSection { index, name } => {
                write!(
                    f,
                    "section {index} ({name}) is both writable and executable (W+X)"
                )
            }
            Self::AddressOverflow => write!(f, "address arithmetic overflow"),
            Self::UnmappedRva(rva) => write!(f, "RVA {rva:#x} does not map into image"),
            Self::InvalidStringTable { rva } => write!(f, "unterminated string at RVA {rva:#x}"),
            Self::InvalidRelocation { offset, reason } => {
                write!(f, "invalid relocation at offset {offset:#x}: {reason}")
            }
            Self::InvalidImportTable { reason } => write!(f, "invalid import table: {reason}"),
            Self::InvalidExportTable { reason } => write!(f, "invalid export table: {reason}"),
            Self::InvalidDelayImportTable { reason } => {
                write!(f, "invalid delay-load import table: {reason}")
            }
            Self::InvalidTlsDirectory { reason } => write!(f, "invalid TLS directory: {reason}"),
            Self::InvalidUnwindInfo { rva, reason } => {
                write!(f, "invalid unwind info at RVA {rva:#x}: {reason}")
            }
        }
    }
}

impl std::error::Error for PeError {}
