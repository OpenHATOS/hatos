//! Validated framebuffer geometry from UEFI before boot services exit.
#![expect(unsafe_code, reason = "UEFI graphics protocol pointers")]

use core::ptr;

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
        || mode.framebuffer_base.checked_add(u64::from(length))? > super::FOUR_GIB as u64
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
