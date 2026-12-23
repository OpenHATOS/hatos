//! Address-space region map for the x86-64 kernel (contract K3).
//!
//! A [`VmSpace`] is a window `[base, end)` of page-aligned addresses that holds
//! non-overlapping regions, each with one protection. A region with protection
//! [`Prot::NONE`] is a reservation: it reads and writes nothing and is not charged
//! against the limit. Any other protection is committed, and its bytes count
//! against the limit until the range is unmapped or set back to `NONE`.
//!
//! The map only does address and accounting bookkeeping. It holds no frames and
//! no page tables, so the kernel decides what backs a committed page. The kernel
//! then charges the same bytes it reports here.
//!
//! Adjacent regions with equal protection are merged, so the region count stays
//! small after a long sequence of reservations and commits. Every failed call
//! leaves the map unchanged.

extern crate alloc;

use alloc::{collections::BTreeMap, vec::Vec};

use crate::abi::errno;

/// Size of the page granule. Every address and length is a multiple of it.
pub const PAGE_SIZE: u64 = 4096;

/// Page protection bits, in the `PROT_READ`, `PROT_WRITE`, `PROT_EXEC` encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prot(u8);

impl Prot {
    /// `PROT_NONE`: a reservation that holds no memory.
    pub const NONE: Self = Self(0);
    /// `PROT_READ`.
    pub const READ: Self = Self(1);
    /// `PROT_WRITE`.
    pub const WRITE: Self = Self(2);
    /// `PROT_EXEC`.
    pub const EXEC: Self = Self(4);
    /// `PROT_READ | PROT_WRITE`.
    pub const READ_WRITE: Self = Self(3);

    /// Parses `PROT_*` bits. Returns `None` for any bit outside the three defined ones.
    #[must_use]
    pub fn from_bits(bits: u64) -> Option<Self> {
        // Three defined bits fit in the low byte; wider values are refused.
        u8::try_from(bits)
            .ok()
            .filter(|byte| byte & !7 == 0)
            .map(Self)
    }

    /// The `PROT_*` bits.
    #[must_use]
    pub const fn bits(self) -> u64 {
        // A `u8` widens losslessly to `u64`.
        self.0 as u64
    }

    /// Whether a region with this protection holds committed memory.
    #[must_use]
    pub const fn is_committed(self) -> bool {
        self.0 != 0
    }
}

/// Where [`VmSpace::map`] places a new region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Any free range. `hint` is taken when that range is free and page-aligned,
    /// and ignored otherwise (K3: an address hint is advisory).
    Any {
        /// The requested start address, if any.
        hint: Option<u64>,
    },
    /// Exactly this start address. Overlapping regions are replaced (`MAP_FIXED`).
    Fixed(u64),
    /// Exactly this start address, or [`VmError::Exists`] when anything overlaps
    /// (`MAP_FIXED_NOREPLACE`).
    FixedNoReplace(u64),
}

/// Why a region-map call was refused. Each variant names the errno that the
/// system call returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmError {
    /// A zero or misaligned argument, or a fixed range outside the window (`EINVAL`).
    Invalid,
    /// No free range, a range that is not fully mapped, or the limit would be
    /// exceeded (`ENOMEM`).
    NoMemory,
    /// `MAP_FIXED_NOREPLACE` over an existing region (`EEXIST`).
    Exists,
}

impl VmError {
    /// The positive Linux errno for this error.
    #[must_use]
    pub const fn errno(self) -> i64 {
        match self {
            Self::Invalid => errno::EINVAL,
            Self::NoMemory => errno::ENOMEM,
            Self::Exists => errno::EEXIST,
        }
    }
}

/// One region: the half-open range `[start, end)` with one protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    /// First address of the region.
    pub start: u64,
    /// First address after the region.
    pub end: u64,
    /// Protection shared by every page of the region.
    pub prot: Prot,
}

/// Internal region entry carrying commit-limit accounting status (#465).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    region: Region,
    /// Whether committed bytes in this region count against `VmSpace::limit`.
    /// Anonymous mappings are charged; file-backed mappings are uncharged.
    charged: bool,
}

/// A page-aligned window of regions with a limit on committed bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSpace {
    base: u64,
    end: u64,
    limit: u64,
    committed: u64,
    regions: BTreeMap<u64, Entry>,
}

