//! Bounded byte ring buffer used by UART RX, pipes, and `AF_UNIX` stream sockets.

extern crate alloc;

use alloc::{collections::VecDeque, vec::Vec};

/// A bounded FIFO byte queue.
#[derive(Debug, Clone)]
pub struct RingBuf {
    data: VecDeque<u8>,
    capacity: usize,
}

impl RingBuf {
    /// Construct a new empty ring buffer holding at most `capacity` bytes.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            data: VecDeque::with_capacity(capacity.min(4096)),
            capacity: capacity.max(1),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.data.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    #[must_use]
    pub fn is_full(&self) -> bool {
        self.data.len() >= self.capacity
    }

    #[must_use]
    pub fn free_space(&self) -> usize {
        self.capacity.saturating_sub(self.data.len())
    }

    /// Push a single byte if capacity remains, returning `true` on success.
    pub fn push(&mut self, byte: u8) -> bool {
        if self.data.len() >= self.capacity {
            return false;
        }
        self.data.push_back(byte);
        true
    }

    /// Push as many bytes from `src` as fit, returning the number written.
    pub fn write(&mut self, src: &[u8]) -> usize {
        let avail = self.capacity.saturating_sub(self.data.len());
        let count = src.len().min(avail);
        self.data.extend(&src[..count]);
        count
    }

    /// Pop up to `dst.len()` bytes into `dst`, returning the number read.
    pub fn read(&mut self, dst: &mut [u8]) -> usize {
        let count = dst.len().min(self.data.len());
        for slot in &mut dst[..count] {
            if let Some(byte) = self.data.pop_front() {
                *slot = byte;
            }
        }
        count
    }

    /// Pop a single byte if available.
    pub fn pop(&mut self) -> Option<u8> {
        self.data.pop_front()
    }

    /// Drain all currently buffered bytes into a `Vec`.
    pub fn drain_all(&mut self) -> Vec<u8> {
        self.data.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_capacity_and_fifo_order() {
        let mut ring = RingBuf::new(4);
        assert_eq!(ring.write(b"abcdef"), 4);
        assert!(ring.is_full());
        let mut out = [0u8; 2];
        assert_eq!(ring.read(&mut out), 2);
        assert_eq!(&out, b"ab");
        assert_eq!(ring.write(b"efg"), 2);
        assert_eq!(ring.drain_all(), b"cdef");
        assert!(ring.is_empty());
    }
}
