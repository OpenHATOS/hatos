//! Kernel IPC primitives: anonymous pipes, `AF_UNIX` sockets, `eventfd2`, `epoll`, and Unix98 PTYs.

pub mod epoll;
pub mod pty;

pub use epoll::{EpollInstance, EventFd};
pub use pty::PtyPair;

use crate::{sched, sync::IrqSpinLock, vfs::OpenFile};
use alloc::{
    collections::{BTreeMap, VecDeque},
    string::{String, ToString},
    sync::Arc,
    vec::Vec,
};
use kernel_core::{
    abi::{errno, sock},
    ring::RingBuf,
};

const PIPE_CAPACITY: usize = 16 * 1024;
const STREAM_CAPACITY: usize = 16 * 1024;
const MAX_DGRAM_QUEUE: usize = 64;

/// Shared state behind an anonymous pipe (`pipe2`).
pub struct Pipe {
    pub buf: RingBuf,
    pub readers: usize,
    pub writers: usize,
}

impl Pipe {
    /// Allocate a new pipe with one reader and one writer.
    #[must_use]
    pub fn new() -> Arc<IrqSpinLock<Self>> {
        Arc::new(IrqSpinLock::new(Self {
            buf: RingBuf::new(PIPE_CAPACITY),
            readers: 1,
            writers: 1,
        }))
    }
}

/// One queued `AF_UNIX` datagram preserving the sender's bound pathname for `recvfrom`.
#[derive(Debug, Clone)]
pub struct UnixDatagramPacket {
    pub data: Vec<u8>,
    pub sender_path: Option<String>,
}

/// Shared inbox for a bound `AF_UNIX` `SOCK_DGRAM` socket.
pub struct DgramEndpoint {
    pub queue: VecDeque<UnixDatagramPacket>,
}

impl DgramEndpoint {
    #[must_use]
    pub fn new() -> Arc<IrqSpinLock<Self>> {
        Arc::new(IrqSpinLock::new(Self {
            queue: VecDeque::new(),
        }))
    }
}

/// Shared bidirectional buffers and `SCM_RIGHTS` FD queues for a connected `AF_UNIX` `SOCK_STREAM`/`SOCK_SEQPACKET` pair.
pub struct StreamConn {
    pub is_seqpacket: bool,
    pub a_to_b: RingBuf,
    pub b_to_a: RingBuf,
    pub a_to_b_fds: VecDeque<Arc<OpenFile>>,
    pub b_to_a_fds: VecDeque<Arc<OpenFile>>,
    pub a_to_b_packets: VecDeque<(Vec<u8>, Vec<Arc<OpenFile>>)>,
    pub b_to_a_packets: VecDeque<(Vec<u8>, Vec<Arc<OpenFile>>)>,
    pub a_pid: u32,
    pub b_pid: u32,
    pub a_closed: bool,
    pub b_closed: bool,
}

impl StreamConn {
    #[must_use]
    pub fn new(a_pid: u32, b_pid: u32, is_seqpacket: bool) -> Arc<IrqSpinLock<Self>> {
        Arc::new(IrqSpinLock::new(Self {
            is_seqpacket,
            a_to_b: RingBuf::new(STREAM_CAPACITY),
            b_to_a: RingBuf::new(STREAM_CAPACITY),
            a_to_b_fds: VecDeque::new(),
            b_to_a_fds: VecDeque::new(),
            a_to_b_packets: VecDeque::new(),
            b_to_a_packets: VecDeque::new(),
            a_pid,
            b_pid,
            a_closed: false,
            b_closed: false,
        }))
    }
}

/// Shared accept queue for a listening `AF_UNIX` `SOCK_STREAM`/`SOCK_SEQPACKET` socket.
pub struct StreamListener {
    pub owner_pid: u32,
    pub sock_type: u64,
    pub pending: VecDeque<Arc<IrqSpinLock<StreamConn>>>,
}

impl StreamListener {
    #[must_use]
    pub fn new(owner_pid: u32, sock_type: u64) -> Arc<IrqSpinLock<Self>> {
        Arc::new(IrqSpinLock::new(Self {
            owner_pid,
            sock_type,
            pending: VecDeque::new(),
        }))
    }
}

