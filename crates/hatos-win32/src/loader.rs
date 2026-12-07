#![allow(unsafe_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use hatos_pe::{
    DataDirectoryIndex, ExportTarget, ImportSymbol, Machine, PeError, PeImage, RelocType,
    build_stub_pe,
};

use crate::api::{builtin_dll_specs, canonical_dll_name, resolve_builtin};
use crate::platform::{Platform, ProtFlags};
use crate::runtime::{LoadedModule, rt};
use crate::seh::register_function_table;
use crate::teb::{GsGuard, ProcessEnvBlock, init_fp_env};
use crate::trampoline::{call_dll_main, call_exe_entry, call_tls_callback};

/// Errors during PE loading or execution.
#[derive(Debug)]
pub enum LoadError {
    Io(std::io::Error),
    Pe(PeError),
    UnsupportedArch(&'static str),
    UnresolvedImport { dll: String, symbol: String },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Pe(e) => write!(f, "PE validation error: {e}"),
            Self::UnsupportedArch(msg) => write!(f, "unsupported architecture: {msg}"),
            Self::UnresolvedImport { dll, symbol } => {
                write!(f, "unresolved import: {dll}!{symbol}")
            }
        }
    }
}

impl std::error::Error for LoadError {}

impl From<std::io::Error> for LoadError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<PeError> for LoadError {
    fn from(value: PeError) -> Self {
        Self::Pe(value)
    }
}

/// Register all builtin native-thunk DLLs with synthetic read-only PE32+ headers.
///
/// # Errors
/// Returns [`LoadError`] if memory mapping or protection fails.
pub fn register_builtin_modules(
    plat: &dyn Platform,
    env: &mut ProcessEnvBlock,
) -> Result<(), LoadError> {
    let mut mods = rt().modules.lock().expect("modules lock");
    if !mods.is_empty() {
        return Ok(());
    }
    for (dll_name, exports, pref_base) in builtin_dll_specs() {
        let stub_bytes = build_stub_pe(dll_name, pref_base, exports);
        let mapped_len = align_up(stub_bytes.len(), 0x1000);
        let base = plat
            .mmap(Some(pref_base), mapped_len, true)
            .or_else(|_| plat.mmap(None, mapped_len, false))?;
        // SAFETY: `base` is an RW-mapped allocation of `mapped_len >= stub_bytes.len()`.
        unsafe {
            core::ptr::copy_nonoverlapping(stub_bytes.as_ptr(), base as *mut u8, stub_bytes.len());
        }
        plat.mprotect(base, mapped_len, ProtFlags::R)?;

        let mut exports_by_name = HashMap::new();
        for &sym in exports {
            if let Some(addr) = resolve_builtin(dll_name, sym) {
                exports_by_name.insert(sym.to_string(), addr);
            }
        }
        let pe = PeImage::parse(&stub_bytes)?;
        env.add_ldr_module(
            base,
            base + u64::from(pe.optional.address_of_entry_point),
            pe.optional.size_of_image,
            dll_name,
            dll_name,
        );
        mods.push(LoadedModule {
            name: dll_name.to_string(),
            base_addr: base,
            size_of_image: pe.optional.size_of_image,
            entry_point: 0,
            is_builtin: true,
            exports_by_name,
            exports_by_ord: HashMap::new(),
        });
    }
    Ok(())
}

/// Load a PE64 image from disk (either `.exe` or `.dll`) and its transitive PE DLL dependencies.
///
/// # Errors
/// Returns [`LoadError`] on I/O, PE validation, relocation, import resolution, or `mprotect` failure.
pub fn load_pe_path(
    plat: &dyn Platform,
    env: &mut ProcessEnvBlock,
    path: &Path,
    search_dirs: &[PathBuf],
    force_relocate: bool,
) -> Result<LoadedModule, LoadError> {
    let file_name = path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or("module.exe")
        .to_string();

    if let Some(existing) = find_loaded_module(&file_name) {
        return Ok(existing);
    }

    let bytes = std::fs::read(path)?;
    load_pe_bytes(plat, env, &file_name, &bytes, search_dirs, force_relocate)
}

