//! CPU random bytes for this x86 VM guest.
use core::arch::x86_64::{__cpuid, _rdrand64_step};
use kernel_core::abi::errno;

pub(super) fn fill(output: &mut [u8]) -> Result<usize, i64> {
    if output.is_empty() {
        return Ok(0);
    }
    if __cpuid(1).ecx & (1 << 30) == 0 {
        return Err(-errno::ENOSYS);
    }
    let mut written = 0;
    for chunk in output.chunks_mut(size_of::<u64>()) {
        let mut word = 0;
        // SAFETY: CPUID advertises RDRAND and word is a writable u64.
        if !(0..10).any(|_| unsafe { _rdrand64_step(&mut word) } == 1) {
            return if written == 0 {
                Err(-errno::EAGAIN)
            } else {
                Ok(written)
            };
        }
        chunk.copy_from_slice(&word.to_ne_bytes()[..chunk.len()]);
        written += chunk.len();
    }
    Ok(written)
}
