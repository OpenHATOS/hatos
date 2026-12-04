//! Linux `eventfd2` and `epoll` (`epoll_create1`, `epoll_ctl`, `epoll_pwait`) primitives.

use crate::vfs::{self, OpenFile};
use alloc::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::Ordering;
use kernel_core::abi::{EpollEvent, epoll, errno, poll};

/// Kernel state behind an `eventfd2` file descriptor.
pub struct EventFd {
    count: u64,
    semaphore: bool,
}

impl EventFd {
    /// Allocate a new `eventfd2` object with initial value and optional semaphore mode.
    #[must_use]
    pub const fn new(initval: u64, semaphore: bool) -> Self {
        Self {
            count: initval,
            semaphore,
        }
    }

    /// Non-blocking 8-byte read from the eventfd counter.
    ///
    /// # Errors
    /// Returns `-EINVAL` if `dst.len() < 8` or `-EAGAIN` if the counter is zero.
    pub fn try_read(&mut self, dst: &mut [u8]) -> Result<usize, i64> {
        if dst.len() < 8 {
            return Err(-errno::EINVAL);
        }
        if self.count == 0 {
            return Err(-errno::EAGAIN);
        }
        let val = if self.semaphore {
            self.count -= 1;
            1
        } else {
            let v = self.count;
            self.count = 0;
            v
        };
        dst[..8].copy_from_slice(&val.to_le_bytes());
        Ok(8)
    }

    /// Non-blocking 8-byte write adding to the eventfd counter.
    ///
    /// # Errors
    /// Returns `-EINVAL` if `src.len() < 8` or `val == u64::MAX`, or `-EAGAIN` on overflow.
    pub fn try_write(&mut self, src: &[u8]) -> Result<usize, i64> {
        if src.len() < 8 {
            return Err(-errno::EINVAL);
        }
        let add = u64::from_le_bytes(src[..8].try_into().unwrap_or_default());
        if add == u64::MAX {
            return Err(-errno::EINVAL);
        }
        let next = self.count.checked_add(add).ok_or(-errno::EAGAIN)?;
        if next == u64::MAX {
            return Err(-errno::EAGAIN);
        }
        self.count = next;
        Ok(8)
    }

    /// Return Linux `poll` readiness flags for this eventfd.
    #[must_use]
    pub const fn poll_events(&self, events: i16) -> i16 {
        let mut rev = 0i16;
        if self.count > 0 && (events & poll::POLLIN) != 0 {
            rev |= poll::POLLIN;
        }
        if self.count < u64::MAX - 1 && (events & poll::POLLOUT) != 0 {
            rev |= poll::POLLOUT;
        }
        rev
    }
}

struct EpollWatch {
    file: Weak<OpenFile>,
    events: u32,
    data: u64,
    armed: bool,
    delivered_once: bool,
    last_ready: u32,
    last_io_seq: u64,
}

/// Kernel state behind an `epoll` file descriptor (`epoll_create1`).
#[derive(Default)]
pub struct EpollInstance {
    watches: BTreeMap<i32, EpollWatch>,
}

