//! Filesystem, descriptor, and mount system calls (`openat`, `read`, `write`, `stat`, `getdents64`, `mount`, ...).

use crate::{
    arch::uaccess,
    sched,
    vfs::{self, FileObject},
};
use alloc::{string::String, vec};
use kernel_core::{
    abi::{IoVec, Termios, WinSize, errno, fcntl, open_flags, proc, rlimit},
    periph,
};

pub(super) fn current_path(raw: String) -> vfs::PathRequest {
    let (root, cwd) =
        sched::with_current(|task| (task.root.clone(), task.cwd.clone())).unwrap_or_default();
    vfs::PathRequest { root, cwd, raw }
}

fn resolve_user_path(dirfd: u64, path_va: u64) -> Result<vfs::PathRequest, i64> {
    let raw = uaccess::read_cstr(path_va, 4096)?;
    if raw.is_empty() {
        return Err(-errno::ENOENT);
    }
    let mut request = current_path(raw);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux dirfd is a 32-bit signed file descriptor passed in x0"
    )]
    let dirfd = dirfd as i32;
    if !request.raw.starts_with('/') && dirfd != open_flags::AT_FDCWD {
        let fds = sched::current_fds().ok_or(-errno::EBADF)?;
        request.cwd = Some(vfs::fd_directory(&fds.lock(), dirfd)?);
    }
    Ok(request)
}

pub fn sys_openat(dirfd: u64, path_va: u64, flags: u64, mode: u64) -> i64 {
    let abs = match resolve_user_path(dirfd, path_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux open flags and mode fit in 32 bits"
    )]
    let (flags_u32, mode_u32) = (flags as u32, mode as u32);
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(fd) = fds.lock().reserve_open() else {
        return -errno::EMFILE;
    };
    let file = match vfs::open_path(&abs, flags_u32, mode_u32) {
        Ok(f) => f,
        Err(e) => {
            fds.lock().release_open(fd);
            return e;
        }
    };
    let cloexec = (flags_u32 & open_flags::O_CLOEXEC) != 0;
    fds.lock().install_open(fd, file, cloexec);
    i64::from(fd)
}

pub fn sys_close(fd: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let result = fds.lock().close(fd_i32);
    if let Ok(closed_file) = &result {
        vfs::release_process_file_locks(closed_file, sched::current_tgid());
    }
    vfs::reap_mounts();
    result.map_or_else(|e| e, |_| 0)
}

pub fn sys_read(fd: u64, buf_va: u64, count: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    let len = usize::try_from(count).unwrap_or(usize::MAX).min(64 * 1024);
    let mut kbuf = vec![0u8; len];
    let deadline = vfs::file_rcv_timeout_ns(&entry.file)
        .map(|ns| crate::drivers::timer::uptime_ns().saturating_add(ns));
    loop {
        sched::check_pending_signals();
        match vfs::try_read_file(&entry.file, &mut kbuf) {
            Ok(n) => {
                if let Err(err) = uaccess::copy_to_user(buf_va, &kbuf[..n]) {
                    return err;
                }
                return i64::try_from(n).unwrap_or(i64::MAX);
            }
            Err(e) if e == -errno::EAGAIN && !entry.file.is_nonblocking() => {
                if sched::has_deliverable_signal() {
                    return -errno::EINTR;
                }
                if let Some(end) = deadline
                    && crate::drivers::timer::uptime_ns() >= end
                {
                    return -errno::EAGAIN;
                }
                sched::sleep_ns(2_000_000);
            }
            Err(err) => return err,
        }
    }
}

/// Raw slot and boot-environment writes complete in full or return an error: a
/// large buffer is written in 64 KiB pieces instead of returning a short count
/// (the `dd` finding in #93). `offset` selects `pwrite` instead of `write`.
fn write_raw_all(file: &vfs::OpenFile, buf_va: u64, count: u64, offset: Option<usize>) -> i64 {
    const CHUNK: usize = 64 * 1024;
    let Ok(total) = usize::try_from(count) else {
        return -errno::EINVAL;
    };
    let mut kbuf = vec![0u8; total.min(CHUNK)];
    let mut done = 0usize;
    while done < total {
        let piece = (total - done).min(CHUNK);
        if let Err(err) = uaccess::copy_from_user(&mut kbuf[..piece], buf_va + done as u64) {
            return err;
        }
        let result = match offset {
            Some(base) => vfs::pwrite_file(file, base + done, &kbuf[..piece]),
            None => vfs::try_write_file(file, &kbuf[..piece]),
        };
        match result {
            Ok(n) if n == piece => done += n,
            Ok(_) => return -errno::EIO,
            Err(err) => return err,
        }
    }
    i64::try_from(done).unwrap_or(i64::MAX)
}

fn check_fsize(end_offset: u64) -> Result<(), i64> {
    let limit = sched::current_rlimit(rlimit::RLIMIT_FSIZE).rlim_cur;
    if limit != rlimit::RLIM_INFINITY && end_offset > limit {
        sched::queue_signal_current(proc::SIGXFSZ);
        return Err(-errno::EFBIG);
    }
    Ok(())
}

pub fn sys_write(fd: u64, buf_va: u64, count: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    if vfs::is_raw_write_file(&entry.file) {
        return write_raw_all(&entry.file, buf_va, count, None);
    }
    let len = usize::try_from(count).unwrap_or(usize::MAX).min(64 * 1024);
    if len > 0
        && let Some(off) = vfs::regular_write_offset(&entry.file)
        && let Err(e) = check_fsize((off as u64).saturating_add(len as u64))
    {
        return e;
    }
    let mut kbuf = vec![0u8; len];
    if let Err(err) = uaccess::copy_from_user(&mut kbuf, buf_va) {
        return err;
    }
    let deadline = vfs::file_snd_timeout_ns(&entry.file)
        .map(|ns| crate::drivers::timer::uptime_ns().saturating_add(ns));
    loop {
        sched::check_pending_signals();
        match vfs::try_write_file(&entry.file, &kbuf) {
            Ok(n) => return i64::try_from(n).unwrap_or(i64::MAX),
            Err(e) if e == -errno::EAGAIN && !entry.file.is_nonblocking() => {
                if sched::has_deliverable_signal() {
                    return -errno::EINTR;
                }
                if let Some(end) = deadline
                    && crate::drivers::timer::uptime_ns() >= end
                {
                    return -errno::EAGAIN;
                }
                sched::sleep_ns(2_000_000);
            }
            Err(err) => return err,
        }
    }
}

pub fn sys_readv(fd: u64, iov_va: u64, iovcnt: u64) -> i64 {
    let count = usize::try_from(iovcnt).unwrap_or(0).min(1024);
    let mut total = 0i64;
    for idx in 0..count {
        let entry_va = iov_va.saturating_add((idx * core::mem::size_of::<IoVec>()) as u64);
        let Ok(raw) = uaccess::read_user_bytes::<16>(entry_va) else {
            return -errno::EFAULT;
        };
        let iov = IoVec {
            base: u64::from_le_bytes(raw[0..8].try_into().unwrap_or_default()),
            len: u64::from_le_bytes(raw[8..16].try_into().unwrap_or_default()),
        };
        if iov.len == 0 {
            continue;
        }
        let n = sys_read(fd, iov.base, iov.len);
        if n < 0 {
            return if total > 0 { total } else { n };
        }
        total = total.saturating_add(n);
        if n.cast_unsigned() < iov.len {
            break;
        }
    }
    total
}

