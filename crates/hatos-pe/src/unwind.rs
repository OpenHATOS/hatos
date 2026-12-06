use crate::error::PeError;
use crate::parser::{PeImage, read_u16, read_u32};
use crate::types::RuntimeFunction;

/// `UNW_FLAG_EHANDLER`: function has an exception handler.
pub const UNW_FLAG_EHANDLER: u8 = 0x01;
/// `UNW_FLAG_UHANDLER`: function has a termination/unwind handler.
pub const UNW_FLAG_UHANDLER: u8 = 0x02;
/// `UNW_FLAG_CHAININFO`: `UNWIND_INFO` chains to a parent `RUNTIME_FUNCTION`.
pub const UNW_FLAG_CHAININFO: u8 = 0x04;

/// Decoded x64 `UNWIND_CODE` operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnwindOp {
    /// Push a nonvolatile integer register (`op_info` = register index 0..15).
    PushNonvol { prolog_off: u8, reg: u8 },
    /// Allocate a large stack area (`size` in bytes).
    AllocLarge { prolog_off: u8, size: u32 },
    /// Allocate a small stack area (`size` = 8..=128 bytes).
    AllocSmall { prolog_off: u8, size: u32 },
    /// Establish frame pointer register (`reg` = `frame_reg`, scaled offset).
    SetFpreg { prolog_off: u8 },
    /// Save a nonvolatile integer register on the stack at `rsp + offset`.
    SaveNonvol {
        prolog_off: u8,
        reg: u8,
        offset: u32,
    },
    /// Save a nonvolatile XMM register on the stack at `rsp + offset`.
    SaveXmm128 {
        prolog_off: u8,
        reg: u8,
        offset: u32,
    },
    /// Push a machine frame (`error_code` = true if 48 bytes, false if 40 bytes).
    PushMachFrame { prolog_off: u8, error_code: bool },
    /// v2 epilog descriptor (no-op during forward prolog-style virtual unwind).
    Epilog { prolog_off: u8, flags: u8 },
}

/// Decoded x64 `UNWIND_INFO` header + operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnwindInfo {
    pub version: u8,
    pub flags: u8,
    pub size_of_prolog: u8,
    pub frame_register: u8,
    pub frame_offset: u8,
    pub ops: Vec<UnwindOp>,
    pub exception_handler_rva: Option<u32>,
    pub handler_data_rva: Option<u32>,
    pub chained_function: Option<RuntimeFunction>,
}

/// One `__C_specific_handler` `SCOPE_RECORD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeRecord {
    pub begin_address: u32,
    pub end_address: u32,
    pub handler_address: u32,
    pub jump_target: u32,
}

/// Binary-search a sorted `.pdata` slice for `rel_pc` (RVA relative to image base).
#[must_use]
pub fn lookup_runtime_function(funcs: &[RuntimeFunction], rel_pc: u32) -> Option<RuntimeFunction> {
    let idx = funcs.partition_point(|f| f.begin_address <= rel_pc);
    if idx == 0 {
        return None;
    }
    let cand = funcs[idx - 1];
    if rel_pc >= cand.begin_address && rel_pc < cand.end_address {
        Some(cand)
    } else {
        None
    }
}

