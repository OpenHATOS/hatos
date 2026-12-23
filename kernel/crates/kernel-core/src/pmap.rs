//! Pure page-table permission and empty-table decisions.

use core::fmt::Write;

/// `AArch64` AP field for user or kernel mappings. A mapping without read
/// permission grants no EL0 data access, including for write-only requests.
#[must_use]
pub const fn access_permissions(user: bool, read: bool, write: bool) -> u64 {
    match (user && read, write) {
        (true, true) => 0b01,
        (true, false) => 0b11,
        (false, true) => 0b00,
        (false, false) => 0b10,
    }
}

/// Normalize user data permissions to what `AArch64` can represent.
#[must_use]
pub const fn normalize_permissions(read: bool, write: bool) -> (bool, bool) {
    (read || write, write)
}

/// Whether a user write may be retried after resolving a permission fault.
#[must_use]
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "models independent PTE permission bits"
)]
pub const fn user_write_permitted(user: bool, read: bool, write: bool, cow: bool) -> bool {
    user && read && write && !cow
}

/// Whether the installed leaf permits an EL0 access.
#[must_use]
pub const fn leaf_permits_access(leaf: u64, write: bool, execute: bool) -> bool {
    let ap = (leaf >> 6) & 3;
    leaf & 3 == 3
        && if execute {
            leaf & (1 << 54) == 0
        } else {
            ap == 1 || (ap == 3 && !write)
        }
}

/// Translation and permission aborts can race a leaf replacement.
#[must_use]
pub const fn retryable_abort(status: u64, address: u64, user_limit: u64) -> bool {
    address < user_limit && ((status >= 4 && status <= 7) || (status >= 12 && status <= 15))
}

/// Shared owned frames must remain read-only in hardware until privatized.
#[must_use]
pub const fn needs_cow(owned: bool, shared: bool, cow: bool) -> bool {
    owned && (shared || cow)
}

/// Whether a table contains no valid descriptors.
#[must_use]
pub fn table_is_empty(entries: &[u64]) -> bool {
    entries.iter().all(|entry| entry & 1 == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_respect_user_read_and_write() {
        assert_eq!(access_permissions(true, false, false), 0b10);
        assert_eq!(access_permissions(true, false, true), 0b00);
        assert_eq!(access_permissions(true, true, false), 0b11);
        assert_eq!(access_permissions(true, true, true), 0b01);
        assert_eq!(access_permissions(false, true, false), 0b10);
        assert_eq!(access_permissions(false, true, true), 0b00);
    }

    #[test]
    fn write_normalization_and_retry_require_effective_access() {
        assert_eq!(normalize_permissions(false, true), (true, true));
        assert_eq!(normalize_permissions(false, false), (false, false));
        assert!(user_write_permitted(true, true, true, false));
        assert!(!user_write_permitted(true, false, true, false));
        assert!(!user_write_permitted(true, true, false, false));
        assert!(!user_write_permitted(true, true, true, true));
        assert!(!user_write_permitted(false, true, true, false));
    }

    #[test]
    fn retry_checks_access_and_fault_type() {
        let rw = 3 | (1 << 6);
        let ro = 3 | (3 << 6);
        assert!(leaf_permits_access(rw, true, false));
        assert!(leaf_permits_access(ro, false, false));
        assert!(!leaf_permits_access(ro, true, false));
        assert!(!leaf_permits_access(rw | (1 << 54), false, true));
        assert!(leaf_permits_access(ro, false, true));
        let execute_only = 3 | (2 << 6);
        assert!(leaf_permits_access(execute_only, false, true));
        assert!(!leaf_permits_access(execute_only, false, false));
        assert!(!leaf_permits_access(execute_only | (1 << 54), false, true));
        assert!(!leaf_permits_access(0, false, false));
        assert!(!leaf_permits_access(3, false, false));
        assert!(retryable_abort(4, 1, 100));
        assert!(retryable_abort(15, 1, 100));
        assert!(!retryable_abort(8, 1, 100));
        assert!(!retryable_abort(4, 100, 100));
    }

    #[test]
    fn shared_owned_pages_stay_cow() {
        assert!(needs_cow(true, true, false));
        assert!(needs_cow(true, false, true));
        assert!(!needs_cow(true, false, false));
        assert!(!needs_cow(false, true, false));
    }

    #[test]
    fn empty_table_ignores_invalid_descriptors() {
        assert!(table_is_empty(&[0, 2, 0]));
        assert!(!table_is_empty(&[0, 3, 0]));
        assert!(!table_is_empty(&[1]));
    }
}

/// Return the end of an extent that fits within the address limit.
#[must_use]
pub fn extent_end(start: u64, len: u64, limit: u64) -> Option<u64> {
    start.checked_add(len).filter(|&end| end <= limit)
}

/// Find the first vacant page-aligned extent at or after `start` in sorted page keys.
#[must_use]
pub fn find_vacant_range(
    start: u64,
    len: u64,
    page_size: u64,
    limit: u64,
    pages: impl Iterator<Item = u64>,
) -> Option<u64> {
    let mut base = start;
    for page in pages {
        if page < base {
            continue;
        }
        let end = base.checked_add(len)?;
        if end > limit {
            return None;
        }
        if page >= end {
            return Some(base);
        }
        base = page.checked_add(page_size)?;
    }
    (base.checked_add(len)? <= limit).then_some(base)
}

/// Requested address-placement mode for `mmap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmapPlacement {
    Free { hint: u64 },
    Fixed,
    FixedNoReplace,
}

