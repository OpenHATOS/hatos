//! Validated framebuffer geometry from UEFI before boot services exit.
#![expect(
    unsafe_code,
    reason = "UEFI graphics protocol pointers and framebuffer page tables"
)]

use core::{arch::asm, ptr};
use kernel_core::gop::{ModeCandidate, ModePolicy, ModeSelector, is_supported_xrgb8888};

#[repr(C)]
struct Guid {
    time_low: u32,
    time_mid: u16,
    time_high: u16,
    rest: [u8; 8],
}

static GOP_GUID: Guid = Guid {
    time_low: 0x9042_a9de,
    time_mid: 0x23dc,
    time_high: 0x4a38,
    rest: [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a],
};

#[repr(C)]
struct Protocol {
    query_mode: usize,
    set_mode: usize,
    blt: usize,
    mode: *const Mode,
}

#[repr(C)]
struct Mode {
    available: u32,
    current: u32,
    info: *const ModeInfo,
    info_size: usize,
    framebuffer_base: u64,
    framebuffer_size: usize,
}

#[repr(C)]
struct ModeInfo {
    version: u32,
    width: u32,
    height: u32,
    format: u32,
    masks: [u32; 4],
    pixels_per_scanline: u32,
}

#[derive(Clone, Copy)]
pub(super) struct Framebuffer {
    pub base: u64,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub length: u32,
}

pub(super) fn discover(system_table: *const usize, policy: ModePolicy) -> Option<Framebuffer> {
    type LocateProtocol =
        unsafe extern "efiapi" fn(*const Guid, *const u8, *mut *const Protocol) -> usize;
    type FreePool = unsafe extern "efiapi" fn(*const u8) -> usize;
    type QueryMode =
        unsafe extern "efiapi" fn(*const Protocol, u32, *mut usize, *mut *const ModeInfo) -> usize;
    type SetMode = unsafe extern "efiapi" fn(*const Protocol, u32) -> usize;

    let mut gop = ptr::null();
    // SAFETY: The caller supplies the live EFI system table. FreePool is slot 6
    // (index 9) and LocateProtocol is slot 37 (index 40) after the 24-byte header.
    let (free_pool, gop_ref) = unsafe {
        let boot_services = system_table.add(12).read() as *const usize;
        let free_pool = core::mem::transmute::<usize, FreePool>(boot_services.add(9).read());
        let locate = core::mem::transmute::<usize, LocateProtocol>(boot_services.add(40).read());
        if locate(&raw const GOP_GUID, ptr::null(), &raw mut gop) != 0 {
            return None;
        }
        (free_pool, gop.as_ref()?)
    };
    // SAFETY: `gop_ref` is the live protocol that boot services returned, and its mode table is
    // read before ExitBootServices.
    let mode = unsafe { gop_ref.mode.as_ref()? };
    let previous = mode.current;

    if policy != ModePolicy::Firmware {
        // SAFETY: `gop_ref` points to a live EFI_GRAPHICS_OUTPUT_PROTOCOL.
        let (query_mode, set_mode) = unsafe {
            (
                core::mem::transmute::<usize, QueryMode>(gop_ref.query_mode),
                core::mem::transmute::<usize, SetMode>(gop_ref.set_mode),
            )
        };
        let mut selector = ModeSelector::new(policy);
        for index in 0..mode.available {
            let mut info_size = 0;
            let mut info_ptr = ptr::null();
            // SAFETY: `info_size` and `info_ptr` are valid writable outputs.
            let status = unsafe { query_mode(gop, index, &raw mut info_size, &raw mut info_ptr) };
            if !info_ptr.is_null() {
                if status == 0 && info_size >= size_of::<ModeInfo>() {
                    // SAFETY: `query_mode` succeeded and reported at least `ModeInfo` bytes.
                    let info = unsafe { &*info_ptr };
                    selector.consider(ModeCandidate {
                        index,
                        width: info.width,
                        height: info.height,
                        pixels_per_scanline: info.pixels_per_scanline,
                        format: info.format,
                        masks: info.masks,
                    });
                }
                // SAFETY: `QueryMode` allocated `info_ptr` from the EFI boot pool.
                let _ = unsafe { free_pool(info_ptr.cast::<u8>()) };
            }
        }
        if let Some(target) = selector.finish() {
            super::serial("HATOS x86 GOP: modes=");
            super::serial_hex(u64::from(mode.available));
            super::serial(" selected=");
            super::serial_hex(u64::from(target));
            super::serial("\r\n");
            if target != previous {
                // SAFETY: `target` is a valid mode index reported by `QueryMode`.
                if unsafe { set_mode(gop, target) } == 0
                    && let Some(fb) = validate_current(gop_ref)
                {
                    return Some(fb);
                }
                // SAFETY: Restore the original firmware mode if the selected one failed.
                let _ = unsafe { set_mode(gop, previous) };
            }
        }
    }

    validate_current(gop_ref)
}

