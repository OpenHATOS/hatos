//! Linear framebuffer driver (`/dev/fb0`) backed by `VideoCore` Property Mailbox.
//!
//! Allocates a `1024x768` 16-bit RGB565 framebuffer on both QEMU `-M raspi3b` and
//! physical Raspberry Pi 3 B HDMI output so `hatos-compositor` can `mmap("/dev/fb0")`
//! with `MapFlags::NOCACHE` and composite Iced applications directly.
#![expect(
    unsafe_code,
    reason = "Clearing and reading/writing linear framebuffer RAM via PhysMap requires raw pointer access"
)]

use crate::{
    arch,
    drivers::mailbox::{self, FramebufferInfo},
    kprintln, mm,
    sync::IrqSpinLock,
};
use kernel_core::obs::{screen, sink::Rgb565Sink};

const TARGET_WIDTH: u32 = 1024;
const TARGET_HEIGHT: u32 = 768;
const TARGET_BPP: u32 = 16;

static FB_INFO: IrqSpinLock<Option<FramebufferInfo>> = IrqSpinLock::new(None);

/// Allocate and initialize the `1024x768` RGB565 framebuffer via `VideoCore` Mailbox.
pub fn init() {
    let Some(info) = mailbox::alloc_framebuffer(TARGET_WIDTH, TARGET_HEIGHT, TARGET_BPP) else {
        kprintln!("fb: VideoCore framebuffer allocation unavailable");
        return;
    };
    kprintln!(
        "fb: /dev/fb0 {}x{} {}bpp pitch={} pa={:#x} size={} KiB",
        info.width,
        info.height,
        info.bpp,
        info.pitch,
        info.phys_addr,
        info.size / 1024
    );
    // Clear initial framebuffer to clean dark slate (#101820 in RGB565 = 0x10c4) and flush to PoC.
    let va = mm::phys_to_virt(info.phys_addr);
    let pixels = info.size / 2;
    // SAFETY: `info.phys_addr..info.phys_addr+info.size` is VideoCore-allocated RAM inside PhysMap.
    unsafe {
        let ptr = va as *mut u16;
        for i in 0..pixels {
            ptr.add(i).write_volatile(0x10c4);
        }
    }
    arch::cache::clean_invalidate_dcache_poc(va, info.size);
    *FB_INFO.lock() = Some(info);
}

/// Return active `/dev/fb0` geometry and physical address, if initialized.
#[must_use]
pub fn info() -> Option<FramebufferInfo> {
    *FB_INFO.lock()
}

/// Read bytes from `/dev/fb0` at `offset` (for diagnostics or `read`/`pread64`).
pub fn read_at(offset: usize, dst: &mut [u8]) -> usize {
    let Some(fb) = info() else {
        return 0;
    };
    if offset >= fb.size {
        return 0;
    }
    let n = dst.len().min(fb.size - offset);
    let src = mm::phys_to_virt(fb.phys_addr) + offset;
    // SAFETY: Range `[offset, offset+n)` is bounds-checked inside the VideoCore framebuffer.
    unsafe {
        core::ptr::copy_nonoverlapping(src as *const u8, dst.as_mut_ptr(), n);
    }
    n
}

/// Write bytes into `/dev/fb0` at `offset` and flush to `PoC`.
pub fn write_at(offset: usize, src: &[u8]) -> usize {
    let Some(fb) = info() else {
        return 0;
    };
    if offset >= fb.size {
        return 0;
    }
    let n = src.len().min(fb.size - offset);
    let dst = mm::phys_to_virt(fb.phys_addr) + offset;
    // SAFETY: Range `[offset, offset+n)` is bounds-checked inside the VideoCore framebuffer.
    unsafe {
        core::ptr::copy_nonoverlapping(src.as_ptr(), dst as *mut u8, n);
    }
    arch::cache::clean_invalidate_dcache_poc(dst, n);
    n
}

/// Draw the panic screen with `record_text`, from the panic path only.
///
/// Uses `try_lock`, so a geometry lock held elsewhere skips the screen rather
/// than waiting. Draws nothing when the framebuffer is uninitialised or not
/// RGB565 (`Rgb565Sink::new` checks bpp, pitch and size); all writes are
/// clipped to the reported width, height and pitch.
pub fn draw_panic(record_text: &[u8]) {
    let Some(info) = FB_INFO.try_lock().and_then(|guard| *guard) else {
        return;
    };
    let va = mm::phys_to_virt(info.phys_addr);
    // SAFETY: `info` describes the VideoCore framebuffer inside PhysMap, and
    // `info.size` bytes from `va` are mapped. No other Rust reference to it
    // exists: `write_at` copies through a raw pointer and userland writes
    // through its `/dev/fb0` mapping. A CPU that did not park (one spinning
    // with IRQs masked) or a user mapping could still write pixels while the
    // screen is drawn; the screen could then show mixed pixels, which is the
    // accepted cost of never waiting for it.
    let buf = unsafe { core::slice::from_raw_parts_mut(va as *mut u8, info.size) };
    let Some(mut sink) = Rgb565Sink::new(buf, info.width, info.height, info.pitch, info.bpp) else {
        return;
    };
    screen::draw_panic(&mut sink, record_text);
    arch::cache::clean_invalidate_dcache_poc(va, info.size);
}
