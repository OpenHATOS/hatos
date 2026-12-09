//! Unix98 pseudo-terminal (`/dev/ptmx` + `/dev/pts/<n>`) implementation.

use crate::sync::IrqSpinLock;
use alloc::{collections::BTreeMap, sync::Arc, vec::Vec};
use kernel_core::{
    abi::{Termios, WinSize, errno, poll},
    ring::RingBuf,
};

const PTY_BUF_CAP: usize = 16 * 1024;
const PTY_COUNT_MAX: usize = 64;
const PTY_LINE_MAX: usize = 4096;
const ICRNL: u32 = 0x0100;
const OPOST: u32 = 0x0001;
const ONLCR: u32 = 0x0004;
const ICANON: u32 = 0x0002;
const ECHO: u32 = 0x0008;

/// Shared state for a Unix98 pseudo-terminal pair.
pub struct PtyPair {
    pub index: u32,
    pub locked: bool,
    pub master_open: bool,
    pub slave_opens: usize,
    pub slave_ever_opened: bool,
    pub master_to_slave: RingBuf,
    pub slave_to_master: RingBuf,
    pub eof_pending: usize,
    pub termios: Termios,
    pub winsize: WinSize,
    pub fg_pgrp: u32,
    line_buf: Vec<u8>,
}

impl PtyPair {
    fn try_new(index: u32) -> Result<Self, i64> {
        Ok(Self {
            index,
            locked: true,
            master_open: true,
            slave_opens: 0,
            slave_ever_opened: false,
            master_to_slave: RingBuf::try_new(PTY_BUF_CAP).map_err(|_| -errno::ENOMEM)?,
            slave_to_master: RingBuf::try_new(PTY_BUF_CAP).map_err(|_| -errno::ENOMEM)?,
            eof_pending: 0,
            termios: Termios::default(),
            winsize: WinSize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
            fg_pgrp: 0,
            line_buf: Vec::new(),
        })
    }

    /// Write bytes from the PTY master (SSH/emulator input) toward the slave process.
    pub fn master_write(&mut self, src: &[u8]) -> Result<usize, i64> {
        if self.slave_ever_opened && self.slave_opens == 0 {
            return Err(-errno::EIO);
        }
        let icanon = (self.termios.c_lflag & ICANON) != 0;
        let echo = (self.termios.c_lflag & ECHO) != 0;
        let icrnl = (self.termios.c_iflag & ICRNL) != 0;
        let eof_ch = self.termios.c_cc[4]; // VEOF (default 0x04 ^D)
        let erase_ch = self.termios.c_cc[2]; // VERASE (default 0x7f)

        for &raw in src {
            let b = if icrnl && raw == b'\r' { b'\n' } else { raw };
            if icanon {
                if b == eof_ch && eof_ch != 0 {
                    if self.line_buf.is_empty() {
                        self.eof_pending += 1;
                    } else {
                        self.master_to_slave
                            .try_write(&self.line_buf)
                            .map_err(|_| -errno::ENOMEM)?;
                        self.line_buf.clear();
                    }
                    continue;
                }
                if b == erase_ch || b == 0x08 {
                    if self.line_buf.pop().is_some() && echo {
                        self.slave_to_master
                            .try_write(b"\x08 \x08")
                            .map_err(|_| -errno::ENOMEM)?;
                    }
                    continue;
                }
                if !kernel_core::limits::fits(self.line_buf.len(), 1, PTY_LINE_MAX - 1)
                    && b != b'\n'
                {
                    continue; // Discard excess canonical input until a line terminator.
                }
                self.line_buf.try_reserve(1).map_err(|_| -errno::ENOSPC)?;
                self.line_buf.push(b);
                if echo {
                    if b == b'\n' {
                        self.echo_output(b"\n")?;
                    } else {
                        self.echo_output(&[b])?;
                    }
                }
                if b == b'\n' {
                    self.master_to_slave
                        .try_write(&self.line_buf)
                        .map_err(|_| -errno::ENOMEM)?;
                    self.line_buf.clear();
                }
            } else {
                self.master_to_slave
                    .try_write(&[b])
                    .map_err(|_| -errno::ENOMEM)?;
                if echo {
                    self.echo_output(&[b])?;
                }
            }
        }
        Ok(src.len())
    }

    fn echo_output(&mut self, data: &[u8]) -> Result<(), i64> {
        let onlcr = (self.termios.c_oflag & (OPOST | ONLCR)) == (OPOST | ONLCR);
        for &b in data {
            if onlcr && b == b'\n' {
                self.slave_to_master
                    .try_write(b"\r\n")
                    .map_err(|_| -errno::ENOMEM)?;
            } else {
                self.slave_to_master
                    .try_write(&[b])
                    .map_err(|_| -errno::ENOMEM)?;
            }
        }
        Ok(())
    }

    /// Non-blocking read from the PTY master (output written by the slave).
    pub fn master_read(&mut self, dst: &mut [u8]) -> Result<usize, i64> {
        if !self.slave_to_master.is_empty() {
            return Ok(self.slave_to_master.read(dst));
        }
        if self.slave_ever_opened && self.slave_opens == 0 {
            // Linux PTY master returns EIO when all slave descriptors have closed.
            return Err(-errno::EIO);
        }
        Err(-errno::EAGAIN)
    }