fn validate_current(gop_ref: &Protocol) -> Option<Framebuffer> {
    // SAFETY: `gop_ref` points to a live EFI_GRAPHICS_OUTPUT_PROTOCOL.
    let (mode, info) = unsafe {
        let mode = gop_ref.mode.as_ref()?;
        if mode.info_size < size_of::<ModeInfo>() {
            return None;
        }
        (mode, mode.info.as_ref()?)
    };
    let candidate = ModeCandidate {
        index: mode.current,
        width: info.width,
        height: info.height,
        pixels_per_scanline: info.pixels_per_scanline,
        format: info.format,
        masks: info.masks,
    };
    if !is_supported_xrgb8888(candidate) {
        return None;
    }
    let pitch = info.pixels_per_scanline.checked_mul(4)?;
    let length = pitch.checked_mul(info.height)?;
    if usize::try_from(length).ok()? > mode.framebuffer_size
        || mode.framebuffer_base == 0
        || !mode.framebuffer_base.is_multiple_of(4096)
        || mode.framebuffer_base.checked_add(u64::from(length))? > super::vm::IDENTITY_END as u64
    {
        return None;
    }
    Some(Framebuffer {
        base: mode.framebuffer_base,
        width: info.width,
        height: info.height,
        pitch,
        length,
    })
}

impl Framebuffer {
    pub(super) fn fixed(self) -> [u8; 80] {
        let mut bytes = [0; 80];
        bytes[..9].copy_from_slice(b"UEFI GOP\0");
        bytes[16..24].copy_from_slice(&self.base.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.length.to_le_bytes());
        bytes[36..40].copy_from_slice(&2_u32.to_le_bytes()); // FB_VISUAL_TRUECOLOR
        bytes[48..52].copy_from_slice(&self.pitch.to_le_bytes());
        bytes
    }

    pub(super) fn variable(self) -> [u32; 42] {
        let mut fields = [0; 42];
        fields[..4].copy_from_slice(&[self.width, self.height, self.width, self.height]);
        fields[6] = 32;
        fields[8..20].copy_from_slice(&[16, 8, 0, 8, 8, 0, 0, 8, 0, 24, 0, 0]);
        fields
    }
}

/// Start of the framebuffer aperture: the first address after the user window (ADR 0005).
pub(super) const USER_FB_BASE: usize = super::vm::USER_END;
const PAGE_BYTES: usize = 4096;
const TABLES: usize = if cfg!(feature = "x86-desktop-memory") {
    64
} else {
    32
};
const PAGES_PER_TABLE: usize = 512;

#[repr(C, align(4096))]
struct FbPages([u64; TABLES * PAGES_PER_TABLE]);

static mut FB_PAGES: FbPages = FbPages([0; TABLES * PAGES_PER_TABLE]);
pub(super) const APERTURE_BYTES: usize = TABLES * PAGES_PER_TABLE * PAGE_BYTES;

