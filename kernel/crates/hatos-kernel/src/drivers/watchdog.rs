//! BCM2835/BCM2837 Power Manager Watchdog driver for hardware system reboot.
#![expect(
    unsafe_code,
    reason = "BCM2835 Power Manager watchdog reset uses volatile MMIO registers"
)]

use crate::{arch, drivers, kprintln, mm};
use alloc::{format, string::String};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use kernel_core::dtb::DEFAULT_PM_BASE;
use kernel_core::update::{self, FeedAction, WatchdogWrite};

const PM_RSTC: usize = 0x1c;
const PM_RSTS: usize = 0x20;
// As in Linux bcm2835_wdt, partition 63 is the firmware halt request.
const PM_RSTS_RASPBERRYPI_HALT: u32 = 0x555;
const PM_WDOG: usize = 0x24;
const PM_PASSWORD: u32 = 0x5a00_0000;
const PM_RSTC_WRCFG_CLR: u32 = 0xffff_ffcf;
const PM_RSTC_WRCFG_FULL_RESET: u32 = 0x0000_0020;

const PM_RSTC_RESET: u32 = 0x0000_0102;

static PM_BASE_VA: AtomicUsize = AtomicUsize::new(0);
/// True while a confirmation window is open (selector armed the watchdog).
static ARMED: AtomicBool = AtomicBool::new(false);
static TRIAL_DISARMED: AtomicBool = AtomicBool::new(false);
/// Test-only: track the window in software without touching `PM_WDOG`/`PM_RSTC`.
static SIMULATED: AtomicBool = AtomicBool::new(false);
static WINDOW_SECS: AtomicU32 = AtomicU32::new(update::DEFAULT_CONFIRM_WINDOW_SECS);
static DEADLINE_MS: AtomicU64 = AtomicU64::new(0);
/// Uptime of the last hardware feed, or `u64::MAX` for none yet.
static LAST_FEED_MS: AtomicU64 = AtomicU64::new(u64::MAX);

fn now_ms() -> u64 {
    drivers::timer::uptime_ns() / 1_000_000
}

fn pm_base() -> usize {
    match PM_BASE_VA.load(Ordering::Acquire) {
        0 => mm::phys_to_virt(DEFAULT_PM_BASE),
        va => va,
    }
}

fn read_rstc() -> u32 {
    // SAFETY: `pm_base` is the PhysMap virtual address of the BCM2835 PM registers.
    unsafe { ((pm_base() + PM_RSTC) as *const u32).read_volatile() }
}

fn hw_feed(timeout_ms: u64) {
    if SIMULATED.load(Ordering::Relaxed) {
        return;
    }
    let ticks = update::wdog_ticks(timeout_ms);
    // SAFETY: Writing `PM_WDOG` with the password reloads the watchdog counter.
    unsafe { ((pm_base() + PM_WDOG) as *mut u32).write_volatile(PM_PASSWORD | ticks) };
}

fn hw_disarm() {
    if SIMULATED.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: `PM_RSTC` with the password and the reset value clears the watchdog config.
    unsafe { ((pm_base() + PM_RSTC) as *mut u32).write_volatile(PM_PASSWORD | PM_RSTC_RESET) };
}

/// Take over a watchdog the boot selector left running (A/B trial boot).
///
/// A running watchdog is re-armed to a finite confirmation window
/// (`hatos.confirm_window=SECS`, default 120, max 600) and fed from the
/// timer tick until it ends. A stopped watchdog is left alone.
/// `hatos.wdt_sim=1` only simulates the window in software (QEMU smoke tests,
/// where the emulated watchdog resets at once instead of counting down).
pub fn takeover(cmdline: &str) {
    let simulated = cmdline
        .split_whitespace()
        .any(|arg| arg == "hatos.wdt_sim=1");
    SIMULATED.store(simulated, Ordering::Relaxed);
    if !simulated && !update::watchdog_running(read_rstc()) {
        return;
    }
    let secs = update::confirm_window_secs(cmdline);
    WINDOW_SECS.store(secs, Ordering::Relaxed);
    let now = now_ms();
    DEADLINE_MS.store(update::window_deadline_ms(now, secs), Ordering::Relaxed);
    LAST_FEED_MS.store(u64::MAX, Ordering::Relaxed);
    ARMED.store(true, Ordering::Release);
    feed(now);
    kprintln!(
        "watchdog: takeover, confirmation window {secs} s{}",
        if simulated { " (simulated)" } else { "" }
    );
}

fn feed(now: u64) {
    let last = LAST_FEED_MS.load(Ordering::Relaxed);
    let last = (last != u64::MAX).then_some(last);
    if let FeedAction::Feed { timeout_ms } =
        update::feed_action(now, DEADLINE_MS.load(Ordering::Relaxed), last)
    {
        hw_feed(timeout_ms);
        LAST_FEED_MS.store(now, Ordering::Relaxed);
    }
}

/// Feed the watchdog from the timer tick of CPU 0 while the window is open.
pub fn tick(cpu_id: usize) {
    if cpu_id == 0 && ARMED.load(Ordering::Acquire) {
        feed(now_ms());
    }
}

/// Whether userspace completed the watchdog disarm in this boot.
pub fn trial_disarmed() -> bool {
    TRIAL_DISARMED.load(Ordering::Acquire)
}

/// Contents of `/dev/watchdog`: `armed=<0|1> remaining_ms=<N>`.
#[must_use]
pub fn status_text() -> String {
    let armed = ARMED.load(Ordering::Acquire);
    let remaining = if armed {
        update::remaining_ms(now_ms(), DEADLINE_MS.load(Ordering::Relaxed))
    } else {
        0
    };
    format!("armed={} remaining_ms={remaining}\n", u8::from(armed))
}

/// Handle a `/dev/watchdog` write: keep alive (extend the window) or disarm.
///
/// # Errors
/// Returns `-EIO` when a keep-alive arrives after the window has ended.
pub fn write(data: &[u8]) -> Result<usize, i64> {
    let Some(action) = update::classify_watchdog_write(data) else {
        return Ok(0);
    };
    if !ARMED.load(Ordering::Acquire) {
        return Ok(data.len());
    }
    match action {
        WatchdogWrite::Disarm => {
            ARMED.store(false, Ordering::Release);
            hw_disarm();
            TRIAL_DISARMED.store(true, Ordering::Release);
            kprintln!("watchdog: disarmed by confirm");
        }
        WatchdogWrite::KeepAlive => {
            let now = now_ms();
            if update::remaining_ms(now, DEADLINE_MS.load(Ordering::Relaxed)) == 0 {
                return Err(-kernel_core::abi::errno::EIO);
            }
            let secs = WINDOW_SECS.load(Ordering::Relaxed);
            DEADLINE_MS.store(update::window_deadline_ms(now, secs), Ordering::Relaxed);
            LAST_FEED_MS.store(u64::MAX, Ordering::Relaxed);
            feed(now);
        }
    }
    Ok(data.len())
}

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
    let base = pm_base();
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