impl VmSpace {
    /// A window that holds nothing and may commit nothing. It stands in for a process
    /// slot that has no address space yet, and every call on it fails.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            base: 0,
            end: 0,
            limit: 0,
            committed: 0,
            regions: BTreeMap::new(),
        }
    }

    /// Creates an empty window `[base, end)` that may commit at most `limit` bytes.
    ///
    /// # Errors
    /// [`VmError::Invalid`] when the bounds are not page-aligned or the window is empty.
    pub fn new(base: u64, end: u64, limit: u64) -> Result<Self, VmError> {
        if !base.is_multiple_of(PAGE_SIZE) || !end.is_multiple_of(PAGE_SIZE) || base >= end {
            return Err(VmError::Invalid);
        }
        Ok(Self {
            base,
            end,
            limit,
            committed: 0,
            regions: BTreeMap::new(),
        })
    }

    /// Reserves `length` bytes with protection `NONE`. Costs no commit charge.
    ///
    /// # Errors
    /// The same as [`VmSpace::map`].
    pub fn reserve(&mut self, placement: Placement, length: u64) -> Result<u64, VmError> {
        self.map(placement, length, Prot::NONE)
    }

    /// Maps `length` bytes (rounded up to whole pages) with protection `prot` and
    /// returns the start address.
    ///
    /// # Errors
    /// [`VmError::Invalid`] for a zero length, a misaligned fixed address, or a fixed
    /// range outside the window. [`VmError::NoMemory`] when no free range fits, when
    /// the length overflows, or when the commit would exceed the limit.
    /// [`VmError::Exists`] for `FixedNoReplace` over an existing region.
    pub fn map(&mut self, placement: Placement, length: u64, prot: Prot) -> Result<u64, VmError> {
        self.map_below(placement, length, prot, self.end)
    }

    /// Maps `length` bytes with `prot`, keeping advisory (`Placement::Any`) placements at or below
    /// `advisory_end` while allowing explicit fixed placements anywhere in the window (#545).
    ///
    /// # Errors
    /// [`VmError::Invalid`] for a zero length, a misaligned fixed address, or a fixed
    /// range outside the window. [`VmError::NoMemory`] when no free range fits, when
    /// the length overflows, or when the commit would exceed the limit.
    /// [`VmError::Exists`] for `FixedNoReplace` over an existing region.
    pub fn map_below(
        &mut self,
        placement: Placement,
        length: u64,
        prot: Prot,
        advisory_end: u64,
    ) -> Result<u64, VmError> {
        self.map_inner(placement, length, prot, advisory_end, true)
    }

    /// Maps `length` bytes of a file-backed region with `prot` without charging the commit limit,
    /// keeping advisory placements at or below `advisory_end` (#465).
    ///
    /// # Errors
    /// [`VmError::Invalid`] for a zero length, a misaligned fixed address, or a fixed
    /// range outside the window. [`VmError::NoMemory`] when no free range fits or the length
    /// overflows. [`VmError::Exists`] for `FixedNoReplace` over an existing region.
    pub fn map_uncharged_below(
        &mut self,
        placement: Placement,
        length: u64,
        prot: Prot,
        advisory_end: u64,
    ) -> Result<u64, VmError> {
        self.map_inner(placement, length, prot, advisory_end, false)
    }

    fn map_inner(
        &mut self,
        placement: Placement,
        length: u64,
        prot: Prot,
        advisory_end: u64,
        charged: bool,
    ) -> Result<u64, VmError> {
        if length == 0 {
            return Err(VmError::Invalid);
        }
        let length = length
            .checked_next_multiple_of(PAGE_SIZE)
            .ok_or(VmError::NoMemory)?;
        let limit_end = advisory_end.min(self.end);
        let start = match placement {
            Placement::Any { hint } => match hint {
                // The hint is advisory: it is used only when the whole range is free and stays
                // within `[self.base, limit_end]`.
                Some(hint)
                    if hint.is_multiple_of(PAGE_SIZE)
                        && hint >= self.base
                        && hint.checked_add(length).is_some_and(|end| end <= limit_end)
                        && !self.overlaps(hint, hint + length) =>
                {
                    hint
                }
                _ => self
                    .first_gap_below(length, limit_end)
                    .ok_or(VmError::NoMemory)?,
            },
            Placement::Fixed(address) | Placement::FixedNoReplace(address) => {
                if !address.is_multiple_of(PAGE_SIZE) || !self.fits(address, length) {
                    return Err(VmError::Invalid);
                }
                address
            }
        };
        let end = start + length;
        if matches!(placement, Placement::FixedNoReplace(_)) && self.overlaps(start, end) {
            return Err(VmError::Exists);
        }
        // Bytes that the new region replaces give back their charge before it is taken.
        let replaced = self.committed_in(start, end);
        let added = if charged && prot.is_committed() {
            length
        } else {
            0
        };
        let committed = self.committed - replaced + added;
        if committed > self.limit {
            return Err(VmError::NoMemory);
        }
        self.carve(start, end);
        self.regions.insert(
            start,
            Entry {
                region: Region { start, end, prot },
                charged,
            },
        );
        self.committed = committed;
        self.coalesce(start);
        Ok(start)
    }

    /// Removes `[address, address + length)`. Unmapped holes inside the range are
    /// accepted. Regions that straddle the range are split, and the committed bytes
    /// removed are uncharged.
    ///
    /// # Errors
    /// [`VmError::Invalid`] for a misaligned address, a zero length, or a range
    /// outside the window.
    pub fn unmap(&mut self, address: u64, length: u64) -> Result<(), VmError> {
        let (start, end) = self.window_range(address, length)?;
        self.committed -= self.committed_in(start, end);
        self.carve(start, end);
        Ok(())
    }

    /// Sets the protection of `[address, address + length)`. Every page of the range
    /// must already be mapped. Committing charges the limit, and decommitting (setting
    /// `NONE`) uncharges.
    ///
    /// # Errors
    /// [`VmError::Invalid`] for a misaligned address, a zero length, or a range outside
    /// the window. [`VmError::NoMemory`] when a page of the range is not mapped or the
    /// commit would exceed the limit. Nothing changes on error.
    pub fn protect(&mut self, address: u64, length: u64, prot: Prot) -> Result<(), VmError> {
        let (start, end) = self.window_range(address, length)?;
        if !self.is_mapped(start, end) {
            return Err(VmError::NoMemory);
        }
        let pieces: Vec<(u64, u64, bool)> = self
            .overlapping_entries(start, end)
            .into_iter()
            .map(|entry| {
                (
                    entry.region.start.max(start),
                    entry.region.end.min(end),
                    entry.charged,
                )
            })
            .collect();
        let added: u64 = if prot.is_committed() {
            pieces
                .iter()
                .filter(|&&(_, _, charged)| charged)
                .map(|&(p_start, p_end, _)| p_end - p_start)
                .sum()
        } else {
            0
        };
        let committed = self.committed - self.committed_in(start, end) + added;
        if committed > self.limit {
            return Err(VmError::NoMemory);
        }
        self.carve(start, end);
        for (p_start, p_end, charged) in pieces {
            self.regions.insert(
                p_start,
                Entry {
                    region: Region {
                        start: p_start,
                        end: p_end,
                        prot,
                    },
                    charged,
                },
            );
            self.coalesce(p_start);
        }
        self.committed = committed;
        Ok(())
    }

    /// The region that contains `address`, if any.
    #[must_use]
    pub fn region_at(&self, address: u64) -> Option<Region> {
        self.regions
            .range(..=address)
            .next_back()
            .map(|(_, entry)| entry.region)
            .filter(|region| address < region.end)
    }

    /// The highest region whose `end <= address`, if any (used to locate the mapping
    /// directly below the stack for the 256-page guard gap, #545).
    #[must_use]
    pub fn region_below(&self, address: u64) -> Option<Region> {
        let below = self
            .region_at(address)
            .map_or(address, |containing| containing.start);
        self.regions
            .range(..below)
            .next_back()
            .map(|(_, entry)| entry.region)
    }

    /// Whether every byte of `[address, address + length)` lies in some region.
    #[must_use]
    pub fn is_covered(&self, address: u64, length: u64) -> bool {
        self.window_range(address, length)
            .is_ok_and(|(start, end)| self.is_mapped(start, end))
    }

    /// Whether any page in `[address, address + length)` is charged against the commit limit.
    #[must_use]
    pub fn any_charged(&self, address: u64, length: u64) -> bool {
        self.window_range(address, length)
            .is_ok_and(|(start, end)| {
                self.overlapping_entries(start, end)
                    .into_iter()
                    .any(|entry| entry.charged)
            })
    }

    /// Committed charged bytes inside `[address, address + length)` (0 if invalid or uncharged).
    #[must_use]
    pub fn committed_in_range(&self, address: u64, length: u64) -> u64 {
        self.window_range(address, length)
            .map_or(0, |(start, end)| self.committed_in(start, end))
    }

    /// The protection that every byte of `[address, address + length)` has, when the range is
    /// fully mapped and all of it has one protection. `None` otherwise.
    #[must_use]
    pub fn uniform_protection(&self, address: u64, length: u64) -> Option<Prot> {
        let (start, end) = self.window_range(address, length).ok()?;
        if !self.is_mapped(start, end) {
            return None;
        }
        let mut overlapping = self.overlapping_entries(start, end).into_iter();
        let first = overlapping.next()?.region.prot;
        overlapping
            .all(|entry| entry.region.prot == first)
            .then_some(first)
    }

    /// Every region, in address order.
    pub fn regions(&self) -> impl Iterator<Item = Region> + '_ {
        self.regions.values().map(|entry| entry.region)
    }

    /// Bytes charged against the limit: the total length of committed regions.
    #[must_use]
    pub fn committed(&self) -> u64 {
        self.committed
    }

    /// The most bytes this window may commit.
    #[must_use]
    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// Whether the regions are sorted, non-empty, page-aligned, inside the window,
    /// non-overlapping, merged where they touch, and charged exactly for their
    /// committed bytes. The fuzz target and the tests check this after every call.
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        let mut committed = 0;
        let mut previous: Option<(u64, Prot, bool)> = None;
        for (&key, entry) in &self.regions {
            let region = entry.region;
            if key != region.start
                || !region.start.is_multiple_of(PAGE_SIZE)
                || !region.end.is_multiple_of(PAGE_SIZE)
                || region.start >= region.end
                || region.start < self.base
                || region.end > self.end
            {
                return false;
            }
            if let Some((previous_end, previous_prot, previous_charged)) = previous {
                // Disjoint, and touching regions with identical protection and accounting must
                // have merged.
                if region.start < previous_end
                    || (region.start == previous_end
                        && previous_prot == region.prot
                        && previous_charged == entry.charged)
                {
                    return false;
                }
            }
            if entry.charged && region.prot.is_committed() {
                committed += region.end - region.start;
            }
            previous = Some((region.end, region.prot, entry.charged));
        }
        committed == self.committed && self.committed <= self.limit
    }

    /// Whether `[start, start + length)` lies inside the window.
    fn fits(&self, start: u64, length: u64) -> bool {
        start >= self.base && start.checked_add(length).is_some_and(|end| end <= self.end)
    }

    /// Validates an unmap or protect range: a non-empty, aligned range inside the window.
    fn window_range(&self, address: u64, length: u64) -> Result<(u64, u64), VmError> {
        if length == 0 || !address.is_multiple_of(PAGE_SIZE) {
            return Err(VmError::Invalid);
        }
        let length = length
            .checked_next_multiple_of(PAGE_SIZE)
            .ok_or(VmError::Invalid)?;
        if !self.fits(address, length) {
            return Err(VmError::Invalid);
        }
        Ok((address, address + length))
    }

    /// Whether any region overlaps `[start, end)`.
    fn overlaps(&self, start: u64, end: u64) -> bool {
        // Regions are disjoint and sorted, so the last one that starts before `end`
        // is the only candidate that can end after `start`.
        self.regions
            .range(..end)
            .next_back()
            .is_some_and(|(_, entry)| entry.region.end > start)
    }

    /// The entries overlapping `[start, end)`, in address order.
    fn overlapping_entries(&self, start: u64, end: u64) -> Vec<Entry> {
        let mut found: Vec<Entry> = self
            .regions
            .range(..end)
            .rev()
            .map(|(_, entry)| *entry)
            .take_while(|entry| entry.region.end > start)
            .collect();
        found.reverse();
        found
    }

    /// Committed charged bytes inside `[start, end)`.
    fn committed_in(&self, start: u64, end: u64) -> u64 {
        self.overlapping_entries(start, end)
            .iter()
            .filter(|entry| entry.charged && entry.region.prot.is_committed())
            .map(|entry| entry.region.end.min(end) - entry.region.start.max(start))
            .sum()
    }

    /// Whether every page of `[start, end)` belongs to some region.
    fn is_mapped(&self, start: u64, end: u64) -> bool {
        let mut cursor = start;
        for entry in self.overlapping_entries(start, end) {
            if entry.region.start > cursor {
                return false;
            }
            cursor = entry.region.end;
        }
        cursor >= end
    }

    /// The lowest start address where `length` bytes lie in no region and end at or below
    /// `limit_end`.
    fn first_gap_below(&self, length: u64, limit_end: u64) -> Option<u64> {
        let mut cursor = self.base;
        for entry in self.regions.values() {
            let region = entry.region;
            if region.start >= cursor && region.start - cursor >= length {
                return cursor
                    .checked_add(length)
                    .is_some_and(|end| end <= limit_end)
                    .then_some(cursor);
            }
            cursor = cursor.max(region.end);
            if cursor >= limit_end {
                return None;
            }
        }
        cursor
            .checked_add(length)
            .is_some_and(|end| end <= limit_end)
            .then_some(cursor)
    }

    /// Removes `[start, end)` from the regions. A region that straddles either edge
    /// keeps the part outside the range. Charges are left to the caller.
    fn carve(&mut self, start: u64, end: u64) {
        for entry in self.overlapping_entries(start, end) {
            let region = entry.region;
            self.regions.remove(&region.start);
            if region.start < start {
                self.regions.insert(
                    region.start,
                    Entry {
                        region: Region {
                            end: start,
                            ..region
                        },
                        charged: entry.charged,
                    },
                );
            }
            if region.end > end {
                self.regions.insert(
                    end,
                    Entry {
                        region: Region {
                            start: end,
                            ..region
                        },
                        charged: entry.charged,
                    },
                );
            }
        }
    }

    /// Merges the region that starts at `start` with its neighbours when they touch
    /// and share a protection and accounting mode.
    fn coalesce(&mut self, start: u64) {
        let Some(mut entry) = self.regions.remove(&start) else {
            return;
        };
        let previous = self
            .regions
            .range(..start)
            .next_back()
            .map(|(&key, &previous)| (key, previous));
        if let Some((key, previous)) = previous
            && previous.region.end == entry.region.start
            && previous.region.prot == entry.region.prot
            && previous.charged == entry.charged
        {
            self.regions.remove(&key);
            entry.region.start = previous.region.start;
        }
        let next = self.regions.get(&entry.region.end).copied();
        if let Some(next) = next
            && next.region.prot == entry.region.prot
            && next.charged == entry.charged
        {
            self.regions.remove(&next.region.start);
            entry.region.end = next.region.end;
        }
        self.regions.insert(entry.region.start, entry);
    }
}