/// Global path registry entry for bound `AF_UNIX` sockets.
#[derive(Clone)]
pub enum BoundUnix {
    Dgram(Arc<IrqSpinLock<DgramEndpoint>>),
    Stream(Arc<IrqSpinLock<StreamListener>>),
}

static UNIX_REGISTRY: IrqSpinLock<BTreeMap<String, BoundUnix>> = IrqSpinLock::new(BTreeMap::new());

/// State of an individual `AF_UNIX` socket descriptor.
#[derive(Clone)]
pub enum UnixRole {
    Unbound,
    Dgram {
        bound_path: Option<String>,
        inbox: Arc<IrqSpinLock<DgramEndpoint>>,
        peer_path: Option<String>,
        peer_direct: Option<Arc<IrqSpinLock<DgramEndpoint>>>,
    },
    StreamListener {
        bound_path: String,
        listener: Arc<IrqSpinLock<StreamListener>>,
    },
    StreamConn {
        conn: Arc<IrqSpinLock<StreamConn>>,
        side_a: bool,
    },
}

/// Result returned by [`UnixSocket::try_recv_with_fds`].
pub struct RecvMsgResult {
    pub bytes: usize,
    pub sender_path: Option<String>,
    pub fds: Vec<Arc<OpenFile>>,
}

/// Per-FD `AF_UNIX` socket object.
pub struct UnixSocket {
    pub sock_type: u64,
    pub role: UnixRole,
    pub rcv_timeout_ns: Option<u64>,
}

impl UnixSocket {
    #[must_use]
    pub fn new(sock_type: u64) -> Self {
        let role = if sock_type == sock::SOCK_DGRAM {
            UnixRole::Dgram {
                bound_path: None,
                inbox: DgramEndpoint::new(),
                peer_path: None,
                peer_direct: None,
            }
        } else {
            UnixRole::Unbound
        };
        Self {
            sock_type,
            role,
            rcv_timeout_ns: None,
        }
    }

    /// Create a connected pair of `AF_UNIX` sockets (`socketpair`).
    #[must_use]
    pub fn pair(sock_type: u64) -> (Self, Self) {
        if sock_type == sock::SOCK_DGRAM {
            let a_in = DgramEndpoint::new();
            let b_in = DgramEndpoint::new();
            let a = Self {
                sock_type,
                role: UnixRole::Dgram {
                    bound_path: None,
                    inbox: a_in.clone(),
                    peer_path: None,
                    peer_direct: Some(b_in.clone()),
                },
                rcv_timeout_ns: None,
            };
            let b = Self {
                sock_type,
                role: UnixRole::Dgram {
                    bound_path: None,
                    inbox: b_in,
                    peer_path: None,
                    peer_direct: Some(a_in),
                },
                rcv_timeout_ns: None,
            };
            (a, b)
        } else {
            let pid = sched::with_current(|t| t.tgid).unwrap_or(0);
            let conn = StreamConn::new(pid, pid, sock_type == sock::SOCK_SEQPACKET);
            let a = Self {
                sock_type,
                role: UnixRole::StreamConn {
                    conn: conn.clone(),
                    side_a: true,
                },
                rcv_timeout_ns: None,
            };
            let b = Self {
                sock_type,
                role: UnixRole::StreamConn {
                    conn,
                    side_a: false,
                },
                rcv_timeout_ns: None,
            };
            (a, b)
        }
    }

    /// Bind this socket to normalized filesystem `path`.
    ///
    /// # Errors
    /// Returns `-EADDRINUSE` or `-EINVAL`.
    pub fn bind(&mut self, path: &str) -> Result<(), i64> {
        let mut reg = UNIX_REGISTRY.lock();
        if reg.contains_key(path) {
            return Err(-errno::EADDRINUSE);
        }
        match &mut self.role {
            UnixRole::Dgram {
                bound_path, inbox, ..
            } => {
                *bound_path = Some(path.to_string());
                reg.insert(path.to_string(), BoundUnix::Dgram(inbox.clone()));
                Ok(())
            }
            UnixRole::Unbound
                if self.sock_type == sock::SOCK_STREAM
                    || self.sock_type == sock::SOCK_SEQPACKET =>
            {
                let owner_pid = sched::with_current(|t| t.tgid).unwrap_or(0);
                let listener = StreamListener::new(owner_pid, self.sock_type);
                reg.insert(path.to_string(), BoundUnix::Stream(listener.clone()));
                self.role = UnixRole::StreamListener {
                    bound_path: path.to_string(),
                    listener,
                };
                Ok(())
            }
            _ => Err(-errno::EINVAL),
        }
    }

