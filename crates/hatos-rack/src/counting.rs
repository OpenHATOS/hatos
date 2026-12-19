//! Test-only readers and writers that record how each call was sized (issue #572).
//!
//! A synchronous read or write of 8 KiB is one `NVMe` command in the guest, so the package
//! I/O tests assert the size and count of the calls, not only the bytes that come out.

use std::{
    cell::RefCell,
    io::{self, Read, Seek, SeekFrom, Write},
    rc::Rc,
};

/// Deterministic bytes that do not compress, so a test sees the real I/O sizes.
pub(crate) fn pseudo_random(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_be_bytes()[0]
        })
        .collect()
}

/// Shared record of `(requested, returned)` byte counts, one pair per `read` call.
#[derive(Clone, Default)]
pub(crate) struct ReadLog(Rc<RefCell<Vec<(usize, usize)>>>);

impl ReadLog {
    /// Each call as `(buffer length asked for, bytes returned)`.
    pub(crate) fn calls(&self) -> Vec<(usize, usize)> {
        self.0.borrow().clone()
    }

    /// Total bytes returned by all calls.
    pub(crate) fn bytes(&self) -> usize {
        self.0.borrow().iter().map(|(_, returned)| returned).sum()
    }
}

/// Wraps a reader and records every `read` call.
pub(crate) struct CountingReader<R> {
    inner: R,
    log: ReadLog,
}

impl<R> CountingReader<R> {
    pub(crate) fn new(inner: R) -> (Self, ReadLog) {
        let log = ReadLog::default();
        (
            Self {
                inner,
                log: log.clone(),
            },
            log,
        )
    }
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let returned = self.inner.read(buf)?;
        self.log.0.borrow_mut().push((buf.len(), returned));
        Ok(returned)
    }
}

impl<R: Seek> Seek for CountingReader<R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

/// Wraps a writer and records the length of every `write` call.
pub(crate) struct CountingWriter<W> {
    inner: W,
    writes: Rc<RefCell<Vec<usize>>>,
}

impl<W> CountingWriter<W> {
    pub(crate) fn new(inner: W) -> (Self, Rc<RefCell<Vec<usize>>>) {
        let writes = Rc::new(RefCell::new(Vec::new()));
        (
            Self {
                inner,
                writes: writes.clone(),
            },
            writes,
        )
    }

    pub(crate) fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writes.borrow_mut().push(buf.len());
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
