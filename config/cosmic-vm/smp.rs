//! One-shot CPU probe shared by the freestanding smoke and COSMIC Terminal.
use core::{
    arch::x86_64::{__cpuid, __cpuid_count, _rdtsc},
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
// APIC IDs can be sparse. Reserve a sentinel outside their 32-bit range.
const EMPTY: u64 = u64::MAX;
static SEEN: [AtomicU64; 64] = [const { AtomicU64::new(EMPTY) }; 64];

fn topology_leaf() -> u32 {
    let max = __cpuid(0).eax;
    for leaf in [0x1f, 0x0b] {
        if max >= leaf && __cpuid_count(leaf, 0).ebx & 0xffff != 0 {
            return leaf;
        }
    }
    if __cpuid(0x8000_0000).eax >= 0x8000_001e && __cpuid(0x8000_0001).ecx & (1 << 22) != 0 {
        return 0x8000_001e;
    }
    1
}

fn observe(leaf: u32) {
    let cpu = __cpuid_count(leaf, 0);
    record(match leaf {
        1 => cpu.ebx >> 24,
        0x8000_001e => cpu.eax,
        _ => cpu.edx,
    });
}

fn record(id: u32) {
    let id = u64::from(id);
    for slot in &SEEN {
        match slot.load(Ordering::Relaxed) {
            EMPTY => match slot.compare_exchange(EMPTY, id, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return,
                Err(other) if other == id => return,
                Err(_) => (),
            },
            seen if seen == id => return,
            _ => (),
        }
    }
}

fn count() -> usize {
    SEEN.iter()
        .take_while(|slot| slot.load(Ordering::Relaxed) != EMPTY)
        .count()
}

extern "C" fn worker(_: *mut u8) -> *mut u8 {
    let leaf = topology_leaf();
    while !STOP.load(Ordering::Acquire) {
        observe(leaf);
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
        let leaf = topology_leaf();
        let start = _rdtsc();
        while count() < cpus && _rdtsc().wrapping_sub(start) < 10_000_000_000 {
            observe(leaf);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_apic_ids_with_identical_low_bytes() {
        for id in [0xff, 0x1ff, 0xff, u32::MAX, 0x1ff] {
            record(id);
        }
        assert_eq!(count(), 3);
    }
}
