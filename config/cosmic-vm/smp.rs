//! One-shot CPU probe shared by the freestanding smoke and COSMIC Terminal.
use core::{
    arch::x86_64::{__cpuid, _rdtsc},
    hint::spin_loop,
    ptr,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

unsafe extern "C" {
    fn pthread_create(
        thread: *mut usize,
        attributes: *const u8,
        entry: extern "C" fn(*mut u8) -> *mut u8,
        data: *mut u8,
    ) -> i32;
    fn pthread_join(thread: usize, value: *mut *mut u8) -> i32;
}

static STOP: AtomicBool = AtomicBool::new(false);
// CPUID.1 reports the initial 8-bit APIC ID. The IDs need not be contiguous.
static SEEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn observe() {
    let id = (__cpuid(1).ebx >> 24) as usize;
    SEEN[id / 64].fetch_or(1 << (id % 64), Ordering::Relaxed);
}

fn count() -> usize {
    SEEN.iter()
        .map(|word| word.load(Ordering::Relaxed).count_ones() as usize)
        .sum()
}

extern "C" fn worker(_: *mut u8) -> *mut u8 {
    while !STOP.load(Ordering::Acquire) {
        observe();
        spin_loop();
    }
    ptr::null_mut()
}

/// Run once per process. Neither workers nor parent issue syscalls while
/// sampling: the kernel must preempt them to make progress on other CPUs.
pub fn measure(cpus: usize) -> Option<usize> {
    let mut threads = [0_usize; 63];
    let workers = threads.get_mut(..cpus.checked_sub(1)?)?;
    // SAFETY: Live pthread handles are joined before return. The independent
    // cycle bound keeps the probe finite if only the parent gets scheduled.
    unsafe {
        let mut started = 0;
        for thread in &mut *workers {
            if pthread_create(thread, ptr::null(), worker, ptr::null_mut()) != 0 {
                break;
            }
            started += 1;
        }
        let start = _rdtsc();
        while count() < cpus && _rdtsc().wrapping_sub(start) < 10_000_000_000 {
            observe();
            spin_loop();
        }
        STOP.store(true, Ordering::Release);
        let mut ok = started == workers.len();
        for &thread in &workers[..started] {
            ok &= pthread_join(thread, ptr::null_mut()) == 0;
        }
        ok.then(count)
    }
}
