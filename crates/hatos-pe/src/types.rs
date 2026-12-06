/// DOS `MZ` magic (`0x5A4D`).
pub const IMAGE_DOS_SIGNATURE: u16 = 0x5A4D;
/// PE `PE\0\0` signature (`0x0000_4550`).
pub const IMAGE_NT_SIGNATURE: u32 = 0x0000_4550;
/// PE32 optional header magic (`0x010B`).
pub const IMAGE_NT_OPTIONAL_HDR32_MAGIC: u16 = 0x010B;
/// PE32+ optional header magic (`0x020B`).
pub const IMAGE_NT_OPTIONAL_HDR64_MAGIC: u16 = 0x020B;

/// COFF characteristics flag indicating a DLL image.
pub const IMAGE_FILE_DLL: u16 = 0x2000;

/// Section contains executable code.
pub const IMAGE_SCN_CNT_CODE: u32 = 0x0000_0020;
/// Section can be executed as code.
pub const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
/// Section can be read.
pub const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
/// Section can be written to.
pub const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;

/// Supported 64-bit PE target architectures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum Machine {
    /// x86-64 / AMD64 (`0x8664`).
    Amd64 = 0x8664,
    /// `AArch64` / ARM64 (`0xAA64`).
    Arm64 = 0xAA64,
}

impl Machine {
    /// Convert a raw COFF machine value into a supported [`Machine`].
    #[must_use]
    pub const fn from_raw(raw: u16) -> Option<Self> {
        match raw {
            0x8664 => Some(Self::Amd64),
            0xAA64 => Some(Self::Arm64),
            _ => None,
        }
    }
}

/// Indices into the PE Optional Header data directory array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum DataDirectoryIndex {
    Export = 0,
    Import = 1,
    Resource = 2,
    Exception = 3,
    Security = 4,
    BaseReloc = 5,
    Debug = 6,
    Tls = 9,
    DelayImport = 13,
}

/// A PE data directory entry (`RVA`, `Size`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DataDirectory {
    pub virtual_address: u32,
    pub size: u32,
}

/// Parsed COFF file header (20 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoffHeader {
    pub machine: Machine,
    pub number_of_sections: u16,
    pub time_date_stamp: u32,
    pub pointer_to_symbol_table: u32,
    pub number_of_symbols: u32,
    pub size_of_optional_header: u16,
    pub characteristics: u16,
}

impl CoffHeader {
    /// Returns `true` if `IMAGE_FILE_DLL` is set.
    #[must_use]
    pub const fn is_dll(self) -> bool {
        (self.characteristics & IMAGE_FILE_DLL) != 0
    }
}

/// Parsed PE32+ Optional Header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionalHeader64 {
    pub address_of_entry_point: u32,
    pub image_base: u64,
    pub section_alignment: u32,
    pub file_alignment: u32,
    pub major_operating_system_version: u16,
    pub minor_operating_system_version: u16,
    pub major_subsystem_version: u16,
    pub minor_subsystem_version: u16,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub subsystem: u16,
    pub dll_characteristics: u16,
    pub size_of_stack_reserve: u64,
    pub size_of_stack_commit: u64,
    pub size_of_heap_reserve: u64,
    pub size_of_heap_commit: u64,
    pub data_directories: [DataDirectory; 16],
}

/// Parsed COFF section header (40 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionHeader {
    pub name: String,
    pub virtual_size: u32,
    pub virtual_address: u32,
    pub size_of_raw_data: u32,
    pub pointer_to_raw_data: u32,
    pub characteristics: u32,
}

impl SectionHeader {
    /// Returns `true` if the section is marked executable.
    #[must_use]
    pub const fn is_executable(&self) -> bool {
        (self.characteristics & IMAGE_SCN_MEM_EXECUTE) != 0
    }

    /// Returns `true` if the section is marked writable.
    #[must_use]
    pub const fn is_writable(&self) -> bool {
        (self.characteristics & IMAGE_SCN_MEM_WRITE) != 0
    }

    /// Returns `true` if the section is marked readable.
    #[must_use]
    pub const fn is_readable(&self) -> bool {
        (self.characteristics & IMAGE_SCN_MEM_READ) != 0
    }

    /// Effective virtual span in bytes (`max(virtual_size, size_of_raw_data)` if `virtual_size == 0`).
    #[must_use]
    pub const fn mapped_size(&self) -> u32 {
        if self.virtual_size == 0 {
            self.size_of_raw_data
        } else {
            self.virtual_size
        }
    }
}

/// Base relocation entry types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelocType {
    /// `IMAGE_REL_BASED_ABSOLUTE` (0) — padding/no-op.
    Absolute,
    /// `IMAGE_REL_BASED_HIGHLOW` (3) — 32-bit direct fixup.
    HighLow,
    /// `IMAGE_REL_BASED_ARM_MOV32` (5) / ARM64 pageoff or similar (`type 5` / `7` / `8` / `9`).
    ArmMov32,
    /// `IMAGE_REL_BASED_DIR64` (10) — 64-bit direct fixup.
    Dir64,
    /// `IMAGE_REL_BASED_HIGH` (1)
    High,
    /// `IMAGE_REL_BASED_LOW` (2)
    Low,
    /// Other relocation type with raw 4-bit code.
    Other(u8),
}

impl RelocType {
    /// Decode a 4-bit PE base relocation type.
    #[must_use]
    pub const fn from_raw(raw: u8) -> Self {
        match raw {
            0 => Self::Absolute,
            1 => Self::High,
            2 => Self::Low,
            3 => Self::HighLow,
            5 => Self::ArmMov32,
            10 => Self::Dir64,
            other => Self::Other(other),
        }
    }
}

/// A single decoded base relocation fixup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BaseRelocation {
    pub rva: u32,
    pub kind: RelocType,
}

/// One imported symbol from a DLL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportSymbol {
    Name { hint: u16, name: String },
    Ordinal(u16),
}

/// A parsed import entry with its IAT slot RVA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportEntry {
    pub iat_rva: u32,
    pub symbol: ImportSymbol,
}

/// One imported DLL descriptor and its resolved entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDescriptor {
    pub dll_name: String,
    pub entries: Vec<ImportEntry>,
}

/// A delay-load import descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelayLoadDescriptor {
    pub dll_name: String,
    pub module_handle_rva: u32,
    pub entries: Vec<ImportEntry>,
}

/// Target of an exported symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportTarget {
    /// Local code/data RVA inside this module.
    Rva(u32),
    /// Forwarded export string, e.g. `"NTDLL.RtlAllocateHeap"` or `"KERNELBASE.#12"`.
    Forwarder(String),
}

/// One exported symbol from the export directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportSymbol {
    pub ordinal: u32,
    pub name: Option<String>,
    pub target: ExportTarget,
}

/// Parsed export directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportDirectory {
    pub dll_name: String,
    pub ordinal_base: u32,
    pub exports: Vec<ExportSymbol>,
}

/// Parsed 64-bit TLS directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TlsDirectory {
    pub start_address_of_raw_data: u64,
    pub end_address_of_raw_data: u64,
    pub address_of_index: u64,
    pub address_of_callbacks: u64,
    pub size_of_zero_fill: u32,
    pub characteristics: u32,
}

/// An x64 `.pdata` `RUNTIME_FUNCTION` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeFunction {
    pub begin_address: u32,
    pub end_address: u32,
    pub unwind_info_address: u32,
}