/// Pure error classification for `mmap` placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmapError {
    Invalid,
    Exists,
    NoMem,
}

/// Choose a page-aligned `[base, base + aligned_len)` range for `mmap`.
///
/// # Errors
/// - `MmapError::Invalid` for zero/overflowing `len`, or an unaligned/zero `MAP_FIXED*` address.
/// - `MmapError::Exists` when `FixedNoReplace` overlaps an existing mapping.
/// - `MmapError::NoMem` when no vacant range fits below `limit`.
pub fn place_mmap_range<O, F>(
    addr: u64,
    len: u64,
    page_size: u64,
    limit: u64,
    placement: MmapPlacement,
    mut is_range_occupied: O,
    mut find_vacant: F,
) -> Result<(u64, u64), MmapError>
where
    O: FnMut(u64, u64) -> bool,
    F: FnMut(u64) -> Option<u64>,
{
    if len == 0 || page_size == 0 || !page_size.is_power_of_two() {
        return Err(MmapError::Invalid);
    }
    let aligned_len = len
        .checked_next_multiple_of(page_size)
        .ok_or(MmapError::Invalid)?;
    let mask = page_size - 1;
    match placement {
        MmapPlacement::Fixed | MmapPlacement::FixedNoReplace => {
            if addr == 0 || (addr & mask) != 0 {
                return Err(MmapError::Invalid);
            }
            let end = addr.checked_add(aligned_len).ok_or(MmapError::Invalid)?;
            if end > limit {
                return Err(MmapError::NoMem);
            }
            if matches!(placement, MmapPlacement::FixedNoReplace) && is_range_occupied(addr, end) {
                return Err(MmapError::Exists);
            }
            Ok((addr, end))
        }
        MmapPlacement::Free { hint } => {
            if hint != 0 {
                let rounded = hint & !mask;
                if rounded >= page_size
                    && let Some(end) = extent_end(rounded, aligned_len, limit)
                    && !is_range_occupied(rounded, end)
                {
                    return Ok((rounded, end));
                }
            }
            let base = find_vacant(aligned_len).ok_or(MmapError::NoMem)?;
            let end = extent_end(base, aligned_len, limit).ok_or(MmapError::NoMem)?;
            Ok((base, end))
        }
    }
}

/// Format sorted resident/lazy user pages `(va, read, write, execute, shared)` as `/proc/self/maps`.
///
/// # Errors
/// Returns `core::fmt::Error` if writing to `out` fails.
pub fn format_proc_maps(
    out: &mut impl Write,
    pages: impl Iterator<Item = (u64, bool, bool, bool, bool)>,
    page_size: u64,
) -> core::fmt::Result {
    let mut current: Option<(u64, u64, [char; 4])> = None;
    let flush = |out: &mut dyn Write, start: u64, end: u64, p: [char; 4]| -> core::fmt::Result {
        writeln!(
            out,
            "{start:012x}-{end:012x} {}{}{}{} 00000000 00:00 0",
            p[0], p[1], p[2], p[3]
        )
    };
    for (va, read, write, execute, shared) in pages {
        let perms = [
            if read { 'r' } else { '-' },
            if write { 'w' } else { '-' },
            if execute { 'x' } else { '-' },
            if shared { 's' } else { 'p' },
        ];
        match current {
            Some((start, end, prev)) if end == va && prev == perms => {
                current = Some((start, va.saturating_add(page_size), perms));
            }
            Some((start, end, prev)) => {
                flush(out, start, end, prev)?;
                current = Some((va, va.saturating_add(page_size), perms));
            }
            None => {
                current = Some((va, va.saturating_add(page_size), perms));
            }
        }
    }
    if let Some((start, end, prev)) = current {
        flush(out, start, end, prev)?;
    }
    Ok(())
}