#[derive(Clone)]
pub(super) enum Backing {
    Mmio(u64),
    Drm(alloc::rc::Rc<super::drm::Buffer>),
    Memfd(alloc::rc::Rc<super::memfd::Lease>),
}

#[derive(Clone)]
pub(super) struct Mapping {
    pub offset: usize,
    pub length: usize,
    pub writable: bool,
    pub backing: Backing,
}

impl Mapping {
    pub(super) fn base(&self) -> u64 {
        let base = match &self.backing {
            Backing::Mmio(base) => *base,
            Backing::Drm(buffer) => buffer.as_ptr() as u64,
            Backing::Memfd(lease) => lease.base(),
        };
        base + self.offset as u64
    }

    pub(super) fn is_mmio(&self) -> bool {
        matches!(self.backing, Backing::Mmio(_))
    }
}

/// The page directory of the framebuffer aperture. Every process's PDPT links to it, so the
/// aperture has one set of tables for all of them.
#[repr(C, align(4096))]
struct ApertureDirectory([u64; PAGES_PER_TABLE]);

static mut APERTURE_DIRECTORY: ApertureDirectory = ApertureDirectory([0; PAGES_PER_TABLE]);

/// Points the aperture directory at the aperture's page tables.
///
/// # Safety
/// Called once at boot, before any address space is created.
pub(super) unsafe fn init_pages() {
    let pages = (&raw mut FB_PAGES).cast::<u64>();
    if pages.addr() + size_of::<FbPages>() > super::vm::IDENTITY_END {
        super::fail("framebuffer page tables above the identity map");
    }
    let directory = (&raw mut APERTURE_DIRECTORY).cast::<u64>();
    // SAFETY: Boot is single-threaded, and the directory is a static that nothing else writes.
    unsafe {
        for table in 0..TABLES {
            directory
                .add(table)
                .write(pages.add(table * PAGES_PER_TABLE) as u64 | 7);
        }
    }
}

/// Physical address of the aperture's page directory, linked into each new PDPT.
pub(super) fn aperture_directory() -> u64 {
    (&raw const APERTURE_DIRECTORY).addr() as u64
}

pub(super) fn set_mapping(offset: usize, length: usize, mapping: Option<&Mapping>) {
    // SAFETY: Every rewritten page is invalidated before returning to the caller.
    unsafe {
        write_mapping(offset, length, mapping);
        for page in (offset..offset + length).step_by(PAGE_BYTES) {
            asm!("invlpg [{}]", in(reg) USER_FB_BASE + page, options(nostack, preserves_flags));
        }
    }
}

/// The caller must invalidate the rewritten translations before using them.
pub(super) unsafe fn write_mapping(offset: usize, length: usize, mapping: Option<&Mapping>) {
    assert!(offset + length <= APERTURE_BYTES);
    let entries = (&raw mut FB_PAGES).cast::<u64>();
    // SAFETY: The caller reserves this page-aligned range and only the
    // dispatcher on this CPU updates these page-table entries.
    unsafe {
        for relative in (0..length).step_by(PAGE_BYTES) {
            let value = if let Some(map) = mapping {
                // Match the identity map's PAT entry for the same physical
                // framebuffer. DRM buffer storage is ordinary RAM.
                let cache = if !map.is_mmio() {
                    0
                } else if cfg!(feature = "x86-hardware") {
                    0x08
                } else {
                    0x18
                };
                let flags = (1 << 63) | cache | 5 | (u64::from(map.writable) * 2);
                let address = map.base() + relative as u64;
                let physical = if map.is_mmio() {
                    address
                } else {
                    // Kernel memory may be demand paged; give the page a frame.
                    super::lazy::resolve(address as *const u8)
                };
                physical | flags
            } else {
                0
            };
            let page = offset + relative;
            entries.add(page / PAGE_BYTES).write(value);
        }
    }
}
