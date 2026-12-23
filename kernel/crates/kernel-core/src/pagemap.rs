//! Fallible, ordered virtual-page metadata map for `VmSpace` (#50).
//!
//! Unlike `alloc::collections::BTreeMap`, every operation that can grow storage
//! uses fallible `Vec::try_reserve` allocation and returns
//! `Err(PageMapAllocError)` instead of panicking on kernel heap exhaustion.

extern crate alloc;

use alloc::{collections::TryReserveError, vec::Vec};
use core::ops::{Bound, RangeBounds};

/// Allocation failure returned when the kernel heap cannot grow a [`PageMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageMapAllocError;

impl From<TryReserveError> for PageMapAllocError {
    fn from(_: TryReserveError) -> Self {
        Self
    }
}

/// Ordered, fallibly allocated map from page-aligned virtual addresses (`u64`) to metadata `V`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageMap<V> {
    entries: Vec<(u64, V)>,
}

impl<V> Default for PageMap<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a, V> IntoIterator for &'a PageMap<V> {
    type Item = &'a (u64, V);
    type IntoIter = core::slice::Iter<'a, (u64, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Mutable iterator over a [`PageMap`] yielding immutable keys and mutable values.
pub struct IterMut<'a, V>(core::slice::IterMut<'a, (u64, V)>);

impl<'a, V> Iterator for IterMut<'a, V> {
    type Item = (&'a u64, &'a mut V);

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(k, v)| (&*k, v))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<V> ExactSizeIterator for IterMut<'_, V> {
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl<V> DoubleEndedIterator for IterMut<'_, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back().map(|(k, v)| (&*k, v))
    }
}