#[cfg(test)]
mod vacant_tests {
    use super::{extent_end, find_vacant_range};

    #[test]
    fn extent_end_checks_limit_and_overflow() {
        assert_eq!(extent_end(0x7000, 0x1000, 0x8000), Some(0x8000));
        assert_eq!(extent_end(0x7000, 0x2000, 0x8000), None);
        assert_eq!(extent_end(u64::MAX, 1, u64::MAX), None);
    }

    #[test]
    fn vacancy_search_accepts_only_keys_at_or_above_start() {
        let pages = [0x1000, 0x4000, 0x5000];
        let start = 0x4000;
        let keys = pages.into_iter().filter(|&page| page >= start);
        assert_eq!(
            find_vacant_range(start, 0x1000, 0x1000, 0x8000, keys),
            Some(0x6000)
        );
    }
    #[test]
    fn skips_occupied_pages_and_obeys_limit() {
        let pages = [0x1000, 0x3000, 0x4000];
        assert_eq!(
            find_vacant_range(0x1000, 0x2000, 0x1000, 0x8000, pages.into_iter()),
            Some(0x5000)
        );
        assert_eq!(
            find_vacant_range(0x1000, 0x2000, 0x1000, 0x6000, pages.into_iter()),
            None
        );
        assert_eq!(
            find_vacant_range(0x6000, 0x2000, 0x1000, 0x8000, pages.into_iter()),
            Some(0x6000)
        );
        assert_eq!(
            find_vacant_range(u64::MAX - 1, 4, 1, u64::MAX, [].into_iter()),
            None
        );
    }
}

#[cfg(test)]
mod placement_and_maps_tests {
    use super::{MmapError, MmapPlacement, format_proc_maps, place_mmap_range};

    const PAGE: u64 = 4096;
    const LIMIT: u64 = 0x10_0000;

    #[test]
    fn free_hint_honored_when_vacant_and_falls_back_when_occupied() {
        let occupied = |s: u64, e: u64| s < 0x2_2000 && e > 0x2_0000;
        let ok = place_mmap_range(
            0x3_0123,
            PAGE,
            PAGE,
            LIMIT,
            MmapPlacement::Free { hint: 0x3_0123 },
            occupied,
            |_| Some(0x8_0000),
        );
        assert_eq!(ok, Ok((0x3_0000, 0x3_1000)));

        let fallback = place_mmap_range(
            0x2_0000,
            PAGE,
            PAGE,
            LIMIT,
            MmapPlacement::Free { hint: 0x2_0000 },
            occupied,
            |_| Some(0x8_0000),
        );
        assert_eq!(fallback, Ok((0x8_0000, 0x8_1000)));

        let out_of_limit = place_mmap_range(
            LIMIT,
            PAGE,
            PAGE,
            LIMIT,
            MmapPlacement::Free { hint: LIMIT },
            |_, _| false,
            |_| Some(0x8_0000),
        );
        assert_eq!(out_of_limit, Ok((0x8_0000, 0x8_1000)));
    }

