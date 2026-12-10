//! Architecture-independent terminal state for a Unix98 PTY pair.

extern crate alloc;

use crate::{
    abi::{Termios, WinSize, errno, poll},
    ring::RingBuf,
};
use alloc::vec::Vec;

const PTY_BUF_CAP: usize = 16 * 1024;
/// Maximum concurrent Unix98 pseudo-terminal pairs.
pub const PTY_COUNT_MAX: usize = 64;
const PTY_LINE_MAX: usize = 4096;
const ICRNL: u32 = 0x0100;
const OPOST: u32 = 0x0001;
const ONLCR: u32 = 0x0004;
const ISIG: u32 = 0x0001;
const ECHOCTL: u32 = 0x0200;
const NOFLSH: u32 = 0x0080;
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
    pub session: Option<i32>,
    line_buf: Vec<u8>,
}

impl PtyPair {
    /// Create a locked pair with its master open.
    ///
    /// # Errors
    /// Returns `-ENOMEM` if either ring cannot be allocated.
    pub fn try_new(index: u32) -> Result<Self, i64> {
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
            session: None,
            line_buf: Vec::new(),
        })
    }

    /// Write bytes from the PTY master (SSH/emulator input) toward the slave process.
    ///
    /// # Errors
    /// Returns `-EIO` after the last slave closes, or an allocation error.
    pub fn master_write(&mut self, src: &[u8]) -> Result<usize, i64> {
        self.master_write_with_interrupt(src, || false)
    }

    /// Write master input, routing VINTR to an attached foreground group.
    ///
    /// The callback returns whether the terminal has a signal recipient.
    ///
    /// # Errors
    /// Returns `-EIO` after the last slave closes, or an allocation error.
    pub fn master_write_with_interrupt(
        &mut self,
        src: &[u8],
        mut interrupt: impl FnMut() -> bool,
    ) -> Result<usize, i64> {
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
            let vintr = self.termios.c_cc[0];
            if self.termios.c_lflag & ISIG != 0 && vintr != 0 && b == vintr && interrupt() {
                self.flush_interrupt_input(b, echo)?;
                continue;
            }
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
                if !crate::limits::fits(self.line_buf.len(), 1, PTY_LINE_MAX - 1) && b != b'\n' {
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

    fn flush_interrupt_input(&mut self, byte: u8, echo: bool) -> Result<(), i64> {
        if self.termios.c_lflag & NOFLSH == 0 {
            self.line_buf.clear();
            self.master_to_slave.clear();
            self.slave_to_master.clear();
            self.eof_pending = 0;
        }
        if echo {
            if self.termios.c_lflag & ECHOCTL != 0 && (byte < b' ' || byte == 0x7f) {
                self.echo_output(&[b'^', byte ^ 0x40])?;
            } else {
                self.echo_output(&[byte])?;
            }
        }
        Ok(())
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
    ///
    /// # Errors
    /// Returns `-EAGAIN` when no output is ready or `-EIO` after the last slave closes.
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
    ///
    /// # Errors
    /// Returns `-EIO` if the master is closed, `-EAGAIN` if the buffer is full, or `-ENOMEM` on allocation failure.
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
    ///
    /// # Errors
    /// Returns `-EAGAIN` when the master is open and no input is ready.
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
