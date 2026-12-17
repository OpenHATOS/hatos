//! Bounded frame-pointer walk for kernel panic backtraces.
//!
//! An `AArch64` (and x86-64) frame record is two words at the frame pointer:
//! the caller's frame pointer, then the return address. The walk is pure: the
//! caller supplies a `read` function that returns `None` for any address it
//! cannot read safely, so a corrupt chain stops the walk instead of faulting.

/// Most frames followed by [`walk`].
pub const MAX_FRAMES: usize = 32;

/// Address window `[lo, hi)`: the stack that frame records must lie in, or
/// the kernel text that return addresses must point into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddrRange {
    /// Lowest valid address (for the stack, the SP at the start of the walk).
    pub lo: u64,
    /// One past the highest valid address.
    pub hi: u64,
}

impl AddrRange {
    /// The `span` bytes from `sp` upwards, saturating at the top of memory.
    #[must_use]
    pub const fn above(sp: u64, span: u64) -> Self {
        Self {
            lo: sp,
            hi: sp.saturating_add(span),
        }
    }

    /// Whether `addr` is inside the range.
    #[must_use]
    pub const fn contains(&self, addr: u64) -> bool {
        addr >= self.lo && addr < self.hi
    }

    /// Whether the 16-byte frame record at `fp` is inside the range.
    #[must_use]
    pub const fn holds_record(&self, fp: u64) -> bool {
        fp >= self.lo && fp <= self.hi.saturating_sub(16) && self.hi.saturating_sub(self.lo) >= 16
    }
}

/// Whether `insn` is an `AArch64` `BL imm26` or `BLR Xn`, the instructions
/// that leave a return address in `x30`.
#[must_use]
pub const fn is_call_insn(insn: u32) -> bool {
    insn & 0xFC00_0000 == 0x9400_0000 || insn & 0xFFFF_FC1F == 0xD63F_0000
}

/// Bytes before an x86-64 return address that [`is_x86_call_site`] inspects:
/// the longest near `CALL` it recognises (`REX FF /2` with SIB and disp32).
pub const X86_CALL_WINDOW: usize = 8;

/// Length of a `ModRM` operand (`ModRM`, optional SIB, displacement), or `None`
/// if the SIB byte is needed but missing.
fn modrm_len(modrm: u8, sib: Option<u8>) -> Option<usize> {
    let (md, rm) = (modrm >> 6, modrm & 7);
    if md == 3 {
        return Some(1);
    }
    let sib_len = usize::from(rm == 4);
    let disp = match md {
        1 => 1,
        2 => 4,
        // md == 0: RIP-relative, or SIB with no base register.
        _ if rm == 5 => 4,
        _ if rm == 4 && sib? & 7 == 5 => 4,
        _ => 0,
    };
    Some(1 + sib_len + disp)
}

/// Whether the bytes just before an x86-64 return address end with a near
/// `CALL`: `E8 rel32`, or `FF /2` (register or memory operand, with an
/// optional REX prefix). `before` holds the [`X86_CALL_WINDOW`] bytes that
/// precede the return address, oldest first. Like [`is_call_insn`] for
/// `AArch64`, this rejects stack words that only look like code addresses.
#[must_use]
pub fn is_x86_call_site(before: &[u8; X86_CALL_WINDOW]) -> bool {
    const N: usize = X86_CALL_WINDOW;
    if before[N - 5] == 0xE8 {
        return true;
    }
    (0..N - 1).any(|at| {
        if before[at] != 0xFF {
            return false;
        }
        let modrm = before[at + 1];
        (modrm >> 3) & 7 == 2
            && modrm_len(modrm, before.get(at + 2).copied()).is_some_and(|len| at + 1 + len == N)
    })
}