/// Parse an x64 `UNWIND_INFO` structure from a `PeImage` at `unwind_info_rva`.
///
/// # Errors
/// Returns [`PeError::InvalidUnwindInfo`] if the header, codes, or trailing handler/chain data
/// is malformed or out of bounds.
pub fn parse_unwind_info(pe: &PeImage<'_>, unwind_info_rva: u32) -> Result<UnwindInfo, PeError> {
    let hdr = pe
        .slice_at_rva(unwind_info_rva, 4)
        .map_err(|_| PeError::InvalidUnwindInfo {
            rva: unwind_info_rva,
            reason: "UNWIND_INFO header out of bounds",
        })?;
    let ver_flags = hdr[0];
    let version = ver_flags & 0x07;
    let flags = ver_flags >> 3;
    if version != 1 && version != 2 {
        return Err(PeError::InvalidUnwindInfo {
            rva: unwind_info_rva,
            reason: "unsupported UNWIND_INFO version",
        });
    }
    let size_of_prolog = hdr[1];
    let count_of_codes = usize::from(hdr[2]);
    let frame_reg_off = hdr[3];
    let frame_register = frame_reg_off & 0x0F;
    let frame_offset = frame_reg_off >> 4;

    let codes_bytes_len = count_of_codes * 2;
    // Align to 4 bytes for trailing handler/chain data.
    let aligned_codes_bytes = (count_of_codes + (count_of_codes & 1)) * 2;
    let total_base = 4usize
        .checked_add(aligned_codes_bytes)
        .ok_or(PeError::AddressOverflow)?;

    let body =
        pe.slice_at_rva(unwind_info_rva, total_base)
            .map_err(|_| PeError::InvalidUnwindInfo {
                rva: unwind_info_rva,
                reason: "UNWIND_CODE array out of bounds",
            })?;

    let codes_slice = &body[4..4 + codes_bytes_len];
    let ops = parse_unwind_ops(codes_slice, count_of_codes, unwind_info_rva)?;

    let tail_rva = unwind_info_rva
        .checked_add(u32::try_from(total_base).map_err(|_| PeError::AddressOverflow)?)
        .ok_or(PeError::AddressOverflow)?;

    let mut exception_handler_rva = None;
    let mut handler_data_rva = None;
    let mut chained_function = None;

    if (flags & UNW_FLAG_CHAININFO) != 0 {
        let ch = pe
            .slice_at_rva(tail_rva, 12)
            .map_err(|_| PeError::InvalidUnwindInfo {
                rva: tail_rva,
                reason: "chained RUNTIME_FUNCTION out of bounds",
            })?;
        chained_function = Some(RuntimeFunction {
            begin_address: read_u32(ch, 0)?,
            end_address: read_u32(ch, 4)?,
            unwind_info_address: read_u32(ch, 8)?,
        });
    } else if (flags & (UNW_FLAG_EHANDLER | UNW_FLAG_UHANDLER)) != 0 {
        let handler_rva = pe
            .read_u32_at_rva(tail_rva)
            .map_err(|_| PeError::InvalidUnwindInfo {
                rva: tail_rva,
                reason: "exception handler RVA out of bounds",
            })?;
        exception_handler_rva = Some(handler_rva);
        handler_data_rva = Some(tail_rva.checked_add(4).ok_or(PeError::AddressOverflow)?);
    }

    Ok(UnwindInfo {
        version,
        flags,
        size_of_prolog,
        frame_register,
        frame_offset,
        ops,
        exception_handler_rva,
        handler_data_rva,
        chained_function,
    })
}

/// Parse a `__C_specific_handler` `SCOPE_TABLE` at `handler_data_rva`.
///
/// # Errors
/// Returns [`PeError`] if the scope table count or entries exceed image bounds.
pub fn parse_scope_table(
    pe: &PeImage<'_>,
    handler_data_rva: u32,
) -> Result<Vec<ScopeRecord>, PeError> {
    let count = pe.read_u32_at_rva(handler_data_rva)?;
    let count_usize = usize::try_from(count).map_err(|_| PeError::AddressOverflow)?;
    if count_usize > 4096 {
        return Err(PeError::InvalidUnwindInfo {
            rva: handler_data_rva,
            reason: "scope table count too large",
        });
    }
    let table_rva = handler_data_rva
        .checked_add(4)
        .ok_or(PeError::AddressOverflow)?;
    let bytes = pe.slice_at_rva(table_rva, count_usize * 16)?;
    let mut out = Vec::with_capacity(count_usize);
    for i in 0..count_usize {
        let off = i * 16;
        out.push(ScopeRecord {
            begin_address: read_u32(bytes, off)?,
            end_address: read_u32(bytes, off + 4)?,
            handler_address: read_u32(bytes, off + 8)?,
            jump_target: read_u32(bytes, off + 12)?,
        });
    }
    Ok(out)
}