/// x86-64 leaf page-table entry bit: the page is present.
pub const X86_PTE_PRESENT: u64 = 1;
/// x86-64 leaf page-table entry bit: the page is writable.
pub const X86_PTE_WRITE: u64 = 2;
/// x86-64 leaf page-table entry bit: user mode may access the page.
pub const X86_PTE_USER: u64 = 4;
/// Software bit 9 of a leaf entry: the frame is a shared kernel-image page. It is
/// mapped read-only and copied on the first write (contract K4, research R4).
pub const X86_PTE_SHARED: u64 = 1 << 9;
/// x86-64 leaf page-table entry bit 63: instruction fetch is forbidden.
pub const X86_PTE_NX: u64 = 1 << 63;

/// The leaf entry bits (without the frame address) for a page of a region with `prot`.
///
/// A reservation has no entry at all, so it yields 0. A committed page is user
/// accessible. Its write bit follows `prot`, except for a shared page, which stays
/// read-only until a write copies it. The execute permission is the NX bit's inverse.
#[must_use]
pub const fn x86_leaf_flags(prot: Prot, shared: bool) -> u64 {
    if !prot.is_committed() {
        return 0;
    }
    let mut flags = X86_PTE_PRESENT | X86_PTE_USER;
    if prot.bits() & 2 != 0 && !shared {
        flags |= X86_PTE_WRITE;
    }
    if shared {
        flags |= X86_PTE_SHARED;
    }
    if prot.bits() & 4 == 0 {
        flags |= X86_PTE_NX;
    }
    flags
}

