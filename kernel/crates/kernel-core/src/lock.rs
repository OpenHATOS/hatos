//! Pure advisory file locking (`fcntl` POSIX/OFD byte-range locks, `flock`, deadlock detection).

use crate::abi::{errno, fcntl, flock_op, seek};

/// Maximum number of concurrent byte-range locks tracked across the kernel.
pub const MAX_RECORD_LOCKS: usize = 256;
/// Maximum number of concurrent `flock` entries tracked across the kernel.
pub const MAX_FLOCKS: usize = 256;
/// Maximum number of concurrent waiting tasks in the deadlock-detection graph.
pub const MAX_WAITERS: usize = 64;

/// Unique file identity `(st_dev, st_ino)` for advisory locking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileKey {
    pub dev: u64,
    pub ino: u64,
}

/// Lock ownership: POSIX process-associated (`tgid`) or Linux open-file-description (`ofd_id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockOwner {
    Process(u32),
    Ofd(u64),
}

impl LockOwner {
    fn pid_for_getlk(self) -> i32 {
        match self {
            Self::Process(pid) => i32::try_from(pid).unwrap_or(-1),
            Self::Ofd(_) => -1,
        }
    }
}

/// Advisory lock mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockKind {
    Read,
    Write,
}

impl LockKind {
    const fn conflicts(self, other: Self) -> bool {
        matches!((self, other), (Self::Write, _) | (_, Self::Write))
    }

    #[must_use]
    pub const fn to_fcntl_type(self) -> i16 {
        match self {
            Self::Read => fcntl::F_RDLCK,
            Self::Write => fcntl::F_WRLCK,
        }
    }
}

/// Inclusive-start, inclusive-end (`None` = to EOF) byte range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    /// `None` represents infinity (EOF / `l_len == 0`).
    pub end: Option<u64>,
}

impl ByteRange {
    fn overlaps(self, other: Self) -> bool {
        let before_other = self.end.is_some_and(|e| e < other.start);
        let after_other = other.end.is_some_and(|e| e < self.start);
        !before_other && !after_other
    }

    fn touches_or_overlaps(self, other: Self) -> bool {
        let strictly_before = self
            .end
            .is_some_and(|e| e.checked_add(1).is_some_and(|next| next < other.start));
        let strictly_after = other
            .end
            .is_some_and(|e| e.checked_add(1).is_some_and(|next| next < self.start));
        !strictly_before && !strictly_after
    }

    fn merge(self, other: Self) -> Self {
        let start = self.start.min(other.start);
        let end = match (self.end, other.end) {
            (Some(a), Some(b)) => Some(a.max(b)),
            _ => None,
        };
        Self { start, end }
    }
}

/// Resolve POSIX `struct flock` `(l_whence, l_start, l_len)` into a `ByteRange`.
///
/// # Errors
/// - `-EINVAL` for invalid `l_whence` or negative resulting offset.
/// - `-EOVERFLOW` when `base + l_start` or `start + l_len` overflows `i64`.
pub fn resolve_byte_range(
    whence: i16,
    l_start: i64,
    l_len: i64,
    cur_offset: u64,
    file_size: u64,
) -> Result<ByteRange, i64> {
    let base: i64 = match u64::try_from(whence) {
        Ok(seek::SEEK_SET) => 0,
        Ok(seek::SEEK_CUR) => i64::try_from(cur_offset).map_err(|_| -errno::EOVERFLOW)?,
        Ok(seek::SEEK_END) => i64::try_from(file_size).map_err(|_| -errno::EOVERFLOW)?,
        _ => return Err(-errno::EINVAL),
    };
    let anchor = base.checked_add(l_start).ok_or(-errno::EOVERFLOW)?;
    match l_len.cmp(&0) {
        core::cmp::Ordering::Equal => {
            let start = u64::try_from(anchor).map_err(|_| -errno::EINVAL)?;
            Ok(ByteRange { start, end: None })
        }
        core::cmp::Ordering::Greater => {
            let start = u64::try_from(anchor).map_err(|_| -errno::EINVAL)?;
            let end_signed = anchor.checked_add(l_len - 1).ok_or(-errno::EOVERFLOW)?;
            let end = u64::try_from(end_signed).map_err(|_| -errno::EINVAL)?;
            Ok(ByteRange {
                start,
                end: Some(end),
            })
        }
        core::cmp::Ordering::Less => {
            let end_signed = anchor.checked_sub(1).ok_or(-errno::EINVAL)?;
            let start_signed = anchor.checked_add(l_len).ok_or(-errno::EOVERFLOW)?;
            let start = u64::try_from(start_signed).map_err(|_| -errno::EINVAL)?;
            let end = u64::try_from(end_signed).map_err(|_| -errno::EINVAL)?;
            Ok(ByteRange {
                start,
                end: Some(end),
            })
        }
    }
}

