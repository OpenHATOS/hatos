//! IPC and networking system calls (`pipe2`, `AF_UNIX`, `AF_INET`, `ppoll`, `pselect6`).

use crate::{
    arch::uaccess,
    drivers,
    ipc::{EpollInstance, EventFd, Pipe, UnixSocket},
    net::InetSocket,
    sched,
    sync::{IrqSpinLock, SpinLock},
    vfs::{self, FdTable, FileObject, OpenFile},
};
use alloc::{string::String, sync::Arc, vec, vec::Vec};
use kernel_core::{
    abi::{
        CMsgHdr, EpollEvent, IoVec, MsgHdr, Timespec, UCred, epoll, errno, eventfd, open_flags,
        poll, rlimit, sock,
    },
    select::{
        FD_SET_WORDS, PselectSigmaskArg, SelectSets, SelectTimeout, decode_fd_set, encode_fd_set,
        evaluate_sets, fd_set_bytes, parse_timeout, remaining_timeout, validate_nfds,
        validate_open_fds, validate_sigmask_arg,
    },
    vfs::normalize_path,
};

enum AnySocket {
    Unix(Arc<IrqSpinLock<UnixSocket>>),
    Inet(Arc<SpinLock<InetSocket>>),
}

fn read_sockaddr_un(addr_va: u64, addrlen: u64) -> Result<String, i64> {
    let len = usize::try_from(addrlen).unwrap_or(0);
    if len <= 2 || len > 110 {
        return Err(-errno::EINVAL);
    }
    let mut buf = vec![0u8; len];
    uaccess::copy_from_user(&mut buf, addr_va)?;
    let family = u16::from_le_bytes([buf[0], buf[1]]);
    if u64::from(family) != sock::AF_UNIX {
        return Err(-errno::EAFNOSUPPORT);
    }
    let path_bytes = &buf[2..];
    let nul = path_bytes
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(path_bytes.len());
    let text = core::str::from_utf8(&path_bytes[..nul]).map_err(|_| -errno::EINVAL)?;
    if text.is_empty() {
        return Err(-errno::EINVAL);
    }
    let directory = if text.starts_with('/') {
        String::from("/")
    } else {
        sched::with_current(|task| task.cwd.clone())
            .flatten()
            .as_ref()
            .map_or_else(|| Ok(String::from("/")), vfs::path_of)?
    };
    Ok(normalize_path(&directory, text))
}

fn write_sockaddr_un(addr_va: u64, addrlen_va: u64, path: Option<&str>) -> Result<(), i64> {
    if addr_va == 0 || addrlen_va == 0 {
        return Ok(());
    }
    let cap_bytes = uaccess::read_user_bytes::<4>(addrlen_va)?;
    let cap = u32::from_le_bytes(cap_bytes) as usize;
    let mut out = vec![0u8; 2];
    out[0..2].copy_from_slice(&1u16.to_le_bytes()); // AF_UNIX
    if let Some(p) = path {
        out.extend_from_slice(p.as_bytes());
        out.push(0);
    }
    let copy_len = out.len().min(cap);
    uaccess::copy_to_user(addr_va, &out[..copy_len])?;
    let actual_len = u32::try_from(out.len()).unwrap_or(u32::MAX);
    uaccess::copy_to_user(addrlen_va, &actual_len.to_le_bytes())
}

fn read_sockaddr_in(addr_va: u64, addrlen: u64) -> Result<([u8; 4], u16), i64> {
    if addrlen < 16 {
        return Err(-errno::EINVAL);
    }
    let raw = uaccess::read_user_bytes::<16>(addr_va)?;
    let family = u16::from_le_bytes([raw[0], raw[1]]);
    if u64::from(family) != sock::AF_INET {
        return Err(-errno::EAFNOSUPPORT);
    }
    let port = u16::from_be_bytes([raw[2], raw[3]]);
    let ip = [raw[4], raw[5], raw[6], raw[7]];
    Ok((ip, port))
}

fn sockaddr_in_bytes(ip: [u8; 4], port: u16) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[0..2].copy_from_slice(&2u16.to_le_bytes()); // AF_INET
    out[2..4].copy_from_slice(&port.to_be_bytes());
    out[4..8].copy_from_slice(&ip);
    out
}

fn write_sockaddr_in(addr_va: u64, addrlen_va: u64, ip: [u8; 4], port: u16) -> Result<(), i64> {
    if addr_va == 0 || addrlen_va == 0 {
        return Ok(());
    }
    let cap = u32::from_le_bytes(uaccess::read_user_bytes::<4>(addrlen_va)?) as usize;
    let out = sockaddr_in_bytes(ip, port);
    let copy_len = out.len().min(cap);
    uaccess::copy_to_user(addr_va, &out[..copy_len])?;
    uaccess::copy_to_user(addrlen_va, &16u32.to_le_bytes())
}

fn get_socket(fd: u64) -> Result<(Arc<OpenFile>, AnySocket), i64> {
    let fd_i32 = i32::try_from(fd).map_err(|_| -errno::EBADF)?;
    let fds = sched::current_fds().ok_or(-errno::EBADF)?;
    let entry = fds.lock().get(fd_i32).ok_or(-errno::EBADF)?;
    let sock = match &*entry.file.object.lock() {
        FileObject::UnixSocket(s) => AnySocket::Unix(s.clone()),
        FileObject::InetSocket(s) => AnySocket::Inet(s.clone()),
        _ => return Err(-errno::ENOTSOCK),
    };
    Ok((entry.file, sock))
}

fn alloc_fd(
    fds: &Arc<IrqSpinLock<FdTable>>,
    file: Arc<OpenFile>,
    cloexec: bool,
) -> Result<i32, i64> {
    let nofile = sched::current_rlimit(rlimit::RLIMIT_NOFILE).rlim_cur;
    fds.lock()
        .try_insert_from(0, nofile, file, cloexec)
        .ok_or(-errno::EMFILE)
}

fn alloc_fd_pair(
    fds: &Arc<IrqSpinLock<FdTable>>,
    fa: Arc<OpenFile>,
    fb: Arc<OpenFile>,
    cloexec: bool,
) -> Result<(i32, i32), i64> {
    let nofile = sched::current_rlimit(rlimit::RLIMIT_NOFILE).rlim_cur;
    let mut table = fds.lock();
    let fd0 = table
        .try_insert_from(0, nofile, fa, cloexec)
        .ok_or(-errno::EMFILE)?;
    if let Some(fd1) = table.try_insert_from(0, nofile, fb, cloexec) {
        Ok((fd0, fd1))
    } else {
        let _ = table.close(fd0);
        Err(-errno::EMFILE)
    }
}