/// Load a PE64 image from raw bytes into guest memory, apply relocations, resolve imports,
/// enforce section protections, register `.pdata`, and invoke TLS/DllMain if it is a DLL.
///
/// # Errors
/// Returns [`LoadError`] if validation, mapping, imports, or protections fail.
pub fn load_pe_bytes(
    plat: &dyn Platform,
    env: &mut ProcessEnvBlock,
    module_name: &str,
    bytes: &[u8],
    search_dirs: &[PathBuf],
    force_relocate: bool,
) -> Result<LoadedModule, LoadError> {
    let pe = PeImage::parse(bytes)?;
    if pe.coff.machine != Machine::Amd64 {
        return Err(LoadError::UnsupportedArch(
            "only x86-64 (AMD64) PE images can be executed on this host",
        ));
    }

    let img_size = align_up(
        usize::try_from(pe.optional.size_of_image).unwrap_or(0x1000),
        0x1000,
    );
    let base = if force_relocate {
        plat.mmap(None, img_size, false)?
    } else {
        plat.mmap(Some(pe.optional.image_base), img_size, true)
            .or_else(|_| plat.mmap(None, img_size, false))?
    };

    // Copy headers
    let hdr_len = usize::try_from(pe.optional.size_of_headers).unwrap_or(0);
    // SAFETY: `hdr_len <= bytes.len()` and `hdr_len <= img_size` validated by `PeImage::parse`.
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), base as *mut u8, hdr_len);
    }

    // Copy sections
    for sec in &pe.sections {
        if sec.size_of_raw_data == 0 {
            continue;
        }
        let raw_off = usize::try_from(sec.pointer_to_raw_data).unwrap_or(0);
        let raw_sz = usize::try_from(sec.size_of_raw_data).unwrap_or(0);
        let copy_sz = raw_sz.min(usize::try_from(sec.mapped_size()).unwrap_or(raw_sz));
        let dst_off = usize::try_from(sec.virtual_address).unwrap_or(0);
        // SAFETY: `PeImage::parse` validated section raw and virtual bounds.
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr().add(raw_off),
                (base as *mut u8).add(dst_off),
                copy_sz,
            );
        }
    }

    // Apply base relocations if mapped away from preferred ImageBase
    let delta = i128::from(base) - i128::from(pe.optional.image_base);
    apply_relocations(&pe, base, delta)?;

    // Resolve standard imports + delay-load imports
    for desc in pe.imports()? {
        resolve_import_descriptor(plat, env, base, &desc.dll_name, &desc.entries, search_dirs)?;
    }
    for ddesc in pe.delay_imports()? {
        resolve_import_descriptor(
            plat,
            env,
            base,
            &ddesc.dll_name,
            &ddesc.entries,
            search_dirs,
        )?;
    }

    // Apply per-section memory protections (check mprotect return value!)
    apply_section_protections(plat, base, &pe)?;

    // Register .pdata for SEH
    let pdata_dir = pe.data_directory(DataDirectoryIndex::Exception);
    register_function_table(
        base,
        pe.optional.size_of_image,
        pdata_dir.virtual_address,
        pdata_dir.size,
    );

    // Collect exports
    let (exports_by_name, exports_by_ord) = collect_exports(&pe, plat, env, base, search_dirs)?;

    let entry_point = if pe.optional.address_of_entry_point != 0 {
        base + u64::from(pe.optional.address_of_entry_point)
    } else {
        0
    };

    env.add_ldr_module(
        base,
        entry_point,
        pe.optional.size_of_image,
        module_name,
        module_name,
    );

    let loaded = LoadedModule {
        name: module_name.to_string(),
        base_addr: base,
        size_of_image: pe.optional.size_of_image,
        entry_point,
        is_builtin: false,
        exports_by_name,
        exports_by_ord,
    };

    {
        let mut mods = rt().modules.lock().expect("modules lock");
        if pe.coff.is_dll() {
            mods.push(loaded.clone());
        } else {
            // Put primary exe at index 0 so GetModuleHandleA(NULL) returns it.
            mods.insert(0, loaded.clone());
            env.set_image_base(base);
        }
    }

    // Run TLS callbacks (DLL_PROCESS_ATTACH = 1)
    if let Some(tls) = pe.tls_directory()?
        && tls.address_of_callbacks != 0
    {
        let cb_table_va = if delta != 0 {
            (i128::from(tls.address_of_callbacks) + delta) as u64
        } else {
            tls.address_of_callbacks
        };
        run_tls_callbacks(cb_table_va, base, 1, 0);
    }

    // If DLL, invoke DllMain(base, DLL_PROCESS_ATTACH = 1, 1)
    if pe.coff.is_dll() && entry_point != 0 {
        // SAFETY: `entry_point` is validated executable DllMain.
        let _ = unsafe { call_dll_main(entry_point, base, 1, 1) };
    }

    Ok(loaded)
}

