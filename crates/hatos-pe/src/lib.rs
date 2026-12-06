#![forbid(unsafe_code)]
#![doc = "Safe, hardened PE32+ parser, validator, and unwind metadata decoder for HATOS wincompat."]

pub mod error;
pub mod parser;
pub mod stub_pe;
pub mod types;
pub mod unwind;

pub use error::PeError;
pub use parser::PeImage;
pub use stub_pe::build_stub_pe;
pub use types::{
    BaseRelocation, CoffHeader, DataDirectory, DataDirectoryIndex, DelayLoadDescriptor,
    ExportDirectory, ExportSymbol, ExportTarget, IMAGE_SCN_MEM_EXECUTE, IMAGE_SCN_MEM_READ,
    IMAGE_SCN_MEM_WRITE, ImportDescriptor, ImportEntry, ImportSymbol, Machine, OptionalHeader64,
    RelocType, RuntimeFunction, SectionHeader, TlsDirectory,
};
pub use unwind::{
    ScopeRecord, UNW_FLAG_CHAININFO, UNW_FLAG_EHANDLER, UNW_FLAG_UHANDLER, UnwindInfo, UnwindOp,
    lookup_runtime_function, parse_scope_table, parse_unwind_info,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u16(buf: &mut [u8], off: usize, v: u16) {
        buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }

    fn put_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn stub_pe_parses_and_exposes_sorted_exports() {
        let img = build_stub_pe(
            "kernel32.dll",
            0x0000_0001_8000_0000,
            &["WriteFile", "ExitProcess", "GetStdHandle"],
        );
        let pe = PeImage::parse(&img).expect("stub PE must parse cleanly");
        assert_eq!(pe.coff.machine, Machine::Amd64);
        assert!(pe.coff.is_dll());
        assert_eq!(pe.optional.image_base, 0x0000_0001_8000_0000);
        let exports = pe.exports().expect("exports parse").expect("has exports");
        assert_eq!(exports.dll_name, "kernel32.dll");
        let names: Vec<_> = exports
            .exports
            .iter()
            .filter_map(|e| e.name.as_deref())
            .collect();
        assert_eq!(names, vec!["ExitProcess", "GetStdHandle", "WriteFile"]);
    }

    #[test]
    fn malformed_images_return_errors_never_panic() {
        let valid = build_stub_pe("test.dll", 0x1_8000_0000, &["Foo"]);
        let e_lfanew = 0x40usize;
        let coff = e_lfanew + 4;
        let opt = coff + 20;
        let sec0 = opt + 240;

        // 1. Truncated buffer
        assert!(matches!(
            PeImage::parse(&valid[..16]),
            Err(PeError::Truncated { .. })
        ));

        // 2. Bad DOS signature
        let mut bad_dos = valid.clone();
        bad_dos[0] = b'X';
        assert_eq!(
            PeImage::parse(&bad_dos).unwrap_err(),
            PeError::InvalidDosSignature
        );

        // 3. Out-of-bounds e_lfanew
        let mut bad_lfanew = valid.clone();
        put_u32(&mut bad_lfanew, 0x3C, 0xFFFF_0000);
        assert!(matches!(
            PeImage::parse(&bad_lfanew),
            Err(PeError::InvalidPeOffset(_))
        ));

        // 4. Bad PE signature
        let mut bad_pe = valid.clone();
        put_u32(&mut bad_pe, e_lfanew, 0xDEAD_BEEF);
        assert_eq!(
            PeImage::parse(&bad_pe).unwrap_err(),
            PeError::InvalidPeSignature
        );

        // 5. Unsupported Machine
        let mut bad_mach = valid.clone();
        put_u16(&mut bad_mach, coff, 0x014C); // x86-32
        assert_eq!(
            PeImage::parse(&bad_mach).unwrap_err(),
            PeError::UnsupportedMachine(0x014C)
        );

        // 6. PE32 magic -> clean refusal
        let mut pe32 = valid.clone();
        put_u16(&mut pe32, opt, 0x010B);
        assert_eq!(PeImage::parse(&pe32).unwrap_err(), PeError::UnsupportedPe32);

        // 7. Invalid SizeOfHeaders
        let mut bad_hdr = valid.clone();
        put_u32(&mut bad_hdr, opt + 60, 0x10_0000);
        assert!(matches!(
            PeImage::parse(&bad_hdr),
            Err(PeError::InvalidSizeOfHeaders(_))
        ));

        // 8. Invalid SizeOfImage
        let mut bad_img = valid.clone();
        put_u32(&mut bad_img, opt + 56, 0x100);
        assert!(matches!(
            PeImage::parse(&bad_img),
            Err(PeError::InvalidSizeOfImage(_))
        ));

        // 9. Entry point outside executable section
        let mut bad_ep = valid.clone();
        put_u32(&mut bad_ep, opt + 16, 0x2000); // points to .rdata (non-exec)
        assert_eq!(
            PeImage::parse(&bad_ep).unwrap_err(),
            PeError::InvalidEntryPoint(0x2000)
        );

        // 10. W+X section rejected
        let mut wx = valid.clone();
        put_u32(
            &mut wx,
            sec0 + 36,
            IMAGE_SCN_MEM_WRITE | IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_READ,
        );
        assert!(matches!(
            PeImage::parse(&wx),
            Err(PeError::WritableExecutableSection { index: 0, .. })
        ));

        // 11. Section raw data exceeding file length
        let mut bad_raw = valid.clone();
        put_u32(&mut bad_raw, sec0 + 16, 0x10_0000);
        assert!(matches!(
            PeImage::parse(&bad_raw),
            Err(PeError::InvalidSectionBounds { index: 0, .. })
        ));
    }

    #[test]
    fn low_section_alignment_is_accepted() {
        let mut img = build_stub_pe("lowalign.dll", 0x1_8000_0000, &["A"]);
        let opt = 0x40 + 4 + 20;
        // Set SectionAlignment = 0x200, FileAlignment = 0x200, SizeOfImage aligned to 0x200
        put_u32(&mut img, opt + 32, 0x200);
        put_u32(&mut img, opt + 36, 0x200);
        let pe = PeImage::parse(&img).expect("low SectionAlignment == FileAlignment works");
        assert_eq!(pe.optional.section_alignment, 0x200);
    }

    #[test]
    fn relocations_forwarders_and_unwind_decode() {
        // Build a synthetic image with a .reloc block and an .pdata + UNWIND_INFO block
        let mut img = build_stub_pe("rich.dll", 0x1_8000_0000, &["LocalFn", "FwdFn"]);
        let opt = 0x40 + 4 + 20;
        let rdata_off = 0x400usize;
        let rdata_rva = 0x2000u32;
        // Expand .rdata virtual_size to cover the extra test data we place at +0x180..+0x1F0
        let sec1 = opt + 240 + 40;
        put_u32(&mut img, sec1 + 8, 0x200);

        // Turn the 2nd export ("FwdFn" -> index 0 is "FwdFn" sorted, index 1 is "LocalFn")
        // into a forwarder string inside .rdata.
        let fwd_str = b"NTDLL.RtlAllocateHeap\0";
        let fwd_off_in_rdata = 0x180usize;
        img[rdata_off + fwd_off_in_rdata..rdata_off + fwd_off_in_rdata + fwd_str.len()]
            .copy_from_slice(fwd_str);
        // AddressOfFunctions[0] is at rdata + 40
        put_u32(
            &mut img,
            rdata_off + 40,
            rdata_rva + u32::try_from(fwd_off_in_rdata).unwrap(),
        );
        // Expand export directory size in header to cover fwd_off_in_rdata + fwd_str.len()
        put_u32(&mut img, opt + 116, 0x1F0);

        // Put a BaseReloc block at rdata + 0x1A0 (RVA 0x21A0), size 12: page=0x1000, DIR64 at +0x04, ABS pad
        let reloc_off = rdata_off + 0x1A0;
        put_u32(&mut img, reloc_off, 0x1000);
        put_u32(&mut img, reloc_off + 4, 12);
        put_u16(&mut img, reloc_off + 8, (10 << 12) | 0x004); // DIR64
        put_u16(&mut img, reloc_off + 10, 0); // ABSOLUTE
        put_u32(&mut img, opt + 112 + 5 * 8, rdata_rva + 0x1A0);
        put_u32(&mut img, opt + 112 + 5 * 8 + 4, 12);

        // Put .pdata + UNWIND_INFO at rdata + 0x1B0 (RVA 0x21B0)
        let pdata_off = rdata_off + 0x1B0;
        let unwind_rva = rdata_rva + 0x1C0;
        put_u32(&mut img, pdata_off, 0x1000);
        put_u32(&mut img, pdata_off + 4, 0x1010);
        put_u32(&mut img, pdata_off + 8, unwind_rva);
        put_u32(&mut img, opt + 112 + 3 * 8, rdata_rva + 0x1B0);
        put_u32(&mut img, opt + 112 + 3 * 8 + 4, 12);

        let u_off = rdata_off + 0x1C0;
        img[u_off] = 1 | (UNW_FLAG_EHANDLER << 3); // ver=1, EHANDLER
        img[u_off + 1] = 8; // prolog size
        img[u_off + 2] = 2; // 2 unwind codes
        img[u_off + 3] = 0; // no frame reg
        img[u_off + 4] = 4; // prolog off
        img[u_off + 5] = (3 << 4) | 2; // ALLOC_SMALL (3*8+8 = 32)
        img[u_off + 6] = 1; // prolog off
        img[u_off + 7] = 3 << 4; // PUSH_NONVOL RBX (reg=3, op=0)
        put_u32(&mut img, u_off + 8, 0x1000); // handler RVA

        let pe = PeImage::parse(&img).expect("rich PE parses");
        let exp = pe.exports().unwrap().unwrap();
        assert_eq!(
            exp.exports[0].target,
            ExportTarget::Forwarder("NTDLL.RtlAllocateHeap".to_string())
        );
        let relocs = pe.relocations().unwrap();
        assert_eq!(
            relocs,
            vec![BaseRelocation {
                rva: 0x1004,
                kind: RelocType::Dir64
            }]
        );
        let funcs = pe.runtime_functions().unwrap();
        assert_eq!(funcs.len(), 1);
        let rf = lookup_runtime_function(&funcs, 0x1005).unwrap();
        let ui = parse_unwind_info(&pe, rf.unwind_info_address).unwrap();
        assert_eq!(ui.exception_handler_rva, Some(0x1000));
        assert_eq!(
            ui.ops,
            vec![
                UnwindOp::AllocSmall {
                    prolog_off: 4,
                    size: 32
                },
                UnwindOp::PushNonvol {
                    prolog_off: 1,
                    reg: 3
                }
            ]
        );
    }

    #[test]
    fn arm64_machine_and_ordinal_delay_tls_parsing() {
        let mut img = build_stub_pe("arm64.dll", 0x1_8000_0000, &["ArmFn"]);
        let coff = 0x40 + 4;
        let opt = coff + 20;
        let sec1 = opt + 240 + 40;
        // Switch machine to ARM64 (0xAA64)
        put_u16(&mut img, coff, 0xAA64);
        // Expand .rdata virtual_size so synthetic tables fit
        put_u32(&mut img, sec1 + 8, 0x200);

        let rdata_off = 0x400usize;
        let rdata_rva = 0x2000u32;

        // Place a 40-byte TLS directory at rdata + 0x140 (RVA 0x2140)
        let tls_off = rdata_off + 0x140;
        let cb_va = 0x0000_0001_8000_1000u64;
        img[tls_off + 24..tls_off + 32].copy_from_slice(&cb_va.to_le_bytes());
        put_u32(&mut img, opt + 112 + 9 * 8, rdata_rva + 0x140);
        put_u32(&mut img, opt + 112 + 9 * 8 + 4, 40);

        // Place a single ImportDescriptor + ordinal thunk + null terminator at rdata + 0x170
        // RVA 0x2170: descriptor (20 bytes) + null descriptor (20 bytes)
        // RVA 0x2198: ILT/IAT [ordinal 42 | (1<<63), 0]
        let imp_off = rdata_off + 0x170;
        let dll_rva = rdata_rva + 0x1A8;
        img[rdata_off + 0x1A8..rdata_off + 0x1B4].copy_from_slice(b"helper.dll\0\0");
        put_u32(&mut img, imp_off, rdata_rva + 0x198); // OriginalFirstThunk
        put_u32(&mut img, imp_off + 12, dll_rva); // Name
        put_u32(&mut img, imp_off + 16, rdata_rva + 0x198); // FirstThunk
        let ord_val: u64 = (1u64 << 63) | 0x002A;
        img[rdata_off + 0x198..rdata_off + 0x1A0].copy_from_slice(&ord_val.to_le_bytes());
        put_u32(&mut img, opt + 112 + 8, rdata_rva + 0x170);
        put_u32(&mut img, opt + 112 + 12, 40);

        let pe = PeImage::parse(&img).expect("ARM64 PE parses");
        assert_eq!(pe.coff.machine, Machine::Arm64);
        let tls = pe.tls_directory().unwrap().expect("TLS present");
        assert_eq!(tls.address_of_callbacks, cb_va);
        let imports = pe.imports().unwrap();
        assert_eq!(imports.len(), 1);
        assert_eq!(imports[0].dll_name, "helper.dll");
        assert_eq!(imports[0].entries[0].symbol, ImportSymbol::Ordinal(42));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn pe_error_display_and_unwind_all_ops_and_delay_imports() {
        let errs = [
            PeError::Truncated { context: "x" },
            PeError::InvalidDosSignature,
            PeError::InvalidPeOffset(12),
            PeError::InvalidPeSignature,
            PeError::UnsupportedMachine(0x1234),
            PeError::UnsupportedPe32,
            PeError::InvalidOptionalMagic(0x9999),
            PeError::InvalidOptionalHeaderSize(10),
            PeError::InvalidSizeOfHeaders(0),
            PeError::InvalidSizeOfImage(0),
            PeError::InvalidAlignment {
                section: 0,
                file: 0,
            },
            PeError::InvalidEntryPoint(0x1234),
            PeError::InvalidSectionBounds {
                index: 0,
                reason: "bad",
            },
            PeError::WritableExecutableSection {
                index: 0,
                name: ".wx".into(),
            },
            PeError::AddressOverflow,
            PeError::UnmappedRva(0x9999),
            PeError::InvalidStringTable { rva: 0x10 },
            PeError::InvalidRelocation {
                offset: 0,
                reason: "bad",
            },
            PeError::InvalidImportTable { reason: "bad" },
            PeError::InvalidExportTable { reason: "bad" },
            PeError::InvalidDelayImportTable { reason: "bad" },
            PeError::InvalidTlsDirectory { reason: "bad" },
            PeError::InvalidUnwindInfo {
                rva: 0x10,
                reason: "bad",
            },
        ];
        for e in &errs {
            assert_ne!(e.to_string(), "");
        }
        assert_eq!(RelocType::from_raw(0), RelocType::Absolute);
        assert_eq!(RelocType::from_raw(1), RelocType::High);
        assert_eq!(RelocType::from_raw(2), RelocType::Low);
        assert_eq!(RelocType::from_raw(3), RelocType::HighLow);
        assert_eq!(RelocType::from_raw(5), RelocType::ArmMov32);
        assert_eq!(RelocType::from_raw(10), RelocType::Dir64);
        assert_eq!(RelocType::from_raw(9), RelocType::Other(9));

        // Build a synthetic image with chained UNWIND_INFO, all unwind opcodes, scope table, and delay imports.
        let mut img = build_stub_pe("all.dll", 0x1_8000_0000, &["ExpA"]);
        let opt = 0x40 + 4 + 20;
        let sec1 = opt + 240 + 40;
        put_u32(&mut img, sec1 + 8, 0x200);
        let rdata_off = 0x400usize;
        let rdata_rva = 0x2000u32;

        // Delay import descriptor at rdata + 0x100 (RVA 0x2100) + null terminator (64 bytes)
        let d_off = rdata_off + 0x100;
        put_u32(&mut img, d_off, 1); // attrs = RVA-based
        put_u32(&mut img, d_off + 4, rdata_rva + 0x148); // dll_name
        put_u32(&mut img, d_off + 8, rdata_rva + 0x140); // mod_handle
        put_u32(&mut img, d_off + 12, rdata_rva + 0x158); // iat
        put_u32(&mut img, d_off + 16, rdata_rva + 0x158); // int
        img[rdata_off + 0x148..rdata_off + 0x152].copy_from_slice(b"delay.dll\0");
        let ord_val: u64 = (1u64 << 63) | 7;
        img[rdata_off + 0x158..rdata_off + 0x160].copy_from_slice(&ord_val.to_le_bytes());
        put_u32(&mut img, opt + 112 + 13 * 8, rdata_rva + 0x100);
        put_u32(&mut img, opt + 112 + 13 * 8 + 4, 64);

        // UNWIND_INFO with chained info + all op codes at rdata + 0x170 (RVA 0x2170)
        // Codes:
        //  0: PUSH_NONVOL (1 slot)
        //  1: ALLOC_LARGE info=0 (2 slots)
        //  3: ALLOC_LARGE info=1 (3 slots)
        //  6: SET_FPREG (1 slot)
        //  7: SAVE_NONVOL (2 slots)
        //  9: SAVE_NONVOL_FAR (3 slots)
        // 12: EPILOG (1 slot)
        // 13: SAVE_XMM128 (2 slots)
        // 15: SAVE_XMM128_FAR (3 slots)
        // 18: PUSH_MACHFRAME (1 slot)
        // Total = 19 codes (38 bytes, padded to 40 bytes) + 12 bytes chained RUNTIME_FUNCTION
        let u_off = rdata_off + 0x170;
        img[u_off] = 2 | (UNW_FLAG_CHAININFO << 3);
        img[u_off + 1] = 20;
        img[u_off + 2] = 19;
        img[u_off + 3] = (2 << 4) | 5;
        let c = u_off + 4;
        img[c] = 1;
        img[c + 1] = 3 << 4; // PUSH_NONVOL
        img[c + 2] = 2;
        img[c + 3] = 1; // ALLOC_LARGE (0)
        put_u16(&mut img, c + 4, 16);
        img[c + 6] = 3;
        img[c + 7] = (1 << 4) | 1; // ALLOC_LARGE (1)
        put_u32(&mut img, c + 8, 0x2_0000);
        img[c + 12] = 4;
        img[c + 13] = 3; // SET_FPREG
        img[c + 14] = 5;
        img[c + 15] = (6 << 4) | 4; // SAVE_NONVOL
        put_u16(&mut img, c + 16, 4);
        img[c + 18] = 6;
        img[c + 19] = (7 << 4) | 5; // SAVE_NONVOL_FAR
        put_u32(&mut img, c + 20, 0x100);
        img[c + 24] = 7;
        img[c + 25] = 6; // EPILOG
        img[c + 26] = 8;
        img[c + 27] = (1 << 4) | 8; // SAVE_XMM128
        put_u16(&mut img, c + 28, 2);
        img[c + 30] = 9;
        img[c + 31] = (2 << 4) | 9; // SAVE_XMM128_FAR
        put_u32(&mut img, c + 32, 0x200);
        img[c + 36] = 10;
        img[c + 37] = (1 << 4) | 0x0A; // PUSH_MACHFRAME
        put_u32(&mut img, u_off + 4 + 40, 0x1000); // chained begin
        put_u32(&mut img, u_off + 4 + 44, 0x1020); // chained end
        put_u32(&mut img, u_off + 4 + 48, rdata_rva + 0x170); // chained unwind

        // Scope table at rdata + 0x1C0 (RVA 0x21C0): 1 entry
        let s_off = rdata_off + 0x1C0;
        put_u32(&mut img, s_off, 1);
        put_u32(&mut img, s_off + 4, 0x1000);
        put_u32(&mut img, s_off + 8, 0x1010);
        put_u32(&mut img, s_off + 12, 1);
        put_u32(&mut img, s_off + 16, 0x1014);

        let pe = PeImage::parse(&img).expect("all.dll parses");
        assert_eq!(pe.rva_to_offset(0x10).unwrap(), 0x10);
        assert!(pe.rva_to_offset(0x9000).is_err());
        let d_imp = pe.delay_imports().unwrap();
        assert_eq!(d_imp.len(), 1);
        assert_eq!(d_imp[0].dll_name, "delay.dll");

        let ui = parse_unwind_info(&pe, rdata_rva + 0x170).unwrap();
        assert_eq!(ui.ops.len(), 10);
        assert!(ui.chained_function.is_some());

        let scopes = parse_scope_table(&pe, rdata_rva + 0x1C0).unwrap();
        assert_eq!(scopes.len(), 1);
        assert_eq!(scopes[0].jump_target, 0x1014);
    }
}