/// The table indices of `address` in a four-level walk below its PML4 slot: the PDPT,
/// page-directory and page-table indices, each in `0..512`.
#[must_use]
pub const fn x86_indices(address: u64) -> [usize; 3] {
    [
        ((address >> 30) & 511) as usize,
        ((address >> 21) & 511) as usize,
        ((address >> 12) & 511) as usize,
    ]
}

#[cfg(test)]
mod x86_tests {
    use super::*;

    #[test]
    fn reservation_has_no_entry() {
        assert_eq!(x86_leaf_flags(Prot::NONE, false), 0);
        assert_eq!(x86_leaf_flags(Prot::NONE, true), 0);
    }

    #[test]
    fn committed_private_page_is_user_writable_and_no_exec() {
        let flags = x86_leaf_flags(Prot::READ_WRITE, false);
        assert_eq!(
            flags,
            X86_PTE_PRESENT | X86_PTE_USER | X86_PTE_WRITE | X86_PTE_NX
        );
    }

    #[test]
    fn executable_read_only_page_has_no_nx_and_no_write() {
        let read_exec = Prot::from_bits(5).expect("PROT_READ | PROT_EXEC");
        let flags = x86_leaf_flags(read_exec, false);
        assert_eq!(flags, X86_PTE_PRESENT | X86_PTE_USER);
        assert_eq!(flags & X86_PTE_WRITE, 0);
        assert_eq!(flags & X86_PTE_NX, 0);
    }

    #[test]
    fn shared_page_is_read_only_even_when_the_region_is_writable() {
        let flags = x86_leaf_flags(Prot::READ_WRITE, true);
        assert_eq!(flags & X86_PTE_WRITE, 0);
        assert_ne!(flags & X86_PTE_SHARED, 0);
        assert_ne!(flags & X86_PTE_PRESENT, 0);
    }