/// Run a loaded primary PE64 executable with `GS` pointing at `env.teb_addr`.
///
/// # Errors
/// Returns [`LoadError`] if `GS` setup fails.
pub fn execute_loaded_exe(
    plat: &dyn Platform,
    env: &ProcessEnvBlock,
    exe: &LoadedModule,
) -> Result<u32, LoadError> {
    *rt().teb_addr.lock().expect("teb_addr") = env.teb_addr;
    let _gs = GsGuard::enter(plat, env.teb_addr)?;
    init_fp_env();
    // SAFETY: `exe.entry_point` is validated executable entry point and `GS` is set.
    let exit_code = unsafe { call_exe_entry(exe.entry_point) };

    // Notify loaded DLLs of DLL_PROCESS_DETACH (0) with lpReserved = 1
    let dll_entries: Vec<(u64, u64)> = {
        let mods = rt().modules.lock().expect("modules lock");
        mods.iter()
            .filter(|m| !m.is_builtin && m.base_addr != exe.base_addr && m.entry_point != 0)
            .map(|m| (m.entry_point, m.base_addr))
            .collect()
    };
    for (ep, base) in dll_entries.into_iter().rev() {
        // SAFETY: Valid mapped DllMain.
        let _ = unsafe { call_dll_main(ep, base, 0, 1) };
    }

    Ok(exit_code)
}

fn resolve_import_descriptor(
    plat: &dyn Platform,
    env: &mut ProcessEnvBlock,
    image_base: u64,
    dll_name: &str,
    entries: &[hatos_pe::ImportEntry],
    search_dirs: &[PathBuf],
) -> Result<(), LoadError> {
    let canon = canonical_dll_name(dll_name);
    let mut disk_dll: Option<LoadedModule> = find_loaded_module(&canon);
    if disk_dll.is_none()
        && let Some(path) = locate_dll_on_disk(dll_name, search_dirs)
    {
        disk_dll = Some(load_pe_path(plat, env, &path, search_dirs, false)?);
    }

    for entry in entries {
        let resolved = match &entry.symbol {
            ImportSymbol::Name { name, .. } => {
                if let Some(ref m) = disk_dll
                    && let Some(&addr) = m.exports_by_name.get(name)
                {
                    addr
                } else if let Some(addr) = resolve_builtin(&canon, name) {
                    addr
                } else {
                    return Err(LoadError::UnresolvedImport {
                        dll: dll_name.to_string(),
                        symbol: name.clone(),
                    });
                }
            }
            ImportSymbol::Ordinal(ord) => {
                if let Some(ref m) = disk_dll
                    && let Some(&addr) = m.exports_by_ord.get(&u32::from(*ord))
                {
                    addr
                } else {
                    return Err(LoadError::UnresolvedImport {
                        dll: dll_name.to_string(),
                        symbol: format!("#{ord}"),
                    });
                }
            }
        };

        let iat_slot = (image_base + u64::from(entry.iat_rva)) as *mut u64;
        // SAFETY: `iat_rva` is validated within `SizeOfImage` by `PeImage::parse`.
        unsafe {
            iat_slot.write_unaligned(resolved);
        }
    }
    Ok(())
}

fn resolve_forwarder(
    plat: &dyn Platform,
    env: &mut ProcessEnvBlock,
    fwd: &str,
    search_dirs: &[PathBuf],
) -> Option<u64> {
    let (dll_stem, sym) = fwd.split_once('.')?;
    let dll_name = if dll_stem.to_ascii_lowercase().ends_with(".dll") {
        dll_stem.to_string()
    } else {
        format!("{dll_stem}.dll")
    };
    let canon = canonical_dll_name(&dll_name);
    if let Some(addr) = resolve_builtin(&canon, sym) {
        return Some(addr);
    }
    if let Some(m) = find_loaded_module(&canon) {
        return m.exports_by_name.get(sym).copied();
    }
    if let Some(path) = locate_dll_on_disk(&dll_name, search_dirs)
        && let Ok(m) = load_pe_path(plat, env, &path, search_dirs, false)
    {
        return m.exports_by_name.get(sym).copied();
    }
    None
}

