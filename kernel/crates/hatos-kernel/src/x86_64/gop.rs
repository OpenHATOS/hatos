//! Validated framebuffer geometry from UEFI before boot services exit.
#![expect(
    unsafe_code,
    reason = "UEFI graphics protocol pointers and framebuffer page tables"
)]

use core::{arch::asm, ptr};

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

pub(super) fn discover(system_table: *const usize) -> Option<Framebuffer> {
    type LocateProtocol =
        unsafe extern "efiapi" fn(*const Guid, *const u8, *mut *const Protocol) -> usize;
    let mut gop = ptr::null();
    // SAFETY: The caller supplies the live EFI system table. LocateProtocol is
    // slot 37 after the header and returns an interface for the specified GUID.
    let (mode, info) = unsafe {
        let boot_services = system_table.add(12).read() as *const usize;
        let locate = core::mem::transmute::<usize, LocateProtocol>(boot_services.add(40).read());
        if locate(&raw const GOP_GUID, ptr::null(), &raw mut gop) != 0 {
            return None;
        }
        let mode = gop.as_ref()?.mode.as_ref()?;
        if mode.info_size < size_of::<ModeInfo>() {
            return None;
        }
        (mode, mode.info.as_ref()?)
    };
    let xrgb8888 = info.format == 1
        || (info.format == 2 && info.masks == [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0xff00_0000]);
    let pitch = info.pixels_per_scanline.checked_mul(4)?;
    let length = pitch.checked_mul(info.height)?;
    if !xrgb8888
        || !(1..=4096).contains(&info.width)
        || !(1..=4096).contains(&info.height)
        || info.pixels_per_scanline < info.width
        || usize::try_from(length).ok()? > mode.framebuffer_size
        || mode.framebuffer_base == 0
        || !mode.framebuffer_base.is_multiple_of(4096)
        || mode.framebuffer_base.checked_add(u64::from(length))? > super::user::USER_BASE as u64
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

pub(super) const USER_FB_BASE: usize = super::user::USER_BASE + super::user::USER_SIZE;
const PAGE_BYTES: usize = 4096;
const TABLES: usize = if cfg!(feature = "x86-desktop-memory") {
    64
} else {
    32
};
const PAGES_PER_TABLE: usize = 512;
const _: () = assert!(super::user::USER_LEAF_TABLES + TABLES <= PAGES_PER_TABLE);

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

pub(super) unsafe fn init_pages(directory: *mut u64) {
    let pages = (&raw mut FB_PAGES).cast::<u64>();
    if pages.addr() + size_of::<FbPages>() > super::user::USER_BASE {
        super::fail("framebuffer page tables above the identity map");
    }
    let first = (USER_FB_BASE - super::user::USER_BASE) / (PAGE_BYTES * PAGES_PER_TABLE);
    // SAFETY: The caller owns the user page directory before CR3 is installed.
    unsafe {
        for table in 0..TABLES {
            directory
                .add(first + table)
                .write(pages.add(table * PAGES_PER_TABLE) as u64 | 7);
        }
    }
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
                // MMIO needs uncached pages. DRM buffer storage is ordinary RAM.
                let cache = if map.is_mmio() { 0x18 } else { 0 };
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