    #[test]
    fn indices_split_the_address_into_three_levels() {
        // The user window starts at 1 TiB, the first entry of its PML4 slot.
        assert_eq!(x86_indices(1 << 40), [0, 0, 0]);
        assert_eq!(
            x86_indices((1 << 40) + (3 << 30) + (5 << 21) + (7 << 12)),
            [3, 5, 7]
        );
        // The last page of a 128 GiB window is entry 127 of its PDPT.
        assert_eq!(x86_indices((1 << 40) + (128 << 30) - 4096)[0], 127);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    /// The x86-64 user window starts at 4 GiB, above the kernel identity map.
    const BASE: u64 = 4 * GIB;

    fn space(limit: u64) -> VmSpace {
        VmSpace::new(BASE, BASE + 64 * GIB, limit).expect("valid window")
    }

    #[test]
    fn window_must_be_page_aligned_and_not_empty() {
        assert_eq!(
            VmSpace::new(BASE + 1, BASE + 64 * GIB, MIB),
            Err(VmError::Invalid)
        );
        assert_eq!(VmSpace::new(BASE, BASE + 4097, MIB), Err(VmError::Invalid));
        assert_eq!(VmSpace::new(BASE, BASE, MIB), Err(VmError::Invalid));
    }

    #[test]
    fn reservations_cost_no_commit_charge() {
        let mut space = space(MIB);
        let first = space
            .reserve(Placement::Any { hint: None }, 8 * GIB)
            .unwrap();
        let second = space
            .reserve(Placement::Any { hint: None }, 8 * GIB)
            .unwrap();
        assert!(second >= first + 8 * GIB);
        assert_eq!(space.committed(), 0);
        assert_eq!(
            space.region_at(first).map(|region| region.prot),
            Some(Prot::NONE)
        );
        assert!(space.is_consistent());
    }

    #[test]
    fn several_gib_reservations_coexist_in_one_window() {
        let mut space = space(MIB);
        let mut starts = Vec::new();
        for _ in 0..4 {
            starts.push(
                space
                    .reserve(Placement::Any { hint: None }, 8 * GIB)
                    .unwrap(),
            );
        }
        for pair in starts.windows(2) {
            assert!(pair[1] >= pair[0] + 8 * GIB);
        }
        let reserved: u64 = space
            .regions()
            .map(|region| region.end - region.start)
            .sum();
        assert_eq!(reserved, 32 * GIB);
        assert_eq!(space.committed(), 0);
    }

    #[test]
    fn protect_commits_part_of_a_reservation_and_splits_it() {
        let mut space = space(MIB);
        let start = space
            .reserve(Placement::Any { hint: None }, 8 * GIB)
            .unwrap();
        space.protect(start, 64 * KIB, Prot::READ_WRITE).unwrap();
        assert_eq!(space.committed(), 64 * KIB);
        let regions: Vec<Region> = space.regions().collect();
        assert_eq!(
            regions,
            vec![
                Region {
                    start,
                    end: start + 64 * KIB,
                    prot: Prot::READ_WRITE
                },
                Region {
                    start: start + 64 * KIB,
                    end: start + 8 * GIB,
                    prot: Prot::NONE
                },
            ]
        );
        assert!(space.is_consistent());
    }

    #[test]
    fn decommitting_releases_the_charge_and_merges_back() {
        let mut space = space(MIB);
        let start = space
            .reserve(Placement::Any { hint: None }, 8 * GIB)
            .unwrap();
        space.protect(start, 64 * KIB, Prot::READ_WRITE).unwrap();
        space.protect(start, 64 * KIB, Prot::NONE).unwrap();
        assert_eq!(space.committed(), 0);
        assert_eq!(
            space.regions().collect::<Vec<_>>(),
            vec![Region {
                start,
                end: start + 8 * GIB,
                prot: Prot::NONE
            }]
        );
        assert!(space.is_consistent());
    }

    #[test]
    fn adjacent_regions_with_equal_protection_merge() {
        let mut space = space(MIB);
        let start = space
            .reserve(Placement::Any { hint: None }, 16 * KIB)
            .unwrap();
        space.protect(start, 4 * KIB, Prot::READ_WRITE).unwrap();
        space
            .protect(start + 4 * KIB, 4 * KIB, Prot::READ_WRITE)
            .unwrap();
        assert_eq!(
            space.regions().collect::<Vec<_>>(),
            vec![
                Region {
                    start,
                    end: start + 8 * KIB,
                    prot: Prot::READ_WRITE
                },
                Region {
                    start: start + 8 * KIB,
                    end: start + 16 * KIB,
                    prot: Prot::NONE
                },
            ]
        );
        assert!(space.is_consistent());
    }

    #[test]
    fn commit_past_the_limit_fails_with_nomem_and_changes_nothing() {
        let mut space = space(MIB);
        let start = space
            .reserve(Placement::Any { hint: None }, 8 * GIB)
            .unwrap();
        let before = space.clone();
        assert_eq!(
            space.protect(start, MIB + 4 * KIB, Prot::READ_WRITE),
            Err(VmError::NoMemory)
        );
        assert_eq!(space, before);
        space.protect(start, MIB, Prot::READ_WRITE).unwrap();
        assert_eq!(space.committed(), MIB);
        assert_eq!(
            space.protect(start + MIB, 4 * KIB, Prot::READ_WRITE),
            Err(VmError::NoMemory)
        );
        assert!(space.is_consistent());
    }

    #[test]
    fn any_mapping_is_charged_against_the_limit() {
        let mut space = space(MIB);
        let before = space.clone();
        assert_eq!(
            space.map(Placement::Any { hint: None }, 2 * MIB, Prot::READ_WRITE),
            Err(VmError::NoMemory)
        );
        assert_eq!(space, before);
        assert!(
            space
                .map(Placement::Any { hint: None }, MIB, Prot::READ_WRITE)
                .is_ok()
        );
        assert_eq!(space.committed(), MIB);
    }

    #[test]
    fn protect_over_an_unmapped_hole_fails_with_nomem() {
        let mut space = space(MIB);
        let start = space
            .reserve(Placement::Any { hint: None }, 12 * KIB)
            .unwrap();
        space.unmap(start + 4 * KIB, 4 * KIB).unwrap();
        let before = space.clone();
        assert_eq!(
            space.protect(start, 12 * KIB, Prot::READ_WRITE),
            Err(VmError::NoMemory)
        );
        assert_eq!(space, before);
    }

    #[test]
    fn fixed_no_replace_refuses_overlap_with_exists() {
        let mut space = space(MIB);
        let start = space
            .reserve(Placement::Any { hint: None }, 8 * GIB)
            .unwrap();
        let before = space.clone();
        assert_eq!(
            space.map(
                Placement::FixedNoReplace(start + 4 * KIB),
                4 * KIB,
                Prot::READ_WRITE
            ),
            Err(VmError::Exists)
        );
        assert_eq!(space, before);
        assert_eq!(
            space.map(
                Placement::FixedNoReplace(start + 8 * GIB),
                4 * KIB,
                Prot::READ_WRITE
            ),
            Ok(start + 8 * GIB)
        );
    }

    #[test]
    fn fixed_replaces_overlapping_pages_and_keeps_the_charge_exact() {
        let mut space = space(MIB);
        let start = space
            .map(Placement::Any { hint: None }, 64 * KIB, Prot::READ_WRITE)
            .unwrap();
        assert_eq!(space.committed(), 64 * KIB);
        space
            .map(Placement::Fixed(start + 4 * KIB), 4 * KIB, Prot::READ_WRITE)
            .unwrap();
        assert_eq!(space.committed(), 64 * KIB);
        space
            .map(Placement::Fixed(start + 4 * KIB), 4 * KIB, Prot::NONE)
            .unwrap();
        assert_eq!(space.committed(), 60 * KIB);
        assert_eq!(
            space.regions().collect::<Vec<_>>(),
            vec![
                Region {
                    start,
                    end: start + 4 * KIB,
                    prot: Prot::READ_WRITE
                },
                Region {
                    start: start + 4 * KIB,
                    end: start + 8 * KIB,
                    prot: Prot::NONE
                },
                Region {
                    start: start + 8 * KIB,
                    end: start + 64 * KIB,
                    prot: Prot::READ_WRITE
                },
            ]
        );
        assert!(space.is_consistent());
    }

    #[test]
    fn fixed_replacement_charges_only_the_bytes_it_adds() {
        let mut space = space(64 * KIB);
        let start = space
            .map(Placement::Any { hint: None }, 64 * KIB, Prot::READ_WRITE)
            .unwrap();
        // Replacing the whole committed range needs no extra charge at the limit.
        space
            .map(Placement::Fixed(start), 64 * KIB, Prot::READ_WRITE)
            .unwrap();
        assert_eq!(space.committed(), 64 * KIB);
        // Growing past the limit into free space fails and changes nothing.
        let before = space.clone();
        assert_eq!(
            space.map(
                Placement::Fixed(start + 64 * KIB),
                4 * KIB,
                Prot::READ_WRITE
            ),
            Err(VmError::NoMemory)
        );
        assert_eq!(space, before);
    }

    #[test]
    fn unmap_splits_a_region_and_uncharges_the_removed_bytes() {
        let mut space = space(MIB);
        let start = space
            .map(Placement::Any { hint: None }, 64 * KIB, Prot::READ_WRITE)
            .unwrap();
        space.unmap(start + 8 * KIB, 8 * KIB).unwrap();
        assert_eq!(space.committed(), 56 * KIB);
        assert_eq!(
            space.regions().collect::<Vec<_>>(),
            vec![
                Region {
                    start,
                    end: start + 8 * KIB,
                    prot: Prot::READ_WRITE
                },
                Region {
                    start: start + 16 * KIB,
                    end: start + 64 * KIB,
                    prot: Prot::READ_WRITE
                },
            ]
        );
        assert!(space.is_consistent());
    }

    #[test]
    fn unmapping_a_hole_succeeds_and_changes_nothing() {
        let mut space = space(MIB);
        let before = space.clone();
        assert_eq!(space.unmap(BASE + 16 * GIB, 4 * KIB), Ok(()));
        assert_eq!(space, before);
    }

    #[test]
    fn hint_is_taken_when_free_and_ignored_when_occupied() {
        let mut space = space(MIB);
        let hint = BASE + GIB;
        assert_eq!(
            space.map(Placement::Any { hint: Some(hint) }, 4 * KIB, Prot::NONE),
            Ok(hint)
        );
        let second = space
            .map(Placement::Any { hint: Some(hint) }, 4 * KIB, Prot::NONE)
            .unwrap();
        assert_ne!(second, hint);
        assert_eq!(second, BASE);
        let unaligned = space
            .map(
                Placement::Any {
                    hint: Some(BASE + GIB + 1),
                },
                4 * KIB,
                Prot::NONE,
            )
            .unwrap();
        assert_eq!(unaligned % PAGE_SIZE, 0);
        assert!(space.is_consistent());
    }

    #[test]
    fn any_placement_takes_the_first_gap_that_fits() {
        let mut space = space(MIB);
        let first = space
            .reserve(Placement::Any { hint: None }, 8 * KIB)
            .unwrap();
        assert_eq!(first, BASE);
        space
            .reserve(Placement::Fixed(BASE + 16 * KIB), 8 * KIB)
            .unwrap();
        // The 8 KiB gap between the two reservations takes a 4 KiB request first.
        assert_eq!(
            space.reserve(Placement::Any { hint: None }, 4 * KIB),
            Ok(BASE + 8 * KIB)
        );
        // Only a 4 KiB gap is left before 16 KiB, so a 16 KiB request goes past the second.
        assert_eq!(
            space.reserve(Placement::Any { hint: None }, 16 * KIB),
            Ok(BASE + 24 * KIB)
        );
        assert!(space.is_consistent());
    }

    #[test]
    fn invalid_arguments_are_rejected() {
        let mut space = space(MIB);
        assert_eq!(
            space.map(Placement::Any { hint: None }, 0, Prot::READ_WRITE),
            Err(VmError::Invalid)
        );
        assert_eq!(
            space.map(
                Placement::FixedNoReplace(BASE + 1),
                4 * KIB,
                Prot::READ_WRITE
            ),
            Err(VmError::Invalid)
        );
        assert_eq!(
            space.map(Placement::Fixed(BASE - 4 * KIB), 4 * KIB, Prot::READ_WRITE),
            Err(VmError::Invalid)
        );
        assert_eq!(
            space.map(Placement::Fixed(BASE + 64 * GIB), 4 * KIB, Prot::READ_WRITE),
            Err(VmError::Invalid)
        );
        assert_eq!(space.unmap(BASE + 1, 4 * KIB), Err(VmError::Invalid));
        assert_eq!(space.unmap(BASE, 0), Err(VmError::Invalid));
        assert_eq!(
            space.protect(BASE + 1, 4 * KIB, Prot::READ_WRITE),
            Err(VmError::Invalid)
        );
        assert_eq!(Prot::from_bits(8), None);
        assert_eq!(Prot::from_bits(3), Some(Prot::READ_WRITE));
    }

    #[test]
    fn oversized_or_overflowing_requests_fail_with_nomem() {
        let mut space = space(MIB);
        assert_eq!(
            space.map(Placement::Any { hint: None }, u64::MAX, Prot::NONE),
            Err(VmError::NoMemory)
        );
        assert_eq!(
            space.map(Placement::Any { hint: None }, 65 * GIB, Prot::NONE),
            Err(VmError::NoMemory)
        );
    }

    #[test]
    fn a_full_window_has_no_gap_left() {
        let mut space = VmSpace::new(BASE, BASE + 8 * KIB, MIB).unwrap();
        space
            .reserve(Placement::Any { hint: None }, 8 * KIB)
            .unwrap();
        assert_eq!(
            space.reserve(Placement::Any { hint: None }, 4 * KIB),
            Err(VmError::NoMemory)
        );
    }

    #[test]
    fn region_at_reports_the_region_covering_an_address() {
        let mut space = space(MIB);
        let start = space
            .reserve(Placement::Any { hint: None }, 8 * GIB)
            .unwrap();
        let expected = Some(Region {
            start,
            end: start + 8 * GIB,
            prot: Prot::NONE,
        });
        assert_eq!(space.region_at(start + 8 * GIB - 1), expected);
        assert_eq!(space.region_at(start + 8 * GIB), None);
    }

    #[test]
    fn consistency_check_rejects_unmerged_neighbours_and_wrong_charge() {
        let mut space = space(MIB);
        let start = space
            .reserve(Placement::Any { hint: None }, 8 * KIB)
            .unwrap();
        assert!(space.is_consistent());
        // Two touching reservations with one protection should have merged.
        space.regions.insert(
            start + 4 * KIB,
            Entry {
                region: Region {
                    start: start + 4 * KIB,
                    end: start + 8 * KIB,
                    prot: Prot::NONE,
                },
                charged: true,
            },
        );
        space.regions.get_mut(&start).unwrap().region.end = start + 4 * KIB;
        assert!(!space.is_consistent());
        // A charge that disagrees with the committed regions is also refused.
        let mut space = self::space(MIB);
        space
            .map(Placement::Any { hint: None }, 4 * KIB, Prot::READ_WRITE)
            .unwrap();
        space.committed = 0;
        assert!(!space.is_consistent());
    }

    #[test]
    fn errors_map_to_linux_errno_values() {
        assert_eq!(VmError::Invalid.errno(), errno::EINVAL);
        assert_eq!(VmError::NoMemory.errno(), errno::ENOMEM);
        assert_eq!(VmError::Exists.errno(), errno::EEXIST);
    }
}

#[cfg(test)]
mod range_tests {
    use super::*;

