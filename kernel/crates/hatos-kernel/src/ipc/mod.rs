//! Kernel IPC primitives: anonymous pipes, `AF_UNIX` sockets, `eventfd2`, `epoll`, and Unix98 PTYs.

pub mod epoll;
pub mod pty;

pub use epoll::{EpollInstance, EventFd};
pub use pty::PtyPair;

use crate::sync::IrqSpinLock;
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

/// Shared bidirectional buffers for a connected `AF_UNIX` `SOCK_STREAM` pair.
pub struct StreamConn {
    pub a_to_b: RingBuf,
    pub b_to_a: RingBuf,
    pub a_closed: bool,
    pub b_closed: bool,
}

impl StreamConn {
    #[must_use]
    pub fn new() -> Arc<IrqSpinLock<Self>> {
        Arc::new(IrqSpinLock::new(Self {
            a_to_b: RingBuf::new(STREAM_CAPACITY),
            b_to_a: RingBuf::new(STREAM_CAPACITY),
            a_closed: false,
            b_closed: false,
        }))
    }
}

/// Shared accept queue for a listening `AF_UNIX` `SOCK_STREAM` socket.
pub struct StreamListener {
    pub pending: VecDeque<Arc<IrqSpinLock<StreamConn>>>,
}

impl StreamListener {
    #[must_use]
    pub fn new() -> Arc<IrqSpinLock<Self>> {
        Arc::new(IrqSpinLock::new(Self {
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
            let conn = StreamConn::new();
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
            UnixRole::Unbound if self.sock_type == sock::SOCK_STREAM => {
                let listener = StreamListener::new();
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
                if self.sock_type == sock::SOCK_STREAM =>
            {
                let conn = StreamConn::new();
                listener.lock().pending.push_back(conn.clone());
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
        let conn = listener.lock().pending.pop_front().ok_or(-errno::EAGAIN)?;
        Ok(Self {
            sock_type: sock::SOCK_STREAM,
            role: UnixRole::StreamConn {
                conn,
                side_a: false,
            },
            rcv_timeout_ns: None,
        })
    }

    /// Send bytes on a connected or addressed `AF_UNIX` socket.
    ///
    /// # Errors
    /// Returns `-ENOTCONN`, `-ENOENT`, `-EPIPE`, or `-EAGAIN`.
    pub fn send(&self, data: &[u8], dest_path: Option<&str>) -> Result<usize, i64> {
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
                if *side_a {
                    if guard.b_closed {
                        return Err(-errno::EPIPE);
                    }
                    let n = guard.a_to_b.write(data);
                    if n == 0 && !data.is_empty() {
                        Err(-errno::EAGAIN)
                    } else {
                        Ok(n)
                    }
                } else {
                    if guard.a_closed {
                        return Err(-errno::EPIPE);
                    }
                    let n = guard.b_to_a.write(data);
                    if n == 0 && !data.is_empty() {
                        Err(-errno::EAGAIN)
                    } else {
                        Ok(n)
                    }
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
        match &self.role {
            UnixRole::Dgram { inbox, .. } => {
                let pkt = inbox.lock().queue.pop_front().ok_or(-errno::EAGAIN)?;
                let count = dst.len().min(pkt.data.len());
                dst[..count].copy_from_slice(&pkt.data[..count]);
                Ok((count, pkt.sender_path))
            }
            UnixRole::StreamConn { conn, side_a } => {
                let mut guard = conn.lock();
                let (peer_closed, buf) = if *side_a {
                    let closed = guard.b_closed;
                    (closed, &mut guard.b_to_a)
                } else {
                    let closed = guard.a_closed;
                    (closed, &mut guard.a_to_b)
                };
                if !buf.is_empty() {
                    Ok((buf.read(dst), None))
                } else if peer_closed {
                    Ok((0, None))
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
                if *side_a {
                    !g.b_to_a.is_empty() || g.b_closed
                } else {
                    !g.a_to_b.is_empty() || g.a_closed
                }
            }
            UnixRole::Unbound => false,
        }
    }

    /// Mark stream peer closed on `shutdown` or descriptor drop.
    pub fn close_endpoint(&self) {
        match &self.role {
            UnixRole::StreamConn { conn, side_a } => {
                let mut g = conn.lock();
                if *side_a {
                    g.a_closed = true;
                } else {
                    g.b_closed = true;
                }
            }
            UnixRole::Dgram {
                bound_path: Some(path),
                ..
            }
            | UnixRole::StreamListener {
                bound_path: path, ..
            } => {
                UNIX_REGISTRY.lock().remove(path);
            }
            _ => {}
        }
    }
}

/// Remove a bound Unix socket path when unlinked via `unlinkat`.
pub fn unregister_unix_path(path: &str) {
    UNIX_REGISTRY.lock().remove(path);
}