impl EpollInstance {
    /// Create an empty epoll interest set.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            watches: BTreeMap::new(),
        }
    }

    /// Add, modify, or remove a monitored file descriptor (`epoll_ctl`).
    ///
    /// # Errors
    /// Returns `-EEXIST`, `-ENOENT`, or `-EINVAL`.
    pub fn ctl(
        &mut self,
        op: u64,
        fd: i32,
        file: Option<Arc<OpenFile>>,
        event: Option<EpollEvent>,
    ) -> Result<(), i64> {
        match op {
            epoll::EPOLL_CTL_ADD => {
                if self.watches.contains_key(&fd) {
                    return Err(-errno::EEXIST);
                }
                let file = file.ok_or(-errno::EBADF)?;
                let ev = event.ok_or(-errno::EINVAL)?;
                let seq = file.io_seq.load(Ordering::Relaxed);
                self.watches.insert(
                    fd,
                    EpollWatch {
                        file: Arc::downgrade(&file),
                        events: ev.events,
                        data: ev.data,
                        armed: true,
                        delivered_once: false,
                        last_ready: 0,
                        last_io_seq: seq,
                    },
                );
                Ok(())
            }
            epoll::EPOLL_CTL_MOD => {
                let ev = event.ok_or(-errno::EINVAL)?;
                let Some(watch) = self.watches.get_mut(&fd) else {
                    return Err(-errno::ENOENT);
                };
                let Some(file) = watch.file.upgrade() else {
                    self.watches.remove(&fd);
                    return Err(-errno::ENOENT);
                };
                watch.events = ev.events;
                watch.data = ev.data;
                watch.armed = true;
                watch.delivered_once = false;
                watch.last_ready = 0;
                watch.last_io_seq = file.io_seq.load(Ordering::Relaxed);
                Ok(())
            }
            epoll::EPOLL_CTL_DEL => self.watches.remove(&fd).map(|_| ()).ok_or(-errno::ENOENT),
            _ => Err(-errno::EINVAL),
        }
    }

    /// Return whether any armed watched descriptor currently has pending events (for `ppoll` on an epoll FD).
    #[must_use]
    pub fn has_ready(&mut self) -> bool {
        let mut ready = false;
        self.watches.retain(|_, watch| {
            let Some(file) = watch.file.upgrade() else {
                return false;
            };
            if !watch.armed || ready {
                return true;
            }
            let req = epoll_to_poll_mask(watch.events);
            let rev = vfs::poll_file(&file, req);
            let cur = poll_to_epoll_mask(rev) & (watch.events | epoll::EPOLLERR | epoll::EPOLLHUP);
            if cur != 0 {
                ready = true;
            }
            true
        });
        ready
    }

    /// Collect currently ready events (up to `max_events`) into `out`, honoring
    /// level-triggered, edge-triggered (`EPOLLET`), and `EPOLLONESHOT` semantics.
    pub fn poll_ready(&mut self, max_events: usize, out: &mut Vec<EpollEvent>) {
        out.clear();
        self.watches.retain(|_, watch| {
            let Some(file) = watch.file.upgrade() else {
                return false;
            };
            if out.len() >= max_events || !watch.armed {
                return true;
            }
            let req = epoll_to_poll_mask(watch.events);
            let rev = vfs::poll_file(&file, req);
            let cur = poll_to_epoll_mask(rev) & (watch.events | epoll::EPOLLERR | epoll::EPOLLHUP);
            let io_seq = file.io_seq.load(Ordering::Relaxed);

            let edge_triggered = (watch.events & epoll::EPOLLET) != 0;
            let should_report = if cur == 0 {
                watch.last_ready = 0;
                watch.last_io_seq = io_seq;
                false
            } else if !edge_triggered {
                true
            } else {
                // Report on first delivery, newly risen bits, or after an EAGAIN reset (`io_seq` bumped).
                !watch.delivered_once
                    || (cur & !watch.last_ready) != 0
                    || io_seq != watch.last_io_seq
            };

            if should_report {
                out.push(EpollEvent {
                    events: cur,
                    pad: 0,
                    data: watch.data,
                });
                watch.delivered_once = true;
                watch.last_ready = cur;
                watch.last_io_seq = io_seq;
                if (watch.events & epoll::EPOLLONESHOT) != 0 {
                    watch.armed = false;
                }
            } else if edge_triggered {
                watch.last_ready = cur;
                watch.last_io_seq = io_seq;
            }
            true
        });
    }
}

const fn epoll_to_poll_mask(ev: u32) -> i16 {
    let mut mask = 0i16;
    if (ev & epoll::EPOLLIN) != 0 {
        mask |= poll::POLLIN;
    }
    if (ev & epoll::EPOLLOUT) != 0 {
        mask |= poll::POLLOUT;
    }
    if (ev & epoll::EPOLLRDHUP) != 0 {
        mask |= poll::POLLRDHUP;
    }
    mask
}

const fn poll_to_epoll_mask(rev: i16) -> u32 {
    let mut out = 0u32;
    if (rev & poll::POLLIN) != 0 {
        out |= epoll::EPOLLIN;
    }
    if (rev & poll::POLLOUT) != 0 {
        out |= epoll::EPOLLOUT;
    }
    if (rev & poll::POLLERR) != 0 {
        out |= epoll::EPOLLERR;
    }
    if (rev & poll::POLLHUP) != 0 {
        out |= epoll::EPOLLHUP;
    }
    if (rev & poll::POLLRDHUP) != 0 {
        out |= epoll::EPOLLRDHUP;
    }
    out
}