    #[test]
    fn fixed_and_noreplace_validate_alignment_overlap_and_limit() {
        assert_eq!(
            place_mmap_range(
                0x2_0001,
                PAGE,
                PAGE,
                LIMIT,
                MmapPlacement::Fixed,
                |_, _| false,
                |_| None
            ),
            Err(MmapError::Invalid)
        );
        assert_eq!(
            place_mmap_range(
                0,
                PAGE,
                PAGE,
                LIMIT,
                MmapPlacement::FixedNoReplace,
                |_, _| false,
                |_| None
            ),
            Err(MmapError::Invalid)
        );
        assert_eq!(
            place_mmap_range(
                LIMIT,
                PAGE,
                PAGE,
                LIMIT,
                MmapPlacement::Fixed,
                |_, _| false,
                |_| None
            ),
            Err(MmapError::NoMem)
        );
        assert_eq!(
            place_mmap_range(
                0x2_0000,
                PAGE,
                PAGE,
                LIMIT,
                MmapPlacement::FixedNoReplace,
                |s, e| s < 0x2_2000 && e > 0x2_0000,
                |_| None,
            ),
            Err(MmapError::Exists)
        );
        assert_eq!(
            place_mmap_range(
                0x2_0000,
                PAGE,
                PAGE,
                LIMIT,
                MmapPlacement::Fixed,
                |_, _| true,
                |_| None,
            ),
            Ok((0x2_0000, 0x2_1000))
        );
        assert_eq!(
            place_mmap_range(
                0x4_0000,
                PAGE,
                PAGE,
                LIMIT,
                MmapPlacement::FixedNoReplace,
                |_, _| false,
                |_| None,
            ),
            Ok((0x4_0000, 0x4_1000))
        );
    }

    #[test]
    fn format_proc_maps_coalesces_adjacent_identical_pages() {
        let pages = [
            (0x1000, true, false, true, false),
            (0x2000, true, false, true, false),
            (0x3000, true, true, false, false),
            (0x5000, true, false, false, true),
        ];
        let mut text = String::new();
        format_proc_maps(&mut text, pages.into_iter(), PAGE).unwrap();
        assert_eq!(
            text,
            "000000001000-000000003000 r-xp 00000000 00:00 0\n\
             000000003000-000000004000 rw-p 00000000 00:00 0\n\
             000000005000-000000006000 r--s 00000000 00:00 0\n"
        );
    }
}

/// Initial eager stack commit on `execve` (64 KiB); additional pages grow on fault.
pub const INITIAL_STACK_COMMIT: u64 = 64 * 1024;
/// Default `RLIMIT_STACK` ceiling (8 MiB).
pub const DEFAULT_STACK_LIMIT: u64 = 8 * 1024 * 1024;
/// Maximum growable main-thread stack reservation (64 MiB).
pub const MAX_STACK_LIMIT: u64 = 64 * 1024 * 1024;
/// Minimum unmapped guard gap below the growable main-thread stack (64 KiB).
pub const STACK_GUARD_GAP: u64 = 64 * 1024;
const STACK_GROWTH_WINDOW: u64 = 64 * 1024;

/// Growable main-thread stack bounds (`[bottom, top)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackRegion {
    pub top: u64,
    pub bottom: u64,
    pub limit: u64,
}

impl StackRegion {
    /// Effective page-aligned stack limit clamped to `[INITIAL_STACK_COMMIT, MAX_STACK_LIMIT]`.
    #[must_use]
    pub const fn effective_limit(rlim_stack: u64) -> u64 {
        let clamped = if rlim_stack < INITIAL_STACK_COMMIT {
            INITIAL_STACK_COMMIT
        } else if rlim_stack > MAX_STACK_LIMIT {
            MAX_STACK_LIMIT
        } else {
            rlim_stack
        };
        clamped & !0xfff
    }

    /// Lowest virtual address reserved for the stack plus its guard gap.
    #[must_use]
    pub const fn reserved_floor(&self, rlim_stack: u64) -> u64 {
        self.top
            .saturating_sub(Self::effective_limit(rlim_stack))
            .saturating_sub(STACK_GUARD_GAP)
    }

    /// Check whether a translation fault at `fault_va` with user stack pointer `sp_el0`
    /// may expand this stack downward under `rlim_stack`, returning the new page-aligned
    /// `bottom` on success.
    #[must_use]
    pub const fn can_grow_to(&self, fault_va: u64, sp_el0: u64, rlim_stack: u64) -> Option<u64> {
        if self.top == 0 || fault_va >= self.bottom {
            return None;
        }
        let min_bottom = self.top.saturating_sub(Self::effective_limit(rlim_stack));
        if fault_va < min_bottom {
            return None;
        }
        if sp_el0 != 0
            && fault_va < sp_el0.saturating_sub(STACK_GROWTH_WINDOW)
            && fault_va < self.bottom.saturating_sub(STACK_GROWTH_WINDOW)
        {
            return None;
        }
        Some(fault_va & !0xfff)
    }
}

