use crate::error::PeError;
use crate::types::{
    BaseRelocation, CoffHeader, DataDirectory, DataDirectoryIndex, DelayLoadDescriptor,
    ExportDirectory, ExportSymbol, ExportTarget, IMAGE_DOS_SIGNATURE,
    IMAGE_NT_OPTIONAL_HDR32_MAGIC, IMAGE_NT_OPTIONAL_HDR64_MAGIC, IMAGE_NT_SIGNATURE,
    ImportDescriptor, ImportEntry, ImportSymbol, Machine, OptionalHeader64, RelocType,
    RuntimeFunction, SectionHeader, TlsDirectory,
};

/// Maximum number of sections permitted in a PE image (matches Windows loader limit of 96,
/// relaxed slightly to 128 for safety while preventing `DoS`).
const MAX_SECTIONS: usize = 128;

/// Zero-copy, bounds-checked PE32+ image parser and validator.
#[derive(Debug, Clone)]
pub struct PeImage<'a> {
    data: &'a [u8],
    pub coff: CoffHeader,
    pub optional: OptionalHeader64,
    pub sections: Vec<SectionHeader>,
}

impl<'a> PeImage<'a> {
    /// Parse and validate a PE32+ image from raw bytes.
    ///
    /// Rejects truncated headers, non-PE32+ images (including PE32 with a dedicated error),
    /// unsupported architectures, out-of-bounds sections, `W+X` sections, and invalid entry points.
    ///
    /// # Errors
    /// Returns [`PeError`] if any header, section, or entry point fails validation.
    pub fn parse(data: &'a [u8]) -> Result<Self, PeError> {
        if data.len() < 64 {
            return Err(PeError::Truncated {
                context: "DOS header",
            });
        }
        let dos_sig = read_u16(data, 0)?;
        if dos_sig != IMAGE_DOS_SIGNATURE {
            return Err(PeError::InvalidDosSignature);
        }

        let e_lfanew = read_u32(data, 0x3C)?;
        let pe_off = usize::try_from(e_lfanew).map_err(|_| PeError::AddressOverflow)?;
        if pe_off < 64
            || pe_off
                .checked_add(4 + 20)
                .is_none_or(|end| end > data.len())
        {
            return Err(PeError::InvalidPeOffset(e_lfanew));
        }

        let pe_sig = read_u32(data, pe_off)?;
        if pe_sig != IMAGE_NT_SIGNATURE {
            return Err(PeError::InvalidPeSignature);
        }

        let coff_off = pe_off + 4;
        let coff = parse_coff(data, coff_off)?;

        let opt_off = coff_off + 20;
        let opt_size = usize::from(coff.size_of_optional_header);
        if opt_size < 112 {
            return Err(PeError::InvalidOptionalHeaderSize(
                coff.size_of_optional_header,
            ));
        }
        let sec_table_off = opt_off
            .checked_add(opt_size)
            .ok_or(PeError::AddressOverflow)?;
        if sec_table_off > data.len() {
            return Err(PeError::Truncated {
                context: "Optional header",
            });
        }

        let optional = parse_optional64(data, opt_off, opt_size)?;
        validate_optional(&optional, data.len(), sec_table_off)?;

        let num_sec = usize::from(coff.number_of_sections);
        if num_sec > MAX_SECTIONS {
            return Err(PeError::InvalidSectionBounds {
                index: num_sec,
                reason: "too many sections",
            });
        }
        let sec_table_bytes = num_sec.checked_mul(40).ok_or(PeError::AddressOverflow)?;
        let sec_table_end = sec_table_off
            .checked_add(sec_table_bytes)
            .ok_or(PeError::AddressOverflow)?;
        if sec_table_end > data.len() {
            return Err(PeError::Truncated {
                context: "section headers",
            });
        }

        let mut sections = Vec::with_capacity(num_sec);
        for i in 0..num_sec {
            let off = sec_table_off + i * 40;
            let sec = parse_section(data, off)?;
            validate_section(i, &sec, data.len(), &optional)?;
            sections.push(sec);
        }

        validate_entry_point(&optional, &sections)?;

        Ok(Self {
            data,
            coff,
            optional,
            sections,
        })
    }