    /// Connect this socket to the bound socket at `path`.
    ///
    /// # Errors
    /// Returns `-ENOENT`, `-ECONNREFUSED`, or `-EINVAL`.
    pub fn connect(&mut self, path: &str) -> Result<(), i64> {
        let target = UNIX_REGISTRY
            .lock()
            .get(path)
            .cloned()
            .ok_or(-errno::ENOENT)?;
        match (&mut self.role, target) {
            (UnixRole::Dgram { peer_path, .. }, BoundUnix::Dgram(_)) => {
                *peer_path = Some(path.to_string());
                Ok(())
            }
            (UnixRole::Unbound, BoundUnix::Stream(listener))
                if self.sock_type == sock::SOCK_STREAM
                    || self.sock_type == sock::SOCK_SEQPACKET =>
            {
                let client_pid = sched::with_current(|t| t.tgid).unwrap_or(0);
                let mut lguard = listener.lock();
                if lguard.sock_type != self.sock_type {
                    return Err(-errno::ECONNREFUSED);
                }
                let conn = StreamConn::new(
                    client_pid,
                    lguard.owner_pid,
                    self.sock_type == sock::SOCK_SEQPACKET,
                );
                lguard.pending.push_back(conn.clone());
                drop(lguard);
                self.role = UnixRole::StreamConn { conn, side_a: true };
                Ok(())
            }
            _ => Err(-errno::ECONNREFUSED),
        }
    }

    /// Nonblocking accept on a listening `SOCK_STREAM` socket.
    ///
    /// # Errors
    /// Returns `-EAGAIN` if no connection is pending, or `-EINVAL` if not listening.
    pub fn try_accept(&self) -> Result<Self, i64> {
        let UnixRole::StreamListener { listener, .. } = &self.role else {
            return Err(-errno::EINVAL);
        };
        let mut lguard = listener.lock();
        let conn = lguard.pending.pop_front().ok_or(-errno::EAGAIN)?;
        let sock_type = lguard.sock_type;
        drop(lguard);
        Ok(Self {
            sock_type,
            role: UnixRole::StreamConn {
                conn,
                side_a: false,
            },
            rcv_timeout_ns: None,
        })
    }

    /// Return peer process ID (`tgid`) for `SO_PEERCRED`, or `0` if not connected.
    #[must_use]
    pub fn peer_pid(&self) -> u32 {
        match &self.role {
            UnixRole::StreamConn { conn, side_a } => {
                let g = conn.lock();
                if *side_a { g.b_pid } else { g.a_pid }
            }
            _ => 0,
        }
    }

    /// Send bytes on a connected or addressed `AF_UNIX` socket.
    ///
    /// # Errors
    /// Returns `-ENOTCONN`, `-ENOENT`, `-EPIPE`, or `-EAGAIN`.
    pub fn send(&self, data: &[u8], dest_path: Option<&str>) -> Result<usize, i64> {
        self.send_with_fds(data, dest_path, &[])
    }