/// Validate `MAP_GROWSDOWN` / `MAP_STACK` flags for `mmap`.
///
/// # Errors
/// Returns `-EINVAL` if `MAP_GROWSDOWN` is combined with `MAP_SHARED`.
pub const fn validate_mmap_stack_flags(flags: u64) -> Result<(), i64> {
    use crate::abi::{errno, map_flags};
    if (flags & map_flags::GROWSDOWN) != 0 && (flags & map_flags::SHARED) != 0 {
        return Err(-errno::EINVAL);
    }
    Ok(())
}

#[cfg(test)]
mod stack_tests {
    use super::*;
    use crate::abi::{errno, map_flags};

    #[test]
    fn stack_grows_past_256kib_up_to_rlimit_and_rejects_overflow() {
        let top = 0x0000_007f_fff0_0000;
        let mut stack = StackRegion {
            top,
            bottom: top - INITIAL_STACK_COMMIT,
            limit: DEFAULT_STACK_LIMIT,
        };
        let rlim = 1024 * 1024; // 1 MiB

        // Grow past 256 KiB (e.g. to -512 KiB).
        let target_512k = top - 512 * 1024;
        let new_bottom = stack
            .can_grow_to(target_512k + 128, target_512k, rlim)
            .expect("stack should grow to 512 KiB");
        assert_eq!(new_bottom, target_512k);
        stack.bottom = new_bottom;

        // Access beyond 1 MiB RLIMIT_STACK fails -> SIGSEGV.
        let overflow = top - rlim - 4096;
        assert_eq!(stack.can_grow_to(overflow, overflow, rlim), None);

        // Stray pointer far below sp_el0 fails.
        assert_eq!(stack.can_grow_to(top - 900 * 1024, target_512k, rlim), None);
    }

    #[test]
    fn guard_floor_leaves_gap_below_stack_limit() {
        let top = 0x0000_007f_fff0_0000;
        let stack = StackRegion {
            top,
            bottom: top - INITIAL_STACK_COMMIT,
            limit: DEFAULT_STACK_LIMIT,
        };
        assert_eq!(
            stack.reserved_floor(DEFAULT_STACK_LIMIT),
            top - DEFAULT_STACK_LIMIT - STACK_GUARD_GAP
        );
    }

    #[test]
    fn mmap_stack_flag_validation_matches_linux() {
        assert_eq!(
            validate_mmap_stack_flags(map_flags::PRIVATE | map_flags::ANONYMOUS | map_flags::STACK),
            Ok(())
        );
        assert_eq!(
            validate_mmap_stack_flags(
                map_flags::PRIVATE | map_flags::ANONYMOUS | map_flags::GROWSDOWN
            ),
            Ok(())
        );
        assert_eq!(
            validate_mmap_stack_flags(
                map_flags::SHARED | map_flags::ANONYMOUS | map_flags::GROWSDOWN
            ),
            Err(-errno::EINVAL)
        );
    }
}

/// `SCTLR_EL1.UCT` (bit 15): allow EL0 reads of `CTR_EL0` (needed for `__clear_cache`).
pub const SCTLR_EL1_UCT: u64 = 1 << 15;
/// `SCTLR_EL1.UCI` (bit 26): allow EL0 `DC CVAU` / `IC IVAU` cache maintenance instructions.
pub const SCTLR_EL1_UCI: u64 = 1 << 26;

/// Return `true` when `mprotect` / `mremap` must clean D-cache to `PoU` and invalidate I-cache.
#[must_use]
pub const fn needs_icache_sync(now_exec: bool, is_resident: bool) -> bool {
    now_exec && is_resident
}

/// Validated layout of a `MAP_PRIVATE` regular-file `mmap` request (#47).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileMmapPlan {
    /// Page-aligned mapping length in bytes.
    pub aligned_len: u64,
    /// Placement strategy (`Free`, `Fixed`, or `FixedNoReplace`).
    pub placement: MmapPlacement,
    /// Total 4 KiB pages covered by the mapping.
    pub total_pages: usize,
    /// Leading pages that overlap `[0, file_size)` and must be populated from the file.
    /// Pages in `populated_pages..total_pages` lie wholly past EOF and raise `SIGBUS`.
    pub populated_pages: usize,
    /// Exact byte count to read from the file starting at `offset` (zero-padded to page boundary).
    pub populated_bytes: usize,
}