    /// Raw image bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.data
    }

    /// Look up a data directory by index.
    #[must_use]
    pub const fn data_directory(&self, idx: DataDirectoryIndex) -> DataDirectory {
        self.optional.data_directories[idx as usize]
    }

    /// Translate an RVA to a file offset within `self.data`.
    ///
    /// # Errors
    /// Returns [`PeError::UnmappedRva`] or [`PeError::AddressOverflow`] if the RVA is unmapped.
    pub fn rva_to_offset(&self, rva: u32) -> Result<usize, PeError> {
        if rva < self.optional.size_of_headers {
            let off = usize::try_from(rva).map_err(|_| PeError::AddressOverflow)?;
            if off < self.data.len() {
                return Ok(off);
            }
        }
        for sec in &self.sections {
            let span = sec.mapped_size();
            let end = sec
                .virtual_address
                .checked_add(span)
                .ok_or(PeError::AddressOverflow)?;
            if rva >= sec.virtual_address && rva < end {
                let delta = rva - sec.virtual_address;
                if delta >= sec.size_of_raw_data {
                    // Falls in zero-filled BSS tail of section.
                    return Err(PeError::UnmappedRva(rva));
                }
                let off = sec
                    .pointer_to_raw_data
                    .checked_add(delta)
                    .ok_or(PeError::AddressOverflow)?;
                let off_usize = usize::try_from(off).map_err(|_| PeError::AddressOverflow)?;
                if off_usize < self.data.len() {
                    return Ok(off_usize);
                }
            }
        }
        Err(PeError::UnmappedRva(rva))
    }

    /// Return a contiguous byte slice starting at `rva` of length `len`.
    ///
    /// # Errors
    /// Returns [`PeError::UnmappedRva`] if the range is not backed by raw image bytes.
    pub fn slice_at_rva(&self, rva: u32, len: usize) -> Result<&'a [u8], PeError> {
        if len == 0 {
            return Ok(&[]);
        }
        if rva < self.optional.size_of_headers {
            let start = usize::try_from(rva).map_err(|_| PeError::AddressOverflow)?;
            let end = start.checked_add(len).ok_or(PeError::AddressOverflow)?;
            let hdr_end = usize::try_from(self.optional.size_of_headers)
                .map_err(|_| PeError::AddressOverflow)?;
            if end <= hdr_end && end <= self.data.len() {
                return Ok(&self.data[start..end]);
            }
        }
        for sec in &self.sections {
            let span = sec.mapped_size();
            let sec_end = sec
                .virtual_address
                .checked_add(span)
                .ok_or(PeError::AddressOverflow)?;
            if rva >= sec.virtual_address && rva < sec_end {
                let delta = rva - sec.virtual_address;
                let delta_usize = usize::try_from(delta).map_err(|_| PeError::AddressOverflow)?;
                let raw_size =
                    usize::try_from(sec.size_of_raw_data).map_err(|_| PeError::AddressOverflow)?;
                let need = delta_usize
                    .checked_add(len)
                    .ok_or(PeError::AddressOverflow)?;
                if need > raw_size {
                    return Err(PeError::UnmappedRva(rva));
                }
                let raw_ptr = usize::try_from(sec.pointer_to_raw_data)
                    .map_err(|_| PeError::AddressOverflow)?;
                let start = raw_ptr
                    .checked_add(delta_usize)
                    .ok_or(PeError::AddressOverflow)?;
                let end = start.checked_add(len).ok_or(PeError::AddressOverflow)?;
                return self.data.get(start..end).ok_or(PeError::UnmappedRva(rva));
            }
        }
        Err(PeError::UnmappedRva(rva))
    }

    /// Read a NUL-terminated ASCII/UTF-8 string at `rva`.
    ///
    /// # Errors
    /// Returns [`PeError`] if the RVA is unmapped or the string is unterminated/non-UTF-8.
    pub fn read_cstr(&self, rva: u32) -> Result<&'a str, PeError> {
        let start = self.rva_to_offset(rva)?;
        let tail = self
            .data
            .get(start..)
            .ok_or(PeError::InvalidStringTable { rva })?;
        // Limit string scan to 4096 bytes to guard against malformed inputs.
        let search_len = tail.len().min(4096);
        let nul_pos = tail[..search_len]
            .iter()
            .position(|&b| b == 0)
            .ok_or(PeError::InvalidStringTable { rva })?;
        std::str::from_utf8(&tail[..nul_pos]).map_err(|_| PeError::InvalidStringTable { rva })
    }

    /// Read a `u32` at `rva`.
    ///
    /// # Errors
    /// Returns [`PeError`] if the 4-byte range at `rva` is unmapped.
    pub fn read_u32_at_rva(&self, rva: u32) -> Result<u32, PeError> {
        let bytes = self.slice_at_rva(rva, 4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Read a `u64` at `rva`.
    ///
    /// # Errors
    /// Returns [`PeError`] if the 8-byte range at `rva` is unmapped.
    pub fn read_u64_at_rva(&self, rva: u32) -> Result<u64, PeError> {
        let bytes = self.slice_at_rva(rva, 8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    /// Parse all base relocation entries from the `BaseReloc` data directory.
    ///
    /// # Errors
    /// Returns [`PeError::InvalidRelocation`] if any block or fixup exceeds bounds.
    pub fn relocations(&self) -> Result<Vec<BaseRelocation>, PeError> {
        let dir = self.data_directory(DataDirectoryIndex::BaseReloc);
        if dir.virtual_address == 0 || dir.size == 0 {
            return Ok(Vec::new());
        }
        let dir_size = usize::try_from(dir.size).map_err(|_| PeError::AddressOverflow)?;
        let block_bytes = self.slice_at_rva(dir.virtual_address, dir_size)?;
        let mut out = Vec::new();
        let mut off = 0usize;
        while off < block_bytes.len() {
            if off + 8 > block_bytes.len() {
                return Err(PeError::InvalidRelocation {
                    offset: off,
                    reason: "truncated relocation block header",
                });
            }
            let page_rva = read_u32(block_bytes, off)?;
            let block_size = read_u32(block_bytes, off + 4)?;
            let block_len = usize::try_from(block_size).map_err(|_| PeError::AddressOverflow)?;
            if block_len < 8 || block_len % 2 != 0 || off + block_len > block_bytes.len() {
                return Err(PeError::InvalidRelocation {
                    offset: off,
                    reason: "invalid relocation block size",
                });
            }
            let entry_count = (block_len - 8) / 2;
            for i in 0..entry_count {
                let raw = read_u16(block_bytes, off + 8 + i * 2)?;
                let kind = RelocType::from_raw((raw >> 12) as u8);
                let delta = u32::from(raw & 0x0FFF);
                if kind == RelocType::Absolute {
                    continue;
                }
                let rva = page_rva
                    .checked_add(delta)
                    .ok_or(PeError::AddressOverflow)?;
                if rva >= self.optional.size_of_image {
                    return Err(PeError::InvalidRelocation {
                        offset: off + 8 + i * 2,
                        reason: "relocation RVA exceeds SizeOfImage",
                    });
                }
                out.push(BaseRelocation { rva, kind });
            }
            off += block_len;
        }
        Ok(out)
    }

    /// Parse the import directory (`IMAGE_IMPORT_DESCRIPTOR` list).
    ///
    /// # Errors
    /// Returns [`PeError::InvalidImportTable`] if any descriptor or thunk is malformed.
    pub fn imports(&self) -> Result<Vec<ImportDescriptor>, PeError> {
        let dir = self.data_directory(DataDirectoryIndex::Import);
        if dir.virtual_address == 0 || dir.size == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut idx = 0u32;
        loop {
            let desc_rva = dir
                .virtual_address
                .checked_add(idx.checked_mul(20).ok_or(PeError::AddressOverflow)?)
                .ok_or(PeError::AddressOverflow)?;
            let desc =
                self.slice_at_rva(desc_rva, 20)
                    .map_err(|_| PeError::InvalidImportTable {
                        reason: "descriptor out of bounds",
                    })?;
            let orig_first_thunk = read_u32(desc, 0)?;
            let name_rva = read_u32(desc, 12)?;
            let first_thunk = read_u32(desc, 16)?;
            if orig_first_thunk == 0 && name_rva == 0 && first_thunk == 0 {
                break;
            }
            if first_thunk == 0 || name_rva == 0 {
                return Err(PeError::InvalidImportTable {
                    reason: "null FirstThunk or DLL name RVA",
                });
            }
            let dll_name = self.read_cstr(name_rva)?.to_string();
            let ilt_rva = if orig_first_thunk != 0 {
                orig_first_thunk
            } else {
                first_thunk
            };
            let entries = self.parse_thunk_list(ilt_rva, first_thunk)?;
            out.push(ImportDescriptor { dll_name, entries });
            idx = idx.checked_add(1).ok_or(PeError::AddressOverflow)?;
            if idx > 4096 {
                return Err(PeError::InvalidImportTable {
                    reason: "too many import descriptors",
                });
            }
        }
        Ok(out)
    }

    /// Parse delay-load import descriptors (`IMAGE_DELAYLOAD_DESCRIPTOR`).
    ///
    /// # Errors
    /// Returns [`PeError::InvalidDelayImportTable`] if any descriptor or thunk is malformed.
    pub fn delay_imports(&self) -> Result<Vec<DelayLoadDescriptor>, PeError> {
        let dir = self.data_directory(DataDirectoryIndex::DelayImport);
        if dir.virtual_address == 0 || dir.size == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut idx = 0u32;
        loop {
            let desc_rva = dir
                .virtual_address
                .checked_add(idx.checked_mul(32).ok_or(PeError::AddressOverflow)?)
                .ok_or(PeError::AddressOverflow)?;
            let desc =
                self.slice_at_rva(desc_rva, 32)
                    .map_err(|_| PeError::InvalidDelayImportTable {
                        reason: "descriptor out of bounds",
                    })?;
            let attrs = read_u32(desc, 0)?;
            let dll_name_rva = read_u32(desc, 4)?;
            let mod_handle_rva = read_u32(desc, 8)?;
            let iat_rva = read_u32(desc, 12)?;
            let name_table_rva = read_u32(desc, 16)?;
            if attrs == 0 && dll_name_rva == 0 && iat_rva == 0 {
                break;
            }
            // Only RVA-based delay descriptors (bit 0 = 1) are standard on PE32+; handle VA fallback cleanly.
            if (attrs & 1) == 0 {
                return Err(PeError::InvalidDelayImportTable {
                    reason: "non-RVA delay-load attributes are unsupported",
                });
            }
            let dll_name = self.read_cstr(dll_name_rva)?.to_string();
            let lookup_rva = if name_table_rva != 0 {
                name_table_rva
            } else {
                iat_rva
            };
            let entries = self.parse_thunk_list(lookup_rva, iat_rva)?;
            out.push(DelayLoadDescriptor {
                dll_name,
                module_handle_rva: mod_handle_rva,
                entries,
            });
            idx = idx.checked_add(1).ok_or(PeError::AddressOverflow)?;
        }
        Ok(out)
    }

    fn parse_thunk_list(
        &self,
        lookup_base_rva: u32,
        iat_base_rva: u32,
    ) -> Result<Vec<ImportEntry>, PeError> {
        let mut entries = Vec::new();
        let mut slot_idx = 0u32;
        loop {
            let byte_off = slot_idx.checked_mul(8).ok_or(PeError::AddressOverflow)?;
            let lookup_rva = lookup_base_rva
                .checked_add(byte_off)
                .ok_or(PeError::AddressOverflow)?;
            let slot_rva = iat_base_rva
                .checked_add(byte_off)
                .ok_or(PeError::AddressOverflow)?;
            if slot_rva
                .checked_add(8)
                .is_none_or(|e| e > self.optional.size_of_image)
            {
                return Err(PeError::InvalidImportTable {
                    reason: "IAT slot exceeds SizeOfImage",
                });
            }
            let val =
                self.read_u64_at_rva(lookup_rva)
                    .map_err(|_| PeError::InvalidImportTable {
                        reason: "thunk entry out of bounds",
                    })?;
            if val == 0 {
                break;
            }
            let symbol = if (val & (1u64 << 63)) != 0 {
                let ord = u16::try_from(val & 0xFFFF).map_err(|_| PeError::AddressOverflow)?;
                ImportSymbol::Ordinal(ord)
            } else {
                let hint_name_rva =
                    u32::try_from(val & 0x7FFF_FFFF).map_err(|_| PeError::AddressOverflow)?;
                let hint_bytes = self.slice_at_rva(hint_name_rva, 2).map_err(|_| {
                    PeError::InvalidImportTable {
                        reason: "hint/name entry out of bounds",
                    }
                })?;
                let hint = read_u16(hint_bytes, 0)?;
                let name = self
                    .read_cstr(
                        hint_name_rva
                            .checked_add(2)
                            .ok_or(PeError::AddressOverflow)?,
                    )?
                    .to_string();
                ImportSymbol::Name { hint, name }
            };
            entries.push(ImportEntry {
                iat_rva: slot_rva,
                symbol,
            });
            slot_idx = slot_idx.checked_add(1).ok_or(PeError::AddressOverflow)?;
            if slot_idx > 16384 {
                return Err(PeError::InvalidImportTable {
                    reason: "too many imported symbols",
                });
            }
        }
        Ok(entries)
    }

    /// Parse the export directory (`IMAGE_EXPORT_DIRECTORY`), including forwarders.
    ///
    /// # Errors
    /// Returns [`PeError::InvalidExportTable`] if export tables exceed bounds.
    pub fn exports(&self) -> Result<Option<ExportDirectory>, PeError> {
        let dir = self.data_directory(DataDirectoryIndex::Export);
        if dir.virtual_address == 0 || dir.size == 0 {
            return Ok(None);
        }
        let exp = self.slice_at_rva(dir.virtual_address, 40).map_err(|_| {
            PeError::InvalidExportTable {
                reason: "export directory header out of bounds",
            }
        })?;
        let dll_name_rva = read_u32(exp, 12)?;
        let ordinal_base = read_u32(exp, 16)?;
        let num_functions = read_u32(exp, 20)?;
        let num_names = read_u32(exp, 24)?;
        let addr_funcs_rva = read_u32(exp, 28)?;
        let addr_names_rva = read_u32(exp, 32)?;
        let addr_ordinals_rva = read_u32(exp, 36)?;

        let dll_name = if dll_name_rva != 0 {
            self.read_cstr(dll_name_rva)?.to_string()
        } else {
            String::new()
        };

        let nf = usize::try_from(num_functions).map_err(|_| PeError::AddressOverflow)?;
        let nn = usize::try_from(num_names).map_err(|_| PeError::AddressOverflow)?;
        if nf > 65536 || nn > 65536 {
            return Err(PeError::InvalidExportTable {
                reason: "export table too large",
            });
        }

        let func_bytes =
            self.slice_at_rva(addr_funcs_rva, nf * 4)
                .map_err(|_| PeError::InvalidExportTable {
                    reason: "AddressOfFunctions out of bounds",
                })?;
        let name_bytes = if nn > 0 {
            self.slice_at_rva(addr_names_rva, nn * 4)
                .map_err(|_| PeError::InvalidExportTable {
                    reason: "AddressOfNames out of bounds",
                })?
        } else {
            &[]
        };
        let ord_bytes = if nn > 0 {
            self.slice_at_rva(addr_ordinals_rva, nn * 2).map_err(|_| {
                PeError::InvalidExportTable {
                    reason: "AddressOfNameOrdinals out of bounds",
                }
            })?
        } else {
            &[]
        };

        let mut names_by_idx: Vec<Option<String>> = vec![None; nf];
        for i in 0..nn {
            let name_rva = read_u32(name_bytes, i * 4)?;
            let ord_idx = usize::from(read_u16(ord_bytes, i * 2)?);
            if ord_idx >= nf {
                return Err(PeError::InvalidExportTable {
                    reason: "name ordinal index out of range",
                });
            }
            names_by_idx[ord_idx] = Some(self.read_cstr(name_rva)?.to_string());
        }

        let dir_end = dir
            .virtual_address
            .checked_add(dir.size)
            .ok_or(PeError::AddressOverflow)?;

        let mut exports = Vec::with_capacity(nf);
        for (idx, name) in names_by_idx.into_iter().enumerate() {
            let fn_rva = read_u32(func_bytes, idx * 4)?;
            if fn_rva == 0 {
                continue;
            }
            let target = if fn_rva >= dir.virtual_address && fn_rva < dir_end {
                ExportTarget::Forwarder(self.read_cstr(fn_rva)?.to_string())
            } else {
                ExportTarget::Rva(fn_rva)
            };
            let idx_u32 = u32::try_from(idx).map_err(|_| PeError::AddressOverflow)?;
            let ordinal = ordinal_base
                .checked_add(idx_u32)
                .ok_or(PeError::AddressOverflow)?;
            exports.push(ExportSymbol {
                ordinal,
                name,
                target,
            });
        }

        Ok(Some(ExportDirectory {
            dll_name,
            ordinal_base,
            exports,
        }))
    }

    /// Parse the 64-bit TLS directory if present.
    ///
    /// # Errors
    /// Returns [`PeError::InvalidTlsDirectory`] if the TLS directory exceeds bounds.
    pub fn tls_directory(&self) -> Result<Option<TlsDirectory>, PeError> {
        let dir = self.data_directory(DataDirectoryIndex::Tls);
        if dir.virtual_address == 0 || dir.size == 0 {
            return Ok(None);
        }
        let bytes = self.slice_at_rva(dir.virtual_address, 40).map_err(|_| {
            PeError::InvalidTlsDirectory {
                reason: "TLS directory out of bounds",
            }
        })?;
        Ok(Some(TlsDirectory {
            start_address_of_raw_data: read_u64(bytes, 0)?,
            end_address_of_raw_data: read_u64(bytes, 8)?,
            address_of_index: read_u64(bytes, 16)?,
            address_of_callbacks: read_u64(bytes, 24)?,
            size_of_zero_fill: read_u32(bytes, 32)?,
            characteristics: read_u32(bytes, 36)?,
        }))
    }

    /// Parse `.pdata` `RUNTIME_FUNCTION` entries from the `Exception` data directory.
    ///
    /// # Errors
    /// Returns [`PeError::InvalidUnwindInfo`] if `.pdata` is misaligned or out of bounds.
    pub fn runtime_functions(&self) -> Result<Vec<RuntimeFunction>, PeError> {
        let dir = self.data_directory(DataDirectoryIndex::Exception);
        if dir.virtual_address == 0 || dir.size == 0 {
            return Ok(Vec::new());
        }
        if !dir.size.is_multiple_of(12) {
            return Err(PeError::InvalidUnwindInfo {
                rva: dir.virtual_address,
                reason: ".pdata size is not a multiple of 12",
            });
        }
        let size = usize::try_from(dir.size).map_err(|_| PeError::AddressOverflow)?;
        let bytes = self.slice_at_rva(dir.virtual_address, size)?;
        let count = size / 12;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let off = i * 12;
            out.push(RuntimeFunction {
                begin_address: read_u32(bytes, off)?,
                end_address: read_u32(bytes, off + 4)?,
                unwind_info_address: read_u32(bytes, off + 8)?,
            });
        }
        Ok(out)
    }
}

fn parse_coff(data: &[u8], off: usize) -> Result<CoffHeader, PeError> {
    let raw_machine = read_u16(data, off)?;
    let machine = Machine::from_raw(raw_machine).ok_or(PeError::UnsupportedMachine(raw_machine))?;
    Ok(CoffHeader {
        machine,
        number_of_sections: read_u16(data, off + 2)?,
        time_date_stamp: read_u32(data, off + 4)?,
        pointer_to_symbol_table: read_u32(data, off + 8)?,
        number_of_symbols: read_u32(data, off + 12)?,
        size_of_optional_header: read_u16(data, off + 16)?,
        characteristics: read_u16(data, off + 18)?,
    })
}

fn parse_optional64(data: &[u8], off: usize, opt_size: usize) -> Result<OptionalHeader64, PeError> {
    let magic = read_u16(data, off)?;
    if magic == IMAGE_NT_OPTIONAL_HDR32_MAGIC {
        return Err(PeError::UnsupportedPe32);
    }
    if magic != IMAGE_NT_OPTIONAL_HDR64_MAGIC {
        return Err(PeError::InvalidOptionalMagic(magic));
    }
    let num_rva_and_sizes = read_u32(data, off + 108)?;
    let dd_count = usize::try_from(num_rva_and_sizes)
        .map_err(|_| PeError::AddressOverflow)?
        .min(16);
    let needed = 112usize
        .checked_add(dd_count * 8)
        .ok_or(PeError::AddressOverflow)?;
    if opt_size < needed {
        return Err(PeError::InvalidOptionalHeaderSize(
            u16::try_from(opt_size).unwrap_or(u16::MAX),
        ));
    }

    let mut data_directories = [DataDirectory::default(); 16];
    for (i, dd) in data_directories.iter_mut().take(dd_count).enumerate() {
        let dd_off = off + 112 + i * 8;
        *dd = DataDirectory {
            virtual_address: read_u32(data, dd_off)?,
            size: read_u32(data, dd_off + 4)?,
        };
    }

    Ok(OptionalHeader64 {
        address_of_entry_point: read_u32(data, off + 16)?,
        image_base: read_u64(data, off + 24)?,
        section_alignment: read_u32(data, off + 32)?,
        file_alignment: read_u32(data, off + 36)?,
        major_operating_system_version: read_u16(data, off + 40)?,
        minor_operating_system_version: read_u16(data, off + 42)?,
        major_subsystem_version: read_u16(data, off + 48)?,
        minor_subsystem_version: read_u16(data, off + 50)?,
        size_of_image: read_u32(data, off + 56)?,
        size_of_headers: read_u32(data, off + 60)?,
        subsystem: read_u16(data, off + 68)?,
        dll_characteristics: read_u16(data, off + 70)?,
        size_of_stack_reserve: read_u64(data, off + 72)?,
        size_of_stack_commit: read_u64(data, off + 80)?,
        size_of_heap_reserve: read_u64(data, off + 88)?,
        size_of_heap_commit: read_u64(data, off + 96)?,
        data_directories,
    })
}

fn validate_optional(
    opt: &OptionalHeader64,
    file_len: usize,
    sec_table_off: usize,
) -> Result<(), PeError> {
    if opt.section_alignment == 0
        || !opt.section_alignment.is_power_of_two()
        || opt.file_alignment == 0
        || !opt.file_alignment.is_power_of_two()
        || opt.section_alignment < opt.file_alignment
    {
        return Err(PeError::InvalidAlignment {
            section: opt.section_alignment,
            file: opt.file_alignment,
        });
    }
    let hdr_sz = usize::try_from(opt.size_of_headers).map_err(|_| PeError::AddressOverflow)?;
    if opt.size_of_headers == 0 || hdr_sz < sec_table_off || hdr_sz > file_len {
        return Err(PeError::InvalidSizeOfHeaders(opt.size_of_headers));
    }
    if opt.size_of_image == 0
        || opt.size_of_image < opt.size_of_headers
        || !opt.size_of_image.is_multiple_of(opt.section_alignment)
    {
        return Err(PeError::InvalidSizeOfImage(opt.size_of_image));
    }
    Ok(())
}

fn parse_section(data: &[u8], off: usize) -> Result<SectionHeader, PeError> {
    let raw_name = data
        .get(off..off + 8)
        .ok_or(PeError::Truncated { context: "section" })?;
    let nul = raw_name.iter().position(|&b| b == 0).unwrap_or(8);
    let name = String::from_utf8_lossy(&raw_name[..nul]).into_owned();
    Ok(SectionHeader {
        name,
        virtual_size: read_u32(data, off + 8)?,
        virtual_address: read_u32(data, off + 12)?,
        size_of_raw_data: read_u32(data, off + 16)?,
        pointer_to_raw_data: read_u32(data, off + 20)?,
        characteristics: read_u32(data, off + 36)?,
    })
}

fn validate_section(
    index: usize,
    sec: &SectionHeader,
    file_len: usize,
    opt: &OptionalHeader64,
) -> Result<(), PeError> {
    if sec.is_writable() && sec.is_executable() {
        return Err(PeError::WritableExecutableSection {
            index,
            name: sec.name.clone(),
        });
    }
    let v_end = sec
        .virtual_address
        .checked_add(sec.mapped_size())
        .ok_or(PeError::AddressOverflow)?;
    if sec.virtual_address < opt.size_of_headers || v_end > opt.size_of_image {
        return Err(PeError::InvalidSectionBounds {
            index,
            reason: "virtual range outside SizeOfHeaders..SizeOfImage",
        });
    }
    if sec.size_of_raw_data > 0 {
        let raw_ptr =
            usize::try_from(sec.pointer_to_raw_data).map_err(|_| PeError::AddressOverflow)?;
        let raw_sz = usize::try_from(sec.size_of_raw_data).map_err(|_| PeError::AddressOverflow)?;
        let raw_end = raw_ptr
            .checked_add(raw_sz)
            .ok_or(PeError::AddressOverflow)?;
        if raw_end > file_len {
            return Err(PeError::InvalidSectionBounds {
                index,
                reason: "raw data extends past end of file",
            });
        }
    }
    Ok(())
}

fn validate_entry_point(opt: &OptionalHeader64, sections: &[SectionHeader]) -> Result<(), PeError> {
    let ep = opt.address_of_entry_point;
    if ep == 0 {
        return Ok(());
    }
    for sec in sections {
        let end = sec
            .virtual_address
            .checked_add(sec.mapped_size())
            .ok_or(PeError::AddressOverflow)?;
        if ep >= sec.virtual_address && ep < end && sec.is_executable() {
            return Ok(());
        }
    }
    Err(PeError::InvalidEntryPoint(ep))
}

#[inline]
pub(crate) fn read_u16(buf: &[u8], off: usize) -> Result<u16, PeError> {
    let end = off.checked_add(2).ok_or(PeError::AddressOverflow)?;
    let slice = buf
        .get(off..end)
        .ok_or(PeError::Truncated { context: "u16" })?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
pub(crate) fn read_u32(buf: &[u8], off: usize) -> Result<u32, PeError> {
    let end = off.checked_add(4).ok_or(PeError::AddressOverflow)?;
    let slice = buf
        .get(off..end)
        .ok_or(PeError::Truncated { context: "u32" })?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
pub(crate) fn read_u64(buf: &[u8], off: usize) -> Result<u64, PeError> {
    let end = off.checked_add(8).ok_or(PeError::AddressOverflow)?;
    let slice = buf
        .get(off..end)
        .ok_or(PeError::Truncated { context: "u64" })?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}