    /// Write bytes from the PTY slave process toward the master.
    pub fn slave_write(&mut self, src: &[u8]) -> Result<usize, i64> {
        if !self.master_open {
            return Err(-errno::EIO);
        }
        if self.slave_to_master.is_full() && !src.is_empty() {
            return Err(-errno::EAGAIN);
        }
        let onlcr = (self.termios.c_oflag & (OPOST | ONLCR)) == (OPOST | ONLCR);
        if !onlcr {
            let n = self
                .slave_to_master
                .try_write(src)
                .map_err(|_| -errno::ENOMEM)?;
            return if n == 0 && !src.is_empty() {
                Err(-errno::EAGAIN)
            } else {
                Ok(n)
            };
        }
        let mut written = 0usize;
        for &b in src {
            if b == b'\n' {
                if self.slave_to_master.free_space() < 2 {
                    break;
                }
                self.slave_to_master
                    .try_write(b"\r\n")
                    .map_err(|_| -errno::ENOMEM)?;
            } else {
                if self.slave_to_master.free_space() < 1 {
                    break;
                }
                self.slave_to_master
                    .try_write(&[b])
                    .map_err(|_| -errno::ENOMEM)?;
            }
            written += 1;
        }
        if written == 0 && !src.is_empty() {
            Err(-errno::EAGAIN)
        } else {
            Ok(written)
        }
    }

    /// Non-blocking read from the PTY slave (input written by the master).
    pub fn slave_read(&mut self, dst: &mut [u8]) -> Result<usize, i64> {
        if !self.master_to_slave.is_empty() {
            return Ok(self.master_to_slave.read(dst));
        }
        if self.eof_pending > 0 {
            self.eof_pending -= 1;
            return Ok(0);
        }
        if !self.master_open {
            return Ok(0);
        }
        Err(-errno::EAGAIN)
    }

    /// Poll readiness mask for the master descriptor.
    #[must_use]
    pub fn poll_master(&self, events: i16) -> i16 {
        let mut rev = 0i16;
        if !self.slave_to_master.is_empty() && (events & poll::POLLIN) != 0 {
            rev |= poll::POLLIN;
        }
        if self.slave_ever_opened && self.slave_opens == 0 {
            rev |= poll::POLLHUP;
            if (events & poll::POLLIN) != 0 {
                rev |= poll::POLLIN;
            }
        }
        if !self.master_to_slave.is_full() && (events & poll::POLLOUT) != 0 {
            rev |= poll::POLLOUT;
        }
        rev
    }

    /// Poll readiness mask for a slave descriptor.
    #[must_use]
    pub fn poll_slave(&self, events: i16) -> i16 {
        let mut rev = 0i16;
        if (!self.master_to_slave.is_empty() || self.eof_pending > 0)
            && (events & poll::POLLIN) != 0
        {
            rev |= poll::POLLIN;
        }
        if !self.master_open {
            rev |= poll::POLLHUP;
        }
        if !self.slave_to_master.is_full() && (events & poll::POLLOUT) != 0 {
            rev |= poll::POLLOUT;
        }
        rev
    }
}

struct PtyRegistry {
    next_index: u32,
    pairs: BTreeMap<u32, Arc<IrqSpinLock<PtyPair>>>,
}

static PTY_TABLE: IrqSpinLock<PtyRegistry> = IrqSpinLock::new(PtyRegistry {
    next_index: 0,
    pairs: BTreeMap::new(),
});

/// Allocate a new Unix98 PTY pair when opening `/dev/ptmx`.
///
/// # Errors
/// Returns `-ENOSPC` when the PTY quota is exhausted, or `-ENOMEM` on ring allocation failure.
pub fn alloc_pty() -> Result<Arc<IrqSpinLock<PtyPair>>, i64> {
    let mut table = PTY_TABLE.lock();
    if table.pairs.len() >= PTY_COUNT_MAX {
        return Err(-errno::ENOSPC);
    }
    let mut idx = table.next_index;
    while table.pairs.contains_key(&idx) {
        idx = idx.wrapping_add(1);
    }
    let pair = Arc::new(IrqSpinLock::new(PtyPair::try_new(idx)?));
    table.next_index = idx.wrapping_add(1);
    table.pairs.insert(idx, pair.clone());
    Ok(pair)
}

/// Open the slave end `/dev/pts/<index>` if it exists and has been unlocked (`TIOCSPTLCK`).
///
/// # Errors
/// Returns `-ENOENT` or `-EIO`.
pub fn open_slave(index: u32) -> Result<Arc<IrqSpinLock<PtyPair>>, i64> {
    let pair = PTY_TABLE
        .lock()
        .pairs
        .get(&index)
        .cloned()
        .ok_or(-errno::ENOENT)?;
    {
        let mut guard = pair.lock();
        if !guard.master_open || guard.locked {
            return Err(-errno::EIO);
        }
        guard.slave_opens += 1;
        guard.slave_ever_opened = true;
    }
    Ok(pair)
}

/// Remove a PTY index once both master and all slave references are closed.
pub fn cleanup_if_dead(index: u32) {
    let mut table = PTY_TABLE.lock();
    let remove = table.pairs.get(&index).is_some_and(|p| {
        let g = p.lock();
        !g.master_open && g.slave_opens == 0
    });
    if remove {
        table.pairs.remove(&index);
    }
}

/// Return active PTY indices for `/dev/pts` directory listing.
#[must_use]
pub fn active_indices() -> Vec<u32> {
    PTY_TABLE.lock().pairs.keys().copied().collect()
}

/// Return whether `/dev/pts/<index>` currently exists.
#[must_use]
pub fn exists(index: u32) -> bool {
    PTY_TABLE.lock().pairs.contains_key(&index)
}
