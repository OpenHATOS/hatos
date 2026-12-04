//! Sparse-aware file helpers: hole punching, bounded copies, comparison, hashing.
//!
//! Everything works on 64 KiB blocks, skips regions that `SEEK_DATA`/`SEEK_HOLE`
//! report as holes, and treats an all-zero block like a hole, so a 32 GiB image
//! costs only the bytes that are actually written.

use std::{
    fs::File,
    io,
    os::{fd::AsRawFd, unix::fs::FileExt},
};

use sha2::{Digest, Sha256};

/// Copy and compare granularity.
pub const BLOCK: usize = 64 * 1024;

/// How `copy_range` treats zero blocks and holes in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZeroMode {
    /// The destination range is already zero: copy only nonzero blocks.
    Skip,
    /// Make the destination zero wherever the source is zero (punch holes).
    Punch,
}

#[expect(
    unsafe_code,
    reason = "lseek(2) with SEEK_DATA/SEEK_HOLE has no safe std wrapper"
)]
fn lseek(file: &File, offset: u64, whence: libc::c_int) -> io::Result<Option<u64>> {
    let offset = i64::try_from(offset).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: the descriptor is valid for the call; lseek reads no memory.
    let r = unsafe { libc::lseek(file.as_raw_fd(), offset, whence) };
    if r >= 0 {
        return Ok(Some(r.cast_unsigned()));
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::ENXIO) => Ok(None),
        _ => Err(err),
    }
}

/// The `[start, end)` data extents of `file` that intersect `[from, to)`.
///
/// Filesystems without hole reporting return the whole range as one extent,
/// and so does a filesystem that rejects `SEEK_DATA`/`SEEK_HOLE` (`EINVAL`,
/// `EOPNOTSUPP`): the range is then scanned as dense, up to the end of the
/// file (past it is a hole, as with extent seeking).
///
/// # Errors
/// An I/O error other than "no more data" or unsupported extent seeking.
pub fn data_extents(file: &File, from: u64, to: u64) -> io::Result<Vec<(u64, u64)>> {
    data_extents_with(file, from, to, lseek)
}

/// [`data_extents`] with an injected `lseek` (tests make it fail).
///
/// # Errors
/// As [`data_extents`].
pub fn data_extents_with(
    file: &File,
    from: u64,
    to: u64,
    seek: impl Fn(&File, u64, libc::c_int) -> io::Result<Option<u64>>,
) -> io::Result<Vec<(u64, u64)>> {
    let unsupported =
        |e: &io::Error| matches!(e.raw_os_error(), Some(libc::EINVAL | libc::EOPNOTSUPP));
    // HATOS: the dense fallbacks stop at the end of the file, so a reader
    // never reads past it.
    let dense_end = || file.metadata().map(|m| m.len().min(to));
    let mut extents = Vec::new();
    let mut pos = from;
    while pos < to {
        let start = match seek(file, pos, libc::SEEK_DATA) {
            Ok(Some(start)) => start,
            Ok(None) => break,
            // HATOS: no extent seeking here; treat the rest of the range as data.
            Err(e) if unsupported(&e) => {
                let end = dense_end()?;
                if pos < end {
                    extents.push((pos, end));
                }
                break;
            }
            Err(e) => return Err(e),
        };
        if start >= to {
            break;
        }
        let end = match seek(file, start, libc::SEEK_HOLE) {
            Ok(end) => end.unwrap_or(to).min(to),
            Err(e) if unsupported(&e) => dense_end()?,
            Err(e) => return Err(e),
        };
        if end <= start {
            break;
        }
        extents.push((start.max(from), end));
        pos = end;
    }
    Ok(extents)
}

/// Deallocate `[offset, offset + len)`, or write zeros when the filesystem
/// cannot punch holes.
///
/// # Errors
/// An I/O error.
#[expect(unsafe_code, reason = "fallocate(2) has no safe std wrapper")]
pub fn punch(file: &File, offset: u64, len: u64) -> io::Result<()> {
    if len == 0 {
        return Ok(());
    }
    let off = i64::try_from(offset).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let n = i64::try_from(len).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: the descriptor is valid; fallocate reads no memory.
    let r = unsafe {
        libc::fallocate(
            file.as_raw_fd(),
            libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
            off,
            n,
        )
    };
    if r == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() != Some(libc::EOPNOTSUPP) {
        return Err(err);
    }
    let zeros = vec![0_u8; BLOCK];
    let mut done = 0_u64;
    while done < len {
        let chunk = usize::try_from(len - done).unwrap_or(BLOCK).min(BLOCK);
        file.write_all_at(&zeros[..chunk], offset + done)?;
        done += chunk as u64;
    }
    Ok(())
}