/// Stored POSIX/OFD byte-range lock entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordLock {
    pub file: FileKey,
    pub owner: LockOwner,
    pub kind: LockKind,
    pub range: ByteRange,
}

/// Stored BSD `flock` entry (always owned by an `Ofd(u64)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlockEntry {
    pub file: FileKey,
    pub ofd_id: u64,
    pub kind: LockKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WaitEdge {
    waiter_pid: u32,
    blocker_pid: u32,
}

/// Conflict returned by `F_GETLK` / `setlk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockConflict {
    pub owner: LockOwner,
    pub kind: LockKind,
    pub range: ByteRange,
}

impl LockConflict {
    #[must_use]
    pub fn pid(self) -> i32 {
        self.owner.pid_for_getlk()
    }

    #[must_use]
    pub fn len_for_getlk(self) -> i64 {
        match self.range.end {
            None => 0,
            Some(end) => {
                let span = end.saturating_sub(self.range.start).saturating_add(1);
                i64::try_from(span).unwrap_or(i64::MAX)
            }
        }
    }
}

/// Kernel-wide advisory lock table and wait-for deadlock detector.
pub struct LockTable {
    records: [Option<RecordLock>; MAX_RECORD_LOCKS],
    flocks: [Option<FlockEntry>; MAX_FLOCKS],
    waiters: [Option<WaitEdge>; MAX_WAITERS],
}

impl Default for LockTable {
    fn default() -> Self {
        Self::new()
    }
}

