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

    fn next_u32(&self) -> Option<u32> {
        if self.initialized && (self.read_reg(RNG_STATUS) >> 24) != 0 {
            Some(self.read_reg(RNG_DATA))
        } else {
            None
        }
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

static RNG: IrqSpinLock<BcmRng> = IrqSpinLock::new(BcmRng::new());

/// Initialize the BCM2835 hardware RNG at physical address `phys_base`.
pub fn init(phys_base: u64) {
    RNG.lock().init(phys_base);
}

/// Fill `dest` with hardware random bytes.
pub fn fill_bytes(dest: &mut [u8]) -> Result<(), i64> {
    if kernel_core::entropy::fill_with(|| RNG.lock().next_u32(), dest, 100_000) {
        Ok(())
    } else {
        Err(-kernel_core::abi::errno::EAGAIN)
    }
}