/// Input parameters for validating a regular-file `mmap` request (#47).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileMmapRequest {
    pub addr_hint: u64,
    pub len: u64,
    pub prot_bits: u64,
    pub flags: u64,
    pub offset: u64,
    pub page_size: u64,
    pub open_acc_mode: u32,
    pub file_size: u64,
}

/// Validate Linux flags, access mode, alignment, and `off_t` span for a regular-file `mmap` (#47).
///
/// # Errors
/// - `-EINVAL`: zero length, invalid `MAP_TYPE`, misaligned offset, or `MAP_GROWSDOWN | MAP_SHARED`.
/// - `-EOPNOTSUPP`: `MAP_SHARED_VALIDATE` carrying an unknown/unsupported flag bit.
/// - `-EACCES`: write-only descriptor (`O_WRONLY`), or `MAP_SHARED` + `PROT_WRITE` on a non-`O_RDWR` descriptor.
/// - `-EOVERFLOW`: `offset` or `offset + aligned_len` exceeds `i64::MAX` (`off_t`).
/// - `-ENOMEM`: `aligned_len` overflows `u64` or page count exceeds `usize::MAX`.
/// - `-ENOSYS`: shared (`MAP_SHARED` / `MAP_SHARED_VALIDATE`) regular-file mapping (not yet supported).
pub fn validate_file_mmap(req: FileMmapRequest) -> Result<FileMmapPlan, i64> {
    use crate::abi::{errno, map_flags, open_flags, prot};

    const VALIDATE_KNOWN_FLAGS: u64 = map_flags::SHARED_VALIDATE
        | map_flags::FIXED
        | map_flags::ANONYMOUS
        | map_flags::GROWSDOWN
        | map_flags::DENYWRITE
        | map_flags::EXECUTABLE
        | map_flags::NORESERVE
        | map_flags::POPULATE
        | map_flags::NONBLOCK
        | map_flags::STACK
        | map_flags::FIXED_NOREPLACE;

    let FileMmapRequest {
        addr_hint,
        len,
        prot_bits,
        flags,
        offset,
        page_size,
        open_acc_mode,
        file_size,
    } = req;

    if len == 0 || page_size == 0 || !page_size.is_power_of_two() {
        return Err(-errno::EINVAL);
    }
    if (offset & (page_size - 1)) != 0 {
        return Err(-errno::EINVAL);
    }
    let map_type = flags & map_flags::TYPE_MASK;
    match map_type {
        map_flags::PRIVATE => {}
        map_flags::SHARED => {
            validate_mmap_stack_flags(flags)?;
        }
        map_flags::SHARED_VALIDATE => {
            if (flags & !VALIDATE_KNOWN_FLAGS) != 0 {
                return Err(-errno::EOPNOTSUPP);
            }
            validate_mmap_stack_flags(flags)?;
        }
        _ => return Err(-errno::EINVAL),
    }

    let aligned_len = len
        .checked_next_multiple_of(page_size)
        .ok_or(-errno::ENOMEM)?;
    let max_off = i64::MAX as u64;
    if offset > max_off
        || offset
            .checked_add(aligned_len)
            .is_none_or(|end| end > max_off)
    {
        return Err(-errno::EOVERFLOW);
    }

    // Linux requires read access on the open file description for all regular-file mappings.
    if open_acc_mode == open_flags::O_WRONLY {
        return Err(-errno::EACCES);
    }
    if map_type != map_flags::PRIVATE {
        if (prot_bits & prot::WRITE) != 0 && open_acc_mode != open_flags::O_RDWR {
            return Err(-errno::EACCES);
        }
        return Err(-errno::ENOSYS);
    }

    let total_pages = usize::try_from(aligned_len / page_size).map_err(|_| -errno::ENOMEM)?;
    let populated_u64 = file_size.saturating_sub(offset).min(aligned_len);
    let populated_bytes = usize::try_from(populated_u64).map_err(|_| -errno::ENOMEM)?;
    let populated_pages =
        usize::try_from(populated_u64.div_ceil(page_size)).map_err(|_| -errno::ENOMEM)?;
    let placement = if (flags & map_flags::FIXED_NOREPLACE) != 0 {
        MmapPlacement::FixedNoReplace
    } else if (flags & map_flags::FIXED) != 0 {
        MmapPlacement::Fixed
    } else {
        MmapPlacement::Free { hint: addr_hint }
    };

    Ok(FileMmapPlan {
        aligned_len,
        placement,
        total_pages,
        populated_pages,
        populated_bytes,
    })
}