    const KIB: u64 = 1024;
    const GIB: u64 = 1024 * 1024 * KIB;
    const BASE: u64 = 4 * GIB;

    fn space() -> VmSpace {
        VmSpace::new(BASE, BASE + 64 * GIB, 16 * GIB).expect("valid window")
    }

    #[test]
    fn coverage_needs_every_page_mapped() {
        let mut window = space();
        window
            .map(Placement::Fixed(BASE), 8 * KIB, Prot::READ_WRITE)
            .expect("mapped");
        assert!(window.is_covered(BASE, 8 * KIB));
        assert!(window.is_covered(BASE + 4 * KIB, 4 * KIB));
        assert!(!window.is_covered(BASE, 12 * KIB));
        assert!(!window.is_covered(BASE + 8 * KIB, 4 * KIB));
        assert!(!window.is_covered(BASE + 1, 4 * KIB));
        assert!(!window.is_covered(BASE, 0));
    }

    #[test]
    fn uniform_protection_reports_one_protection_or_none() {
        let mut window = space();
        window
            .map(Placement::Fixed(BASE), 8 * KIB, Prot::READ_WRITE)
            .expect("mapped");
        assert_eq!(
            window.uniform_protection(BASE, 8 * KIB),
            Some(Prot::READ_WRITE)
        );
        window
            .map(Placement::Fixed(BASE + 8 * KIB), 4 * KIB, Prot::READ)
            .expect("adjacent mapping");
        assert_eq!(
            window.uniform_protection(BASE, 8 * KIB),
            Some(Prot::READ_WRITE)
        );
        assert_eq!(window.uniform_protection(BASE, 12 * KIB), None);
        assert_eq!(
            window.uniform_protection(BASE + 8 * KIB, 4 * KIB),
            Some(Prot::READ)
        );
        assert_eq!(window.uniform_protection(BASE + 16 * KIB, 4 * KIB), None);
        assert_eq!(window.uniform_protection(BASE + 1, 4 * KIB), None);
        assert_eq!(window.uniform_protection(BASE, 0), None);
    }