pub fn sys_pipe2(fds_va: u64, flags: u64) -> i64 {
    let pipe = Pipe::new();
    let cloexec = (flags & u64::from(open_flags::O_CLOEXEC)) != 0;
    let status = if (flags & u64::from(open_flags::O_NONBLOCK)) != 0 {
        open_flags::O_NONBLOCK
    } else {
        0
    };
    let read_file = OpenFile::new(FileObject::PipeRead(pipe.clone()), status);
    let write_file = OpenFile::new(FileObject::PipeWrite(pipe), status);
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let (rfd, wfd) = match alloc_fd_pair(&fds, read_file, write_file, cloexec) {
        Ok(pair) => pair,
        Err(e) => return e,
    };
    let mut pair = [0u8; 8];
    pair[0..4].copy_from_slice(&rfd.to_le_bytes());
    pair[4..8].copy_from_slice(&wfd.to_le_bytes());
    if let Err(err) = uaccess::copy_to_user(fds_va, &pair) {
        let mut table = fds.lock();
        let _ = table.close(rfd);
        let _ = table.close(wfd);
        return err;
    }
    0
}

pub fn sys_socket(domain: u64, raw_type: u64) -> i64 {
    let kind = raw_type & 0xff;
    if kind != sock::SOCK_STREAM && kind != sock::SOCK_DGRAM && kind != sock::SOCK_SEQPACKET {
        return -errno::EINVAL;
    }
    if domain == sock::AF_INET && kind == sock::SOCK_SEQPACKET {
        return -errno::EOPNOTSUPP;
    }
    let cloexec = (raw_type & sock::SOCK_CLOEXEC) != 0;
    let status = if (raw_type & sock::SOCK_NONBLOCK) != 0 {
        open_flags::O_NONBLOCK
    } else {
        0
    };
    let obj = match domain {
        sock::AF_UNIX => FileObject::UnixSocket(Arc::new(IrqSpinLock::new(UnixSocket::new(kind)))),
        sock::AF_INET => match InetSocket::new(kind) {
            Ok(inet) => FileObject::InetSocket(Arc::new(SpinLock::new(inet))),
            Err(err) => return err,
        },
        _ => return -errno::EAFNOSUPPORT,
    };
    let file = OpenFile::new(obj, status);
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    alloc_fd(&fds, file, cloexec).map_or_else(|e| e, i64::from)
}

pub fn sys_socketpair(domain: u64, raw_type: u64, sv_va: u64) -> i64 {
    if domain != sock::AF_UNIX {
        return -errno::EAFNOSUPPORT;
    }
    let kind = raw_type & 0xff;
    if kind != sock::SOCK_STREAM && kind != sock::SOCK_DGRAM && kind != sock::SOCK_SEQPACKET {
        return -errno::EINVAL;
    }
    let cloexec = (raw_type & sock::SOCK_CLOEXEC) != 0;
    let status = if (raw_type & sock::SOCK_NONBLOCK) != 0 {
        open_flags::O_NONBLOCK
    } else {
        0
    };
    let (a, b) = UnixSocket::pair(kind);
    let fa = OpenFile::new(
        FileObject::UnixSocket(Arc::new(IrqSpinLock::new(a))),
        status,
    );
    let fb = OpenFile::new(
        FileObject::UnixSocket(Arc::new(IrqSpinLock::new(b))),
        status,
    );
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let (fd0, fd1) = match alloc_fd_pair(&fds, fa, fb, cloexec) {
        Ok(pair) => pair,
        Err(e) => return e,
    };
    let mut pair = [0u8; 8];
    pair[0..4].copy_from_slice(&fd0.to_le_bytes());
    pair[4..8].copy_from_slice(&fd1.to_le_bytes());
    uaccess::copy_to_user(sv_va, &pair).map_or_else(|e| e, |()| 0)
}

