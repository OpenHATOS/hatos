//! Filesystem watches attached to x86 open descriptions.
use alloc::{collections::VecDeque, vec::Vec};
use kernel_core::{abi::errno, mount::FsId};

pub(super) const MODIFY: u32 = 2;
pub(super) const MOVED_FROM: u32 = 0x40;
pub(super) const MOVED_TO: u32 = 0x80;
pub(super) const MOVE_SELF: u32 = 0x800;
pub(super) const CREATE: u32 = 0x100;
pub(super) const DELETE: u32 = 0x200;
pub(super) const ISDIR: u32 = 0x4000_0000;
const IGNORED: u32 = 0x8000;
const OVERFLOW: u32 = 0x4000;
const LIMIT: usize = 256;
pub(super) type Node = (FsId, u64);

struct Watch {
    node: Node,
    descriptor: i32,
    mask: u32,
}

struct Event {
    descriptor: i32,
    mask: u32,
    name: Vec<u8>,
    cookie: u32,
}

pub(super) struct Inotify {
    watches: Vec<Watch>,
    events: VecDeque<Event>,
    next: i32,
}

impl Inotify {
    pub(super) const fn new() -> Self {
        Self {
            watches: Vec::new(),
            events: VecDeque::new(),
            next: 1,
        }
    }

    pub(super) fn add(&mut self, node: Node, mask: u32) -> Result<i32, i64> {
        if mask.trailing_zeros() >= 12 {
            return Err(-errno::EINVAL);
        }
        if let Some(watch) = self.watches.iter_mut().find(|watch| watch.node == node) {
            if mask & 0x1000_0000 != 0 {
                return Err(-errno::EEXIST);
            }
            watch.mask = if mask & 0x2000_0000 == 0 {
                mask
            } else {
                watch.mask | mask
            };
            return Ok(watch.descriptor);
        }
        if self.watches.len() >= LIMIT {
            return Err(-errno::ENOSPC);
        }
        let descriptor = self.next;
        self.next = descriptor.checked_add(1).ok_or(-errno::ENOSPC)?;
        self.watches.try_reserve(1).map_err(|_| -errno::ENOMEM)?;
        self.watches.push(Watch {
            node,
            descriptor,
            mask,
        });
        Ok(descriptor)
    }

    pub(super) fn remove(&mut self, descriptor: i32) -> Result<(), i64> {
        let index = self
            .watches
            .iter()
            .position(|watch| watch.descriptor == descriptor)
            .ok_or(-errno::EINVAL)?;
        self.watches.swap_remove(index);
        self.queue(descriptor, IGNORED, "", 0);
        Ok(())
    }

    fn queue(&mut self, descriptor: i32, mask: u32, name: &str, cookie: u32) {
        let Some(event) = (match self.events.len() {
            LIMIT => Some(Event {
                descriptor: -1,
                mask: OVERFLOW,
                name: Vec::new(),
                cookie: 0,
            }),
            n if n < LIMIT => Some(Event {
                descriptor,
                mask,
                name: name.as_bytes().to_vec(),
                cookie,
            }),
            _ => None,
        }) else {
            return;
        };
        if self.events.try_reserve(1).is_ok() {
            self.events.push_back(event);
        }
    }

    pub(super) fn notify(&mut self, node: Node, mask: u32, name: &str, cookie: u32) {
        let Some(watch) = self
            .watches
            .iter()
            .find(|watch| watch.node == node && watch.mask & mask & 0xfff != 0)
        else {
            return;
        };
        let descriptor = watch.descriptor;
        let oneshot = watch.mask & 0x8000_0000 != 0;
        self.queue(descriptor, mask, name, cookie);
        if oneshot {
            let _ = self.remove(descriptor);
        }
    }

    pub(super) fn ready(&self) -> bool {
        !self.events.is_empty()
    }

    pub(super) fn read(&mut self, output: &mut [u8]) -> Result<usize, i64> {
        let mut used = 0;
        while let Some(event) = self.events.front() {
            let name_len = if event.name.is_empty() {
                0
            } else {
                (event.name.len() + 1).next_multiple_of(4)
            };
            let end = used + 16 + name_len;
            let Some(record) = output.get_mut(used..end) else {
                return if used == 0 {
                    Err(-errno::EINVAL)
                } else {
                    Ok(used)
                };
            };
            record.fill(0);
            record[..4].copy_from_slice(&event.descriptor.to_ne_bytes());
            record[4..8].copy_from_slice(&event.mask.to_ne_bytes());
            record[8..12].copy_from_slice(&event.cookie.to_ne_bytes());
            record[12..16].copy_from_slice(&u32::try_from(name_len).unwrap_or(0).to_ne_bytes());
            record[16..16 + event.name.len()].copy_from_slice(&event.name);
            self.events.pop_front();
            used = end;
        }
        if used == 0 {
            Err(-errno::EAGAIN)
        } else {
            Ok(used)
        }
    }
}