impl LockTable {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            records: [None; MAX_RECORD_LOCKS],
            flocks: [None; MAX_FLOCKS],
            waiters: [None; MAX_WAITERS],
        }
    }

    /// Find the first conflicting byte-range lock held by another owner.
    #[must_use]
    pub fn getlk(
        &self,
        file: FileKey,
        owner: LockOwner,
        kind: LockKind,
        range: ByteRange,
    ) -> Option<LockConflict> {
        self.records.iter().flatten().find_map(|lock| {
            (lock.file == file
                && lock.owner != owner
                && lock.kind.conflicts(kind)
                && lock.range.overlaps(range))
            .then_some(LockConflict {
                owner: lock.owner,
                kind: lock.kind,
                range: lock.range,
            })
        })
    }

    /// Apply a non-blocking `F_SETLK` / `F_OFD_SETLK` or `F_UNLCK`.
    ///
    /// # Errors
    /// - `Err(Some(conflict))` if blocked by another owner's conflicting lock.
    /// - `Err(None)` if the lock table capacity (`MAX_RECORD_LOCKS`) is exhausted.
    pub fn setlk(
        &mut self,
        file: FileKey,
        owner: LockOwner,
        kind: Option<LockKind>,
        range: ByteRange,
    ) -> Result<(), Option<LockConflict>> {
        if let Some(kind) = kind
            && let Some(conflict) = self.getlk(file, owner, kind, range)
        {
            return Err(Some(conflict));
        }

        // Remove/split any existing locks for `(file, owner)` overlapping `range`,
        // or adjacent with the same `LockKind` (for merging).
        let mut merged_range = range;
        let mut staged: [Option<RecordLock>; 4] = [None; 4];
        let mut staged_len = 0usize;

        for slot in &mut self.records {
            let Some(existing) = *slot else {
                continue;
            };
            if existing.file != file || existing.owner != owner {
                continue;
            }
            if let Some(new_kind) = kind
                && existing.kind == new_kind
                && existing.range.touches_or_overlaps(merged_range)
            {
                merged_range = merged_range.merge(existing.range);
                *slot = None;
                continue;
            }
            if !existing.range.overlaps(range) {
                continue;
            }
            *slot = None;
            // Left remainder: [existing.start, range.start - 1]
            if existing.start_before(range.start) {
                staged[staged_len] = Some(RecordLock {
                    file,
                    owner,
                    kind: existing.kind,
                    range: ByteRange {
                        start: existing.range.start,
                        end: Some(range.start - 1),
                    },
                });
                staged_len += 1;
            }
            // Right remainder: [range.end + 1, existing.end]
            if let Some(r_end) = range.end
                && existing.ends_after(r_end)
                && let Some(right_start) = r_end.checked_add(1)
            {
                staged[staged_len] = Some(RecordLock {
                    file,
                    owner,
                    kind: existing.kind,
                    range: ByteRange {
                        start: right_start,
                        end: existing.range.end,
                    },
                });
                staged_len += 1;
            }
        }

        // Ensure enough free slots exist before inserting.
        let needed = staged_len + usize::from(kind.is_some());
        let free_slots = self.records.iter().filter(|s| s.is_none()).count();
        if free_slots < needed {
            return Err(None);
        }

        for item in staged.into_iter().take(staged_len).flatten() {
            self.insert_record(item);
        }
        if let Some(kind) = kind {
            // Re-scan in case merging expanded `merged_range` to touch another same-kind lock.
            loop {
                let mut absorbed = false;
                for slot in &mut self.records {
                    if let Some(existing) = *slot
                        && existing.file == file
                        && existing.owner == owner
                        && existing.kind == kind
                        && existing.range.touches_or_overlaps(merged_range)
                    {
                        merged_range = merged_range.merge(existing.range);
                        *slot = None;
                        absorbed = true;
                    }
                }
                if !absorbed {
                    break;
                }
            }
            self.insert_record(RecordLock {
                file,
                owner,
                kind,
                range: merged_range,
            });
        }
        Ok(())
    }

    fn insert_record(&mut self, lock: RecordLock) {
        if let Some(slot) = self.records.iter_mut().find(|s| s.is_none()) {
            *slot = Some(lock);
        }
    }

    /// Release all POSIX locks held by `pid` on `file` (called on `close(fd)`).
    pub fn release_process_file(&mut self, file: FileKey, pid: u32) {
        for slot in &mut self.records {
            if let Some(lock) = *slot
                && lock.file == file
                && lock.owner == LockOwner::Process(pid)
            {
                *slot = None;
            }
        }
    }

    /// Release all record locks (and `flock` entries if `Ofd`) held by `owner`.
    pub fn release_owner(&mut self, owner: LockOwner) {
        for slot in &mut self.records {
            if slot.is_some_and(|lock| lock.owner == owner) {
                *slot = None;
            }
        }
        if let LockOwner::Ofd(ofd_id) = owner {
            for slot in &mut self.flocks {
                if slot.is_some_and(|entry| entry.ofd_id == ofd_id) {
                    *slot = None;
                }
            }
        }
        if let LockOwner::Process(pid) = owner {
            self.clear_waiter(pid);
        }
    }

    /// Check if `waiter_pid` waiting on `blocker_pid` would create a wait-for cycle (`EDEADLK`).
    #[must_use]
    pub fn would_deadlock(&self, waiter_pid: u32, blocker_pid: u32) -> bool {
        if waiter_pid == blocker_pid {
            return true;
        }
        let mut cursor = blocker_pid;
        for _ in 0..MAX_WAITERS {
            let Some(next) = self
                .waiters
                .iter()
                .flatten()
                .find_map(|edge| (edge.waiter_pid == cursor).then_some(edge.blocker_pid))
            else {
                return false;
            };
            if next == waiter_pid {
                return true;
            }
            cursor = next;
        }
        true
    }

    /// Record that `waiter_pid` is blocked waiting on `blocker_pid`.
    pub fn set_waiter(&mut self, waiter_pid: u32, blocker_pid: u32) {
        self.clear_waiter(waiter_pid);
        if let Some(slot) = self.waiters.iter_mut().find(|s| s.is_none()) {
            *slot = Some(WaitEdge {
                waiter_pid,
                blocker_pid,
            });
        }
    }

    /// Clear any pending wait edge for `waiter_pid`.
    pub fn clear_waiter(&mut self, waiter_pid: u32) {
        for slot in &mut self.waiters {
            if slot.is_some_and(|edge| edge.waiter_pid == waiter_pid) {
                *slot = None;
            }
        }
    }

    /// Apply a BSD `flock(2)` operation (`LOCK_SH`, `LOCK_EX`, `LOCK_UN`, optional `LOCK_NB`).
    ///
    /// # Errors
    /// - `-EINVAL` for invalid operation combinations.
    /// - `-EAGAIN` when a conflicting `flock` is held by another OFD (caller loops if `!LOCK_NB`).
    /// - `-ENOMEM` if the `flock` table is full.
    pub fn flock(&mut self, file: FileKey, ofd_id: u64, op: u32) -> Result<(), i64> {
        let base_op = op & !flock_op::LOCK_NB;
        let kind = match base_op {
            flock_op::LOCK_UN => {
                for slot in &mut self.flocks {
                    if slot.is_some_and(|e| e.file == file && e.ofd_id == ofd_id) {
                        *slot = None;
                    }
                }
                return Ok(());
            }
            flock_op::LOCK_SH => LockKind::Read,
            flock_op::LOCK_EX => LockKind::Write,
            _ => return Err(-errno::EINVAL),
        };

        let conflict = self.flocks.iter().flatten().any(|entry| {
            entry.file == file && entry.ofd_id != ofd_id && entry.kind.conflicts(kind)
        });
        if conflict {
            return Err(-errno::EAGAIN);
        }

        if let Some(existing) = self
            .flocks
            .iter_mut()
            .flatten()
            .find(|entry| entry.file == file && entry.ofd_id == ofd_id)
        {
            existing.kind = kind;
            return Ok(());
        }
        let slot = self
            .flocks
            .iter_mut()
            .find(|s| s.is_none())
            .ok_or(-errno::ENOMEM)?;
        *slot = Some(FlockEntry { file, ofd_id, kind });
        Ok(())
    }
}