pub fn sys_writev(fd: u64, iov_va: u64, iovcnt: u64) -> i64 {
    let count = usize::try_from(iovcnt).unwrap_or(0).min(1024);
    let mut total = 0i64;
    for idx in 0..count {
        let entry_va = iov_va.saturating_add((idx * core::mem::size_of::<IoVec>()) as u64);
        let Ok(raw) = uaccess::read_user_bytes::<16>(entry_va) else {
            return -errno::EFAULT;
        };
        let iov = IoVec {
            base: u64::from_le_bytes(raw[0..8].try_into().unwrap_or_default()),
            len: u64::from_le_bytes(raw[8..16].try_into().unwrap_or_default()),
        };
        if iov.len == 0 {
            continue;
        }
        let n = sys_write(fd, iov.base, iov.len);
        if n < 0 {
            return if total > 0 { total } else { n };
        }
        total = total.saturating_add(n);
    }
    total
}

pub fn sys_pread64(fd: u64, buf_va: u64, count: u64, offset: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    let Ok(off) = usize::try_from(offset) else {
        return -errno::EINVAL;
    };
    let len = usize::try_from(count).unwrap_or(usize::MAX).min(64 * 1024);
    if len > 0
        && vfs::regular_write_offset(&entry.file).is_some()
        && let Err(e) = check_fsize(offset.saturating_add(len as u64))
    {
        return e;
    }
    let mut kbuf = vec![0u8; len];
    match vfs::pread_file(&entry.file, off, &mut kbuf) {
        Ok(n) => uaccess::copy_to_user(buf_va, &kbuf[..n])
            .map_or_else(|e| e, |()| i64::try_from(n).unwrap_or(i64::MAX)),
        Err(e) => e,
    }
}

pub fn sys_pwrite64(fd: u64, buf_va: u64, count: u64, offset: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    let Ok(off) = usize::try_from(offset) else {
        return -errno::EINVAL;
    };
    if vfs::is_raw_write_file(&entry.file) {
        return write_raw_all(&entry.file, buf_va, count, Some(off));
    }
    let len = usize::try_from(count).unwrap_or(usize::MAX).min(64 * 1024);
    if len > 0
        && vfs::regular_write_offset(&entry.file).is_some()
        && let Err(e) = check_fsize(offset.saturating_add(len as u64))
    {
        return e;
    }
    let mut kbuf = vec![0u8; len];
    if let Err(err) = uaccess::copy_from_user(&mut kbuf, buf_va) {
        return err;
    }
    match vfs::pwrite_file(&entry.file, off, &kbuf) {
        Ok(n) => i64::try_from(n).unwrap_or(i64::MAX),
        Err(e) => e,
    }
}

fn read_iovec_entry(iov_va: u64, idx: usize) -> Result<IoVec, i64> {
    let entry_va = iov_va.saturating_add((idx * core::mem::size_of::<IoVec>()) as u64);
    let raw = uaccess::read_user_bytes::<16>(entry_va).map_err(|_| -errno::EFAULT)?;
    Ok(IoVec {
        base: u64::from_le_bytes(raw[0..8].try_into().unwrap_or_default()),
        len: u64::from_le_bytes(raw[8..16].try_into().unwrap_or_default()),
    })
}

pub fn sys_preadv(fd: u64, iov_va: u64, iovcnt: u64, pos_l: u64, pos_h: u64) -> i64 {
    let mut offset = match kernel_core::abi::validate_preadv_offset(pos_l, pos_h) {
        Ok(off) => off,
        Err(e) => return e,
    };
    let count = usize::try_from(iovcnt).unwrap_or(0).min(1024);
    let mut total = 0i64;
    for idx in 0..count {
        let iov = match read_iovec_entry(iov_va, idx) {
            Ok(v) => v,
            Err(e) => return if total > 0 { total } else { e },
        };
        if iov.len == 0 {
            continue;
        }
        let n = sys_pread64(fd, iov.base, iov.len, offset);
        if n < 0 {
            return if total > 0 { total } else { n };
        }
        let n_u64 = n.cast_unsigned();
        total = total.saturating_add(n);
        offset = offset.saturating_add(n_u64);
        if n_u64 < iov.len {
            break;
        }
    }
    total
}

pub fn sys_pwritev(fd: u64, iov_va: u64, iovcnt: u64, pos_l: u64, pos_h: u64) -> i64 {
    let mut offset = match kernel_core::abi::validate_preadv_offset(pos_l, pos_h) {
        Ok(off) => off,
        Err(e) => return e,
    };
    let count = usize::try_from(iovcnt).unwrap_or(0).min(1024);
    let mut total = 0i64;
    for idx in 0..count {
        let iov = match read_iovec_entry(iov_va, idx) {
            Ok(v) => v,
            Err(e) => return if total > 0 { total } else { e },
        };
        if iov.len == 0 {
            continue;
        }
        let n = sys_pwrite64(fd, iov.base, iov.len, offset);
        if n < 0 {
            return if total > 0 { total } else { n };
        }
        let n_u64 = n.cast_unsigned();
        total = total.saturating_add(n);
        offset = offset.saturating_add(n_u64);
        if n_u64 < iov.len {
            break;
        }
    }
    total
}

pub fn sys_fallocate(fd: u64, mode: u64, offset: u64, len: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    let mode_u32 = u32::try_from(mode).unwrap_or(u32::MAX);
    let end = match kernel_core::abi::validate_fallocate(
        mode_u32,
        offset.cast_signed(),
        len.cast_signed(),
    ) {
        Ok(end) => end,
        Err(e) => return e,
    };
    let acc = entry.file.status_flags.lock().get() & open_flags::O_ACCMODE;
    if acc != open_flags::O_WRONLY && acc != open_flags::O_RDWR {
        return -errno::EBADF;
    }
    let Ok(st) = vfs::fstat_file(&entry.file) else {
        return -errno::EBADF;
    };
    if (st.st_mode & kernel_core::abi::file_mode::S_IFMT) != kernel_core::abi::file_mode::S_IFREG {
        return -errno::EOPNOTSUPP;
    }
    let cur_size = u64::try_from(st.st_size).unwrap_or(0);
    if end <= cur_size {
        return 0;
    }
    let Ok(end_usize) = usize::try_from(end) else {
        return -errno::EFBIG;
    };
    vfs::ftruncate_file(&entry.file, end_usize).map_or_else(|e| e, |()| 0)
}

pub fn sys_lseek(fd: u64, offset: u64, whence: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    vfs::lseek_file(&entry.file, offset.cast_signed(), whence).unwrap_or_else(|e| e)
}

