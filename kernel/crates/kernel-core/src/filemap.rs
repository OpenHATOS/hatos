//! File-backed runs of an x86-64 address space (research R4, ADR 0005).
//!
//! A [`FileRuns`] records which address ranges of a space are file pages, and the file byte
//! that each range starts at. Like the region map in [`crate::vmspace`], it holds no frames and
//! no page tables: the kernel gives a file page its frame when the page is first touched, from
//! the cache of the file's pages.

extern crate alloc;

use alloc::{collections::BTreeMap, vec::Vec};

use crate::mount::FsId;

/// A regular file: the mounted filesystem it lives on, its inode number, and its inode generation
/// so an unlinked inode whose number is later reused never collides in the page cache (#465).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileId {
    /// The mounted filesystem that holds the inode.
    pub filesystem: FsId,
    /// The inode number on that filesystem.
    pub inode: u64,
    /// Inode generation counter distinguishing incarnations of a reused inode number.
    pub generation: u64,
}

/// Inclusive `(first_page, last_page)` page indices covered by `[offset, offset + length)`,
/// or `None` when `length == 0` or `page_size == 0` (#465).
#[must_use]
pub const fn page_span(offset: u64, length: u64, page_size: u64) -> Option<(u64, u64)> {
    if length == 0 || page_size == 0 {
        return None;
    }
    let last_byte = offset.saturating_add(length - 1);
    Some((offset / page_size, last_byte / page_size))
}

/// Byte overlap between a cached page `page_index` (of size `page_size`) and the file byte range
/// `[offset, offset + length)`. Returns `(src_offset, dst_offset_in_page, copy_len)` (#465).
#[must_use]
pub fn page_overlap(
    page_index: u64,
    offset: u64,
    length: u64,
    page_size: u64,
) -> Option<(usize, usize, usize)> {
    if length == 0 || page_size == 0 {
        return None;
    }
    let page_start = page_index.checked_mul(page_size)?;
    let page_end = page_start.checked_add(page_size)?;
    let range_end = offset.saturating_add(length);
    let overlap_start = page_start.max(offset);
    let overlap_end = page_end.min(range_end);
    if overlap_start >= overlap_end {
        return None;
    }
    let src_offset = usize::try_from(overlap_start - offset).ok()?;
    let dst_offset = usize::try_from(overlap_start - page_start).ok()?;
    let copy_len = usize::try_from(overlap_end - overlap_start).ok()?;
    Some((src_offset, dst_offset, copy_len))
}

/// `length` bytes of file pages, from the file byte `offset`. A run starts at its key in the
/// map, and its bytes are the file's bytes from `offset` on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    /// Bytes in the run, a whole number of pages.
    pub length: u64,
    /// The file the run reads from.
    pub file: FileId,
    /// The file byte at the run's first address.
    pub offset: u64,
    /// Whether the mapping is `MAP_SHARED`. A shared mapping cannot be made writable.
    pub shared: bool,
    /// Whether the file was opened on a `noexec` mount. Its pages cannot be made executable.
    pub noexec: bool,
}

/// The file runs of one address space, keyed by start address. Runs never overlap.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileRuns {
    runs: BTreeMap<u64, Run>,
}