fn parse_unwind_ops(
    codes_slice: &[u8],
    count_of_codes: usize,
    unwind_info_rva: u32,
) -> Result<Vec<UnwindOp>, PeError> {
    let mut ops = Vec::new();
    let mut i = 0usize;
    while i < count_of_codes {
        let prolog_off = codes_slice[i * 2];
        let op_byte = codes_slice[i * 2 + 1];
        let op_code = op_byte & 0x0F;
        let op_info = op_byte >> 4;
        let consumed = match op_code {
            0 => {
                ops.push(UnwindOp::PushNonvol {
                    prolog_off,
                    reg: op_info,
                });
                1
            }
            1 => decode_alloc_large(
                codes_slice,
                i,
                count_of_codes,
                prolog_off,
                op_info,
                unwind_info_rva,
                &mut ops,
            )?,
            2 => {
                ops.push(UnwindOp::AllocSmall {
                    prolog_off,
                    size: u32::from(op_info) * 8 + 8,
                });
                1
            }
            3 => {
                ops.push(UnwindOp::SetFpreg { prolog_off });
                1
            }
            4 | 8 => decode_scaled_save(
                codes_slice,
                i,
                count_of_codes,
                prolog_off,
                op_code,
                op_info,
                unwind_info_rva,
                &mut ops,
            )?,
            5 | 9 => decode_far_save(
                codes_slice,
                i,
                count_of_codes,
                prolog_off,
                op_code,
                op_info,
                unwind_info_rva,
                &mut ops,
            )?,
            6 => {
                ops.push(UnwindOp::Epilog {
                    prolog_off,
                    flags: op_info,
                });
                1
            }
            10 => {
                ops.push(UnwindOp::PushMachFrame {
                    prolog_off,
                    error_code: op_info != 0,
                });
                1
            }
            _ => {
                return Err(PeError::InvalidUnwindInfo {
                    rva: unwind_info_rva,
                    reason: "unknown UNWIND_CODE op",
                });
            }
        };
        i += consumed;
    }
    Ok(ops)
}

fn decode_alloc_large(
    codes: &[u8],
    i: usize,
    count: usize,
    prolog_off: u8,
    op_info: u8,
    rva: u32,
    ops: &mut Vec<UnwindOp>,
) -> Result<usize, PeError> {
    if op_info == 0 {
        if i + 1 >= count {
            return Err(PeError::InvalidUnwindInfo {
                rva,
                reason: "truncated UWOP_ALLOC_LARGE (0)",
            });
        }
        let scaled = u32::from(read_u16(codes, (i + 1) * 2)?);
        ops.push(UnwindOp::AllocLarge {
            prolog_off,
            size: scaled * 8,
        });
        Ok(2)
    } else {
        if i + 2 >= count {
            return Err(PeError::InvalidUnwindInfo {
                rva,
                reason: "truncated UWOP_ALLOC_LARGE (1)",
            });
        }
        let size = read_u32(codes, (i + 1) * 2)?;
        ops.push(UnwindOp::AllocLarge { prolog_off, size });
        Ok(3)
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_scaled_save(
    codes: &[u8],
    i: usize,
    count: usize,
    prolog_off: u8,
    op_code: u8,
    reg: u8,
    rva: u32,
    ops: &mut Vec<UnwindOp>,
) -> Result<usize, PeError> {
    if i + 1 >= count {
        return Err(PeError::InvalidUnwindInfo {
            rva,
            reason: "truncated scaled save UNWIND_CODE",
        });
    }
    let scaled = u32::from(read_u16(codes, (i + 1) * 2)?);
    if op_code == 4 {
        ops.push(UnwindOp::SaveNonvol {
            prolog_off,
            reg,
            offset: scaled * 8,
        });
    } else {
        ops.push(UnwindOp::SaveXmm128 {
            prolog_off,
            reg,
            offset: scaled * 16,
        });
    }
    Ok(2)
}

#[allow(clippy::too_many_arguments)]
fn decode_far_save(
    codes: &[u8],
    i: usize,
    count: usize,
    prolog_off: u8,
    op_code: u8,
    reg: u8,
    rva: u32,
    ops: &mut Vec<UnwindOp>,
) -> Result<usize, PeError> {
    if i + 2 >= count {
        return Err(PeError::InvalidUnwindInfo {
            rva,
            reason: "truncated far save UNWIND_CODE",
        });
    }
    let offset = read_u32(codes, (i + 1) * 2)?;
    if op_code == 5 {
        ops.push(UnwindOp::SaveNonvol {
            prolog_off,
            reg,
            offset,
        });
    } else {
        ops.push(UnwindOp::SaveXmm128 {
            prolog_off,
            reg,
            offset,
        });
    }
    Ok(3)
}