pub fn sys_ftruncate(fd: u64, length: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Ok(len) = usize::try_from(length) else {
        return -errno::EINVAL;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    if vfs::regular_write_offset(&entry.file).is_some()
        && let Err(e) = check_fsize(length)
    {
        return e;
    }
    vfs::ftruncate_file(&entry.file, len).map_or_else(|e| e, |()| 0)
}

pub fn sys_fstat(fd: u64, stat_va: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    match vfs::fstat_file(&entry.file) {
        Ok(st) => uaccess::write_pod(stat_va, &st).map_or_else(|e| e, |()| 0),
        Err(e) => e,
    }
}

pub fn sys_newfstatat(dirfd: u64, path_va: u64, stat_va: u64, flags: u64) -> i64 {
    // AT_EMPTY_PATH (0x1000) with empty path stats dirfd directly.
    if (flags & 0x1000) != 0
        && let Ok(raw) = uaccess::read_cstr(path_va, 4096)
        && raw.is_empty()
    {
        return sys_fstat(dirfd, stat_va);
    }
    let abs = match resolve_user_path(dirfd, path_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let follow = (flags & 0x100) == 0; // AT_SYMLINK_NOFOLLOW
    match vfs::stat_path_ex(&abs, follow) {
        Ok(st) => uaccess::write_pod(stat_va, &st).map_or_else(|e| e, |()| 0),
        Err(e) => e,
    }
}

pub fn sys_statfs(path_va: u64, buf_va: u64) -> i64 {
    let Ok(raw) = uaccess::read_cstr(path_va, 4096) else {
        return -errno::EFAULT;
    };
    let abs = current_path(raw);
    match vfs::statfs_path(&abs) {
        Ok(st) => uaccess::write_pod(buf_va, &st).map_or_else(|e| e, |()| 0),
        Err(e) => e,
    }
}

pub fn sys_fstatfs(fd: u64, buf_va: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    match vfs::fstatfs_file(&entry.file) {
        Ok(st) => uaccess::write_pod(buf_va, &st).map_or_else(|e| e, |()| 0),
        Err(e) => e,
    }
}

pub fn sys_truncate(path_va: u64, length: u64) -> i64 {
    let Ok(len) = usize::try_from(length) else {
        return -errno::EINVAL;
    };
    let Ok(raw) = uaccess::read_cstr(path_va, 4096) else {
        return -errno::EFAULT;
    };
    let abs = current_path(raw);
    if let Err(e) = check_fsize(length) {
        return e;
    }
    vfs::truncate_path(&abs, len).map_or_else(|e| e, |()| 0)
}

pub fn sys_linkat(
    olddirfd: u64,
    oldpath_va: u64,
    newdirfd: u64,
    newpath_va: u64,
    flags: u64,
) -> i64 {
    let follow = (flags & u64::from(open_flags::AT_SYMLINK_FOLLOW)) != 0;
    let old_path = match resolve_user_path(olddirfd, oldpath_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let new_path = match resolve_user_path(newdirfd, newpath_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    vfs::link_path(&old_path, &new_path, follow).map_or_else(|e| e, |()| 0)
}

pub fn sys_mknodat(dirfd: u64, path_va: u64, mode: u64, _dev: u64) -> i64 {
    let path = match resolve_user_path(dirfd, path_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux file mode fits in u32"
    )]
    let mode_u32 = mode as u32;
    let umask = sched::current_umask();
    let effective =
        (mode_u32 & kernel_core::abi::file_mode::S_IFMT) | ((mode_u32 & 0o7777) & !umask);
    vfs::mknod_path(&path, effective).map_or_else(|e| e, |()| 0)
}

pub fn sys_getdents64(fd: u64, buf_va: u64, count: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    if entry.file.is_path_only() {
        return -errno::EBADF;
    }
    let max_len = usize::try_from(count).unwrap_or(0).min(64 * 1024);
    let mut out = vec![0u8; 0];
    let mut obj = entry.file.object.lock();
    let FileObject::Dir { entries, index, .. } = &mut *obj else {
        return -errno::ENOTDIR;
    };
    while *index < entries.len() {
        let de = &entries[*index];
        let name_bytes = de.name.as_bytes();
        let reclen = (19 + name_bytes.len() + 1 + 7) & !7;
        if out.len() + reclen > max_len {
            break;
        }
        let next_off = i64::try_from(*index + 1).unwrap_or(i64::MAX);
        out.extend_from_slice(&de.ino.to_le_bytes());
        out.extend_from_slice(&next_off.to_le_bytes());
        let reclen_u16 = u16::try_from(reclen).unwrap_or(u16::MAX);
        out.extend_from_slice(&reclen_u16.to_le_bytes());
        out.push(de.kind);
        out.extend_from_slice(name_bytes);
        out.push(0);
        while !out.len().is_multiple_of(8) {
            out.push(0);
        }
        *index += 1;
    }
    if out.is_empty() {
        return 0;
    }
    uaccess::copy_to_user(buf_va, &out)
        .map_or_else(|e| e, |()| i64::try_from(out.len()).unwrap_or(i64::MAX))
}

pub fn sys_mkdirat(dirfd: u64, path_va: u64, mode: u64) -> i64 {
    let abs = match resolve_user_path(dirfd, path_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "POSIX mode bits fit in u32"
    )]
    let mode_u32 = mode as u32;
    vfs::mkdir_path(&abs, mode_u32).map_or_else(|e| e, |()| 0)
}

pub fn sys_unlinkat(dirfd: u64, path_va: u64, flags: u64) -> i64 {
    let abs = match resolve_user_path(dirfd, path_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let rmdir = (flags & u64::from(open_flags::AT_REMOVEDIR)) != 0;
    vfs::unlink_path(&abs, rmdir).map_or_else(|e| e, |()| 0)
}

pub fn sys_fchmod(fd: u64, mode: u64) -> i64 {
    let Ok(fd) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd) else {
        return -errno::EBADF;
    };
    if entry.file.status_flags.lock().fchmod_open_target().is_err() {
        return -errno::EBADF;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "POSIX mode bits fit in u32"
    )]
    vfs::chmod_file(&entry.file, mode as u32).map_or_else(|e| e, |()| 0)
}

pub fn sys_fchmodat(dirfd: u64, path_va: u64, mode: u64) -> i64 {
    let abs = match resolve_user_path(dirfd, path_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "POSIX mode bits fit in u32"
    )]
    let mode_u32 = mode as u32;
    vfs::chmod_path(&abs, mode_u32).map_or_else(|e| e, |()| 0)
}

pub fn sys_getcwd(buf_va: u64, size: u64) -> i64 {
    let cwd = match current_path(String::new())
        .cwd
        .as_ref()
        .map_or_else(|| Ok(String::from("/")), vfs::path_of)
    {
        Ok(cwd) => cwd,
        Err(e) => return e,
    };
    let bytes = cwd.as_bytes();
    let needed = bytes.len() + 1;
    if usize::try_from(size).unwrap_or(0) < needed {
        return -errno::ERANGE;
    }
    let mut out = bytes.to_vec();
    out.push(0);
    uaccess::copy_to_user(buf_va, &out).map_or_else(|e| e, |()| i64::try_from(needed).unwrap_or(0))
}

pub fn sys_chdir(path_va: u64) -> i64 {
    let Ok(raw) = uaccess::read_cstr(path_va, 4096) else {
        return -errno::EFAULT;
    };
    let abs = current_path(raw);
    let directory = match vfs::directory_location(&abs) {
        Ok(dir) => dir,
        Err(e) => return e,
    };
    sched::with_current_mut(|task| task.cwd = Some(directory));
    vfs::reap_mounts();
    0
}

