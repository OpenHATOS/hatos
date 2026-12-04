//! `VideoCore` IV 3D / QPU (`V3D` at `0x3fc0_0000`) hardware driver (`/dev/v3d` + `/proc/v3d`).
//!
//! Enables QPU power/clocks via property tag `0x0003_0012` before touching MMIO registers so
//! QEMU (whose stub mailbox declines QPU enable) degrades cleanly without an AXI bus fault.
#![expect(
    unsafe_code,
    reason = "BCM2837 V3D hardware block uses volatile MMIO register reads and writes"
)]

use crate::{arch, drivers::mailbox, kprintln, mm, sync::IrqSpinLock};
use alloc::{format, string::String};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use kernel_core::{
    abi::errno,
    v3d::{
        QpuStatus, V3D_BASE_PA, V3D_IDENT0, V3D_IDENT1, V3D_IDENT2, V3D_L2CACTL, V3D_SLCACTL,
        V3D_SRQCS, V3D_SRQPC, V3D_SRQUA, V3D_SRQUL, V3dIdent,
    },
};

static READY: AtomicBool = AtomicBool::new(false);
static JOBS_SUBMITTED: AtomicU64 = AtomicU64::new(0);
static IDENT: IrqSpinLock<Option<V3dIdent>> = IrqSpinLock::new(None);

fn base() -> usize {
    mm::phys_to_virt(V3D_BASE_PA)
}

fn read_u32(offset: usize) -> u32 {
    // SAFETY: `V3D_BASE_PA + offset` lies inside the mapped BCM2837 V3D MMIO page, accessed only after `enable_qpu(true)`.
    unsafe { ((base() + offset) as *const u32).read_volatile() }
}

fn write_u32(offset: usize, val: u32) {
    // SAFETY: `V3D_BASE_PA + offset` lies inside the mapped BCM2837 V3D MMIO page.
    unsafe { ((base() + offset) as *mut u32).write_volatile(val) }
}

/// Power on `VideoCore` IV QPUs via mailbox and inspect `V3D_IDENT0..IDENT2`.
pub fn init() {
    if !mailbox::enable_qpu(true) {
        return;
    }
    let ident0 = read_u32(V3D_IDENT0);
    let ident1 = read_u32(V3D_IDENT1);
    let ident2 = read_u32(V3D_IDENT2);
    let Some(ident) = V3dIdent::from_regs(ident0, ident1, ident2) else {
        return;
    };
    *IDENT.lock() = Some(ident);
    READY.store(true, Ordering::Release);
    kprintln!(
        "v3d: /dev/v3d ready (tver={} slices={} qpus={} vpm={}KiB)",
        ident.tver,
        ident.num_slices,
        ident.total_qpus(),
        ident.vpm_kb
    );
}

/// Return `true` when `V3D` / QPU hardware is powered and identified.
#[must_use]
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Submit a QPU shader invocation (`code_bus_addr`, `uniforms_bus_addr`, `uniforms_words`).
///
/// # Errors
/// Returns `-ENODEV` when `V3D` is offline or `-EIO` if the QPU scheduler reports an error.
pub fn submit_qpu(
    code_bus_addr: u32,
    uniforms_bus_addr: u32,
    uniforms_words: u32,
) -> Result<QpuStatus, i64> {
    if !is_ready() {
        return Err(-errno::ENODEV);
    }
    write_u32(V3D_L2CACTL, 1 << 2);
    write_u32(V3D_SLCACTL, 0x0f0f_0f0f);
    write_u32(V3D_SRQUL, uniforms_words);
    write_u32(V3D_SRQUA, uniforms_bus_addr);
    arch::dsb_sy();
    write_u32(V3D_SRQPC, code_bus_addr);
    JOBS_SUBMITTED.fetch_add(1, Ordering::Relaxed);
    let st = QpuStatus::from_srqcs(read_u32(V3D_SRQCS));
    if st.error { Err(-errno::EIO) } else { Ok(st) }
}

/// Format `/proc/v3d` hardware and QPU status.
#[must_use]
pub fn status_text() -> String {
    let ident = *IDENT.lock();
    if let Some(id) = ident {
        let qpu = QpuStatus::from_srqcs(read_u32(V3D_SRQCS));
        format!(
            "ready=true tver={} slices={} qpus={} vpm_kb={} idle={} jobs={} qpu_completed={} err={}\n",
            id.tver,
            id.num_slices,
            id.total_qpus(),
            id.vpm_kb,
            qpu.qpus_idle,
            JOBS_SUBMITTED.load(Ordering::Relaxed),
            qpu.completed,
            qpu.error,
        )
    } else {
        String::from("ready=false v3d=unavailable jobs=0\n")
    }
}