pub fn sys_bind(fd: u64, addr_va: u64, addrlen: u64) -> i64 {
    let (_, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match sock {
        AnySocket::Unix(u) => {
            let path = match read_sockaddr_un(addr_va, addrlen) {
                Ok(p) => p,
                Err(e) => return e,
            };
            if let Err(err) = vfs::create_socket_node(&path) {
                return err;
            }
            if let Err(err) = u.lock().bind(&path) {
                let _ = vfs::unlink_path(&vfs::PathRequest::absolute(&path), false);
                return err;
            }
            0
        }
        AnySocket::Inet(inet) => {
            let (ip, port) = match read_sockaddr_in(addr_va, addrlen) {
                Ok(v) => v,
                Err(e) => return e,
            };
            inet.lock().bind(ip, port).map_or_else(|e| e, |()| 0)
        }
    }
}

pub fn sys_listen(fd: u64) -> i64 {
    let (_, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match sock {
        AnySocket::Unix(_) => 0,
        AnySocket::Inet(inet) => inet.lock().listen().map_or_else(|e| e, |()| 0),
    }
}

pub fn sys_connect(fd: u64, addr_va: u64, addrlen: u64) -> i64 {
    let (file, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match sock {
        AnySocket::Unix(u) => {
            let path = match read_sockaddr_un(addr_va, addrlen) {
                Ok(p) => p,
                Err(e) => return e,
            };
            u.lock().connect(&path).map_or_else(|e| e, |()| 0)
        }
        AnySocket::Inet(inet) => {
            let (ip, port) = match read_sockaddr_in(addr_va, addrlen) {
                Ok(v) => v,
                Err(e) => return e,
            };
            let connected = match inet.lock().connect_start(ip, port) {
                Ok(done) => done,
                Err(e) => return e,
            };
            if connected {
                return 0;
            }
            if file.is_nonblocking() {
                return -errno::EINPROGRESS;
            }
            let deadline = drivers::timer::uptime_ns().saturating_add(10_000_000_000);
            loop {
                sched::check_pending_signals();
                match inet.lock().check_connected() {
                    Ok(true) => return 0,
                    Ok(false) => {
                        if drivers::timer::uptime_ns() >= deadline {
                            return -errno::ETIMEDOUT;
                        }
                        sched::sleep_ns(2_000_000);
                    }
                    Err(e) => return e,
                }
            }
        }
    }
}

pub fn sys_accept4(fd: u64, addr_va: u64, addrlen_va: u64, flags: u64) -> i64 {
    let (file, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let cloexec = (flags & sock::SOCK_CLOEXEC) != 0;
    let status = if (flags & sock::SOCK_NONBLOCK) != 0 {
        open_flags::O_NONBLOCK
    } else {
        0
    };
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };

    match sock {
        AnySocket::Unix(u) => {
            let peer = loop {
                sched::check_pending_signals();
                match u.lock().try_accept() {
                    Ok(s) => break s,
                    Err(e) if e == -errno::EAGAIN => {
                        file.bump_io_seq();
                        if file.is_nonblocking() {
                            return e;
                        }
                        sched::sleep_ns(2_000_000);
                    }
                    Err(e) => return e,
                }
            };
            if let Err(err) = write_sockaddr_un(addr_va, addrlen_va, None) {
                return err;
            }
            let peer_file = OpenFile::new(
                FileObject::UnixSocket(Arc::new(IrqSpinLock::new(peer))),
                status,
            );
            alloc_fd(&fds, peer_file, cloexec).map_or_else(|e| e, i64::from)
        }
        AnySocket::Inet(inet) => {
            let (peer, peer_ip, peer_port) = loop {
                sched::check_pending_signals();
                match inet.lock().try_accept() {
                    Ok(v) => break v,
                    Err(e) if e == -errno::EAGAIN => {
                        file.bump_io_seq();
                        if file.is_nonblocking() {
                            return e;
                        }
                        sched::sleep_ns(2_000_000);
                    }
                    Err(e) => return e,
                }
            };
            if let Err(err) = write_sockaddr_in(addr_va, addrlen_va, peer_ip, peer_port) {
                return err;
            }
            let peer_file = OpenFile::new(
                FileObject::InetSocket(Arc::new(SpinLock::new(peer))),
                status,
            );
            alloc_fd(&fds, peer_file, cloexec).map_or_else(|e| e, i64::from)
        }
    }
}

pub fn sys_sendto(fd: u64, buf_va: u64, len: u64, flags: u64, addr_va: u64, addrlen: u64) -> i64 {
    let (file, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let count = usize::try_from(len).unwrap_or(0).min(64 * 1024);
    let mut kbuf = vec![0u8; count];
    if let Err(err) = uaccess::copy_from_user(&mut kbuf, buf_va) {
        return err;
    }
    let dontwait = (flags & sock::MSG_DONTWAIT) != 0;

    match sock {
        AnySocket::Unix(u) => {
            let dest = if addr_va != 0 && addrlen > 0 {
                match read_sockaddr_un(addr_va, addrlen) {
                    Ok(p) => Some(p),
                    Err(e) => return e,
                }
            } else {
                None
            };
            loop {
                sched::check_pending_signals();
                let result = u.lock().send(&kbuf, dest.as_deref());
                match file.record_write_result(kbuf.len(), result) {
                    Ok(n) => return i64::try_from(n).unwrap_or(i64::MAX),
                    Err(e) if e == -errno::EAGAIN && !file.is_nonblocking() && !dontwait => {
                        sched::sleep_ns(2_000_000);
                    }
                    Err(e) => return e,
                }
            }
        }
        AnySocket::Inet(inet) => {
            let dest = if addr_va != 0 && addrlen >= 16 {
                match read_sockaddr_in(addr_va, addrlen) {
                    Ok(v) => Some(v),
                    Err(e) => return e,
                }
            } else {
                None
            };
            let deadline = inet
                .lock()
                .snd_timeout_ns
                .map(|ns| drivers::timer::uptime_ns().saturating_add(ns));
            loop {
                sched::check_pending_signals();
                let (result, more) = {
                    let mut s = inet.lock();
                    let r = s.try_send(&kbuf, dest);
                    let more = r.is_ok() && (s.poll_events(poll::POLLOUT) & poll::POLLOUT) != 0;
                    (r, more)
                };
                if more {
                    file.bump_io_seq();
                }
                match file.record_write_result(kbuf.len(), result) {
                    Ok(n) => return i64::try_from(n).unwrap_or(i64::MAX),
                    Err(e) if e == -errno::EAGAIN && !file.is_nonblocking() && !dontwait => {
                        if let Some(end) = deadline
                            && drivers::timer::uptime_ns() >= end
                        {
                            return -errno::EAGAIN;
                        }
                        sched::sleep_ns(2_000_000);
                    }
                    Err(e) => return e,
                }
            }
        }
    }
}

pub fn sys_recvfrom(
    fd: u64,
    buf_va: u64,
    len: u64,
    flags: u64,
    addr_va: u64,
    addrlen_va: u64,
) -> i64 {
    let (file, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let count = usize::try_from(len).unwrap_or(0).min(64 * 1024);
    let mut kbuf = vec![0u8; count];
    let dontwait = (flags & 0x40) != 0; // MSG_DONTWAIT

    match sock {
        AnySocket::Unix(u) => {
            let deadline = u
                .lock()
                .rcv_timeout_ns
                .map(|ns| drivers::timer::uptime_ns().saturating_add(ns));
            loop {
                sched::check_pending_signals();
                match u.lock().try_recv(&mut kbuf) {
                    Ok((n, sender)) => {
                        if n < kbuf.len() {
                            file.bump_io_seq();
                        }
                        if let Err(err) = uaccess::copy_to_user(buf_va, &kbuf[..n]) {
                            return err;
                        }
                        if let Err(err) = write_sockaddr_un(addr_va, addrlen_va, sender.as_deref())
                        {
                            return err;
                        }
                        return i64::try_from(n).unwrap_or(i64::MAX);
                    }
                    Err(e) if e == -errno::EAGAIN => {
                        file.bump_io_seq();
                        if file.is_nonblocking() || dontwait {
                            return -errno::EAGAIN;
                        }
                        if let Some(end) = deadline
                            && drivers::timer::uptime_ns() >= end
                        {
                            return -errno::EAGAIN;
                        }
                        sched::sleep_ns(2_000_000);
                    }
                    Err(e) => return e,
                }
            }
        }
        AnySocket::Inet(inet) => {
            let deadline = inet
                .lock()
                .rcv_timeout_ns
                .map(|ns| drivers::timer::uptime_ns().saturating_add(ns));
            loop {
                sched::check_pending_signals();
                match inet.lock().try_recv(&mut kbuf) {
                    Ok((n, peer)) => {
                        if n < kbuf.len() {
                            file.bump_io_seq();
                        }
                        if let Err(err) = uaccess::copy_to_user(buf_va, &kbuf[..n]) {
                            return err;
                        }
                        if let Some((ip, port)) = peer
                            && let Err(err) = write_sockaddr_in(addr_va, addrlen_va, ip, port)
                        {
                            return err;
                        }
                        return i64::try_from(n).unwrap_or(i64::MAX);
                    }
                    Err(e) if e == -errno::EAGAIN => {
                        file.bump_io_seq();
                        if file.is_nonblocking() || dontwait {
                            return -errno::EAGAIN;
                        }
                        if let Some(end) = deadline
                            && drivers::timer::uptime_ns() >= end
                        {
                            return -errno::EAGAIN;
                        }
                        sched::sleep_ns(2_000_000);
                    }
                    Err(e) => return e,
                }
            }
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "sendmsg combines iovec gather, SCM_RIGHTS control-message lookup, and blocking retry"
)]
pub fn sys_sendmsg(fd: u64, msg_va: u64, flags: u64) -> i64 {
    let (file, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let Ok(msg) = uaccess::read_pod::<MsgHdr>(msg_va) else {
        return -errno::EFAULT;
    };
    let iov_count = usize::try_from(msg.msg_iovlen).unwrap_or(0).min(64);
    let mut kbuf = Vec::new();
    for idx in 0..iov_count {
        let entry_va = msg
            .msg_iov
            .saturating_add((idx * core::mem::size_of::<IoVec>()) as u64);
        let Ok(iov) = uaccess::read_pod::<IoVec>(entry_va) else {
            return -errno::EFAULT;
        };
        let len = usize::try_from(iov.len)
            .unwrap_or(0)
            .min((64 * 1024usize).saturating_sub(kbuf.len()));
        if len == 0 {
            continue;
        }
        let start = kbuf.len();
        kbuf.resize(start + len, 0);
        if let Err(err) = uaccess::copy_from_user(&mut kbuf[start..], iov.base) {
            return err;
        }
    }

    let mut passed_fds = Vec::new();
    if msg.msg_control != 0 && msg.msg_controllen >= 16 {
        let ctrl_len = usize::try_from(msg.msg_controllen).unwrap_or(0).min(4096);
        let mut ctrl = vec![0u8; ctrl_len];
        if let Err(err) = uaccess::copy_from_user(&mut ctrl, msg.msg_control) {
            return err;
        }
        let Some(fds) = sched::current_fds() else {
            return -errno::EBADF;
        };
        let mut off = 0usize;
        while ctrl.len().saturating_sub(off) >= 16 {
            let cmsg_len = usize::try_from(u64::from_le_bytes(
                ctrl[off..off + 8].try_into().unwrap_or_default(),
            ))
            .unwrap_or(0);
            let cmsg_level =
                i32::from_le_bytes(ctrl[off + 8..off + 12].try_into().unwrap_or_default());
            let cmsg_type =
                i32::from_le_bytes(ctrl[off + 12..off + 16].try_into().unwrap_or_default());
            if cmsg_len < 16 || cmsg_len > ctrl.len() - off {
                break;
            }
            if cmsg_level == 1 && cmsg_type == sock::SCM_RIGHTS {
                let table = fds.lock();
                for &chunk in ctrl[off + 16..off + cmsg_len].as_chunks::<4>().0 {
                    let raw_fd = i32::from_le_bytes(chunk);
                    let Some(entry) = table.get(raw_fd) else {
                        return -errno::EBADF;
                    };
                    passed_fds.push(entry.file);
                }
            }
            let Some(step) = cmsg_len.checked_next_multiple_of(8) else {
                break;
            };
            off = off.saturating_add(step);
        }
    }

    let dontwait = (flags & sock::MSG_DONTWAIT) != 0;
    match sock {
        AnySocket::Unix(u) => {
            if !passed_fds.is_empty() {
                let self_conn = match &u.lock().role {
                    crate::ipc::UnixRole::StreamConn { conn, .. } => Some(conn.clone()),
                    _ => None,
                };
                for f in &passed_fds {
                    let other_sock = match &*f.object.lock() {
                        FileObject::UnixSocket(other) => Some(other.clone()),
                        _ => None,
                    };
                    if let Some(other) = other_sock {
                        if Arc::ptr_eq(&u, &other) {
                            return -errno::ELOOP;
                        }
                        if let Some(ref sc) = self_conn
                            && let crate::ipc::UnixRole::StreamConn {
                                conn: other_conn, ..
                            } = &other.lock().role
                            && Arc::ptr_eq(sc, other_conn)
                        {
                            return -errno::ELOOP;
                        }
                    }
                }
            }
            let dest = if msg.msg_name != 0 && msg.msg_namelen > 0 {
                match read_sockaddr_un(msg.msg_name, u64::from(msg.msg_namelen)) {
                    Ok(p) => Some(p),
                    Err(e) => return e,
                }
            } else {
                None
            };
            loop {
                sched::check_pending_signals();
                let result = u.lock().send_with_fds(&kbuf, dest.as_deref(), &passed_fds);
                match file.record_write_result(kbuf.len(), result) {
                    Ok(n) => return i64::try_from(n).unwrap_or(i64::MAX),
                    Err(e) if e == -errno::EAGAIN && !file.is_nonblocking() && !dontwait => {
                        if sched::has_deliverable_signal() {
                            return -errno::EINTR;
                        }
                        sched::sleep_ns(2_000_000);
                    }
                    Err(e) => return e,
                }
            }
        }
        AnySocket::Inet(inet) => {
            let dest = if msg.msg_name != 0 && msg.msg_namelen >= 16 {
                match read_sockaddr_in(msg.msg_name, u64::from(msg.msg_namelen)) {
                    Ok(v) => Some(v),
                    Err(e) => return e,
                }
            } else {
                None
            };
            let deadline = inet
                .lock()
                .snd_timeout_ns
                .map(|ns| drivers::timer::uptime_ns().saturating_add(ns));
            loop {
                sched::check_pending_signals();
                let (result, more) = {
                    let mut s = inet.lock();
                    let r = s.try_send(&kbuf, dest);
                    let more = r.is_ok() && (s.poll_events(poll::POLLOUT) & poll::POLLOUT) != 0;
                    (r, more)
                };
                if more {
                    file.bump_io_seq();
                }
                match file.record_write_result(kbuf.len(), result) {
                    Ok(n) => return i64::try_from(n).unwrap_or(i64::MAX),
                    Err(e) if e == -errno::EAGAIN && !file.is_nonblocking() && !dontwait => {
                        if let Some(end) = deadline
                            && drivers::timer::uptime_ns() >= end
                        {
                            return -errno::EAGAIN;
                        }
                        sched::sleep_ns(2_000_000);
                    }
                    Err(e) => return e,
                }
            }
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "recvmsg combines iovec scatter, SCM_RIGHTS control-message installation, and blocking retry"
)]
pub fn sys_recvmsg(fd: u64, msg_va: u64, flags: u64) -> i64 {
    let (file, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let Ok(mut msg) = uaccess::read_pod::<MsgHdr>(msg_va) else {
        return -errno::EFAULT;
    };
    let iov_count = usize::try_from(msg.msg_iovlen).unwrap_or(0).min(64);
    let mut iovs = Vec::with_capacity(iov_count);
    let mut total_cap = 0usize;
    for idx in 0..iov_count {
        let entry_va = msg
            .msg_iov
            .saturating_add((idx * core::mem::size_of::<IoVec>()) as u64);
        let Ok(iov) = uaccess::read_pod::<IoVec>(entry_va) else {
            return -errno::EFAULT;
        };
        total_cap = total_cap
            .saturating_add(usize::try_from(iov.len).unwrap_or(0))
            .min(64 * 1024);
        iovs.push(iov);
    }

    let mut kbuf = vec![0u8; total_cap];
    let dontwait = (flags & sock::MSG_DONTWAIT) != 0;
    let cmsg_cloexec = (flags & sock::MSG_CMSG_CLOEXEC) != 0;
    let max_fds = if msg.msg_control != 0 && msg.msg_controllen >= 16 {
        usize::try_from((msg.msg_controllen - 16) / 4)
            .unwrap_or(0)
            .min(64)
    } else {
        0
    };

    msg.msg_flags = 0;
    let (n, rx_fds, peer) = match sock {
        AnySocket::Unix(u) => {
            let deadline = u
                .lock()
                .rcv_timeout_ns
                .map(|ns| drivers::timer::uptime_ns().saturating_add(ns));
            loop {
                sched::check_pending_signals();
                match u.lock().try_recv_with_fds(&mut kbuf, max_fds) {
                    Ok(res) => {
                        if res.bytes < kbuf.len() {
                            file.bump_io_seq();
                        }
                        break (res.bytes, res.fds, None);
                    }
                    Err(e) if e == -errno::EAGAIN => {
                        file.bump_io_seq();
                        if file.is_nonblocking() || dontwait {
                            return -errno::EAGAIN;
                        }
                        if sched::has_deliverable_signal() {
                            return -errno::EINTR;
                        }
                        if let Some(end) = deadline
                            && drivers::timer::uptime_ns() >= end
                        {
                            return -errno::EAGAIN;
                        }
                        sched::sleep_ns(2_000_000);
                    }
                    Err(e) => return e,
                }
            }
        }
        AnySocket::Inet(inet) => {
            let deadline = inet
                .lock()
                .rcv_timeout_ns
                .map(|ns| drivers::timer::uptime_ns().saturating_add(ns));
            loop {
                sched::check_pending_signals();
                match inet.lock().try_recv_msg(&mut kbuf) {
                    Ok((n, peer, output_flags)) => {
                        msg.msg_flags = output_flags;
                        if n < kbuf.len() {
                            file.bump_io_seq();
                        }
                        break (n, Vec::new(), peer);
                    }
                    Err(e) if e == -errno::EAGAIN => {
                        file.bump_io_seq();
                        if file.is_nonblocking() || dontwait {
                            return -errno::EAGAIN;
                        }
                        if sched::has_deliverable_signal() {
                            return -errno::EINTR;
                        }
                        if let Some(end) = deadline
                            && drivers::timer::uptime_ns() >= end
                        {
                            return -errno::EAGAIN;
                        }
                        sched::sleep_ns(2_000_000);
                    }
                    Err(e) => return e,
                }
            }
        }
    };

    let mut off = 0usize;
    for iov in &iovs {
        if off >= n {
            break;
        }
        let take = usize::try_from(iov.len).unwrap_or(0).min(n - off);
        if take > 0 {
            if let Err(err) = uaccess::copy_to_user(iov.base, &kbuf[off..off + take]) {
                return err;
            }
            off += take;
        }
    }

    if let Some((ip, port)) = peer
        && msg.msg_name != 0
    {
        let address = sockaddr_in_bytes(ip, port);
        let copied = address.len().min(msg.msg_namelen as usize);
        if let Err(err) = uaccess::copy_to_user(msg.msg_name, &address[..copied]) {
            return err;
        }
        msg.msg_namelen = 16;
    }

    if rx_fds.is_empty() {
        msg.msg_controllen = 0;
        if let Err(err) = uaccess::write_pod(msg_va, &msg) {
            return err;
        }
    } else {
        let total_rx_fds = rx_fds.len();
        let max_fds_in_buf = if msg.msg_control == 0 || msg.msg_controllen < 16 {
            0
        } else {
            usize::try_from((msg.msg_controllen - 16) / 4).unwrap_or(0)
        };
        let Some(fds) = sched::current_fds() else {
            return -errno::EBADF;
        };
        let nofile = sched::current_rlimit(rlimit::RLIMIT_NOFILE).rlim_cur;
        let mut installed = Vec::new();
        {
            let mut table = fds.lock();
            for f in rx_fds.into_iter().take(max_fds_in_buf) {
                if let Some(fd_num) = table.try_insert_from(0, nofile, f, cmsg_cloexec) {
                    installed.push(fd_num);
                } else {
                    break;
                }
            }
        }
        let ctrunc = installed.len() < total_rx_fds;
        if installed.is_empty() {
            msg.msg_controllen = 0;
        } else {
            let payload_len = 16 + installed.len() * 4;
            let space = payload_len.next_multiple_of(8);
            let mut ctrl = vec![0u8; space];
            let hdr = CMsgHdr {
                cmsg_len: payload_len as u64,
                cmsg_level: 1, // SOL_SOCKET
                cmsg_type: sock::SCM_RIGHTS,
            };
            ctrl[0..8].copy_from_slice(&hdr.cmsg_len.to_le_bytes());
            ctrl[8..12].copy_from_slice(&hdr.cmsg_level.to_le_bytes());
            ctrl[12..16].copy_from_slice(&hdr.cmsg_type.to_le_bytes());
            for (idx, fd_num) in installed.iter().enumerate() {
                let pos = 16 + idx * 4;
                ctrl[pos..pos + 4].copy_from_slice(&fd_num.to_le_bytes());
            }
            let write_len = ctrl
                .len()
                .min(usize::try_from(msg.msg_controllen).unwrap_or(0));
            if let Err(err) = uaccess::copy_to_user(msg.msg_control, &ctrl[..write_len]) {
                let mut table = fds.lock();
                for fd_num in installed {
                    let _ = table.close(fd_num);
                }
                return err;
            }
            msg.msg_controllen = write_len as u64;
        }
        msg.msg_flags = if ctrunc { sock::MSG_CTRUNC } else { 0 };
        if let Err(err) = uaccess::write_pod(msg_va, &msg) {
            let mut table = fds.lock();
            for fd_num in installed {
                let _ = table.close(fd_num);
            }
            return err;
        }
    }
    i64::try_from(n).unwrap_or(i64::MAX)
}

pub fn sys_sendmmsg(fd: u64, msgvec_va: u64, vlen: u64, flags: u64) -> i64 {
    let count = usize::try_from(vlen).unwrap_or(usize::MAX).min(1024);
    let mut sent = 0i64;
    for idx in 0..count {
        let slot_va = msgvec_va.saturating_add((idx * 64) as u64);
        let n = sys_sendmsg(fd, slot_va, flags);
        if n < 0 {
            return if sent > 0 { sent } else { n };
        }
        let msg_len = u32::try_from(n).unwrap_or(u32::MAX);
        if let Err(err) = uaccess::copy_to_user(slot_va.saturating_add(56), &msg_len.to_le_bytes())
        {
            return if sent > 0 { sent } else { err };
        }
        sent += 1;
    }
    sent
}

pub fn sys_recvmmsg(fd: u64, msgvec_va: u64, vlen: u64, flags: u64, _timeout_va: u64) -> i64 {
    let count = usize::try_from(vlen).unwrap_or(usize::MAX).min(1024);
    let wait_for_one = (flags & sock::MSG_WAITFORONE) != 0;
    let mut recvd = 0i64;
    for idx in 0..count {
        let slot_va = msgvec_va.saturating_add((idx * 64) as u64);
        let iter_flags = if wait_for_one && recvd > 0 {
            flags | sock::MSG_DONTWAIT
        } else {
            flags
        };
        let n = sys_recvmsg(fd, slot_va, iter_flags);
        if n < 0 {
            return if recvd > 0 { recvd } else { n };
        }
        let msg_len = u32::try_from(n).unwrap_or(u32::MAX);
        if let Err(err) = uaccess::copy_to_user(slot_va.saturating_add(56), &msg_len.to_le_bytes())
        {
            return if recvd > 0 { recvd } else { err };
        }
        recvd += 1;
    }
    recvd
}

pub fn sys_getsockname(fd: u64, addr_va: u64, addrlen_va: u64) -> i64 {
    let (_, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match sock {
        AnySocket::Unix(_) => {
            write_sockaddr_un(addr_va, addrlen_va, None).map_or_else(|e| e, |()| 0)
        }
        AnySocket::Inet(inet) => {
            let (ip, port) = inet.lock().local_addr();
            write_sockaddr_in(addr_va, addrlen_va, ip, port).map_or_else(|e| e, |()| 0)
        }
    }
}

pub fn sys_getpeername(fd: u64, addr_va: u64, addrlen_va: u64) -> i64 {
    let (_, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match sock {
        AnySocket::Unix(_) => {
            write_sockaddr_un(addr_va, addrlen_va, None).map_or_else(|e| e, |()| 0)
        }
        AnySocket::Inet(inet) => {
            let Some((ip, port)) = inet.lock().remote else {
                return -errno::ENOTCONN;
            };
            write_sockaddr_in(addr_va, addrlen_va, ip, port).map_or_else(|e| e, |()| 0)
        }
    }
}

pub fn sys_setsockopt(fd: u64, level: u64, optname: u64, optval_va: u64, optlen: u64) -> i64 {
    let (_, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    // SOL_SOCKET = 1, SO_RCVTIMEO = 20, SO_SNDTIMEO = 21.
    if level == 1
        && (optname == 20 || optname == 21)
        && optlen >= 16
        && optval_va != 0
        && let Ok(raw) = uaccess::read_user_bytes::<16>(optval_va)
    {
        let sec = i64::from_le_bytes(raw[0..8].try_into().unwrap_or_default());
        let usec = i64::from_le_bytes(raw[8..16].try_into().unwrap_or_default());
        let timeout = if sec > 0 || usec > 0 {
            Some(
                sec.max(0)
                    .cast_unsigned()
                    .saturating_mul(1_000_000_000)
                    .saturating_add(usec.max(0).cast_unsigned().saturating_mul(1_000)),
            )
        } else {
            None
        };
        match sock {
            AnySocket::Unix(u) => {
                if optname == 20 {
                    u.lock().rcv_timeout_ns = timeout;
                }
            }
            AnySocket::Inet(inet) => {
                let mut guard = inet.lock();
                if optname == 20 {
                    guard.rcv_timeout_ns = timeout;
                } else {
                    guard.snd_timeout_ns = timeout;
                }
            }
        }
    }
    0
}

pub fn sys_getsockopt(fd: u64, level: u64, optname: u64, optval_va: u64, optlen_va: u64) -> i64 {
    let Ok((_, sock)) = get_socket(fd) else {
        return -errno::ENOTSOCK;
    };
    if level == sock::SOL_SOCKET && optname == sock::SO_PEERCRED {
        let AnySocket::Unix(u) = sock else {
            return -errno::EINVAL;
        };
        let cred = UCred {
            pid: u.lock().peer_pid().cast_signed(),
            uid: 0,
            gid: 0,
        };
        if optval_va != 0 && optlen_va != 0 {
            let Ok(cap_bytes) = uaccess::read_user_bytes::<4>(optlen_va) else {
                return -errno::EFAULT;
            };
            let cap = u32::from_le_bytes(cap_bytes) as usize;
            if cap < core::mem::size_of::<UCred>() {
                return -errno::EINVAL;
            }
            if let Err(err) = uaccess::write_pod(optval_va, &cred) {
                return err;
            }
            if let Err(err) = uaccess::copy_to_user(optlen_va, &12u32.to_le_bytes()) {
                return err;
            }
        }
        return 0;
    }
    let val = if level == sock::SOL_SOCKET && optname == sock::SO_ERROR {
        match sock {
            AnySocket::Unix(_) => 0,
            AnySocket::Inet(inet) => inet.lock().take_error(),
        }
    } else {
        0
    };
    if optval_va != 0 && optlen_va != 0 {
        let _ = uaccess::copy_to_user(optval_va, &val.to_le_bytes());
        let _ = uaccess::copy_to_user(optlen_va, &4u32.to_le_bytes());
    }
    0
}

pub fn sys_shutdown(fd: u64, how: u64) -> i64 {
    let mask = match how {
        0 => 1,
        1 => 2,
        2 => 3,
        _ => return -errno::EINVAL,
    };
    let (_, sock) = match get_socket(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match sock {
        AnySocket::Unix(u) => u.lock().close_endpoint(),
        AnySocket::Inet(inet) => return inet.lock().shutdown(mask).map_or_else(|e| e, |()| 0),
    }
    0
}

fn poll_open_fd(fd_table: &Arc<IrqSpinLock<FdTable>>, fd: i32, events: i16) -> Option<i16> {
    let guard = fd_table.lock();
    let entry = guard.get(fd)?;
    Some(vfs::poll_file(&entry.file, events))
}

struct SavedSigmaskGuard {
    active: bool,
}

impl SavedSigmaskGuard {
    fn install(mask: Option<u64>) -> Self {
        if let Some(new_mask) = mask {
            sched::set_temporary_sigmask(new_mask);
            Self { active: true }
        } else {
            Self { active: false }
        }
    }

    fn disarm_for_signal_delivery(&mut self) {
        self.active = false;
    }
}

impl Drop for SavedSigmaskGuard {
    fn drop(&mut self) {
        if self.active {
            sched::restore_saved_sigmask();
        }
    }
}

fn read_pselect_sigmask_arg(sigmask_va: u64) -> Result<Option<PselectSigmaskArg>, i64> {
    if sigmask_va == 0 {
        return Ok(None);
    }
    Ok(Some(uaccess::read_pod::<PselectSigmaskArg>(sigmask_va)?))
}

fn read_pselect_user_sigmask(arg: Option<PselectSigmaskArg>) -> Result<Option<u64>, i64> {
    let Some(arg) = arg else {
        return Ok(None);
    };
    if !validate_sigmask_arg(arg)? {
        return Ok(None);
    }
    let raw = uaccess::read_user_bytes::<8>(arg.ss_va)?;
    Ok(Some(u64::from_le_bytes(raw)))
}

fn read_pselect_timeout(timeout_va: u64) -> Result<SelectTimeout, i64> {
    if timeout_va == 0 {
        return Ok(SelectTimeout::Infinite);
    }
    let raw = uaccess::read_user_bytes::<16>(timeout_va)?;
    let ts = Timespec {
        tv_sec: i64::from_le_bytes(raw[0..8].try_into().unwrap_or_default()),
        tv_nsec: i64::from_le_bytes(raw[8..16].try_into().unwrap_or_default()),
    };
    parse_timeout(ts, drivers::timer::uptime_ns())
}

fn write_pselect_timeout(timeout_va: u64, timeout: SelectTimeout) {
    if timeout_va != 0
        && let Some(rem) = remaining_timeout(timeout, drivers::timer::uptime_ns())
    {
        // Match Linux poll_select_finish: ignore EFAULT if userspace placed timespec in RO memory.
        let _ = uaccess::write_pod(timeout_va, &rem);
    }
}

fn read_fd_set(user_va: u64, nfds: usize) -> Result<[u64; FD_SET_WORDS], i64> {
    let nbytes = fd_set_bytes(nfds);
    if user_va == 0 || nbytes == 0 {
        return Ok([0u64; FD_SET_WORDS]);
    }
    let mut buf = [0u8; FD_SET_WORDS * 8];
    uaccess::copy_from_user(&mut buf[..nbytes], user_va)?;
    Ok(decode_fd_set(&buf[..nbytes], nfds))
}

fn write_fd_sets(
    readfds_va: u64,
    writefds_va: u64,
    exceptfds_va: u64,
    nfds: usize,
    sets: &SelectSets,
) -> Result<(), i64> {
    let nbytes = fd_set_bytes(nfds);
    if nbytes == 0 {
        return Ok(());
    }
    let mut buf = [0u8; FD_SET_WORDS * 8];
    for (va, words) in [
        (readfds_va, &sets.read),
        (writefds_va, &sets.write),
        (exceptfds_va, &sets.except),
    ] {
        if va != 0 {
            encode_fd_set(words, nfds, &mut buf[..nbytes]);
            uaccess::copy_to_user(va, &buf[..nbytes])?;
        }
    }
    Ok(())
}

fn pselect6_core(
    nfds_raw: u64,
    readfds_va: u64,
    writefds_va: u64,
    exceptfds_va: u64,
    timeout: SelectTimeout,
) -> i64 {
    let nfds = match validate_nfds(nfds_raw) {
        Ok(n) => n,
        Err(e) => return e,
    };

    let input_sets = SelectSets {
        read: match read_fd_set(readfds_va, nfds) {
            Ok(s) => s,
            Err(e) => return e,
        },
        write: match read_fd_set(writefds_va, nfds) {
            Ok(s) => s,
            Err(e) => return e,
        },
        except: match read_fd_set(exceptfds_va, nfds) {
            Ok(s) => s,
            Err(e) => return e,
        },
    };

    let Some(fd_table_arc) = sched::current_fds() else {
        return -errno::EBADF;
    };

    {
        let table = fd_table_arc.lock();
        if let Err(e) = validate_open_fds(nfds, &input_sets, |fd| table.get(fd).is_some()) {
            return e;
        }
    }

    loop {
        let (ready, out_sets) = match evaluate_sets(nfds, &input_sets, |fd, ev| {
            poll_open_fd(&fd_table_arc, fd, ev)
        }) {
            Ok(res) => res,
            Err(e) => return e,
        };

        if ready > 0 {
            if let Err(e) = write_fd_sets(readfds_va, writefds_va, exceptfds_va, nfds, &out_sets) {
                return e;
            }
            return i64::try_from(ready).unwrap_or(0);
        }

        sched::check_pending_signals();
        if sched::has_interrupting_signal() {
            return -errno::EINTR;
        }

        let timed_out = match timeout {
            SelectTimeout::Zero => true,
            SelectTimeout::Deadline(end) => drivers::timer::uptime_ns() >= end,
            SelectTimeout::Infinite => false,
        };
        if timed_out {
            if let Err(e) = write_fd_sets(
                readfds_va,
                writefds_va,
                exceptfds_va,
                nfds,
                &SelectSets::default(),
            ) {
                return e;
            }
            return 0;
        }

        let chunk = match timeout {
            SelectTimeout::Deadline(end) => {
                let rem = end.saturating_sub(drivers::timer::uptime_ns());
                if rem == 0 {
                    continue;
                }
                rem.min(1_000_000)
            }
            SelectTimeout::Infinite => 1_000_000,
            SelectTimeout::Zero => continue,
        };
        let _ = sched::sleep_interruptible_ns(chunk);
    }
}

pub fn sys_pselect6(
    nfds_raw: u64,
    readfds_va: u64,
    writefds_va: u64,
    exceptfds_va: u64,
    timeout_va: u64,
    sigmask_va: u64,
) -> i64 {
    let sigmask_arg = match read_pselect_sigmask_arg(sigmask_va) {
        Ok(arg) => arg,
        Err(e) => return e,
    };
    let timeout = match read_pselect_timeout(timeout_va) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let temp_sigmask = match read_pselect_user_sigmask(sigmask_arg) {
        Ok(m) => m,
        Err(e) => return e,
    };

    let mut sig_guard = SavedSigmaskGuard::install(temp_sigmask);
    let ret = pselect6_core(nfds_raw, readfds_va, writefds_va, exceptfds_va, timeout);
    if ret == -errno::EINTR {
        sig_guard.disarm_for_signal_delivery();
    } else {
        drop(sig_guard);
    }
    write_pselect_timeout(timeout_va, timeout);
    ret
}

pub fn sys_ppoll(fds_va: u64, nfds: u64, timeout_va: u64) -> i64 {
    let count = usize::try_from(nfds).unwrap_or(0).min(1024);
    let deadline = if timeout_va != 0 {
        let Ok(raw) = uaccess::read_user_bytes::<16>(timeout_va) else {
            return -errno::EFAULT;
        };
        let sec = i64::from_le_bytes(raw[0..8].try_into().unwrap_or_default());
        let nsec = i64::from_le_bytes(raw[8..16].try_into().unwrap_or_default());
        let dur = sec
            .max(0)
            .cast_unsigned()
            .saturating_mul(1_000_000_000)
            .saturating_add(nsec.max(0).cast_unsigned());
        Some(drivers::timer::uptime_ns().saturating_add(dur))
    } else {
        None
    };

    let Some(fd_table_arc) = sched::current_fds() else {
        return -errno::EBADF;
    };

    loop {
        sched::check_pending_signals();
        let mut ready = 0i64;
        for idx in 0..count {
            let entry_va = fds_va.saturating_add((idx * 8) as u64);
            let Ok(mut raw) = uaccess::read_user_bytes::<8>(entry_va) else {
                return -errno::EFAULT;
            };
            let fd = i32::from_le_bytes(raw[0..4].try_into().unwrap_or_default());
            let events = i16::from_le_bytes(raw[4..6].try_into().unwrap_or_default());
            let revents = if fd < 0 {
                0
            } else {
                poll_open_fd(&fd_table_arc, fd, events).unwrap_or(poll::POLLNVAL)
            };
            if revents != 0 {
                ready += 1;
            }
            raw[6..8].copy_from_slice(&revents.to_le_bytes());
            if let Err(err) = uaccess::copy_to_user(entry_va, &raw) {
                return err;
            }
        }
        if ready > 0 {
            return ready;
        }
        if let Some(end) = deadline
            && drivers::timer::uptime_ns() >= end
        {
            return 0;
        }
        if sched::has_deliverable_signal() {
            return -errno::EINTR;
        }
        sched::sleep_ns(1_000_000);
    }
}

pub fn sys_eventfd2(initval: u64, flags: u64) -> i64 {
    let semaphore = (flags & eventfd::EFD_SEMAPHORE) != 0;
    let cloexec = (flags & eventfd::EFD_CLOEXEC) != 0;
    let status = if (flags & eventfd::EFD_NONBLOCK) != 0 {
        open_flags::O_NONBLOCK
    } else {
        0
    };
    let efd = Arc::new(IrqSpinLock::new(EventFd::new(initval, semaphore)));
    let file = OpenFile::new(FileObject::EventFd(efd), status);
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    alloc_fd(&fds, file, cloexec).map_or_else(|e| e, i64::from)
}

pub fn sys_epoll_create1(flags: u64) -> i64 {
    let cloexec = (flags & epoll::EPOLL_CLOEXEC) != 0;
    let ep = Arc::new(SpinLock::new(EpollInstance::new()));
    let file = OpenFile::new(FileObject::Epoll(ep), 0);
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    alloc_fd(&fds, file, cloexec).map_or_else(|e| e, i64::from)
}

pub fn sys_epoll_ctl(epfd: u64, op: u64, fd: u64, event_va: u64) -> i64 {
    let (Ok(ep_i32), Ok(target_fd)) = (i32::try_from(epfd), i32::try_from(fd)) else {
        return -errno::EBADF;
    };
    if ep_i32 == target_fd {
        return -errno::EINVAL;
    }
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let (ep_inst, target_file) = {
        let table = fds.lock();
        let Some(ep_entry) = table.get(ep_i32) else {
            return -errno::EBADF;
        };
        let ep_inst = match &*ep_entry.file.object.lock() {
            FileObject::Epoll(e) => e.clone(),
            _ => return -errno::EINVAL,
        };
        let target_file = table.get(target_fd).map(|e| e.file);
        (ep_inst, target_file)
    };
    let event = if op == epoll::EPOLL_CTL_DEL {
        None
    } else {
        if event_va == 0 {
            return -errno::EFAULT;
        }
        match uaccess::read_pod::<EpollEvent>(event_va) {
            Ok(ev) => Some(ev),
            Err(e) => return e,
        }
    };
    ep_inst
        .lock()
        .ctl(op, target_fd, target_file, event)
        .map_or_else(|e| e, |()| 0)
}

pub fn sys_epoll_pwait(epfd: u64, events_va: u64, maxevents: u64, timeout_ms: u64) -> i64 {
    let Ok(ep_i32) = i32::try_from(epfd) else {
        return -errno::EBADF;
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Linux epoll_pwait maxevents and timeout are 32-bit signed integers"
    )]
    let (max_i32, timeout_i32) = (maxevents as i32, timeout_ms as i32);
    if max_i32 <= 0 {
        return -errno::EINVAL;
    }
    let max_count = usize::try_from(max_i32).unwrap_or(1).min(256);
    let Some(fds) = sched::current_fds() else {
        return -errno::EBADF;
    };
    let ep_inst = {
        let table = fds.lock();
        let Some(ep_entry) = table.get(ep_i32) else {
            return -errno::EBADF;
        };
        match &*ep_entry.file.object.lock() {
            FileObject::Epoll(e) => e.clone(),
            _ => return -errno::EINVAL,
        }
    };

    let deadline = if timeout_i32 < 0 {
        None
    } else {
        let ns = u64::try_from(timeout_i32)
            .unwrap_or(0)
            .saturating_mul(1_000_000);
        Some(drivers::timer::uptime_ns().saturating_add(ns))
    };

    let mut ready = Vec::with_capacity(max_count.min(32));
    loop {
        sched::check_pending_signals();
        ep_inst.lock().poll_ready(max_count, &mut ready);
        if !ready.is_empty() {
            for (idx, ev) in ready.iter().enumerate() {
                let dst_va =
                    events_va.saturating_add((idx * core::mem::size_of::<EpollEvent>()) as u64);
                if let Err(err) = uaccess::write_pod(dst_va, ev) {
                    return err;
                }
            }
            return i64::try_from(ready.len()).unwrap_or(0);
        }
        if sched::has_deliverable_signal() {
            return -errno::EINTR;
        }
        if let Some(end) = deadline
            && drivers::timer::uptime_ns() >= end
        {
            return 0;
        }
        sched::sleep_ns(1_000_000);
    }
}