/// Copy `[src_off, src_off + len)` of `src` to `dst_off` in `dst`.
///
/// With [`ZeroMode::Punch`] every zero block and hole in the source becomes a
/// hole in the destination, so the destination range reads back equal to the
/// source. With [`ZeroMode::Skip`] only nonzero blocks are written.
///
/// The part of the range past the end of `src` reads as a hole.
///
/// # Errors
/// An I/O error.
pub fn copy_range(
    src: &File,
    src_off: u64,
    dst: &File,
    dst_off: u64,
    len: u64,
    mode: ZeroMode,
) -> io::Result<()> {
    copy_range_with(src, src_off, dst, dst_off, len, mode, lseek)
}

/// [`copy_range`] with an injected `lseek` (tests make extent seeking fail).
///
/// # Errors
/// As [`copy_range`].
pub fn copy_range_with(
    src: &File,
    src_off: u64,
    dst: &File,
    dst_off: u64,
    len: u64,
    mode: ZeroMode,
    seek: impl Fn(&File, u64, libc::c_int) -> io::Result<Option<u64>>,
) -> io::Result<()> {
    let end = src_off + len;
    let mut buf = vec![0_u8; BLOCK];
    let mut cursor = src_off;
    let mut extents = data_extents_with(src, src_off, end, seek)?;
    extents.push((end, end));
    for (start, stop) in extents {
        if mode == ZeroMode::Punch && start > cursor {
            punch(dst, dst_off + (cursor - src_off), start - cursor)?;
        }
        let mut at = start;
        while at < stop {
            let n = usize::try_from(stop - at).unwrap_or(BLOCK).min(BLOCK);
            src.read_exact_at(&mut buf[..n], at)?;
            let to = dst_off + (at - src_off);
            if buf[..n].iter().all(|&b| b == 0) {
                if mode == ZeroMode::Punch {
                    punch(dst, to, n as u64)?;
                }
            } else {
                dst.write_all_at(&buf[..n], to)?;
            }
            at += n as u64;
        }
        cursor = cursor.max(stop);
    }
    Ok(())
}

/// Whether `[off, off + len)` is byte-identical in both files (holes read as zero).
///
/// # Errors
/// An I/O error.
pub fn ranges_equal(a: &File, b: &File, off: u64, len: u64) -> io::Result<bool> {
    let end = off + len;
    let mut regions = data_extents(a, off, end)?;
    regions.extend(data_extents(b, off, end)?);
    regions.sort_unstable();
    let (mut ba, mut bb) = (vec![0_u8; BLOCK], vec![0_u8; BLOCK]);
    let mut done = off;
    for (start, stop) in regions {
        let mut at = start.max(done);
        while at < stop {
            let n = usize::try_from(stop - at).unwrap_or(BLOCK).min(BLOCK);
            read_zero_padded(a, &mut ba[..n], at)?;
            read_zero_padded(b, &mut bb[..n], at)?;
            if ba[..n] != bb[..n] {
                return Ok(false);
            }
            at += n as u64;
        }
        done = done.max(stop);
    }
    Ok(true)
}

/// Read `buf.len()` bytes at `offset`, padding with zeros past the end of the file.
fn read_zero_padded(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = file.read_at(&mut buf[filled..], offset + filled as u64)?;
        if n == 0 {
            buf[filled..].fill(0);
            break;
        }
        filled += n;
    }
    Ok(())
}

/// SHA-256 of `[off, off + len)` (holes hash as zeros), as lowercase hex.
///
/// # Errors
/// An I/O error.
pub fn sha256_range(file: &File, off: u64, len: u64) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; BLOCK];
    let mut at = off;
    let end = off + len;
    while at < end {
        let n = usize::try_from(end - at).unwrap_or(BLOCK).min(BLOCK);
        read_zero_padded(file, &mut buf[..n], at)?;
        hasher.update(&buf[..n]);
        at += n as u64;
    }
    Ok(hasher.finalize().iter().fold(String::new(), |mut s, b| {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
        s
    }))
}

/// SHA-256 of a whole file.
///
/// # Errors
/// An I/O error.
pub fn sha256_file(file: &File) -> io::Result<String> {
    sha256_range(file, 0, file.metadata()?.len())
}

/// Clone `src` into the empty file `dst` with `FICLONE` when the filesystem
/// supports it, else with a sparse copy. Returns true when a reflink was used.
///
/// # Errors
/// An I/O error.
#[expect(unsafe_code, reason = "the FICLONE ioctl has no safe std wrapper")]
pub fn clone_file(src: &File, dst: &File) -> io::Result<bool> {
    const FICLONE: libc::c_ulong = 0x4004_9409;
    // SAFETY: both descriptors are valid; FICLONE takes the source fd by value and reads no memory.
    let r = unsafe { libc::ioctl(dst.as_raw_fd(), FICLONE as _, src.as_raw_fd()) };
    if r == 0 {
        return Ok(true);
    }
    let len = src.metadata()?.len();
    dst.set_len(len)?;
    copy_range(src, 0, dst, 0, len, ZeroMode::Skip)?;
    Ok(false)
}
