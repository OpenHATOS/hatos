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

/// A page-aligned window of regions with a limit on committed bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSpace {
    base: u64,
    end: u64,
    limit: u64,
    committed: u64,
    regions: BTreeMap<u64, Region>,
}

impl VmSpace {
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
        if length == 0 {
            return Err(VmError::Invalid);
        }
        let length = length
            .checked_next_multiple_of(PAGE_SIZE)
            .ok_or(VmError::NoMemory)?;
        let start = match placement {
            Placement::Any { hint } => match hint {
                // The hint is advisory: it is used only when the whole range is free.
                Some(hint)
                    if hint.is_multiple_of(PAGE_SIZE)
                        && self.fits(hint, length)
                        && !self.overlaps(hint, hint + length) =>
                {
                    hint
                }
                _ => self.first_gap(length).ok_or(VmError::NoMemory)?,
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
        let added = if prot.is_committed() { length } else { 0 };
        let committed = self.committed - replaced + added;
        if committed > self.limit {
            return Err(VmError::NoMemory);
        }
        self.carve(start, end);
        self.regions.insert(start, Region { start, end, prot });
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
        let added = if prot.is_committed() { end - start } else { 0 };
        let committed = self.committed - self.committed_in(start, end) + added;
        if committed > self.limit {
            return Err(VmError::NoMemory);
        }
        self.carve(start, end);
        self.regions.insert(start, Region { start, end, prot });
        self.committed = committed;
        self.coalesce(start);
        Ok(())
    }

    /// The region that contains `address`, if any.
    #[must_use]
    pub fn region_at(&self, address: u64) -> Option<Region> {
        self.regions
            .range(..=address)
            .next_back()
            .map(|(_, region)| *region)
            .filter(|region| address < region.end)
    }

    /// Every region, in address order.
    pub fn regions(&self) -> impl Iterator<Item = Region> + '_ {
        self.regions.values().copied()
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
        let mut previous: Option<(u64, Prot)> = None;
        for (&key, region) in &self.regions {
            if key != region.start
                || !region.start.is_multiple_of(PAGE_SIZE)
                || !region.end.is_multiple_of(PAGE_SIZE)
                || region.start >= region.end
                || region.start < self.base
                || region.end > self.end
            {
                return false;
            }
            if let Some((previous_end, previous_prot)) = previous {
                // Disjoint, and touching regions with one protection must have merged.
                if region.start < previous_end
                    || (region.start == previous_end && previous_prot == region.prot)
                {
                    return false;
                }
            }
            if region.prot.is_committed() {
                committed += region.end - region.start;
            }
            previous = Some((region.end, region.prot));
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
            .is_some_and(|(_, region)| region.end > start)
    }

    /// The regions overlapping `[start, end)`, in address order.
    fn overlapping(&self, start: u64, end: u64) -> Vec<Region> {
        let mut found: Vec<Region> = self
            .regions
            .range(..end)
            .rev()
            .map(|(_, region)| *region)
            .take_while(|region| region.end > start)
            .collect();
        found.reverse();
        found
    }

    /// Committed bytes inside `[start, end)`.
    fn committed_in(&self, start: u64, end: u64) -> u64 {
        self.overlapping(start, end)
            .iter()
            .filter(|region| region.prot.is_committed())
            .map(|region| region.end.min(end) - region.start.max(start))
            .sum()
    }

    /// Whether every page of `[start, end)` belongs to some region.
    fn is_mapped(&self, start: u64, end: u64) -> bool {
        let mut cursor = start;
        for region in self.overlapping(start, end) {
            if region.start > cursor {
                return false;
            }
            cursor = region.end;
        }
        cursor >= end
    }

    /// The lowest start address where `length` bytes lie in no region.
    fn first_gap(&self, length: u64) -> Option<u64> {
        let mut cursor = self.base;
        for region in self.regions.values() {
            if region.start >= cursor && region.start - cursor >= length {
                return Some(cursor);
            }
            cursor = cursor.max(region.end);
        }
        self.fits(cursor, length).then_some(cursor)
    }

    /// Removes `[start, end)` from the regions. A region that straddles either edge
    /// keeps the part outside the range. Charges are left to the caller.
    fn carve(&mut self, start: u64, end: u64) {
        for region in self.overlapping(start, end) {
            self.regions.remove(&region.start);
            if region.start < start {
                self.regions.insert(
                    region.start,
                    Region {
                        end: start,
                        ..region
                    },
                );
            }
            if region.end > end {
                self.regions.insert(
                    end,
                    Region {
                        start: end,
                        ..region
                    },
                );
            }
        }
    }

    /// Merges the region that starts at `start` with its neighbours when they touch
    /// and share a protection.
    fn coalesce(&mut self, start: u64) {
        let Some(mut region) = self.regions.remove(&start) else {
            return;
        };
        let previous = self
            .regions
            .range(..start)
            .next_back()
            .map(|(&key, &previous)| (key, previous));
        if let Some((key, previous)) = previous
            && previous.end == region.start
            && previous.prot == region.prot
        {
            self.regions.remove(&key);
            region.start = previous.start;
        }
        let next = self.regions.get(&region.end).copied();
        if let Some(next) = next
            && next.prot == region.prot
        {
            self.regions.remove(&next.start);
            region.end = next.end;
        }
        self.regions.insert(region.start, region);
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
            Region {
                start: start + 4 * KIB,
                end: start + 8 * KIB,
                prot: Prot::NONE,
            },
        );
        space.regions.get_mut(&start).unwrap().end = start + 4 * KIB;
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
