//! Raw device access behind a trait, so everything is testable with fakes.
//!
//! The real devices (`/dev/mmcblk0p2`, `/dev/mmcblk0p3`, `/dev/hatos-bootenv`)
//! are plain files to userspace. The kernel contract is that a `write(2)`
//! completes in full or fails, so this module treats any short write as an
//! error instead of retrying: a device that quietly drops bytes must never be
//! reported as written.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

/// Largest single read or write issued to a device.
pub const IO_CHUNK: usize = 64 * 1024;

/// A seekable raw device with explicit offsets.
pub trait RawDevice {
    /// Size in bytes.
    ///
    /// # Errors
    /// The device cannot report its size.
    fn size(&mut self) -> io::Result<u64>;
    /// Read at `offset`; returns the byte count (0 at end of device).
    ///
    /// # Errors
    /// Device I/O failed.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;
    /// Write at `offset`; returns the byte count written.
    ///
    /// # Errors
    /// Device I/O failed.
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<usize>;
    /// Flush written data to the medium.
    ///
    /// # Errors
    /// The flush failed.
    fn sync(&mut self) -> io::Result<()>;
}

/// Write all of `data` at `offset` in bounded chunks. The loop runs at most
/// `ceil(len / IO_CHUNK)` times and every write must complete in full.
///
/// # Errors
/// Any device error, or [`io::ErrorKind::WriteZero`] for a short write.
pub fn write_all_at(dev: &mut dyn RawDevice, offset: u64, data: &[u8]) -> io::Result<()> {
    let mut at = offset;
    for chunk in data.chunks(IO_CHUNK) {
        let n = dev.write_at(at, chunk)?;
        if n != chunk.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                format!(
                    "short write at offset {at}: {n} of {} bytes (refusing to continue)",
                    chunk.len()
                ),
            ));
        }
        at += chunk.len() as u64;
    }
    Ok(())
}

/// Read exactly `buf.len()` bytes at `offset`. Each read must make progress;
/// the loop is bounded by the buffer length.
///
/// # Errors
/// Any device error, or [`io::ErrorKind::UnexpectedEof`].
pub fn read_exact_at(dev: &mut dyn RawDevice, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    let mut done = 0;
    let mut budget = buf.len();
    while done < buf.len() {
        let end = buf.len().min(done + IO_CHUNK);
        let n = dev.read_at(offset + done as u64, &mut buf[done..end])?;
        if n == 0 || budget == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("device ended at offset {}", offset + done as u64),
            ));
        }
        done += n;
        budget = budget.saturating_sub(n);
    }
    Ok(())
}

/// A real file or device node.
pub struct FileDevice {
    file: File,
}

impl FileDevice {
    /// Wrap an open file.
    #[must_use]
    pub const fn new(file: File) -> Self {
        Self { file }
    }
}

impl RawDevice for FileDevice {
    fn size(&mut self) -> io::Result<u64> {
        use io::Seek;
        self.file.seek(io::SeekFrom::End(0))
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read_at(buf, offset)
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<usize> {
        self.file.write_at(buf, offset)
    }
    fn sync(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }
}

/// In-memory device with fault injection, for tests and host tools.
#[derive(Debug, Clone, Default)]
pub struct MemDevice {
    /// Backing bytes.
    pub data: Vec<u8>,
    /// Fail every write once this many bytes have been accepted in total.
    pub fail_after: Option<u64>,
    /// Accept at most this many bytes per write call (a short write).
    pub max_write: Option<usize>,
    /// Bytes accepted so far.
    pub written: u64,
    /// Number of `sync` calls.
    pub syncs: usize,
}

impl MemDevice {
    /// A zero-filled device.
    #[must_use]
    pub fn zeroed(len: usize) -> Self {
        Self {
            data: vec![0; len],
            ..Self::default()
        }
    }
}

impl RawDevice for MemDevice {
    fn size(&mut self) -> io::Result<u64> {
        Ok(self.data.len() as u64)
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let Ok(start) = usize::try_from(offset) else {
            return Ok(0);
        };
        if start >= self.data.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.data.len() - start);
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        Ok(n)
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<usize> {
        let start = usize::try_from(offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "offset too large"))?;
        if start + buf.len() > self.data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "write beyond end of device",
            ));
        }
        let mut n = self.max_write.map_or(buf.len(), |m| m.min(buf.len()));
        if let Some(limit) = self.fail_after {
            if self.written >= limit {
                return Err(io::Error::other("injected write failure"));
            }
            n = n.min(usize::try_from(limit - self.written).unwrap_or(usize::MAX));
        }
        self.data[start..start + n].copy_from_slice(&buf[..n]);
        self.written += n as u64;
        Ok(n)
    }
    fn sync(&mut self) -> io::Result<()> {
        self.syncs += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_across_chunks() {
        let mut dev = MemDevice::zeroed(3 * IO_CHUNK);
        let data: Vec<u8> = (0..2 * IO_CHUNK + 5).map(|i| (i % 251) as u8).collect();
        write_all_at(&mut dev, 7, &data).unwrap();
        let mut back = vec![0; data.len()];
        read_exact_at(&mut dev, 7, &mut back).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn short_write_is_rejected() {
        let mut dev = MemDevice::zeroed(1024);
        dev.max_write = Some(10);
        let err = write_all_at(&mut dev, 0, &[1; 100]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WriteZero);
        assert_eq!(dev.written, 10);
    }

    #[test]
    fn injected_failure_and_eof() {
        let mut dev = MemDevice::zeroed(1024);
        dev.fail_after = Some(4);
        assert!(write_all_at(&mut dev, 0, &[1; 8]).is_err());
        let mut buf = [0; 16];
        let err = read_exact_at(&mut dev, 1020, &mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(write_all_at(&mut MemDevice::zeroed(4), 0, &[0; 8]).is_err());
    }

    #[test]
    fn file_device_round_trip() {
        let file = tempfile::tempfile().unwrap();
        file.set_len(4096).unwrap();
        let mut dev = FileDevice::new(file);
        assert_eq!(dev.size().unwrap(), 4096);
        write_all_at(&mut dev, 100, b"hello").unwrap();
        dev.sync().unwrap();
        let mut buf = [0; 5];
        read_exact_at(&mut dev, 100, &mut buf).unwrap();
        assert_eq!(&buf, b"hello");
    }
}
