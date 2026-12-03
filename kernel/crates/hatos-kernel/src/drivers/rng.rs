//! BCM2835 Hardware Random Number Generator driver (`0x3f10_4000`).
#![expect(
    unsafe_code,
    reason = "BCM2835 RNG reads and writes hardware MMIO registers"
)]

use crate::{arch, mm, sync::IrqSpinLock};
use kernel_core::dtb::DEFAULT_RNG_BASE;

const RNG_CTRL: usize = 0x00;
const RNG_STATUS: usize = 0x04;
const RNG_DATA: usize = 0x08;
const RNG_CTRL_ENABLE: u32 = 1 << 0;
/// Recommended initial entropy warmup discard count on bare-metal BCM2835/2837 silicon.
const RNG_WARMUP_COUNT: u32 = 0x4_0000;

/// Trait for board entropy sources backing `getrandom()` and `AT_RANDOM`.
pub trait EntropySource {
    fn fill_bytes(&mut self, dest: &mut [u8]);
}

struct BcmRng {
    base: usize,
    initialized: bool,
}

impl BcmRng {
    const fn new() -> Self {
        Self {
            base: 0,
            initialized: false,
        }
    }

    fn init(&mut self, phys_base: u64) {
        let pa = if phys_base == 0 {
            DEFAULT_RNG_BASE
        } else {
            phys_base
        };
        self.base = mm::phys_to_virt(pa);
        arch::dsb_sy();
        // Program warmup count before enabling RNG (required on physical Pi 3 silicon).
        self.write_reg(RNG_STATUS, RNG_WARMUP_COUNT);
        let ctrl = self.read_reg(RNG_CTRL);
        self.write_reg(RNG_CTRL, ctrl | RNG_CTRL_ENABLE);
        arch::dsb_sy();
        self.initialized = true;
    }

    fn next_u32(&self) -> u32 {
        // Bounded spin in case hardware is unavailable; fall back to counter mix if exhausted.
        for _ in 0..100_000 {
            if (self.read_reg(RNG_STATUS) >> 24) != 0 {
                return self.read_reg(RNG_DATA);
            }
            core::hint::spin_loop();
        }
        let cnt = arch::cntpct_el0();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Fallback mixes lower and upper 32 bits of the 64-bit hardware counter"
        )]
        let mixed = (cnt as u32) ^ ((cnt >> 32) as u32) ^ 0x9e37_79b9;
        mixed
    }

    #[inline]
    fn read_reg(&self, offset: usize) -> u32 {
        // SAFETY: `self.base` is the PhysMap-mapped MMIO base of the BCM2835 RNG peripheral.
        unsafe { ((self.base + offset) as *const u32).read_volatile() }
    }

    #[inline]
    fn write_reg(&self, offset: usize, value: u32) {
        // SAFETY: `self.base` is the PhysMap-mapped MMIO base of the BCM2835 RNG peripheral.
        unsafe { ((self.base + offset) as *mut u32).write_volatile(value) }
    }
}

impl EntropySource for BcmRng {
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        if !self.initialized {
            self.init(DEFAULT_RNG_BASE);
        }
        let (chunks, rem) = dest.as_chunks_mut::<4>();
        for chunk in chunks {
            *chunk = self.next_u32().to_ne_bytes();
        }
        if !rem.is_empty() {
            let word = self.next_u32().to_ne_bytes();
            rem.copy_from_slice(&word[..rem.len()]);
        }
    }
}

static RNG: IrqSpinLock<BcmRng> = IrqSpinLock::new(BcmRng::new());

/// Initialize the BCM2835 hardware RNG at physical address `phys_base`.
pub fn init(phys_base: u64) {
    RNG.lock().init(phys_base);
}

/// Fill `dest` with hardware random bytes.
pub fn fill_bytes(dest: &mut [u8]) {
    RNG.lock().fill_bytes(dest);
}