impl FileRuns {
    /// No file runs.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            runs: BTreeMap::new(),
        }
    }

    /// Records `run` at `start`, replacing any run that overlaps `[start, start + run.length)`.
    pub fn insert(&mut self, start: u64, run: Run) {
        self.clear(start, start + run.length);
        self.runs.insert(start, run);
    }

    /// Forgets the file pages in `[start, end)`. A run that extends past the range keeps the
    /// part outside it.
    pub fn clear(&mut self, start: u64, end: u64) {
        let _ = self.take(start, end);
    }

    /// Removes the file pages in `[start, end)` and returns them, clipped to the range, as
    /// `(start, run)` pairs in address order. The parts of runs outside the range stay.
    pub fn take(&mut self, start: u64, end: u64) -> Vec<(u64, Run)> {
        let mut taken = Vec::new();
        if start >= end {
            return taken;
        }
        // Runs never overlap, so only the run that starts before `start` can reach into the range.
        let mut keys: Vec<u64> = Vec::new();
        if let Some((&key, run)) = self.runs.range(..start).next_back()
            && key + run.length > start
        {
            keys.push(key);
        }
        keys.extend(self.runs.range(start..end).map(|(&key, _)| key));
        for key in keys {
            let Some(run) = self.runs.remove(&key) else {
                continue;
            };
            let stop = key + run.length;
            if key < start {
                self.runs.insert(
                    key,
                    Run {
                        length: start - key,
                        ..run
                    },
                );
            }
            if stop > end {
                self.runs.insert(
                    end,
                    Run {
                        length: stop - end,
                        offset: run.offset + (end - key),
                        ..run
                    },
                );
            }
            let cut = key.max(start);
            taken.push((
                cut,
                Run {
                    length: stop.min(end) - cut,
                    offset: run.offset + (cut - key),
                    ..run
                },
            ));
        }
        taken
    }

    /// The file and the file byte at `address`, and whether its mapping is shared. `None` if
    /// `address` is not a file page.
    #[must_use]
    pub fn at(&self, address: u64) -> Option<(FileId, u64, bool)> {
        let (&start, run) = self.runs.range(..=address).next_back()?;
        (address - start < run.length).then_some((
            run.file,
            run.offset + (address - start),
            run.shared,
        ))
    }

    /// Whether any file page lies in `[start, end)`.
    #[must_use]
    pub fn overlaps(&self, start: u64, end: u64) -> bool {
        let reaches_in = self
            .runs
            .range(..start)
            .next_back()
            .is_some_and(|(&key, run)| key + run.length > start);
        reaches_in || self.runs.range(start..end).next().is_some()
    }

    /// Whether any shared file page lies in `[start, end)`.
    #[must_use]
    pub fn any_shared(&self, start: u64, end: u64) -> bool {
        self.any(start, end, |run| run.shared)
    }

    /// Whether any page in `[start, end)` is of a file that was opened on a `noexec` mount.
    #[must_use]
    pub fn any_noexec(&self, start: u64, end: u64) -> bool {
        self.any(start, end, |run| run.noexec)
    }

    /// Whether any page is of a file on `filesystem`, which must then stay alive.
    #[must_use]
    pub fn uses(&self, filesystem: FsId) -> bool {
        self.runs
            .values()
            .any(|run| run.file.filesystem == filesystem)
    }

    /// All file identifiers currently referenced by at least one mapped run (may repeat).
    pub fn file_ids(&self) -> impl Iterator<Item = FileId> + '_ {
        self.runs.values().map(|run| run.file)
    }

    /// Virtual address ranges `[vstart, vend)` mapping `file` at file byte offsets
    /// `>= first_byte_offset` (used to unmap cached pages past EOF on truncate, #465).
    #[must_use]
    pub fn file_ranges_from(&self, file: FileId, first_byte_offset: u64) -> Vec<(u64, u64)> {
        let mut ranges = Vec::new();
        for (&start, run) in &self.runs {
            if run.file != file {
                continue;
            }
            let run_file_end = run.offset.saturating_add(run.length);
            if run_file_end <= first_byte_offset {
                continue;
            }
            let skip = first_byte_offset.saturating_sub(run.offset);
            ranges.push((start + skip, start + run.length));
        }
        ranges
    }

    fn any(&self, start: u64, end: u64, wanted: impl Fn(&Run) -> bool) -> bool {
        let reaches_in = self
            .runs
            .range(..start)
            .next_back()
            .is_some_and(|(&key, run)| wanted(run) && key + run.length > start);
        reaches_in || self.runs.range(start..end).any(|(_, run)| wanted(run))
    }

    /// Whether there are no file pages at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(inode: u64) -> FileId {
        FileId {
            filesystem: FsId(2),
            inode,
            generation: 1,
        }
    }

    fn run(length: u64, inode: u64, offset: u64, shared: bool) -> Run {
        Run {
            length,
            file: file(inode),
            offset,
            shared,
            noexec: false,
        }
    }

    const PAGE: u64 = 4096;

    #[test]
    fn address_maps_to_the_file_byte_of_its_run() {
        let mut runs = FileRuns::new();
        runs.insert(0x10_0000, run(4 * PAGE, 7, 3 * PAGE, true));
        assert_eq!(runs.at(0x10_0000), Some((file(7), 3 * PAGE, true)));
        assert_eq!(
            runs.at(0x10_0000 + PAGE + 8),
            Some((file(7), 4 * PAGE + 8, true))
        );
        assert_eq!(
            runs.at(0x10_0000 + 4 * PAGE - 1),
            Some((file(7), 6 * PAGE + PAGE - 1, true))
        );
        assert_eq!(runs.at(0x10_0000 + 4 * PAGE), None);
        assert_eq!(runs.at(0x0f_ffff), None);
    }

    #[test]
    fn insert_replaces_an_overlapping_run() {
        let mut runs = FileRuns::new();
        runs.insert(0x10_0000, run(4 * PAGE, 7, 0, false));
        runs.insert(0x10_0000 + PAGE, run(PAGE, 8, 0, false));
        assert_eq!(runs.at(0x10_0000), Some((file(7), 0, false)));
        assert_eq!(runs.at(0x10_0000 + PAGE), Some((file(8), 0, false)));
        assert_eq!(
            runs.at(0x10_0000 + 2 * PAGE),
            Some((file(7), 2 * PAGE, false))
        );
    }

    #[test]
    fn clearing_the_middle_splits_a_run_and_keeps_both_offsets() {
        let mut runs = FileRuns::new();
        runs.insert(0x10_0000, run(8 * PAGE, 7, PAGE, true));
        runs.clear(0x10_0000 + 2 * PAGE, 0x10_0000 + 5 * PAGE);
        assert_eq!(runs.at(0x10_0000 + PAGE), Some((file(7), 2 * PAGE, true)));
        assert_eq!(runs.at(0x10_0000 + 2 * PAGE), None);
        assert_eq!(runs.at(0x10_0000 + 4 * PAGE), None);
        assert_eq!(
            runs.at(0x10_0000 + 5 * PAGE),
            Some((file(7), 6 * PAGE, true))
        );
    }

    #[test]
    fn clearing_the_head_or_the_tail_trims_the_run() {
        let mut runs = FileRuns::new();
        runs.insert(0x10_0000, run(4 * PAGE, 7, 0, true));
        runs.clear(0x10_0000, 0x10_0000 + PAGE);
        assert_eq!(runs.at(0x10_0000), None);
        assert_eq!(runs.at(0x10_0000 + PAGE), Some((file(7), PAGE, true)));
        runs.clear(0x10_0000 + 3 * PAGE, 0x10_0000 + 9 * PAGE);
        assert_eq!(
            runs.at(0x10_0000 + 2 * PAGE),
            Some((file(7), 2 * PAGE, true))
        );
        assert_eq!(runs.at(0x10_0000 + 3 * PAGE), None);
    }

    #[test]
    fn take_returns_the_clipped_pieces_in_address_order() {
        let mut runs = FileRuns::new();
        runs.insert(0x10_0000, run(2 * PAGE, 7, 0, false));
        runs.insert(0x10_0000 + 4 * PAGE, run(2 * PAGE, 8, 5 * PAGE, true));
        let taken = runs.take(0x10_0000 + PAGE, 0x10_0000 + 5 * PAGE);
        assert_eq!(
            taken,
            vec![
                (0x10_0000 + PAGE, run(PAGE, 7, PAGE, false)),
                (0x10_0000 + 4 * PAGE, run(PAGE, 8, 5 * PAGE, true)),
            ]
        );
        assert_eq!(runs.at(0x10_0000), Some((file(7), 0, false)));
        assert_eq!(runs.at(0x10_0000 + PAGE), None);
        assert_eq!(
            runs.at(0x10_0000 + 5 * PAGE),
            Some((file(8), 6 * PAGE, true))
        );
    }

    #[test]
    fn overlaps_sees_a_run_that_starts_before_or_inside_the_range() {
        let mut runs = FileRuns::new();
        runs.insert(0x10_0000, run(4 * PAGE, 7, 0, false));
        assert!(runs.overlaps(0x10_0000 + 3 * PAGE, 0x10_0000 + 6 * PAGE));
        assert!(runs.overlaps(0x0f_0000, 0x10_0000 + PAGE));
        assert!(!runs.overlaps(0x10_0000 + 4 * PAGE, 0x10_0000 + 8 * PAGE));
        assert!(!runs.overlaps(0x0f_0000, 0x10_0000));
    }

    #[test]
    fn any_shared_sees_only_the_range_asked_about() {
        let mut runs = FileRuns::new();
        assert!(!runs.any_shared(0, u64::MAX));
        runs.insert(0x10_0000, run(PAGE, 7, 0, false));
        runs.insert(0x20_0000, run(PAGE, 8, 0, true));
        assert!(runs.any_shared(0x20_0000, 0x20_0000 + PAGE));
        assert!(!runs.any_shared(0x10_0000, 0x10_0000 + PAGE));
        assert!(!runs.is_empty());
        runs.clear(0, u64::MAX);
        assert!(runs.is_empty());
    }

    #[test]
    fn noexec_and_the_filesystem_stay_with_every_piece_of_a_run() {
        let mut runs = FileRuns::new();
        let mut plain = run(PAGE, 8, 0, false);
        plain.file.filesystem = FsId(3);
        runs.insert(0x20_0000, plain);
        let noexec = Run {
            noexec: true,
            ..run(4 * PAGE, 7, 0, true)
        };
        runs.insert(0x10_0000, noexec);
        runs.clear(0x10_0000 + PAGE, 0x10_0000 + 2 * PAGE);
        assert!(runs.any_noexec(0x10_0000, 0x10_0000 + PAGE));
        assert!(!runs.any_noexec(0x10_0000 + PAGE, 0x10_0000 + 2 * PAGE));
        assert!(runs.any_noexec(0x10_0000 + 3 * PAGE, 0x10_0000 + 4 * PAGE));
        assert!(!runs.any_noexec(0x20_0000, 0x20_0000 + PAGE));
        assert!(runs.uses(FsId(2)) && runs.uses(FsId(3)));
        let live: alloc::collections::BTreeSet<FileId> = runs.file_ids().collect();
        assert!(live.contains(&file(7)) && !live.contains(&file(99)));
        runs.clear(0x10_0000, 0x10_0000 + 4 * PAGE);
        assert!(!runs.uses(FsId(2)) && runs.uses(FsId(3)));
        let live: alloc::collections::BTreeSet<FileId> = runs.file_ids().collect();
        assert!(!live.contains(&file(7)));
    }

    #[test]
    fn page_span_and_overlap_cover_unaligned_and_multi_page_writes() {
        assert_eq!(page_span(0, 0, PAGE), None);
        assert_eq!(page_span(0, 10, 0), None);
        assert_eq!(page_span(100, 50, PAGE), Some((0, 0)));
        assert_eq!(page_span(PAGE - 1, 2, PAGE), Some((0, 1)));
        assert_eq!(page_span(PAGE - 10, PAGE + 20, PAGE), Some((0, 2)));

        assert_eq!(page_overlap(0, 0, 0, PAGE), None);
        assert_eq!(page_overlap(0, PAGE, 100, PAGE), None);
        assert_eq!(
            page_overlap(0, PAGE - 10, PAGE + 20, PAGE),
            Some((0, 4086, 10))
        );
        assert_eq!(
            page_overlap(1, PAGE - 10, PAGE + 20, PAGE),
            Some((10, 0, 4096))
        );
        assert_eq!(
            page_overlap(2, PAGE - 10, PAGE + 20, PAGE),
            Some((4106, 0, 10))
        );
        assert_eq!(page_overlap(3, PAGE - 10, PAGE + 20, PAGE), None);
    }

    #[test]
    fn file_ranges_from_clips_only_matching_file_and_generation() {
        let mut runs = FileRuns::new();
        runs.insert(0x10_0000, run(4 * PAGE, 7, PAGE, true));
        runs.insert(0x20_0000, run(2 * PAGE, 7, 0, false));
        let reused = FileId {
            filesystem: FsId(2),
            inode: 7,
            generation: 2,
        };
        runs.insert(
            0x30_0000,
            Run {
                length: 4 * PAGE,
                file: reused,
                offset: 0,
                shared: true,
                noexec: false,
            },
        );
        assert_eq!(
            runs.file_ranges_from(file(7), 2 * PAGE),
            alloc::vec![(0x10_0000 + PAGE, 0x10_0000 + 4 * PAGE)]
        );
        assert_eq!(
            runs.file_ranges_from(file(7), PAGE),
            alloc::vec![
                (0x10_0000, 0x10_0000 + 4 * PAGE),
                (0x20_0000 + PAGE, 0x20_0000 + 2 * PAGE),
            ]
        );
        assert_eq!(
            runs.file_ranges_from(reused, 2 * PAGE),
            alloc::vec![(0x30_0000 + 2 * PAGE, 0x30_0000 + 4 * PAGE)]
        );
    }
}