    /// Send bytes plus optional `SCM_RIGHTS` file descriptions on an `AF_UNIX` socket.
    ///
    /// # Errors
    /// Returns `-ENOTCONN`, `-ENOENT`, `-EPIPE`, or `-EAGAIN`.
    pub fn send_with_fds(
        &self,
        data: &[u8],
        dest_path: Option<&str>,
        fds: &[Arc<OpenFile>],
    ) -> Result<usize, i64> {
        match &self.role {
            UnixRole::Dgram {
                bound_path,
                peer_path,
                peer_direct,
                ..
            } => {
                let endpoint = if let Some(dest) = dest_path.or(peer_path.as_deref()) {
                    match UNIX_REGISTRY.lock().get(dest).cloned() {
                        Some(BoundUnix::Dgram(ep)) => ep,
                        _ => return Err(-errno::ENOENT),
                    }
                } else if let Some(ep) = peer_direct {
                    ep.clone()
                } else {
                    return Err(-errno::ENOTCONN);
                };
                let mut ep = endpoint.lock();
                if ep.queue.len() >= MAX_DGRAM_QUEUE {
                    return Err(-errno::EAGAIN);
                }
                ep.queue.push_back(UnixDatagramPacket {
                    data: data.to_vec(),
                    sender_path: bound_path.clone(),
                });
                Ok(data.len())
            }
            UnixRole::StreamConn { conn, side_a } => {
                let mut guard = conn.lock();
                if guard.is_seqpacket {
                    let (peer_closed, queued_fds, packets) = if *side_a {
                        let q = guard.a_to_b_packets.iter().map(|p| p.1.len()).sum();
                        (guard.b_closed, q, &mut guard.a_to_b_packets)
                    } else {
                        let q = guard.b_to_a_packets.iter().map(|p| p.1.len()).sum();
                        (guard.a_closed, q, &mut guard.b_to_a_packets)
                    };
                    if peer_closed {
                        return Err(-errno::EPIPE);
                    }
                    if packets.len() >= MAX_DGRAM_QUEUE {
                        return Err(-errno::EAGAIN);
                    }
                    kernel_core::limits::check_scm_rights_queue(
                        queued_fds,
                        fds.len(),
                        kernel_core::limits::SCM_RIGHTS_MAX_FDS,
                    )?;
                    packets.push_back((data.to_vec(), fds.to_vec()));
                    return Ok(data.len());
                }
                if *side_a {
                    if guard.b_closed {
                        return Err(-errno::EPIPE);
                    }
                    kernel_core::limits::check_scm_rights_queue(
                        guard.a_to_b_fds.len(),
                        fds.len(),
                        kernel_core::limits::SCM_RIGHTS_MAX_FDS,
                    )?;
                    guard
                        .a_to_b_fds
                        .try_reserve(fds.len())
                        .map_err(|_| -errno::ENOBUFS)?;
                    let n = guard.a_to_b.write(data);
                    if n == 0 && !data.is_empty() {
                        return Err(-errno::EAGAIN);
                    }
                    for f in fds {
                        guard.a_to_b_fds.push_back(f.clone());
                    }
                    Ok(n)
                } else {
                    if guard.a_closed {
                        return Err(-errno::EPIPE);
                    }
                    kernel_core::limits::check_scm_rights_queue(
                        guard.b_to_a_fds.len(),
                        fds.len(),
                        kernel_core::limits::SCM_RIGHTS_MAX_FDS,
                    )?;
                    guard
                        .b_to_a_fds
                        .try_reserve(fds.len())
                        .map_err(|_| -errno::ENOBUFS)?;
                    let n = guard.b_to_a.write(data);
                    if n == 0 && !data.is_empty() {
                        return Err(-errno::EAGAIN);
                    }
                    for f in fds {
                        guard.b_to_a_fds.push_back(f.clone());
                    }
                    Ok(n)
                }
            }
            _ => Err(-errno::ENOTCONN),
        }
    }

    /// Nonblocking receive returning `(bytes_read, optional_sender_path)`.
    ///
    /// # Errors
    /// Returns `-EAGAIN` when no data is ready yet, or `-ENOTCONN`.
    pub fn try_recv(&self, dst: &mut [u8]) -> Result<(usize, Option<String>), i64> {
        let res = self.try_recv_with_fds(dst, 0)?;
        Ok((res.bytes, res.sender_path))
    }

