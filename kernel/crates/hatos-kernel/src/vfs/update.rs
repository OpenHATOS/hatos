//! A/B update nodes: `/dev/watchdog`, `/dev/hatos-bootenv` and bounded slot writes.

use super::{Arc, FileObject, OpenFile, Stat, errno, file_mode, open_flags, synthetic_stat};
use crate::{drivers::sdhost, drivers::watchdog, sched};
use kernel_core::update::{self, BOOTENV_SIZE};

const WATCHDOG_INO: u64 = 60;
const BOOTENV_INO: u64 = 61;

fn require_root_node(flags: u32) -> Result<(), i64> {
    if sched::current_cred().euid != 0 {
        return Err(-errno::EACCES);
    }
    if flags & open_flags::O_DIRECTORY != 0 {
        return Err(-errno::ENOTDIR);
    }
    Ok(())
}

pub(super) fn open_watchdog(flags: u32) -> Result<Arc<OpenFile>, i64> {
    require_root_node(flags)?;
    Ok(OpenFile::new(FileObject::Watchdog { offset: 0 }, flags))
}

pub(super) fn stat_watchdog() -> Stat {
    let mut st = synthetic_stat(WATCHDOG_INO, 5, file_mode::S_IFCHR | 0o600, 0);
    st.st_rdev = (10 << 8) | 0x82;
    st
}

pub(super) fn bootenv_ready() -> bool {
    sdhost::bootenv_available()
}

pub(super) fn open_bootenv(flags: u32) -> Result<Arc<OpenFile>, i64> {
    if !bootenv_ready() {
        return Err(-errno::ENOENT);
    }
    require_root_node(flags)?;
    Ok(OpenFile::new(FileObject::BootEnv { offset: 0 }, flags))
}

pub(super) fn stat_bootenv() -> Result<Stat, i64> {
    if !bootenv_ready() {
        return Err(-errno::ENOENT);
    }
    let mut st = synthetic_stat(BOOTENV_INO, 5, file_mode::S_IFCHR | 0o600, BOOTENV_SIZE);
    st.st_rdev = (10 << 8) | 0x83;
    Ok(st)
}

pub(super) fn watchdog_read(offset: usize, dst: &mut [u8]) -> usize {
    let text = watchdog::status_text();
    let data = text.as_bytes();
    if offset >= data.len() {
        return 0;
    }
    let count = dst.len().min(data.len() - offset);
    dst[..count].copy_from_slice(&data[offset..offset + count]);
    count
}

pub(super) fn watchdog_write(src: &[u8]) -> Result<usize, i64> {
    watchdog::write(src)
}

pub(super) fn bootenv_read(offset: usize, dst: &mut [u8]) -> Result<usize, i64> {
    let segments = update::bootenv_segments(offset, dst.len(), true)?;
    let mut total = 0;
    for segment in segments.into_iter().flatten() {
        let piece = &mut dst[segment.buf_start..segment.buf_start + segment.len];
        total += sdhost::bootenv_read(segment.disk_offset, piece)?;
    }
    Ok(total)
}

/// Write the whole request or fail: a request past the node end writes nothing.
pub(super) fn bootenv_write(offset: usize, src: &[u8]) -> Result<usize, i64> {
    let segments = update::bootenv_segments(offset, src.len(), false)?;
    for segment in segments.into_iter().flatten() {
        let piece = &src[segment.buf_start..segment.buf_start + segment.len];
        sdhost::bootenv_write(segment.disk_offset, piece)?;
    }
    Ok(src.len())
}

/// Write the whole request inside a claimed slot partition or fail.
pub(super) fn slot_write(
    minor: u8,
    claim: &mut sdhost::ClaimedPartition,
    offset: usize,
    src: &[u8],
) -> Result<usize, i64> {
    let sectors = sdhost::geometry(minor).ok_or(-errno::ENODEV)?;
    update::check_write_bounds(offset as u64, src.len(), sectors * 512)?;
    kernel_core::block::write_bytes(claim, offset as u64, src)?;
    Ok(src.len())
}

/// True for nodes whose `write(2)` must take the whole request or fail.
pub(super) fn is_raw_write_node(object: &FileObject) -> bool {
    matches!(
        object,
        FileObject::BootEnv { .. } | FileObject::SdBlock { claim: Some(_), .. }
    )
}