    #[test]
    fn region_below_finds_highest_mapping_below_address() {
        let mut space = VmSpace::new(BASE, BASE + 64 * GIB, 4 * GIB).unwrap();
        assert_eq!(space.region_below(BASE + 64 * GIB), None);
        let first = space
            .map(Placement::Fixed(BASE + 4 * KIB), 8 * KIB, Prot::READ_WRITE)
            .unwrap();
        let second = space
            .map(Placement::Fixed(BASE + 32 * KIB), 4 * KIB, Prot::READ)
            .unwrap();
        assert_eq!(
            space.region_below(BASE + 64 * GIB),
            Some(Region {
                start: second,
                end: second + 4 * KIB,
                prot: Prot::READ
            })
        );
        assert_eq!(
            space.region_below(second),
            Some(Region {
                start: first,
                end: first + 8 * KIB,
                prot: Prot::READ_WRITE
            })
        );
        // Interior addresses inside a region still return the highest earlier region.
        assert_eq!(
            space.region_below(second + 2 * KIB),
            Some(Region {
                start: first,
                end: first + 8 * KIB,
                prot: Prot::READ_WRITE
            })
        );
        assert_eq!(space.region_below(first + 4 * KIB), None);
        assert_eq!(space.region_below(first), None);
    }

    #[test]
    fn map_below_relocates_advisory_hints_above_ceiling_but_keeps_fixed() {
        let mut space = VmSpace::new(BASE, BASE + 64 * KIB, 64 * KIB).unwrap();
        let ceiling = BASE + 32 * KIB;
        // Advisory hint above ceiling is deflected below ceiling.
        let placed = space
            .map_below(
                Placement::Any {
                    hint: Some(BASE + 40 * KIB),
                },
                4 * KIB,
                Prot::NONE,
                ceiling,
            )
            .unwrap();
        assert_eq!(placed, BASE);
        // Advisory hint straddling ceiling is also deflected.
        let straddling = space
            .map_below(
                Placement::Any {
                    hint: Some(ceiling - 4 * KIB),
                },
                8 * KIB,
                Prot::NONE,
                ceiling,
            )
            .unwrap();
        assert_eq!(straddling, BASE + 4 * KIB);
        // Explicit fixed mapping above ceiling is still allowed.
        let fixed = space
            .map_below(
                Placement::FixedNoReplace(BASE + 40 * KIB),
                4 * KIB,
                Prot::READ_WRITE,
                ceiling,
            )
            .unwrap();
        assert_eq!(fixed, BASE + 40 * KIB);
        // Exhausting space below ceiling causes advisory placement to fail with NoMemory.
        let rest = space
            .map_below(Placement::Any { hint: None }, 20 * KIB, Prot::NONE, ceiling)
            .unwrap();
        assert_eq!(rest, BASE + 12 * KIB);
        assert_eq!(
            space.map_below(Placement::Any { hint: None }, 4 * KIB, Prot::NONE, ceiling),
            Err(VmError::NoMemory)
        );
    }