    /// Nonblocking receive returning bytes read, optional sender path, and received `SCM_RIGHTS` FDs.
    ///
    /// # Errors
    /// Returns `-EAGAIN` when no data is ready yet, or `-ENOTCONN`.
    pub fn try_recv_with_fds(&self, dst: &mut [u8], max_fds: usize) -> Result<RecvMsgResult, i64> {
        match &self.role {
            UnixRole::Dgram { inbox, .. } => {
                let pkt = inbox.lock().queue.pop_front().ok_or(-errno::EAGAIN)?;
                let count = dst.len().min(pkt.data.len());
                dst[..count].copy_from_slice(&pkt.data[..count]);
                Ok(RecvMsgResult {
                    bytes: count,
                    sender_path: pkt.sender_path,
                    fds: Vec::new(),
                })
            }
            UnixRole::StreamConn { conn, side_a } => {
                let mut guard = conn.lock();
                let conn_ref = &mut *guard;
                if conn_ref.is_seqpacket {
                    let (peer_closed, packets) = if *side_a {
                        (conn_ref.b_closed, &mut conn_ref.b_to_a_packets)
                    } else {
                        (conn_ref.a_closed, &mut conn_ref.a_to_b_packets)
                    };
                    if let Some((data, pkt_fds)) = packets.pop_front() {
                        let n = dst.len().min(data.len());
                        dst[..n].copy_from_slice(&data[..n]);
                        let out_fds = pkt_fds.into_iter().take(max_fds).collect();
                        return Ok(RecvMsgResult {
                            bytes: n,
                            sender_path: None,
                            fds: out_fds,
                        });
                    }
                    return if peer_closed {
                        Ok(RecvMsgResult {
                            bytes: 0,
                            sender_path: None,
                            fds: Vec::new(),
                        })
                    } else {
                        Err(-errno::EAGAIN)
                    };
                }
                let (peer_closed, buf, fd_queue) = if *side_a {
                    (
                        conn_ref.b_closed,
                        &mut conn_ref.b_to_a,
                        &mut conn_ref.b_to_a_fds,
                    )
                } else {
                    (
                        conn_ref.a_closed,
                        &mut conn_ref.a_to_b,
                        &mut conn_ref.a_to_b_fds,
                    )
                };
                if !buf.is_empty() || (max_fds > 0 && !fd_queue.is_empty()) {
                    let n = buf.read(dst);
                    let mut out_fds = Vec::new();
                    while out_fds.len() < max_fds {
                        if let Some(f) = fd_queue.pop_front() {
                            out_fds.push(f);
                        } else {
                            break;
                        }
                    }
                    Ok(RecvMsgResult {
                        bytes: n,
                        sender_path: None,
                        fds: out_fds,
                    })
                } else if peer_closed {
                    Ok(RecvMsgResult {
                        bytes: 0,
                        sender_path: None,
                        fds: Vec::new(),
                    })
                } else {
                    Err(-errno::EAGAIN)
                }
            }
            _ => Err(-errno::ENOTCONN),
        }
    }

    /// Check if reading or accepting would succeed without blocking.
    #[must_use]
    pub fn is_readable(&self) -> bool {
        match &self.role {
            UnixRole::Dgram { inbox, .. } => !inbox.lock().queue.is_empty(),
            UnixRole::StreamListener { listener, .. } => !listener.lock().pending.is_empty(),
            UnixRole::StreamConn { conn, side_a } => {
                let g = conn.lock();
                if g.is_seqpacket {
                    if *side_a {
                        !g.b_to_a_packets.is_empty() || g.b_closed
                    } else {
                        !g.a_to_b_packets.is_empty() || g.a_closed
                    }
                } else if *side_a {
                    !g.b_to_a.is_empty() || !g.b_to_a_fds.is_empty() || g.b_closed
                } else {
                    !g.a_to_b.is_empty() || !g.a_to_b_fds.is_empty() || g.a_closed
                }
            }
            UnixRole::Unbound => false,
        }
    }

    /// Mark stream peer closed on `shutdown` or descriptor drop and release unread queued FDs.
    pub fn close_endpoint(&self) {
        match &self.role {
            UnixRole::StreamConn { conn, side_a } => {
                let (dropped_fds, dropped_packets) = {
                    let mut g = conn.lock();
                    if *side_a {
                        g.a_closed = true;
                        (
                            core::mem::take(&mut g.b_to_a_fds),
                            core::mem::take(&mut g.b_to_a_packets),
                        )
                    } else {
                        g.b_closed = true;
                        (
                            core::mem::take(&mut g.a_to_b_fds),
                            core::mem::take(&mut g.a_to_b_packets),
                        )
                    }
                };
                drop(dropped_fds);
                drop(dropped_packets);
            }
            UnixRole::Dgram {
                bound_path: Some(path),
                ..
            } => {
                UNIX_REGISTRY.lock().remove(path);
            }
            UnixRole::StreamListener {
                bound_path: path,
                listener,
            } => {
                UNIX_REGISTRY.lock().remove(path);
                let dropped_pending = {
                    let mut l = listener.lock();
                    core::mem::take(&mut l.pending)
                };
                drop(dropped_pending);
            }
            _ => {}
        }
    }
}

/// Remove a bound Unix socket path when unlinked via `unlinkat`.
pub fn unregister_unix_path(path: &str) {
    UNIX_REGISTRY.lock().remove(path);
}