pub fn sys_fchdir(fd: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let directory = match vfs::fd_directory(&fds.lock(), fd_i32) {
        Ok(dir) => dir,
        Err(e) => return e,
    };
    sched::with_current_mut(|task| task.cwd = Some(directory));
    vfs::reap_mounts();
    0
}

pub fn sys_readlinkat(dirfd: u64, path_va: u64, buf_va: u64, bufsiz: u64) -> i64 {
    let abs = match resolve_user_path(dirfd, path_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let target = match vfs::readlink_path(&abs) {
        Ok(target) => target,
        Err(e) => return e,
    };
    let bytes = target.as_bytes();
    let n = bytes.len().min(usize::try_from(bufsiz).unwrap_or(0));
    uaccess::copy_to_user(buf_va, &bytes[..n])
        .map_or_else(|e| e, |()| i64::try_from(n).unwrap_or(0))
}

pub fn sys_faccessat(dirfd: u64, path_va: u64) -> i64 {
    let abs = match resolve_user_path(dirfd, path_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    vfs::stat_path(&abs).map_or_else(|e| e, |_| 0)
}

pub fn sys_symlinkat(target_va: u64, newdirfd: u64, linkpath_va: u64) -> i64 {
    let Ok(target) = uaccess::read_cstr(target_va, 4096) else {
        return -errno::EFAULT;
    };
    let abs = match resolve_user_path(newdirfd, linkpath_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    vfs::symlink_path(&abs, &target).map_or_else(|e| e, |()| 0)
}

pub fn sys_renameat(
    olddirfd: u64,
    oldpath_va: u64,
    newdirfd: u64,
    newpath_va: u64,
    flags: u64,
) -> i64 {
    if let Err(e) = kernel_core::vfs::validate_rename_flags(flags) {
        return e;
    }
    let old_abs = match resolve_user_path(olddirfd, oldpath_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let new_abs = match resolve_user_path(newdirfd, newpath_va) {
        Ok(p) => p,
        Err(e) => return e,
    };
    vfs::rename_path(&old_abs, &new_abs, flags).map_or_else(|e| e, |()| 0)
}

fn mount_permission() -> Result<(), i64> {
    if sched::current_cred().is_privileged(kernel_core::cred::CAP_SYS_ADMIN) {
        Ok(())
    } else {
        Err(-errno::EPERM)
    }
}

fn optional_string(va: u64, length: usize) -> Result<String, i64> {
    if va == 0 {
        Ok(String::new())
    } else {
        uaccess::read_cstr(va, length)
    }
}

pub fn sys_mount(src: u64, target: u64, fstype: u64, flags: u64, data: u64) -> i64 {
    (|| {
        mount_permission()?;
        let path = current_path(uaccess::read_cstr(target, 4096)?);
        let source = optional_string(src, 4096)?;
        let fstype = optional_string(fstype, 256)?;
        let data = optional_string(data, 4096)?;
        vfs::mount(&source, &path, &fstype, flags, &data)
    })()
    .map_or_else(|e| e, |()| 0)
}

pub fn sys_umount2(target: u64, flags: u64) -> i64 {
    (|| {
        mount_permission()?;
        vfs::umount2(&current_path(uaccess::read_cstr(target, 4096)?), flags)
    })()
    .map_or_else(|e| e, |()| 0)
}

pub fn sys_pivot_root(new_root: u64, put_old: u64) -> i64 {
    (|| {
        mount_permission()?;
        let path = current_path(uaccess::read_cstr(new_root, 4096)?);
        let old = uaccess::read_cstr(put_old, 4096)?;
        vfs::pivot_root(&old, &path)
    })()
    .map_or_else(|e| e, |()| 0)
}

pub fn sys_dup(oldfd: u64) -> i64 {
    let Ok(old) = i32::try_from(oldfd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let nofile = sched::current_rlimit(rlimit::RLIMIT_NOFILE).rlim_cur;
    let mut table = fds.lock();
    let Some(entry) = table.get(old) else {
        return -errno::EBADF;
    };
    table
        .try_insert_from(0, nofile, entry.file, false)
        .map_or(-errno::EMFILE, i64::from)
}

pub fn sys_dup3(oldfd: u64, newfd: u64, flags: u64) -> i64 {
    let (Ok(old), Ok(new)) = (i32::try_from(oldfd), i32::try_from(newfd)) else {
        return -errno::EBADF;
    };
    if old == new {
        return -errno::EINVAL;
    }
    let nofile = sched::current_rlimit(rlimit::RLIMIT_NOFILE).rlim_cur;
    if new < 0 || u64::from(new.cast_unsigned()) >= nofile {
        return -errno::EBADF;
    }
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let mut table = fds.lock();
    let Some(entry) = table.get(old) else {
        return -errno::EBADF;
    };
    if table.is_reserved(new) {
        return -errno::EBUSY;
    }
    let cloexec = (flags & u64::from(open_flags::O_CLOEXEC)) != 0;
    let replaced = table.insert_at(new, entry.file, cloexec);
    drop(table);
    if let Some(old_file) = replaced {
        vfs::release_process_file_locks(&old_file, sched::current_tgid());
    }
    i64::from(new)
}

pub fn sys_fcntl(fd: u64, cmd: u64, arg: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let mut table = fds.lock();
    let Some(entry) = table.get(fd_i32) else {
        return -errno::EBADF;
    };
    match cmd {
        fcntl::F_DUPFD | fcntl::F_DUPFD_CLOEXEC => {
            let nofile = sched::current_rlimit(rlimit::RLIMIT_NOFILE).rlim_cur;
            if arg >= nofile {
                return -errno::EINVAL;
            }
            let min = i32::try_from(arg).unwrap_or(0);
            let cloexec = cmd == fcntl::F_DUPFD_CLOEXEC;
            table
                .try_insert_from(min, nofile, entry.file, cloexec)
                .map_or(-errno::EMFILE, i64::from)
        }
        fcntl::F_GETFD => i64::from(u32::from(entry.cloexec)),
        fcntl::F_SETFD => {
            let cloexec = (arg & u64::from(fcntl::FD_CLOEXEC)) != 0;
            table
                .set_cloexec(fd_i32, cloexec)
                .map_or_else(|e| e, |()| 0)
        }
        fcntl::F_GETFL => i64::from(entry.file.status_flags.lock().get()),
        fcntl::F_SETFL => {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "Linux file status flags fit in u32"
            )]
            let new_flags = arg as u32;
            let mut flags = entry.file.status_flags.lock();
            flags.set_status_flags(new_flags);
            0
        }
        fcntl::F_GETLK
        | fcntl::F_SETLK
        | fcntl::F_SETLKW
        | fcntl::F_OFD_GETLK
        | fcntl::F_OFD_SETLK
        | fcntl::F_OFD_SETLKW => {
            let file = entry.file;
            drop(table);
            fcntl_record_lock(&file, cmd, arg)
        }
        _ => -errno::EINVAL,
    }
}

fn read_user_flock(arg: u64) -> Result<kernel_core::abi::Flock, i64> {
    let raw = uaccess::read_user_bytes::<32>(arg).map_err(|_| -errno::EFAULT)?;
    Ok(kernel_core::abi::Flock {
        l_type: i16::from_le_bytes([raw[0], raw[1]]),
        l_whence: i16::from_le_bytes([raw[2], raw[3]]),
        l_start: i64::from_le_bytes(raw[8..16].try_into().unwrap()),
        l_len: i64::from_le_bytes(raw[16..24].try_into().unwrap()),
        l_pid: i32::from_le_bytes(raw[24..28].try_into().unwrap()),
    })
}

fn write_user_flock(arg: u64, flock: &kernel_core::abi::Flock) -> i64 {
    let mut bytes = [0u8; 32];
    bytes[0..2].copy_from_slice(&flock.l_type.to_le_bytes());
    bytes[2..4].copy_from_slice(&flock.l_whence.to_le_bytes());
    bytes[8..16].copy_from_slice(&flock.l_start.to_le_bytes());
    bytes[16..24].copy_from_slice(&flock.l_len.to_le_bytes());
    bytes[24..28].copy_from_slice(&flock.l_pid.to_le_bytes());
    uaccess::copy_to_user(arg, &bytes).map_or_else(|e| e, |()| 0)
}

fn fcntl_record_lock(file: &vfs::OpenFile, cmd: u64, arg: u64) -> i64 {
    use kernel_core::{
        abi::seek,
        lock::{LockKind, LockOwner, resolve_byte_range},
    };

    let mut flock = match read_user_flock(arg) {
        Ok(f) => f,
        Err(e) => return e,
    };
    let is_ofd = matches!(
        cmd,
        fcntl::F_OFD_GETLK | fcntl::F_OFD_SETLK | fcntl::F_OFD_SETLKW
    );
    if is_ofd && flock.l_pid != 0 {
        return -errno::EINVAL;
    }
    let is_get = matches!(cmd, fcntl::F_GETLK | fcntl::F_OFD_GETLK);
    let is_wait = matches!(cmd, fcntl::F_SETLKW | fcntl::F_OFD_SETLKW);
    let kind = match flock.l_type {
        fcntl::F_RDLCK => {
            let mode = file.access_mode();
            if !is_get && mode != open_flags::O_RDONLY && mode != open_flags::O_RDWR {
                return -errno::EBADF;
            }
            Some(LockKind::Read)
        }
        fcntl::F_WRLCK => {
            let mode = file.access_mode();
            if !is_get && mode != open_flags::O_WRONLY && mode != open_flags::O_RDWR {
                return -errno::EBADF;
            }
            Some(LockKind::Write)
        }
        fcntl::F_UNLCK if !is_get => None,
        _ => return -errno::EINVAL,
    };

    let Ok((key, file_size)) = vfs::file_key(file) else {
        return -errno::EBADF;
    };
    let cur_offset = match vfs::lseek_file(file, 0, seek::SEEK_CUR) {
        Ok(off) => u64::try_from(off).unwrap_or(0),
        Err(_) => 0,
    };
    let range = match resolve_byte_range(
        flock.l_whence,
        flock.l_start,
        flock.l_len,
        cur_offset,
        file_size,
    ) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let tgid = sched::current_tgid();
    let owner = if is_ofd {
        LockOwner::Ofd(file.ofd_id)
    } else {
        LockOwner::Process(tgid)
    };

    if is_get {
        let conflict =
            vfs::LOCK_TABLE
                .lock()
                .getlk(key, owner, kind.expect("checked above"), range);
        if let Some(c) = conflict {
            flock.l_type = c.kind.to_fcntl_type();
            flock.l_whence = i16::try_from(seek::SEEK_SET).unwrap_or(0);
            flock.l_start = i64::try_from(c.range.start).unwrap_or(i64::MAX);
            flock.l_len = c.len_for_getlk();
            flock.l_pid = c.pid();
        } else {
            flock.l_type = fcntl::F_UNLCK;
        }
        return write_user_flock(arg, &flock);
    }

    apply_record_lock(key, owner, kind, range, is_ofd, is_wait, tgid)
}

fn apply_record_lock(
    key: kernel_core::lock::FileKey,
    owner: kernel_core::lock::LockOwner,
    kind: Option<kernel_core::lock::LockKind>,
    range: kernel_core::lock::ByteRange,
    is_ofd: bool,
    is_wait: bool,
    tgid: u32,
) -> i64 {
    use kernel_core::lock::LockOwner;

    loop {
        let res = {
            let mut locks = vfs::LOCK_TABLE.lock();
            match locks.setlk(key, owner, kind, range) {
                Ok(()) => {
                    if !is_ofd {
                        locks.clear_waiter(tgid);
                    }
                    Ok(())
                }
                Err(Some(conflict)) if is_wait => {
                    if !is_ofd && let LockOwner::Process(blocker_pid) = conflict.owner {
                        if locks.would_deadlock(tgid, blocker_pid) {
                            locks.clear_waiter(tgid);
                            return -errno::EDEADLK;
                        }
                        locks.set_waiter(tgid, blocker_pid);
                    }
                    Err(-errno::EAGAIN)
                }
                Err(Some(_)) => Err(-errno::EAGAIN),
                Err(None) => Err(-errno::ENOMEM),
            }
        };
        match res {
            Ok(()) => return 0,
            Err(e) if e == -errno::EAGAIN && is_wait => {
                if sched::has_deliverable_signal() {
                    vfs::LOCK_TABLE.lock().clear_waiter(tgid);
                    return -errno::EINTR;
                }
                sched::sleep_ns(2_000_000);
            }
            Err(e) => return e,
        }
    }
}

pub fn sys_flock(fd: u64, op: u64) -> i64 {
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    let Ok(op_u32) = u32::try_from(op) else {
        return -errno::EINVAL;
    };
    let Ok((key, _)) = vfs::file_key(&entry.file) else {
        return -errno::EBADF;
    };
    let nonblocking = (op_u32 & kernel_core::abi::flock_op::LOCK_NB) != 0;
    loop {
        let res = vfs::LOCK_TABLE.lock().flock(key, entry.file.ofd_id, op_u32);
        match res {
            Ok(()) => return 0,
            Err(e) if e == -errno::EAGAIN && !nonblocking => {
                if sched::has_deliverable_signal() {
                    return -errno::EINTR;
                }
                sched::sleep_ns(2_000_000);
            }
            Err(e) => return e,
        }
    }
}

pub fn sys_ioctl(fd: u64, req: u64, arg: u64) -> i64 {
    enum PeriphIoctl {
        Gpio,
        I2c,
        Spi,
    }
    // Linux ioctl `cmd` is a 32-bit unsigned int; musl passes signed `int`, sign-extending bit 31 (e.g. TIOCGPTN).
    let req = req & 0xffff_ffff;
    let Ok(fd_i32) = i32::try_from(fd) else {
        return -errno::EBADF;
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let Some(entry) = fds.lock().get(fd_i32) else {
        return -errno::EBADF;
    };
    if req == 0x5421 {
        // FIONBIO: toggle O_NONBLOCK according to *(int *)arg.
        let Ok(raw) = uaccess::read_user_bytes::<4>(arg) else {
            return -errno::EFAULT;
        };
        let nonblock = i32::from_le_bytes(raw) != 0;
        let mut flags = entry.file.status_flags.lock();
        let current = flags.get();
        let requested = if nonblock {
            current | open_flags::O_NONBLOCK
        } else {
            current & !open_flags::O_NONBLOCK
        };
        flags.set_status_flags(requested);
        return 0;
    }
    if req == 0x5451 || req == 0x5450 {
        // FIOCLEX / FIONCLEX
        let _ = fds.lock().set_cloexec(fd_i32, req == 0x5451);
        return 0;
    }
    let is_inet = matches!(&*entry.file.object.lock(), FileObject::InetSocket(_));
    if is_inet {
        return handle_net_ioctl(req, arg);
    }
    let pty_target = {
        let obj = entry.file.object.lock();
        match &*obj {
            FileObject::PtyMaster(p) => Some((true, p.clone())),
            FileObject::PtySlave(p) => Some((false, p.clone())),
            _ => None,
        }
    };
    if let Some((is_master, pty)) = pty_target {
        return handle_pty_ioctl(is_master, &pty, req, arg);
    }
    let periph_target = {
        let obj = entry.file.object.lock();
        match &*obj {
            FileObject::GpioChip => Some(PeriphIoctl::Gpio),
            FileObject::I2c { .. } => Some(PeriphIoctl::I2c),
            FileObject::Spi { .. } => Some(PeriphIoctl::Spi),
            _ => None,
        }
    };
    if let Some(target) = periph_target {
        return match target {
            PeriphIoctl::Gpio => handle_gpio_ioctl(req, arg),
            PeriphIoctl::I2c => handle_i2c_ioctl(&entry.file, req, arg),
            PeriphIoctl::Spi => handle_spi_ioctl(&entry.file, req, arg),
        };
    }
    match &*entry.file.object.lock() {
        FileObject::Console => handle_console_ioctl(req, arg),
        FileObject::Framebuffer { .. } => handle_fb_ioctl(req, arg),
        // KDSETMODE (0x4b3a) and KDSKBMODE (0x4b45) used by hatos-console / hatos-compositor on /dev/tty1.
        FileObject::Tty1 if req == 0x4b3a => {
            crate::drivers::recovery::set_mode(arg == 0);
            0
        }
        FileObject::Tty1 if req == 0x4b45 => 0,
        _ => -errno::ENOTTY,
    }
}

fn handle_gpio_ioctl(req: u64, arg: u64) -> i64 {
    match req {
        periph::GPIO_GET_CHIPINFO_IOCTL => {
            let mut info = periph::GpioChipInfo {
                name: [0; 32],
                label: [0; 32],
                lines: 54,
            };
            info.name[..9].copy_from_slice(b"gpiochip0");
            info.label[..16].copy_from_slice(b"pinctrl-bcm2835\0");
            uaccess::write_pod(arg, &info).map_or_else(|e| e, |()| 0)
        }
        periph::GPIO_GET_LINEINFO_IOCTL => {
            let Ok(mut line) = uaccess::read_pod::<periph::GpioLineInfo>(arg) else {
                return -errno::EFAULT;
            };
            if line.line_offset >= 54 {
                return -errno::EINVAL;
            }
            let fsel = crate::drivers::gpio::get_function(line.line_offset);
            line.flags = if fsel == 1 {
                periph::GPIOLINE_FLAG_IS_OUT
            } else {
                0
            };
            line.name = [0; 32];
            line.consumer = [0; 32];
            let label = alloc::format!("GPIO{}", line.line_offset);
            let n = label.len().min(31);
            line.name[..n].copy_from_slice(&label.as_bytes()[..n]);
            uaccess::write_pod(arg, &line).map_or_else(|e| e, |()| 0)
        }
        _ => -errno::ENOTTY,
    }
}

fn handle_i2c_ioctl(file: &vfs::OpenFile, req: u64, arg: u64) -> i64 {
    if req != periph::I2C_SLAVE && req != periph::I2C_SLAVE_FORCE {
        return -errno::ENOTTY;
    }
    let Ok(raw_addr) = u16::try_from(arg) else {
        return -errno::EINVAL;
    };
    if raw_addr > 0x7f {
        return -errno::EINVAL;
    }
    if let FileObject::I2c { addr } = &mut *file.object.lock() {
        *addr = raw_addr;
    }
    0
}

fn handle_spi_ioctl(file: &vfs::OpenFile, req: u64, arg: u64) -> i64 {
    let (cur_mode, cur_speed, cur_bits) = {
        let obj = file.object.lock();
        let FileObject::Spi {
            mode,
            speed_hz,
            bits,
        } = &*obj
        else {
            return -errno::EBADF;
        };
        (*mode, *speed_hz, *bits)
    };
    match req {
        periph::SPI_IOC_RD_MODE => {
            uaccess::copy_to_user(arg, &[cur_mode]).map_or_else(|e| e, |()| 0)
        }
        periph::SPI_IOC_WR_MODE => {
            let Ok(raw) = uaccess::read_user_bytes::<1>(arg) else {
                return -errno::EFAULT;
            };
            if (raw[0] & !0x03) != 0 {
                return -errno::EINVAL;
            }
            if let FileObject::Spi { mode, .. } = &mut *file.object.lock() {
                *mode = raw[0];
            }
            0
        }
        periph::SPI_IOC_RD_BITS_PER_WORD => {
            uaccess::copy_to_user(arg, &[cur_bits]).map_or_else(|e| e, |()| 0)
        }
        periph::SPI_IOC_WR_BITS_PER_WORD => {
            let Ok(raw) = uaccess::read_user_bytes::<1>(arg) else {
                return -errno::EFAULT;
            };
            if raw[0] != 0 && raw[0] != 8 {
                return -errno::EINVAL;
            }
            if let FileObject::Spi { bits, .. } = &mut *file.object.lock() {
                *bits = 8;
            }
            0
        }
        periph::SPI_IOC_RD_MAX_SPEED_HZ => {
            uaccess::copy_to_user(arg, &cur_speed.to_le_bytes()).map_or_else(|e| e, |()| 0)
        }
        periph::SPI_IOC_WR_MAX_SPEED_HZ => {
            let Ok(raw) = uaccess::read_user_bytes::<4>(arg) else {
                return -errno::EFAULT;
            };
            let hz = u32::from_le_bytes(raw);
            let next = if hz == 0 { 1_000_000 } else { hz };
            if let FileObject::Spi { speed_hz, .. } = &mut *file.object.lock() {
                *speed_hz = next;
            }
            0
        }
        periph::SPI_IOC_MESSAGE_1 => {
            let Ok(xfer) = uaccess::read_pod::<periph::SpiIocTransfer>(arg) else {
                return -errno::EFAULT;
            };
            if xfer.bits_per_word != 0 && xfer.bits_per_word != 8 {
                return -errno::EINVAL;
            }
            let len = usize::try_from(xfer.len).unwrap_or(usize::MAX);
            if len > 4096 {
                return -errno::EINVAL;
            }
            let tx = if xfer.tx_buf != 0 && len > 0 {
                let mut buf = vec![0u8; len];
                if let Err(err) = uaccess::copy_from_user(&mut buf, xfer.tx_buf) {
                    return err;
                }
                buf
            } else {
                vec![0u8; len]
            };
            let mut rx = vec![0u8; len];
            let speed = if xfer.speed_hz == 0 {
                cur_speed
            } else {
                xfer.speed_hz
            };
            match crate::drivers::spi::transfer(0, cur_mode, speed, &tx, &mut rx) {
                Ok(n) => {
                    if xfer.rx_buf != 0
                        && n > 0
                        && let Err(err) = uaccess::copy_to_user(xfer.rx_buf, &rx[..n])
                    {
                        return err;
                    }
                    i64::try_from(n).unwrap_or(i64::MAX)
                }
                Err(e) => e,
            }
        }
        _ => -errno::ENOTTY,
    }
}

fn handle_fb_ioctl(req: u64, arg: u64) -> i64 {
    const FBIOGET_VSCREENINFO: u64 = 0x4600;
    const FBIOGET_FSCREENINFO: u64 = 0x4602;
    let Some(info) = crate::drivers::fb::info() else {
        return -errno::ENOTTY;
    };
    match req {
        FBIOGET_VSCREENINFO => {
            let mut var = [0u8; 160];
            var[0..4].copy_from_slice(&info.width.to_le_bytes());
            var[4..8].copy_from_slice(&info.height.to_le_bytes());
            var[8..12].copy_from_slice(&info.width.to_le_bytes());
            var[12..16].copy_from_slice(&info.height.to_le_bytes());
            var[24..28].copy_from_slice(&info.bpp.to_le_bytes());
            // RGB565 bitfields: red 11..16, green 5..11, blue 0..5.
            var[36..40].copy_from_slice(&11u32.to_le_bytes());
            var[40..44].copy_from_slice(&5u32.to_le_bytes());
            var[48..52].copy_from_slice(&5u32.to_le_bytes());
            var[52..56].copy_from_slice(&6u32.to_le_bytes());
            var[60..64].copy_from_slice(&0u32.to_le_bytes());
            var[64..68].copy_from_slice(&5u32.to_le_bytes());
            uaccess::copy_to_user(arg, &var).map_or_else(|e| e, |()| 0)
        }
        FBIOGET_FSCREENINFO => {
            let mut fix = [0u8; 68];
            fix[0..9].copy_from_slice(b"hatos-fb0");
            fix[16..24].copy_from_slice(&info.phys_addr.to_le_bytes());
            let smem_len = u32::try_from(info.size).unwrap_or(u32::MAX);
            fix[24..28].copy_from_slice(&smem_len.to_le_bytes());
            fix[36..40].copy_from_slice(&2u32.to_le_bytes()); // FB_VISUAL_TRUECOLOR
            fix[44..48].copy_from_slice(&info.pitch.to_le_bytes());
            uaccess::copy_to_user(arg, &fix).map_or_else(|e| e, |()| 0)
        }
        _ => -errno::ENOTTY,
    }
}

fn handle_console_ioctl(req: u64, arg: u64) -> i64 {
    const TCGETS: u64 = 0x5401;
    const TCSETS: u64 = 0x5402;
    const TCSETSW: u64 = 0x5403;
    const TCSETSF: u64 = 0x5404;
    const TIOCGPGRP: u64 = 0x540f;
    const TIOCSPGRP: u64 = 0x5410;
    const TIOCGWINSZ: u64 = 0x5413;
    const TIOCSWINSZ: u64 = 0x5414;
    match req {
        TCGETS => uaccess::write_pod(arg, &Termios::default()).map_or_else(|e| e, |()| 0),
        TCSETS | TCSETSW | TCSETSF | TIOCSPGRP | TIOCSWINSZ => 0,
        TIOCGPGRP => {
            let pgid = sched::with_current(|t| t.pgid).unwrap_or(1);
            uaccess::copy_to_user(arg, &pgid.to_le_bytes()).map_or_else(|e| e, |()| 0)
        }
        TIOCGWINSZ => {
            let ws = WinSize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            uaccess::write_pod(arg, &ws).map_or_else(|e| e, |()| 0)
        }
        _ => -errno::ENOTTY,
    }
}

fn handle_pty_ioctl(
    is_master: bool,
    pty: &alloc::sync::Arc<crate::sync::IrqSpinLock<crate::ipc::PtyPair>>,
    req: u64,
    arg: u64,
) -> i64 {
    const TCGETS: u64 = 0x5401;
    const TCSETS: u64 = 0x5402;
    const TCSETSW: u64 = 0x5403;
    const TCSETSF: u64 = 0x5404;
    const TIOCSCTTY: u64 = 0x540e;
    const TIOCGPGRP: u64 = 0x540f;
    const TIOCSPGRP: u64 = 0x5410;
    const TIOCGWINSZ: u64 = 0x5413;
    const TIOCSWINSZ: u64 = 0x5414;
    const FIONREAD: u64 = 0x541b;
    const TIOCGPTN: u64 = 0x8004_5430;
    const TIOCSPTLCK: u64 = 0x4004_5431;

    match req {
        TIOCGPTN => {
            let idx = pty.lock().index;
            uaccess::copy_to_user(arg, &idx.to_le_bytes()).map_or_else(|e| e, |()| 0)
        }
        TIOCSPTLCK => {
            let Ok(raw) = uaccess::read_user_bytes::<4>(arg) else {
                return -errno::EFAULT;
            };
            pty.lock().locked = i32::from_le_bytes(raw) != 0;
            0
        }
        TIOCSCTTY => {
            let idx = {
                let mut g = pty.lock();
                if g.fg_pgrp == 0 {
                    g.fg_pgrp = sched::with_current(|t| t.pgid).unwrap_or(0);
                }
                g.index
            };
            sched::set_ctty(idx);
            0
        }
        TCGETS => {
            let t = pty.lock().termios;
            uaccess::write_pod(arg, &t).map_or_else(|e| e, |()| 0)
        }
        TCSETS | TCSETSW | TCSETSF => {
            let Ok(t) = uaccess::read_pod::<Termios>(arg) else {
                return -errno::EFAULT;
            };
            pty.lock().termios = t;
            0
        }
        TIOCGWINSZ => {
            let ws = pty.lock().winsize;
            uaccess::write_pod(arg, &ws).map_or_else(|e| e, |()| 0)
        }
        TIOCSWINSZ => {
            let Ok(ws) = uaccess::read_pod::<WinSize>(arg) else {
                return -errno::EFAULT;
            };
            pty.lock().winsize = ws;
            0
        }
        TIOCGPGRP => {
            let mut pgid = pty.lock().fg_pgrp;
            if pgid == 0 {
                pgid = sched::with_current(|t| t.pgid).unwrap_or(0);
            }
            uaccess::copy_to_user(arg, &pgid.to_le_bytes()).map_or_else(|e| e, |()| 0)
        }
        TIOCSPGRP => {
            let Ok(raw) = uaccess::read_user_bytes::<4>(arg) else {
                return -errno::EFAULT;
            };
            pty.lock().fg_pgrp = u32::from_le_bytes(raw);
            0
        }
        FIONREAD => {
            let g = pty.lock();
            let avail = if is_master {
                g.slave_to_master.len()
            } else {
                g.master_to_slave.len()
            };
            let val = i32::try_from(avail).unwrap_or(i32::MAX);
            uaccess::copy_to_user(arg, &val.to_le_bytes()).map_or_else(|e| e, |()| 0)
        }
        _ => -errno::ENOTTY,
    }
}

fn read_ifname(arg: u64) -> Result<String, i64> {
    let raw = uaccess::read_user_bytes::<16>(arg)?;
    let nul = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    core::str::from_utf8(&raw[..nul])
        .map(String::from)
        .map_err(|_| -errno::EINVAL)
}

fn handle_net_ioctl(req: u64, arg: u64) -> i64 {
    const SIOCADDRT: u64 = 0x890b;
    const SIOCGIFFLAGS: u64 = 0x8913;
    const SIOCSIFFLAGS: u64 = 0x8914;
    const SIOCSIFADDR: u64 = 0x8916;
    const SIOCSIFNETMASK: u64 = 0x891c;
    const SIOCGIFINDEX: u64 = 0x8933;

    match req {
        SIOCGIFFLAGS => {
            let Ok(name) = read_ifname(arg) else {
                return -errno::EFAULT;
            };
            let flags: i16 = if name == "lo" {
                0x0049 // IFF_UP | IFF_LOOPBACK | IFF_RUNNING
            } else if name == "eth0" && crate::net::has_eth0() {
                0x0043 // IFF_UP | IFF_BROADCAST | IFF_RUNNING
            } else {
                return -errno::ENOENT;
            };
            uaccess::copy_to_user(arg + 16, &flags.to_le_bytes()).map_or_else(|e| e, |()| 0)
        }
        SIOCSIFFLAGS => {
            let Ok(name) = read_ifname(arg) else {
                return -errno::EFAULT;
            };
            if name == "lo" || (name == "eth0" && crate::net::has_eth0()) {
                0
            } else {
                -errno::ENOENT
            }
        }
        SIOCGIFINDEX => {
            let Ok(name) = read_ifname(arg) else {
                return -errno::EFAULT;
            };
            let idx: i32 = if name == "lo" {
                1
            } else if name == "eth0" && crate::net::has_eth0() {
                2
            } else {
                return -errno::ENOENT;
            };
            uaccess::copy_to_user(arg + 16, &idx.to_le_bytes()).map_or_else(|e| e, |()| 0)
        }
        SIOCSIFADDR => {
            let Ok(name) = read_ifname(arg) else {
                return -errno::EFAULT;
            };
            let Ok(ip) = uaccess::read_user_bytes::<4>(arg + 20) else {
                return -errno::EFAULT;
            };
            crate::net::ioctl_set_ipv4(&name, ip)
        }
        SIOCSIFNETMASK => {
            let Ok(name) = read_ifname(arg) else {
                return -errno::EFAULT;
            };
            let Ok(mask) = uaccess::read_user_bytes::<4>(arg + 20) else {
                return -errno::EFAULT;
            };
            crate::net::ioctl_set_netmask(&name, mask)
        }
        SIOCADDRT => {
            let Ok(gw) = uaccess::read_user_bytes::<4>(arg + 28) else {
                return -errno::EFAULT;
            };
            let dev_ptr = uaccess::read_user_bytes::<8>(arg + 96).map_or(0, u64::from_le_bytes);
            let ifname = if dev_ptr != 0 {
                read_ifname(dev_ptr).unwrap_or_else(|_| String::from("eth0"))
            } else {
                String::from("eth0")
            };
            crate::net::ioctl_set_gateway(&ifname, gw)
        }
        _ => -errno::ENOTTY,
    }
}

fn open_file_at_fd(fd: u64) -> Result<alloc::sync::Arc<vfs::OpenFile>, i64> {
    let fd = i32::try_from(fd).map_err(|_| -errno::EBADF)?;
    let table = sched::current_fds().ok_or(-errno::EBADF)?;
    let entry = table.lock().get(fd).ok_or(-errno::EBADF)?;
    Ok(entry.file)
}

pub fn sys_fsync(fd: u64) -> i64 {
    open_file_at_fd(fd)
        .and_then(|file| vfs::sync_file(&file))
        .map_or_else(|error| error, |()| 0)
}

fn utimensat(dirfd: u64, path: u64, times: u64, flags: u64) -> Result<(), i64> {
    use kernel_core::abi::Timespec;

    const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
    const UTIME_NOW: i64 = (1 << 30) - 1;
    const UTIME_OMIT: i64 = (1 << 30) - 2;
    if flags & !AT_SYMLINK_NOFOLLOW != 0 || (path == 0 && flags != 0) {
        return Err(-errno::EINVAL);
    }
    let clock = crate::drivers::timer::realtime_ns();
    let now = Timespec {
        tv_sec: i64::try_from(clock / 1_000_000_000).map_err(|_| -errno::EOVERFLOW)?,
        tv_nsec: i64::try_from(clock % 1_000_000_000).map_err(|_| -errno::EOVERFLOW)?,
    };
    let mut stamps = [Some(now), Some(now)];
    let mut current = true;
    if times != 0 {
        let raw = uaccess::read_user_bytes::<32>(times)?;
        for (stamp, bytes) in stamps.iter_mut().zip(raw.as_chunks::<16>().0) {
            let secs = i64::from_le_bytes(bytes[..8].try_into().map_err(|_| -errno::EFAULT)?);
            let nsecs = i64::from_le_bytes(bytes[8..].try_into().map_err(|_| -errno::EFAULT)?);
            match nsecs {
                UTIME_NOW => *stamp = Some(now),
                UTIME_OMIT => {
                    *stamp = None;
                    current = false;
                }
                0..=999_999_999 => {
                    *stamp = Some(Timespec {
                        tv_sec: secs,
                        tv_nsec: nsecs,
                    });
                    current = false;
                }
                _ => return Err(-errno::EINVAL),
            }
        }
    }
    if stamps.iter().all(Option::is_none) {
        return Ok(());
    }
    if path == 0 {
        let file = open_file_at_fd(dirfd)?;
        vfs::set_times_fd(&file, stamps, current)
    } else {
        let path = resolve_user_path(dirfd, path)?;
        vfs::set_times_path(&path, flags & AT_SYMLINK_NOFOLLOW == 0, stamps, current)
    }
}

pub fn sys_utimensat(dirfd: u64, path: u64, times: u64, flags: u64) -> i64 {
    utimensat(dirfd, path, times, flags).map_or_else(|error| error, |()| 0)
}

fn swap_minor(path_va: u64) -> Result<u8, i64> {
    use kernel_core::{
        abi::file_mode,
        procfs::{MMC_MAJOR, MMC_NAMES, makedev},
    };
    mount_permission()?;
    let path = current_path(uaccess::read_cstr(path_va, 4096)?);
    let stat = vfs::stat_path(&path)?;
    match stat.st_mode & file_mode::S_IFMT {
        file_mode::S_IFREG => return Err(-errno::EINVAL),
        file_mode::S_IFBLK => (),
        _ => return Err(-errno::ENOTBLK),
    }
    (1..MMC_NAMES.len())
        .filter_map(|minor| u8::try_from(minor).ok())
        .find(|&minor| stat.st_rdev == makedev(MMC_MAJOR, u32::from(minor)))
        .ok_or(-errno::EINVAL)
}

pub fn sys_swapon(path_va: u64, flags: u64) -> i64 {
    swap_minor(path_va)
        .and_then(|minor| crate::mm::swap::activate(minor, flags))
        .map_or_else(|error| error, |()| 0)
}

pub fn sys_swapoff(path_va: u64) -> i64 {
    swap_minor(path_va)
        .and_then(crate::mm::swap::deactivate)
        .map_or_else(|error| error, |()| 0)
}
