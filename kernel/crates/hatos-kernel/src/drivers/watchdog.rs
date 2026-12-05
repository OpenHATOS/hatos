//! BCM2835/BCM2837 Power Manager Watchdog driver for hardware system reboot.
#![expect(
    unsafe_code,
    reason = "BCM2835 Power Manager watchdog reset uses volatile MMIO registers"
)]

use crate::{arch, mm};
use core::sync::atomic::{AtomicUsize, Ordering};
use kernel_core::dtb::DEFAULT_PM_BASE;

const PM_RSTC: usize = 0x1c;
const PM_RSTS: usize = 0x20;
// As in Linux bcm2835_wdt, partition 63 is the firmware halt request.
const PM_RSTS_RASPBERRYPI_HALT: u32 = 0x555;
const PM_WDOG: usize = 0x24;
const PM_PASSWORD: u32 = 0x5a00_0000;
const PM_RSTC_WRCFG_CLR: u32 = 0xffff_ffcf;
const PM_RSTC_WRCFG_FULL_RESET: u32 = 0x0000_0020;

static PM_BASE_VA: AtomicUsize = AtomicUsize::new(0);

/// Record the Power Manager MMIO base address discovered from DTB.
pub fn init(pm_pa: u64) {
    let pa = if pm_pa == 0 { DEFAULT_PM_BASE } else { pm_pa };
    PM_BASE_VA.store(mm::phys_to_virt(pa), Ordering::Release);
}

/// Trigger a full hardware reset via the BCM2835 PM Watchdog (~150 us delay).
pub fn reboot() -> ! {
    reset(false)
}

/// Ask the `VideoCore` firmware to halt instead of booting a partition.
pub fn poweroff() -> ! {
    reset(true)
}

fn reset(poweroff: bool) -> ! {
    let _ = arch::irq_save_disable();
    let base = match PM_BASE_VA.load(Ordering::Acquire) {
        0 => mm::phys_to_virt(DEFAULT_PM_BASE),
        va => va,
    };
    arch::dsb_sy();
    // SAFETY: `base` is the validated PhysMap virtual address of BCM2835 PM registers.
    unsafe {
        let rstc = (base + PM_RSTC) as *mut u32;
        let wdog = (base + PM_WDOG) as *mut u32;
        let cur = rstc.read_volatile();
        if poweroff {
            let status = (base + PM_RSTS) as *mut u32;
            status.write_volatile(status.read_volatile() | PM_PASSWORD | PM_RSTS_RASPBERRYPI_HALT);
        }
        wdog.write_volatile(PM_PASSWORD | 0x000a);
        rstc.write_volatile(PM_PASSWORD | (cur & PM_RSTC_WRCFG_CLR) | PM_RSTC_WRCFG_FULL_RESET);
    }
    arch::dsb_sy();
    arch::halt_forever()
}