impl RecordLock {
    fn start_before(self, target_start: u64) -> bool {
        self.range.start < target_start
    }

    fn ends_after(self, target_end: u64) -> bool {
        match self.range.end {
            None => true,
            Some(e) => e > target_end,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE_A: FileKey = FileKey { dev: 1, ino: 42 };
    const FILE_B: FileKey = FileKey { dev: 1, ino: 43 };

    #[test]
    fn resolve_byte_range_handles_whence_zero_positive_and_negative_len() {
        assert_eq!(
            resolve_byte_range(0, 10, 0, 5, 100),
            Ok(ByteRange {
                start: 10,
                end: None
            })
        );
        assert_eq!(
            resolve_byte_range(1, 5, 10, 20, 100),
            Ok(ByteRange {
                start: 25,
                end: Some(34)
            })
        );
        assert_eq!(
            resolve_byte_range(2, 0, -4, 0, 100),
            Ok(ByteRange {
                start: 96,
                end: Some(99)
            })
        );
        assert_eq!(resolve_byte_range(0, -1, 5, 0, 100), Err(-errno::EINVAL));
        assert_eq!(resolve_byte_range(99, 0, 5, 0, 100), Err(-errno::EINVAL));
    }

    #[test]
    fn split_merge_and_getlk_conflicts() {
        let mut table = LockTable::new();
        let p1 = LockOwner::Process(10);
        let p2 = LockOwner::Process(20);

        // Lock [0, 99] write for p1.
        table
            .setlk(
                FILE_A,
                p1,
                Some(LockKind::Write),
                ByteRange {
                    start: 0,
                    end: Some(99),
                },
            )
            .unwrap();

        // Unlock middle [20, 39] -> splits into [0, 19] and [40, 99].
        table
            .setlk(
                FILE_A,
                p1,
                None,
                ByteRange {
                    start: 20,
                    end: Some(39),
                },
            )
            .unwrap();

        // p2 checks [20, 39] -> free!
        assert_eq!(
            table.getlk(
                FILE_A,
                p2,
                LockKind::Write,
                ByteRange {
                    start: 20,
                    end: Some(39)
                }
            ),
            None
        );
        // p2 checks [10, 25] -> conflicts with p1 [0, 19].
        let conflict = table
            .getlk(
                FILE_A,
                p2,
                LockKind::Read,
                ByteRange {
                    start: 10,
                    end: Some(25),
                },
            )
            .unwrap();
        assert_eq!(conflict.pid(), 10);
        assert_eq!(conflict.range.start, 0);
        assert_eq!(conflict.range.end, Some(19));

        // p1 locks [20, 39] write again -> merges back into single [0, 99].
        table
            .setlk(
                FILE_A,
                p1,
                Some(LockKind::Write),
                ByteRange {
                    start: 20,
                    end: Some(39),
                },
            )
            .unwrap();
        let count = table.records.iter().flatten().count();
        assert_eq!(count, 1);
        let merged = table.records.iter().flatten().next().unwrap();
        assert_eq!(
            merged.range,
            ByteRange {
                start: 0,
                end: Some(99)
            }
        );
    }

    #[test]
    fn posix_close_releases_all_process_locks_on_file_and_exit_releases_all() {
        let mut table = LockTable::new();
        let p1 = LockOwner::Process(10);
        table
            .setlk(
                FILE_A,
                p1,
                Some(LockKind::Write),
                ByteRange {
                    start: 0,
                    end: Some(10),
                },
            )
            .unwrap();
        table
            .setlk(
                FILE_B,
                p1,
                Some(LockKind::Write),
                ByteRange {
                    start: 0,
                    end: Some(10),
                },
            )
            .unwrap();

        table.release_process_file(FILE_A, 10);
        assert!(
            table
                .getlk(
                    FILE_A,
                    LockOwner::Process(20),
                    LockKind::Write,
                    ByteRange {
                        start: 0,
                        end: Some(10)
                    }
                )
                .is_none()
        );
        assert!(
            table
                .getlk(
                    FILE_B,
                    LockOwner::Process(20),
                    LockKind::Write,
                    ByteRange {
                        start: 0,
                        end: Some(10)
                    }
                )
                .is_some()
        );

        table.release_owner(p1);
        assert_eq!(table.records.iter().flatten().count(), 0);
    }

    #[test]
    fn ofd_locks_conflict_across_descriptions_even_in_same_process() {
        let mut table = LockTable::new();
        let ofd1 = LockOwner::Ofd(1);
        let ofd2 = LockOwner::Ofd(2);
        table
            .setlk(
                FILE_A,
                ofd1,
                Some(LockKind::Write),
                ByteRange {
                    start: 0,
                    end: None,
                },
            )
            .unwrap();
        let conflict = table
            .getlk(
                FILE_A,
                ofd2,
                LockKind::Read,
                ByteRange {
                    start: 5,
                    end: Some(10),
                },
            )
            .unwrap();
        assert_eq!(conflict.pid(), -1);
    }

    #[test]
    fn deadlock_detector_finds_cycles() {
        let mut table = LockTable::new();
        table.set_waiter(1, 2);
        assert!(table.would_deadlock(2, 1));
        assert!(!table.would_deadlock(3, 1));
        table.set_waiter(2, 3);
        assert!(table.would_deadlock(3, 1));
        table.clear_waiter(1);
        assert!(!table.would_deadlock(3, 1));
    }

    #[test]
    fn flock_handles_shared_exclusive_upgrade_and_release() {
        let mut table = LockTable::new();
        table.flock(FILE_A, 1, flock_op::LOCK_SH).unwrap();
        table.flock(FILE_A, 2, flock_op::LOCK_SH).unwrap();
        assert_eq!(
            table.flock(FILE_A, 1, flock_op::LOCK_EX | flock_op::LOCK_NB),
            Err(-errno::EAGAIN)
        );
        table.flock(FILE_A, 2, flock_op::LOCK_UN).unwrap();
        table.flock(FILE_A, 1, flock_op::LOCK_EX).unwrap();
        assert_eq!(
            table.flock(FILE_A, 2, flock_op::LOCK_SH | flock_op::LOCK_NB),
            Err(-errno::EAGAIN)
        );
        table.release_owner(LockOwner::Ofd(1));
        table.flock(FILE_A, 2, flock_op::LOCK_EX).unwrap();
    }
}