    #[test]
    fn uncharged_file_mappings_do_not_consume_commit_limit() {
        let mut space = VmSpace::new(BASE, BASE + 64 * KIB, 16 * KIB).unwrap();
        // A 32 KiB file mapping exceeds the 16 KiB anonymous commit limit and succeeds.
        let file_addr = space
            .map_uncharged_below(
                Placement::Any { hint: None },
                32 * KIB,
                Prot::READ,
                BASE + 64 * KIB,
            )
            .unwrap();
        assert_eq!(space.committed(), 0);
        assert!(!space.any_charged(file_addr, 32 * KIB));
        assert!(space.is_consistent());
        // Changing protection preserves uncharged accounting.
        space
            .protect(file_addr, 16 * KIB, Prot::from_bits(5).unwrap())
            .unwrap();
        assert_eq!(space.committed(), 0);
        assert!(space.is_consistent());
        // Anonymous mappings still use the full 16 KiB limit alongside the file mapping.
        let anon = space
            .map(Placement::Any { hint: None }, 16 * KIB, Prot::READ_WRITE)
            .unwrap();
        assert_eq!(space.committed(), 16 * KIB);
        assert!(space.any_charged(anon, 16 * KIB));
        // Overwriting part of the anonymous mapping with an uncharged fixed file mapping refunds
        // the replaced anonymous bytes.
        space
            .map_uncharged_below(Placement::Fixed(anon), 8 * KIB, Prot::READ, BASE + 64 * KIB)
            .unwrap();
        assert_eq!(space.committed(), 8 * KIB);
        assert_eq!(space.committed_in_range(anon, 16 * KIB), 8 * KIB);
        assert_eq!(space.committed_in_range(file_addr, 32 * KIB), 0);
        assert!(space.is_consistent());
        space.unmap(file_addr, 32 * KIB).unwrap();
        assert_eq!(space.committed(), 8 * KIB);
        assert!(space.is_consistent());
    }
}
