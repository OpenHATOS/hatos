//! Single-vCPU timekeeping seeded by OVMF before boot services exit.
#![expect(
    unsafe_code,
    reason = "Firmware time services and the x86 timestamp counter"
)]

use core::sync::atomic::{AtomicU64, Ordering};
use kernel_core::abi::{clock_id, errno};

const NS_PER_SECOND: u64 = 1_000_000_000;
const SAMPLE_US: usize = 10_000;

static START_TICKS: AtomicU64 = AtomicU64::new(0);
static TICKS_PER_SAMPLE: AtomicU64 = AtomicU64::new(0);
static WALL_SECONDS: AtomicU64 = AtomicU64::new(u64::MAX);
static WALL_NANOS: AtomicU64 = AtomicU64::new(0);

#[repr(C)]
#[derive(Default)]
struct EfiTime {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    pad1: u8,
    nanosecond: u32,
    timezone: i16,
    daylight: u8,
    pad2: u8,
}

fn leap(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn unix_seconds(time: &EfiTime) -> Option<u64> {
    if !(1970..=9999).contains(&time.year)
        || time.hour >= 24
        || time.minute >= 60
        || time.second >= 60
        || u64::from(time.nanosecond) >= NS_PER_SECOND
    {
        return None;
    }
    let months = [
        31,
        if leap(time.year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let month = usize::from(time.month.checked_sub(1)?);
    if time.day == 0 || i64::from(time.day) > *months.get(month)? {
        return None;
    }
    let days: i64 = (1970..time.year)
        .map(|year| if leap(year) { 366 } else { 365 })
        .sum();
    let local_seconds = (days + months[..month].iter().sum::<i64>() + i64::from(time.day - 1))
        * 86400
        + i64::from(time.hour) * 3600
        + i64::from(time.minute) * 60
        + i64::from(time.second);
    let timezone = match time.timezone {
        -1440..=1440 => i64::from(time.timezone),
        // The QEMU guest RTC is UTC when firmware omits a timezone.
        2047 => 0,
        _ => return None,
    };
    // UEFI defines local time as UTC minus the timezone offset.
    u64::try_from(local_seconds + timezone * 60).ok()
}

fn ticks() -> u64 {
    // SAFETY: RDTSC is available in the x86-64 QEMU CPU. LFENCE prevents
    // the sample from moving ahead of preceding work on this vCPU.
    unsafe {
        core::arch::x86_64::_mm_lfence();
        core::arch::x86_64::_rdtsc()
    }
}

pub(super) fn init(system_table: *const usize) {
    type Stall = unsafe extern "efiapi" fn(usize) -> usize;
    type GetTime = unsafe extern "efiapi" fn(*mut EfiTime, *mut u8) -> usize;
    // SAFETY: Called once from the EFI entry using the firmware system
    // table. Its service tables prefix their function pointers with three
    // pointer-sized slots for the header.
    let (stall, get_time) = unsafe {
        let boot = system_table.add(12).read() as *const usize;
        let runtime = system_table.add(11).read() as *const usize;
        (
            core::mem::transmute::<usize, Stall>(boot.add(31).read()),
            core::mem::transmute::<usize, GetTime>(runtime.add(3).read()),
        )
    };
    let mut best = None;
    for _ in 0..3 {
        let before = ticks();
        // SAFETY: Stall takes a duration in microseconds and no pointers.
        if unsafe { stall(SAMPLE_US) } == 0
            && let Some(delta) = ticks().checked_sub(before).filter(|delta| *delta != 0)
        {
            best = Some(best.map_or(delta, |previous: u64| previous.min(delta)));
        }
    }
    let Some(sample) = best else { return };
    let mut time = EfiTime::default();
    // SAFETY: The writable EFI_TIME is correctly sized and the optional
    // capabilities output is null.
    if unsafe { get_time(&raw mut time, core::ptr::null_mut()) } == 0
        && let Some(seconds) = unix_seconds(&time)
    {
        WALL_SECONDS.store(seconds, Ordering::Relaxed);
        WALL_NANOS.store(u64::from(time.nanosecond), Ordering::Relaxed);
    }
    START_TICKS.store(ticks(), Ordering::Relaxed);
    TICKS_PER_SAMPLE.store(sample, Ordering::Relaxed);
}

/// The resolution that `clock_getres` reports: one nanosecond for each clock that `gettime` reads
/// (contract K21). Any other clock returns EINVAL.
pub(super) fn resolution(clock: u64) -> Result<[i64; 2], i64> {
    match clock {
        clock_id::CLOCK_MONOTONIC
        | clock_id::CLOCK_MONOTONIC_RAW
        | clock_id::CLOCK_BOOTTIME
        | clock_id::CLOCK_REALTIME => Ok([0, 1]),
        _ => Err(-errno::EINVAL),
    }
}

pub(super) fn gettime(clock: u64) -> Result<[i64; 2], i64> {
    let sample = TICKS_PER_SAMPLE.load(Ordering::Relaxed);
    if sample == 0 {
        return Err(-errno::ENOSYS);
    }
    let elapsed = ticks().saturating_sub(START_TICKS.load(Ordering::Relaxed));
    let elapsed_ns = u128::from(elapsed) * (SAMPLE_US as u128) * 1000 / u128::from(sample);
    let ns = match clock {
        clock_id::CLOCK_MONOTONIC | clock_id::CLOCK_MONOTONIC_RAW | clock_id::CLOCK_BOOTTIME => {
            elapsed_ns
        }
        clock_id::CLOCK_REALTIME => {
            let seconds = WALL_SECONDS.load(Ordering::Relaxed);
            if seconds == u64::MAX {
                return Err(-errno::ENOSYS);
            }
            elapsed_ns
                + u128::from(seconds) * u128::from(NS_PER_SECOND)
                + u128::from(WALL_NANOS.load(Ordering::Relaxed))
        }
        _ => return Err(-errno::EINVAL),
    };
    let seconds = i64::try_from(ns / u128::from(NS_PER_SECOND)).map_err(|_| -errno::EOVERFLOW)?;
    let nanos = i64::try_from(ns % u128::from(NS_PER_SECOND)).map_err(|_| -errno::EOVERFLOW)?;
    Ok([seconds, nanos])
}

pub(super) fn sleep_deadline(clock: u64, absolute: bool, request: [i64; 2]) -> Result<i128, i64> {
    let [seconds, nanos] = request;
    if seconds < 0 || !(0..i128::from(NS_PER_SECOND)).contains(&i128::from(nanos)) {
        return Err(-errno::EINVAL);
    }
    match clock {
        clock_id::CLOCK_REALTIME | clock_id::CLOCK_MONOTONIC | clock_id::CLOCK_BOOTTIME => {}
        clock_id::CLOCK_MONOTONIC_RAW => return Err(-errno::EOPNOTSUPP),
        _ => return Err(-errno::EINVAL),
    }
    let deadline = i128::from(seconds) * i128::from(NS_PER_SECOND) + i128::from(nanos);
    if absolute {
        Ok(deadline)
    } else {
        Ok(time_ns(clock_id::CLOCK_MONOTONIC)? + deadline)
    }
}

pub(super) fn time_ns(clock: u64) -> Result<i128, i64> {
    gettime(clock)
        .map(|[seconds, nanos]| i128::from(seconds) * i128::from(NS_PER_SECOND) + i128::from(nanos))
}