impl<'a, V> IntoIterator for &'a mut PageMap<V> {
    type Item = (&'a u64, &'a mut V);
    type IntoIter = IterMut<'a, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<V> PageMap<V> {
    /// Construct an empty page map without allocating.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Number of stored page entries.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the map holds no entries.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Current allocated entry capacity.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.entries.capacity()
    }

    /// Remove all entries while retaining allocated capacity.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Fallibly reserve capacity for at least `additional` more entries.
    ///
    /// # Errors
    /// Returns [`PageMapAllocError`] if the heap cannot satisfy the reservation.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), PageMapAllocError> {
        self.entries
            .try_reserve(additional)
            .map_err(PageMapAllocError::from)
    }

    /// Look up `key` in `O(log n)` time.
    #[must_use]
    pub fn get(&self, key: u64) -> Option<&V> {
        self.entries
            .binary_search_by_key(&key, |&(k, _)| k)
            .ok()
            .map(|idx| &self.entries[idx].1)
    }

    /// Mutably look up `key` in `O(log n)` time.
    #[must_use]
    pub fn get_mut(&mut self, key: u64) -> Option<&mut V> {
        self.entries
            .binary_search_by_key(&key, |&(k, _)| k)
            .ok()
            .map(|idx| &mut self.entries[idx].1)
    }

    /// Insert or replace `key` without invoking the global allocator.
    ///
    /// Replaces an existing entry in place, or inserts a new entry only when
    /// `self.len() < self.capacity()`.
    ///
    /// # Errors
    /// Returns [`PageMapAllocError`] if `key` is absent and no spare capacity remains.
    pub fn try_insert_within_capacity(
        &mut self,
        key: u64,
        value: V,
    ) -> Result<Option<V>, PageMapAllocError> {
        if self.entries.last().is_some_and(|&(last, _)| key > last) {
            if self.entries.len() == self.entries.capacity() {
                return Err(PageMapAllocError);
            }
            self.entries.push((key, value));
            return Ok(None);
        }
        match self.entries.binary_search_by_key(&key, |&(k, _)| k) {
            Ok(idx) => Ok(Some(core::mem::replace(&mut self.entries[idx].1, value))),
            Err(idx) => {
                if self.entries.len() == self.entries.capacity() {
                    return Err(PageMapAllocError);
                }
                self.entries.insert(idx, (key, value));
                Ok(None)
            }
        }
    }

    /// Fallibly insert or replace `key`, growing capacity by at least one slot if needed.
    ///
    /// # Errors
    /// Returns [`PageMapAllocError`] if growing the underlying storage fails.
    pub fn try_insert(&mut self, key: u64, value: V) -> Result<Option<V>, PageMapAllocError> {
        if self.entries.last().is_some_and(|&(last, _)| key > last) {
            self.entries.try_reserve(1)?;
            self.entries.push((key, value));
            return Ok(None);
        }
        match self.entries.binary_search_by_key(&key, |&(k, _)| k) {
            Ok(idx) => Ok(Some(core::mem::replace(&mut self.entries[idx].1, value))),
            Err(idx) => {
                self.entries.try_reserve(1)?;
                self.entries.insert(idx, (key, value));
                Ok(None)
            }
        }
    }

    /// Fallibly insert `count` ascending keys `start, start + step, ...` with `value`.
    ///
    /// When the target interval is vacant (the normal case for `mmap`, `brk`, stack
    /// growth, and in-place `mremap`), inserts the entire range with a single reservation
    /// and a single tail shift. If any key in the range already exists, reserves all
    /// `count` slots upfront and updates each key without partial allocation failures.
    ///
    /// # Errors
    /// Returns [`PageMapAllocError`] on address overflow or heap exhaustion, leaving
    /// the map unchanged.
    pub fn try_insert_range(
        &mut self,
        start: u64,
        count: usize,
        step: u64,
        value: V,
    ) -> Result<(), PageMapAllocError>
    where
        V: Copy,
    {
        if count == 0 {
            return Ok(());
        }
        if step == 0 {
            return Err(PageMapAllocError);
        }
        let span = u64::try_from(count - 1)
            .ok()
            .and_then(|n| n.checked_mul(step))
            .ok_or(PageMapAllocError)?;
        let last = start.checked_add(span).ok_or(PageMapAllocError)?;

        let idx = self.entries.partition_point(|&(k, _)| k < start);
        let vacant = idx == self.entries.len() || self.entries[idx].0 > last;
        if vacant {
            self.entries.try_reserve(count)?;
            let old_len = self.entries.len();
            for i in 0..count {
                let key = start + (i as u64) * step;
                self.entries.push((key, value));
            }
            self.entries[idx..old_len + count].rotate_right(count);
            return Ok(());
        }

        // Overlap fallback: reserve the upper bound before mutating any entry.
        self.entries.try_reserve(count)?;
        for i in 0..count {
            let key = start + (i as u64) * step;
            let _ = self.try_insert_within_capacity(key, value)?;
        }
        Ok(())
    }

    /// Replace every entry with key in `[start, end)` with `new_entries` using
    /// already-reserved capacity (zero heap allocation).
    ///
    /// `new_entries` must have strictly ascending keys inside `[start, end)`.
    ///
    /// # Errors
    /// Returns [`PageMapAllocError`] if `start > end`, any key in `new_entries`
    /// is out of bounds or not strictly ascending, or the map lacks spare
    /// capacity for the net entry growth; on error the map is left unchanged.
    pub fn replace_range_within_capacity(
        &mut self,
        start: u64,
        end: u64,
        new_entries: &[(u64, V)],
    ) -> Result<(), PageMapAllocError>
    where
        V: Copy,
    {
        if start > end {
            return Err(PageMapAllocError);
        }
        let mut prev_key: Option<u64> = None;
        for &(key, _) in new_entries {
            if key < start || key >= end || prev_key.is_some_and(|prev| key <= prev) {
                return Err(PageMapAllocError);
            }
            prev_key = Some(key);
        }

        let lo = self.entries.partition_point(|&(k, _)| k < start);
        let hi = self.entries.partition_point(|&(k, _)| k < end);
        let old_count = hi - lo;
        let new_count = new_entries.len();
        let old_len = self.entries.len();

        if new_count == old_count {
            self.entries[lo..hi].copy_from_slice(new_entries);
            return Ok(());
        }
        if new_count < old_count {
            self.entries[lo..lo + new_count].copy_from_slice(new_entries);
            self.entries.copy_within(hi..old_len, lo + new_count);
            self.entries.truncate(old_len - (old_count - new_count));
            return Ok(());
        }
        let extra = new_count - old_count;
        if old_len
            .checked_add(extra)
            .is_none_or(|n| n > self.entries.capacity())
        {
            return Err(PageMapAllocError);
        }
        self.entries[lo..hi].copy_from_slice(&new_entries[..old_count]);
        for &entry in &new_entries[old_count..] {
            self.entries.push(entry);
        }
        self.entries[hi..old_len + extra].rotate_right(extra);
        Ok(())
    }

    /// Remove and return the entry for `key`, if present.
    pub fn remove(&mut self, key: u64) -> Option<V> {
        self.entries
            .binary_search_by_key(&key, |&(k, _)| k)
            .ok()
            .map(|idx| self.entries.remove(idx).1)
    }

    /// Drain and yield all entries with keys in `[start, end)` in ascending order.
    pub fn drain_range(&mut self, start: u64, end: u64) -> alloc::vec::Drain<'_, (u64, V)> {
        if start >= end {
            return self.entries.drain(0..0);
        }
        let lo = self.entries.partition_point(|&(k, _)| k < start);
        let hi = self.entries.partition_point(|&(k, _)| k < end);
        self.entries.drain(lo..hi)
    }

    /// Iterate over all `(key, value)` pairs in ascending key order.
    pub fn iter(&self) -> core::slice::Iter<'_, (u64, V)> {
        self.entries.iter()
    }

    /// Mutably iterate over all `(key, value)` pairs in ascending key order with immutable keys.
    pub fn iter_mut(&mut self) -> IterMut<'_, V> {
        IterMut(self.entries.iter_mut())
    }

    /// Iterate over all stored values in ascending key order.
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, v)| v)
    }

    /// Return whether any entry has a key in `[start, end)`.
    #[must_use]
    pub fn has_any_in(&self, start: u64, end: u64) -> bool {
        start < end && !self.range_slice(start..end).is_empty()
    }

    /// Iterate over `(key, value)` pairs whose keys fall within `bounds` in ascending order.
    pub fn range<R: RangeBounds<u64>>(&self, bounds: R) -> core::slice::Iter<'_, (u64, V)> {
        self.range_slice(bounds).iter()
    }

    /// Mutably iterate over `(key, value)` pairs whose keys fall within `bounds` in ascending
    /// order with immutable keys.
    pub fn range_mut<R: RangeBounds<u64>>(&mut self, bounds: R) -> IterMut<'_, V> {
        let (lo, hi) = self.range_indices(bounds);
        IterMut(self.entries[lo..hi].iter_mut())
    }

    fn range_slice<R: RangeBounds<u64>>(&self, bounds: R) -> &[(u64, V)] {
        let (lo, hi) = self.range_indices(bounds);
        &self.entries[lo..hi]
    }

    fn range_indices<R: RangeBounds<u64>>(&self, bounds: R) -> (usize, usize) {
        let lo = match bounds.start_bound() {
            Bound::Included(&s) => self.entries.partition_point(|&(k, _)| k < s),
            Bound::Excluded(&s) => self.entries.partition_point(|&(k, _)| k <= s),
            Bound::Unbounded => 0,
        };
        let hi = match bounds.end_bound() {
            Bound::Included(&e) => self.entries.partition_point(|&(k, _)| k <= e),
            Bound::Excluded(&e) => self.entries.partition_point(|&(k, _)| k < e),
            Bound::Unbounded => self.entries.len(),
        };
        if lo > hi { (hi, hi) } else { (lo, hi) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn insert_lookup_replace_and_order() {
        let mut map = PageMap::new();
        assert!(map.is_empty());
        assert_eq!(map.try_insert(0x3000, 3), Ok(None));
        assert_eq!(map.try_insert(0x1000, 1), Ok(None));
        assert_eq!(map.try_insert(0x2000, 2), Ok(None));
        assert_eq!(map.try_insert(0x4000, 4), Ok(None));
        assert_eq!(map.try_insert(0x2000, 20), Ok(Some(2)));

        assert_eq!(map.len(), 4);
        assert_eq!(map.get(0x1000), Some(&1));
        assert_eq!(map.get(0x2000), Some(&20));
        assert_eq!(map.get(0x5000), None);
        if let Some(v) = map.get_mut(0x3000) {
            *v = 30;
        }
        let collected: Vec<(u64, i32)> = map.iter().copied().collect();
        assert_eq!(
            collected,
            vec![(0x1000, 1), (0x2000, 20), (0x3000, 30), (0x4000, 4)]
        );
    }

    #[test]
    fn try_reserve_failure_does_not_panic_or_corrupt_entries() {
        let mut map = PageMap::new();
        assert_eq!(map.try_insert(0x1000, 7), Ok(None));
        assert_eq!(map.try_reserve(usize::MAX), Err(PageMapAllocError));
        assert_eq!(
            map.try_insert_range(0x2000, usize::MAX, 0x1000, 9),
            Err(PageMapAllocError)
        );
        assert_eq!(map.len(), 1);
        assert_eq!(map.get(0x1000), Some(&7));
    }

    #[test]
    fn try_insert_within_capacity_enforces_preallocation_and_allows_in_place_replace() {
        let mut map = PageMap::new();
        assert_eq!(
            map.try_insert_within_capacity(0x1000, 1),
            Err(PageMapAllocError)
        );
        assert_eq!(map.try_reserve(2), Ok(()));
        let cap = map.capacity();
        assert!(cap >= 2);
        for i in 0..cap {
            assert_eq!(
                map.try_insert_within_capacity((i as u64 + 1) * 0x1000, i),
                Ok(None)
            );
        }
        // Replacing an existing entry needs no additional capacity.
        assert_eq!(map.try_insert_within_capacity(0x1000, 99), Ok(Some(0)));
        assert_eq!(map.get(0x1000), Some(&99));
        // Inserting a new key at full capacity fails without allocating.
        assert_eq!(
            map.try_insert_within_capacity(0x9999_0000, 1),
            Err(PageMapAllocError)
        );
        assert_eq!(
            map.try_insert_within_capacity(0x0, 1),
            Err(PageMapAllocError)
        );
        assert_eq!(map.capacity(), cap);
    }

    #[test]
    fn try_insert_range_inserts_at_start_middle_end_and_overlaps() {
        let mut map = PageMap::new();
        // End (into empty)
        assert_eq!(map.try_insert_range(0x4000, 3, 0x1000, 1), Ok(()));
        // Start (downward stack growth)
        assert_eq!(map.try_insert_range(0x1000, 2, 0x1000, 2), Ok(()));
        // Middle (gap at 0x3000)
        assert_eq!(map.try_insert_range(0x3000, 1, 0x1000, 3), Ok(()));
        // Overlap fallback
        assert_eq!(map.try_insert_range(0x2000, 3, 0x1000, 4), Ok(()));
        let collected: Vec<(u64, i32)> = map.iter().copied().collect();
        assert_eq!(
            collected,
            vec![
                (0x1000, 2),
                (0x2000, 4),
                (0x3000, 4),
                (0x4000, 4),
                (0x5000, 1),
                (0x6000, 1),
            ]
        );
        // Zero count is a no-op; zero step or overflow fails cleanly.
        assert_eq!(map.try_insert_range(0x8000, 0, 0x1000, 0), Ok(()));
        assert_eq!(
            map.try_insert_range(0x8000, 2, 0, 0),
            Err(PageMapAllocError)
        );
        assert_eq!(
            map.try_insert_range(u64::MAX - 0xfff, 2, 0x1000, 0),
            Err(PageMapAllocError)
        );
    }

    #[test]
    fn ranges_drain_and_remove_handle_bounds_and_extremes() {
        let mut map = PageMap::new();
        assert_eq!(map.try_insert(0x1000, 1), Ok(None));
        assert_eq!(map.try_insert(0x2000, 2), Ok(None));
        assert_eq!(map.try_insert(0x3000, 3), Ok(None));
        assert_eq!(map.try_insert(u64::MAX, 9), Ok(None));

        assert!(map.has_any_in(0x1500, 0x2500));
        assert!(!map.has_any_in(0x2001, 0x3000));
        assert!(!map.has_any_in(0x3000, 0x2000));

        let mid: Vec<u64> = map.range(0x2000..=u64::MAX).map(|&(k, _)| k).collect();
        assert_eq!(mid, vec![0x2000, 0x3000, u64::MAX]);

        let excluded: Vec<u64> = map
            .range((Bound::Excluded(0x1000), Bound::Excluded(0x3000)))
            .map(|&(k, _)| k)
            .collect();
        assert_eq!(excluded, vec![0x2000]);

        assert_eq!(
            map.range((Bound::Included(0x4000), Bound::Excluded(0x2000)))
                .count(),
            0
        );

        for (&key, v) in map.range_mut(0x1000..0x3000) {
            assert!(key == 0x1000 || key == 0x2000);
            *v += 10;
        }
        for (&key, v) in &mut map {
            if key == 0x3000 {
                *v += 100;
            }
        }
        assert_eq!(map.get(0x1000), Some(&11));
        assert_eq!(map.get(0x2000), Some(&12));
        assert_eq!(map.get(0x3000), Some(&103));

        let drained: Vec<(u64, i32)> = map.drain_range(0x2000, 0x4000).collect();
        assert_eq!(drained, vec![(0x2000, 12), (0x3000, 103)]);
        assert_eq!(map.remove(0x1000), Some(11));
        assert_eq!(map.remove(0x1000), None);
        assert_eq!(map.values().copied().collect::<Vec<_>>(), vec![9]);
        map.clear();
        assert!(map.is_empty());
    }

    #[test]
    fn replace_range_within_capacity_handles_same_shrink_grow_and_oom() {
        let mut map = PageMap::new();
        assert_eq!(map.try_reserve(8), Ok(()));
        assert_eq!(map.try_insert_range(0x1000, 5, 0x1000, 1), Ok(()));

        // Same count: in-place overwrite.
        assert_eq!(
            map.replace_range_within_capacity(0x2000, 0x4000, &[(0x2000, 20), (0x3000, 30)]),
            Ok(())
        );
        // Shrink range [0x2000, 0x5000) from 3 entries to 1 entry.
        assert_eq!(
            map.replace_range_within_capacity(0x2000, 0x5000, &[(0x2000, 22)]),
            Ok(())
        );
        assert_eq!(
            map.iter().copied().collect::<Vec<_>>(),
            vec![(0x1000, 1), (0x2000, 22), (0x5000, 1)]
        );

        // Grow range [0x2000, 0x5000) from 1 entry to 4 entries within capacity.
        let grown = [(0x2000, 2), (0x2800, 3), (0x3000, 4), (0x4000, 5)];
        assert_eq!(
            map.replace_range_within_capacity(0x2000, 0x5000, &grown),
            Ok(())
        );
        assert_eq!(
            map.iter().copied().collect::<Vec<_>>(),
            vec![
                (0x1000, 1),
                (0x2000, 2),
                (0x2800, 3),
                (0x3000, 4),
                (0x4000, 5),
                (0x5000, 1),
            ]
        );

        // Reject unsorted/out-of-range keys and capacity overflow without mutating.
        let snapshot = map.clone();
        assert_eq!(
            map.replace_range_within_capacity(0x2000, 0x3000, &[(0x2000, 9), (0x2000, 9)]),
            Err(PageMapAllocError)
        );
        assert_eq!(
            map.replace_range_within_capacity(0x2000, 0x3000, &[(0x3000, 9)]),
            Err(PageMapAllocError)
        );
        assert_eq!(
            map.replace_range_within_capacity(0x4000, 0x2000, &[]),
            Err(PageMapAllocError)
        );
        let cap = map.capacity();
        let too_many: Vec<(u64, i32)> = (0..=cap)
            .map(|i| (0x6000 + (i as u64) * 0x1000, 7))
            .collect();
        assert_eq!(
            map.replace_range_within_capacity(
                0x6000,
                0x6000 + ((cap as u64) + 2) * 0x1000,
                &too_many
            ),
            Err(PageMapAllocError)
        );
        assert_eq!(map, snapshot);
    }
}