/// Follow the frame-pointer chain from `fp`, writing return addresses to `out`.
///
/// Stops at the first frame pointer that is not 16-byte aligned, lies outside
/// `stack`, cannot be read, or does not move strictly up the stack; at a
/// return address that `is_return` rejects; or after [`MAX_FRAMES`] or
/// `out.len()` frames. Returns the number of frames written.
///
/// Without frame pointers `fp` is an arbitrary register value; these checks
/// make a bogus chain stop early rather than record data as addresses. The
/// kernel's `is_return` accepts only kernel-text addresses that follow a call
/// instruction (see [`is_call_insn`]).
pub fn walk(
    mut fp: u64,
    stack: AddrRange,
    mut is_return: impl FnMut(u64) -> bool,
    mut read: impl FnMut(u64) -> Option<u64>,
    out: &mut [u64],
) -> usize {
    let cap = out.len().min(MAX_FRAMES);
    let mut n = 0;
    while n < cap {
        if !fp.is_multiple_of(16) || !stack.holds_record(fp) {
            break;
        }
        let (Some(next), Some(ret)) = (read(fp), read(fp + 8)) else {
            break;
        };
        if !is_return(ret) {
            break;
        }
        out[n] = ret;
        n += 1;
        if next <= fp {
            break;
        }
        fp = next;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake stack: `(fp, next_fp, ret)` frame records.
    fn stack(records: &[(u64, u64, u64)]) -> impl FnMut(u64) -> Option<u64> + '_ {
        move |addr| {
            records.iter().find_map(|&(fp, next, ret)| {
                if addr == fp {
                    Some(next)
                } else if addr == fp + 8 {
                    Some(ret)
                } else {
                    None
                }
            })
        }
    }

    const R: AddrRange = AddrRange {
        lo: 0x1000,
        hi: 0x2000,
    };
    /// Fake kernel text: every return address used below is inside it.
    const T: AddrRange = AddrRange { lo: 1, hi: 0x100 };

    fn in_text(ret: u64) -> bool {
        T.contains(ret)
    }

    #[test]
    fn follows_chain_until_zero_fp() {
        let recs = [
            (0x1000, 0x1040, 0xA),
            (0x1040, 0x1100, 0xB),
            (0x1100, 0, 0xC),
        ];
        let mut out = [0u64; 8];
        assert_eq!(walk(0x1000, R, in_text, stack(&recs), &mut out), 3);
        assert_eq!(&out[..3], &[0xA, 0xB, 0xC]);
    }

    #[test]
    fn stops_on_misaligned_out_of_range_or_unreadable() {
        let mut out = [0u64; 8];
        let recs = [(0x1000, 0x1048, 0xA)];
        assert_eq!(walk(0x1000, R, in_text, stack(&recs), &mut out), 1);
        assert_eq!(walk(0x1008, R, in_text, stack(&recs), &mut out), 0);
        assert_eq!(walk(0x0ff0, R, in_text, |_| Some(1), &mut out), 0);
        assert_eq!(walk(0x1ff0, R, in_text, |_| Some(1), &mut out), 1);
        assert_eq!(walk(0x2000, R, in_text, |_| Some(1), &mut out), 0);
        assert_eq!(walk(0x1000, R, in_text, |_| None, &mut out), 0);
    }

    #[test]
    fn stops_on_loop_downward_link_or_return_outside_text() {
        let mut out = [0u64; 8];
        let looped = [(0x1040, 0x1040, 0xA)];
        assert_eq!(walk(0x1040, R, in_text, stack(&looped), &mut out), 1);
        let down = [(0x1040, 0x1000, 0xA), (0x1000, 0x1040, 0xB)];
        assert_eq!(walk(0x1040, R, in_text, stack(&down), &mut out), 1);
        let zero = [(0x1040, 0x1080, 0)];
        assert_eq!(walk(0x1040, R, in_text, stack(&zero), &mut out), 0);
        let data = [(0x1040, 0x1080, 0xA), (0x1080, 0x10c0, 0x5000)];
        assert_eq!(walk(0x1040, R, in_text, stack(&data), &mut out), 1);
    }

    #[test]
    fn bounded_by_max_frames_and_output() {
        // Every address reads as "next frame is 16 bytes up, return 0x42".
        let big = AddrRange::above(0x1_0000, 0x10_0000);
        let mut fp_read = |addr: u64| {
            Some(if addr.is_multiple_of(16) {
                addr + 16
            } else {
                0x42
            })
        };
        let mut out = [0u64; 64];
        assert_eq!(
            walk(0x1_0000, big, in_text, &mut fp_read, &mut out),
            MAX_FRAMES
        );
        let mut small = [0u64; 3];
        assert_eq!(walk(0x1_0000, big, in_text, &mut fp_read, &mut small), 3);
    }

    #[test]
    fn call_instructions() {
        assert!(is_call_insn(0x9400_0000)); // bl .
        assert!(is_call_insn(0x97FF_FFFF)); // bl -4
        assert!(is_call_insn(0xD63F_0100)); // blr x8
        assert!(!is_call_insn(0xD65F_03C0)); // ret
        assert!(!is_call_insn(0x1400_0000)); // b .
        assert!(!is_call_insn(0xD61F_0100)); // br x8
        assert!(!is_call_insn(0xD63F_0101)); // not a valid blr encoding
    }

    /// The window before a return address that follows `code`.
    fn window(code: &[u8]) -> [u8; X86_CALL_WINDOW] {
        let mut w = [0x90u8; X86_CALL_WINDOW]; // NOP padding
        w[X86_CALL_WINDOW - code.len()..].copy_from_slice(code);
        w
    }

    #[test]
    fn x86_call_sites() {
        // call rel32
        assert!(is_x86_call_site(&window(&[0xE8, 1, 2, 3, 4])));
        // call rax, call r11 (REX.B)
        assert!(is_x86_call_site(&window(&[0xFF, 0xD0])));
        assert!(is_x86_call_site(&window(&[0x41, 0xFF, 0xD3])));
        // call [rip + disp32]
        assert!(is_x86_call_site(&window(&[0xFF, 0x15, 1, 2, 3, 4])));
        // call [rax + 8], call [rax + disp32], call [rsp + 8]
        assert!(is_x86_call_site(&window(&[0xFF, 0x50, 0x08])));
        assert!(is_x86_call_site(&window(&[0xFF, 0x90, 1, 2, 3, 4])));
        assert!(is_x86_call_site(&window(&[0xFF, 0x54, 0x24, 0x08])));
        // call [rax], call [rax*8 + disp32] (SIB, no base), REX + SIB + disp32
        assert!(is_x86_call_site(&window(&[0xFF, 0x10])));
        assert!(is_x86_call_site(&window(&[0xFF, 0x14, 0xC5, 1, 2, 3, 4])));
        assert!(is_x86_call_site(&[0x42, 0xFF, 0x94, 0xC0, 1, 2, 3, 4]));
    }

    #[test]
    fn x86_non_calls() {
        assert!(!is_x86_call_site(&window(&[])));
        // jmp rax (FF /4), push [rax] (FF /6), jmp rel32 (E9)
        assert!(!is_x86_call_site(&window(&[0xFF, 0xE0])));
        assert!(!is_x86_call_site(&window(&[0xFF, 0x30])));
        assert!(!is_x86_call_site(&window(&[0xE9, 1, 2, 3, 4])));
        // FF /2 whose operand length does not end at the return address.
        assert!(!is_x86_call_site(&window(&[0xFF, 0x50, 0x08, 0x90])));
        assert!(!is_x86_call_site(&window(&[0xFF, 0x15, 1, 2, 3])));
        // A trailing FF has no ModRM byte to read.
        assert!(!is_x86_call_site(&window(&[0xFF])));
        // FF 14 needs a SIB byte, which would lie past the window.
        assert!(!is_x86_call_site(&window(&[0xFF, 0x14])));
    }

    #[test]
    fn range_above_saturates_and_rejects_tiny_ranges() {
        let r = AddrRange::above(u64::MAX - 8, 64);
        assert_eq!(r.hi, u64::MAX);
        assert!(!AddrRange { lo: 0x10, hi: 0x18 }.holds_record(0x10));
        assert!(AddrRange { lo: 0x10, hi: 0x20 }.holds_record(0x10));
        assert!(!AddrRange { lo: 0x20, hi: 0x10 }.holds_record(0x10));
        assert!(T.contains(1) && T.contains(0xff));
        assert!(!T.contains(0) && !T.contains(0x100));
    }
}