#[cfg(test)]
mod icache_tests {
    use super::*;
    use crate::abi::{errno, map_flags, open_flags, prot};

    #[test]
    fn sctlr_el0_cache_bits_and_icache_predicate() {
        assert_eq!(SCTLR_EL1_UCT, 1 << 15);
        assert_eq!(SCTLR_EL1_UCI, 1 << 26);
        assert!(needs_icache_sync(true, true));
        assert!(!needs_icache_sync(true, false));
        assert!(!needs_icache_sync(false, true));
    }

    #[test]
    fn file_mmap_validation_checks_flags_access_overflow_and_eof_pages() {
        let base_req = FileMmapRequest {
            addr_hint: 0,
            len: 4096,
            prot_bits: prot::READ,
            flags: map_flags::PRIVATE,
            offset: 0,
            page_size: 4096,
            open_acc_mode: open_flags::O_RDONLY,
            file_size: 4096,
        };
        // Basic private mapping spanning 1 populated partial page + 2 whole past-EOF SIGBUS pages.
        let plan = validate_file_mmap(FileMmapRequest {
            len: 10_000,
            file_size: 512,
            ..base_req
        })
        .expect("valid MAP_PRIVATE");
        assert_eq!(plan.aligned_len, 12_288);
        assert_eq!(plan.total_pages, 3);
        assert_eq!(plan.populated_pages, 1);
        assert_eq!(plan.populated_bytes, 512);
        assert_eq!(plan.placement, MmapPlacement::Free { hint: 0 });

        // Offset strictly past EOF: zero populated pages, all pages SIGBUS.
        let past_eof = validate_file_mmap(FileMmapRequest {
            addr_hint: 0x20_0000,
            flags: map_flags::PRIVATE | map_flags::FIXED_NOREPLACE,
            offset: 8192,
            file_size: 100,
            ..base_req
        })
        .expect("past-EOF MAP_PRIVATE");
        assert_eq!(past_eof.populated_pages, 0);
        assert_eq!(past_eof.total_pages, 1);
        assert_eq!(past_eof.placement, MmapPlacement::FixedNoReplace);

        // Write-only descriptor returns EACCES even for PROT_READ or PROT_NONE.
        assert_eq!(
            validate_file_mmap(FileMmapRequest {
                open_acc_mode: open_flags::O_WRONLY,
                ..base_req
            }),
            Err(-errno::EACCES)
        );
        // Rounded offset span overflowing off_t returns EOVERFLOW.
        let near_max = (i64::MAX as u64) & !0xfff;
        assert_eq!(
            validate_file_mmap(FileMmapRequest {
                len: 8192,
                offset: near_max,
                ..base_req
            }),
            Err(-errno::EOVERFLOW)
        );
        // MAP_SHARED_VALIDATE rejects unknown flag bits with EOPNOTSUPP.
        assert_eq!(
            validate_file_mmap(FileMmapRequest {
                flags: map_flags::SHARED_VALIDATE | (1 << 30),
                ..base_req
            }),
            Err(-errno::EOPNOTSUPP)
        );
        // MAP_SHARED | PROT_WRITE on O_RDONLY returns EACCES.
        assert_eq!(
            validate_file_mmap(FileMmapRequest {
                prot_bits: prot::READ | prot::WRITE,
                flags: map_flags::SHARED,
                ..base_req
            }),
            Err(-errno::EACCES)
        );
        // Missing MAP_TYPE or unaligned offset returns EINVAL.
        assert_eq!(
            validate_file_mmap(FileMmapRequest {
                flags: 0,
                ..base_req
            }),
            Err(-errno::EINVAL)
        );
        assert_eq!(
            validate_file_mmap(FileMmapRequest {
                offset: 1,
                ..base_req
            }),
            Err(-errno::EINVAL)
        );
    }
}