fn apply_section_protections(
    plat: &dyn Platform,
    base: u64,
    pe: &PeImage<'_>,
) -> Result<(), LoadError> {
    // Protect headers read-only
    let hdr_pages = align_up(
        usize::try_from(pe.optional.size_of_headers).unwrap_or(0x1000),
        0x1000,
    );
    plat.mprotect(base, hdr_pages, ProtFlags::R)?;

    if pe.optional.section_alignment >= 0x1000 {
        for sec in &pe.sections {
            let va = u64::from(sec.virtual_address);
            let len = align_up(usize::try_from(sec.mapped_size()).unwrap_or(0), 0x1000);
            if len == 0 {
                continue;
            }
            let prot = ProtFlags {
                read: sec.is_readable() || sec.is_executable() || sec.is_writable(),
                write: sec.is_writable(),
                exec: sec.is_executable(),
            };
            plat.mprotect(base + va, len, prot)?;
        }
    } else {
        // Low SectionAlignment (< 0x1000): aggregate per-4K-page permissions without W+X.
        let total_pages = align_up(
            usize::try_from(pe.optional.size_of_image).unwrap_or(0x1000),
            0x1000,
        ) / 0x1000;
        for page_idx in 1..total_pages {
            let page_start = u32::try_from(page_idx * 0x1000).unwrap_or(0);
            let page_end = page_start + 0x1000;
            let mut any_exec = false;
            let mut any_write = false;
            for sec in &pe.sections {
                let s_start = sec.virtual_address;
                let s_end = s_start.saturating_add(sec.mapped_size());
                if s_start < page_end && s_end > page_start {
                    any_exec |= sec.is_executable();
                    any_write |= sec.is_writable();
                }
            }
            let prot = if any_exec && !any_write {
                ProtFlags::RX
            } else if any_write && !any_exec {
                ProtFlags::RW
            } else {
                ProtFlags::R
            };
            plat.mprotect(base + u64::from(page_start), 0x1000, prot)?;
        }
    }
    Ok(())
}

fn run_tls_callbacks(table_va: u64, image_base: u64, reason: u32, reserved: u64) {
    let mut ptr = table_va as *const u64;
    for _ in 0..64 {
        // SAFETY: `table_va` points to a NUL-terminated array of TLS callback VAs.
        let cb = unsafe { ptr.read_unaligned() };
        if cb == 0 {
            break;
        }
        // SAFETY: Non-null TLS callback function pointer.
        unsafe {
            call_tls_callback(cb, image_base, reason, reserved);
            ptr = ptr.add(1);
        }
    }
}

fn find_loaded_module(name: &str) -> Option<LoadedModule> {
    let mods = rt().modules.lock().expect("modules lock");
    mods.iter()
        .find(|m| m.name.eq_ignore_ascii_case(name))
        .cloned()
}

fn locate_dll_on_disk(dll_name: &str, search_dirs: &[PathBuf]) -> Option<PathBuf> {
    let base = dll_name.rsplit(['/', '\\']).next().unwrap_or(dll_name);
    for dir in search_dirs {
        let exact = dir.join(base);
        if exact.is_file() {
            return Some(exact);
        }
        let lower = dir.join(base.to_ascii_lowercase());
        if lower.is_file() {
            return Some(lower);
        }
    }
    None
}

const fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

fn apply_relocations(pe: &PeImage<'_>, base: u64, delta: i128) -> Result<(), LoadError> {
    if delta == 0 {
        return Ok(());
    }
    for reloc in pe.relocations()? {
        let slot_addr = base + u64::from(reloc.rva);
        match reloc.kind {
            RelocType::Dir64 => {
                // SAFETY: `reloc.rva < SizeOfImage` validated by `PeImage::parse`.
                unsafe {
                    let p = slot_addr as *mut u64;
                    let old = i128::from(p.read_unaligned());
                    p.write_unaligned((old + delta) as u64);
                }
            }
            RelocType::HighLow => {
                // SAFETY: `reloc.rva < SizeOfImage` validated by `PeImage::parse`.
                unsafe {
                    let p = slot_addr as *mut u32;
                    let old = i128::from(p.read_unaligned());
                    p.write_unaligned((old + delta) as u32);
                }
            }
            RelocType::Absolute
            | RelocType::High
            | RelocType::Low
            | RelocType::ArmMov32
            | RelocType::Other(_) => {}
        }
    }
    Ok(())
}

type ExportMaps = (HashMap<String, u64>, HashMap<u32, u64>);

fn collect_exports(
    pe: &PeImage<'_>,
    plat: &dyn Platform,
    env: &mut ProcessEnvBlock,
    base: u64,
    search_dirs: &[PathBuf],
) -> Result<ExportMaps, LoadError> {
    let mut exports_by_name = HashMap::new();
    let mut exports_by_ord = HashMap::new();
    if let Some(exp_dir) = pe.exports()? {
        for sym in exp_dir.exports {
            let resolved_va = match sym.target {
                ExportTarget::Rva(rva) => base + u64::from(rva),
                ExportTarget::Forwarder(fwd) => {
                    resolve_forwarder(plat, env, &fwd, search_dirs).unwrap_or(0)
                }
            };
            if resolved_va != 0 {
                exports_by_ord.insert(sym.ordinal, resolved_va);
                if let Some(name) = sym.name {
                    exports_by_name.insert(name, resolved_va);
                }
            }
        }
    }
    Ok((exports_by_name, exports_by_ord))
}
