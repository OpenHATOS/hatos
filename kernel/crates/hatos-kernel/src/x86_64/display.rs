//! The scanout behind the DRM card: the VirtIO GPU when one is present, or the
//! firmware (GOP) framebuffer at its native mode on hardware builds.
//!
//! The GOP path copies each presented buffer into the linear framebuffer. It
//! reports the VirtIO GPU's PCI identity, so userspace takes the same
//! dumb-buffer, software-rendered path that the VM image is tested with.
#![expect(
    unsafe_code,
    reason = "The firmware framebuffer is device memory owned by the kernel"
)]

use super::{gop::Framebuffer, pci::Identity, virtio_gpu};
use core::ptr::addr_of_mut;

struct Gop {
    framebuffer: Framebuffer,
    enabled: bool,
    measure: bool,
}

static mut GOP: Option<Gop> = None;
static GOP_IDENTITY: Identity = Identity {
    device: 1,
    function: 0,
    ids: [0x1af4, 0x1050, 0x1af4, 0x1100],
    revision: 1,
};

fn gop() -> Option<&'static mut Gop> {
    // SAFETY: Boot installs the framebuffer once; afterwards only the serial
    // DRM ioctl path on the sole CPU uses it.
    unsafe { (*addr_of_mut!(GOP)).as_mut() }
}

/// Maps the firmware framebuffer's pages write-combining, which makes the
/// kernel log and whole-frame copies fast.
///
/// # Safety
/// The kernel's page tables at `root` must be active, with an identity map
/// that covers the framebuffer.
#[cfg(feature = "x86-hardware")]
pub(super) unsafe fn write_combine(framebuffer: Framebuffer, root: *mut u64) {
    // SAFETY: Per the function contract. PAT entry 1 becomes write-combining
    // (it is write-through by default, which nothing else here uses), and the
    // framebuffer's 2 MiB identity pages select it with the PWT bit.
    unsafe {
        let (low, high): (u32, u32);
        core::arch::asm!("rdmsr", in("ecx") 0x277_u32, out("eax") low, out("edx") high, options(nostack));
        core::arch::asm!("wrmsr", in("ecx") 0x277_u32, in("eax") low & !0xff00 | 0x0100, in("edx") high, options(nostack));
        let first = framebuffer.base >> 21;
        let last = (framebuffer.base + u64::from(framebuffer.length) - 1) >> 21;
        for page in first..=last {
            let directory = root.add((2 + (page >> 9) as usize) * 512);
            directory
                .add((page & 511) as usize)
                .write(page << 21 | 0x83 | 0x08);
        }
        core::arch::asm!("mov {scratch}, cr3", "mov cr3, {scratch}", scratch = out(reg) _, options(nostack));
    }
}

#[cfg(feature = "x86-hardware")]
static GOP_REQUESTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Records that the kernel command line has `hatos.firmware-display=1`.
#[cfg(feature = "x86-hardware")]
pub(super) fn request_gop() {
    GOP_REQUESTED.store(true, core::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "x86-hardware")]
static MEASURE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "x86-hardware")]
pub(super) fn measure_copies() {
    MEASURE.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// Uses the firmware framebuffer as the DRM scanout, if the command line asked
/// for it and no VirtIO GPU is in use.
///
/// # Safety
/// Boot must call this once, before userspace runs.
#[cfg(feature = "x86-hardware")]
pub(super) unsafe fn use_gop(framebuffer: Framebuffer) {
    if virtio_gpu::active() || !GOP_REQUESTED.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    // SAFETY: Per the function contract.
    unsafe {
        addr_of_mut!(GOP).write(Some(Gop {
            framebuffer,
            enabled: false,
            measure: MEASURE.load(core::sync::atomic::Ordering::Relaxed),
        }));
    }
    super::serial("HATOS x86 DRM scanout: firmware framebuffer\r\n");
}

pub(super) fn active() -> bool {
    gop().is_some() || virtio_gpu::active()
}

pub(super) fn width() -> usize {
    gop().map_or(virtio_gpu::WIDTH, |gop| gop.framebuffer.width as usize)
}

pub(super) fn height() -> usize {
    gop().map_or(virtio_gpu::HEIGHT, |gop| gop.framebuffer.height as usize)
}

pub(super) fn pci_identity() -> Option<&'static Identity> {
    if gop().is_some() {
        return Some(&GOP_IDENTITY);
    }
    virtio_gpu::pci_identity()
}

pub(super) fn connected() -> Option<bool> {
    if gop().is_some() {
        return Some(true);
    }
    virtio_gpu::connected()
}

pub(super) fn scanout_enabled() -> bool {
    gop().map_or_else(virtio_gpu::scanout_enabled, |gop| gop.enabled)
}

pub(super) fn disable_scanout() -> Option<()> {
    let Some(gop) = gop() else {
        return virtio_gpu::disable_scanout();
    };
    gop.enabled = false;
    Some(())
}

/// Shows the top-left `width()` by `height()` pixels of `buffer`.
pub(super) fn display_buffer(buffer: &super::drm::Buffer) -> Option<()> {
    let Some(gop) = gop() else {
        return virtio_gpu::display_buffer(buffer);
    };
    let framebuffer = gop.framebuffer;
    let row = framebuffer.width as usize * 4;
    let pitch = buffer.pitch();
    if pitch < row || buffer.size() < pitch * framebuffer.height as usize {
        return None;
    }
    if !gop.enabled {
        gop.enabled = true;
        // The desktop owns the screen now; stop drawing the kernel log on it.
        #[cfg(feature = "x86-hardware")]
        if !gop.measure {
            super::fb::disable();
        }
    }
    let now = || super::clock::time_ns(kernel_core::abi::clock_id::CLOCK_MONOTONIC);
    let start = gop.measure.then(now);
    // SAFETY: Both pitches cover the visible row. The validated GOP base is
    // page-aligned; use streaming stores only if every row stays aligned.
    unsafe {
        for line in 0..framebuffer.height as usize {
            let src = buffer.as_ptr().add(line * pitch);
            let dst = (framebuffer.base as *mut u8).add(line * framebuffer.pitch as usize);
            if framebuffer.pitch.is_multiple_of(16) {
                let end = row & !15;
                for offset in (0..end).step_by(16) {
                    core::arch::asm!(
                        "movdqu xmm0, [{src}]",
                        "movntdq [{dst}], xmm0",
                        src = in(reg) src.add(offset), dst = in(reg) dst.add(offset),
                        out("xmm0") _, options(nostack, preserves_flags)
                    );
                }
                core::ptr::copy_nonoverlapping(src.add(end), dst.add(end), row - end);
            } else {
                core::ptr::copy_nonoverlapping(src, dst, row);
            }
        }
        core::arch::asm!("sfence", options(nostack, preserves_flags));
    }
    if let Some(Ok(start)) = start {
        // SAFETY: x86-64 has SSE2. Drain write-combining stores before
        // sampling the timestamp counter; exclude the diagnostic output.
        unsafe { core::arch::asm!("mfence", "lfence", options(nostack, preserves_flags)) };
        if let Ok(end) = now() {
            super::serial(&alloc::format!(
                "HATOS x86 GOP copy: {}x{} {} us\r\n",
                framebuffer.width,
                framebuffer.height,
                (end - start) / 1000
            ));
        }
    }
    Some(())
}
