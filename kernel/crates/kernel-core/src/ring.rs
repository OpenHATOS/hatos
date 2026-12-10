//! Bounded byte ring buffer used by UART RX, pipes, and `AF_UNIX` stream sockets.

extern crate alloc;

use alloc::{
    collections::{TryReserveError, VecDeque},
    vec::Vec,
};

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

    /// Construct a new empty ring buffer, returning an error if initial backing allocation fails.
    ///
    /// # Errors
    /// Returns [`TryReserveError`] when the allocator cannot reserve the initial queue capacity.
    pub fn try_new(capacity: usize) -> Result<Self, TryReserveError> {
        let cap = capacity.max(1);
        let mut data = VecDeque::new();
        data.try_reserve(cap.min(4096))?;
        Ok(Self {
            data,
            capacity: cap,
        })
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

    /// Fallibly push a single byte if capacity remains, returning `true` on success.
    ///
    /// # Errors
    /// Returns [`TryReserveError`] when growing the backing queue fails.
    pub fn try_push(&mut self, byte: u8) -> Result<bool, TryReserveError> {
        if self.data.len() >= self.capacity {
            return Ok(false);
        }
        self.data.try_reserve(1)?;
        self.data.push_back(byte);
        Ok(true)
    }

    /// Push as many bytes from `src` as fit, returning the number written.
    pub fn write(&mut self, src: &[u8]) -> usize {
        let avail = self.capacity.saturating_sub(self.data.len());
        let count = src.len().min(avail);
        self.data.extend(&src[..count]);
        count
    }

    /// Fallibly push as many bytes from `src` as fit, returning the number written.
    ///
    /// # Errors
    /// Returns [`TryReserveError`] when growing the backing queue fails.
    pub fn try_write(&mut self, src: &[u8]) -> Result<usize, TryReserveError> {
        let avail = self.capacity.saturating_sub(self.data.len());
        let count = src.len().min(avail);
        self.data.try_reserve(count)?;
        self.data.extend(&src[..count]);
        Ok(count)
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

    /// Discard all queued bytes while retaining the backing allocation.
    pub fn clear(&mut self) {
        self.data.clear();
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

    #[test]
    fn try_new_and_try_write_enforce_capacity() {
        let mut ring = RingBuf::try_new(0).expect("try_new clamps zero to 1");
        assert_eq!(ring.try_push(b'x'), Ok(true));
        assert_eq!(ring.try_push(b'y'), Ok(false));
        assert_eq!(ring.drain_all(), b"x");

        let mut large = RingBuf::try_new(4).expect("try_new(4)");
        assert_eq!(large.try_write(b"abcdef"), Ok(4));
        assert_eq!(large.try_write(b"z"), Ok(0));
        assert_eq!(large.drain_all(), b"abcd");
    }
}
