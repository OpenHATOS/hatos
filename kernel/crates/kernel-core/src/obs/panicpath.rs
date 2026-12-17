//! Panic-path record assembly and re-entrancy guard.
//!
//! Runs inside the kernel panic handler, so nothing here allocates, locks or
//! uses `std`. Stack use of [`build_panic_record`] is bounded: a 256-byte
//! message scratch buffer plus a 1100-byte body buffer, about 1.4 KiB in
//! total including locals. Callers must check that the panic stack has that
//! much headroom, plus the output buffer they pass in.
//!
//! The message and file name are written with `\n` and `\r` replaced by the
//! literal text `\x0a` / `\x0d`, so a multi-line message stays on one `msg=`
//! line. The record encoder then escapes the backslash, so the decoded body
//! shows `\x5cx0a` on the wire and `\x0a` after decoding.

use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

use super::record::{self, Kind, Record, Severity};

/// Fixed line written when the panic handler is entered a second time.
pub const REENTRANT_LINE: &[u8] = b"HATOS panic: re-entered\n";

const MSG_CAP: usize = 256;
const BODY_CAP: usize = 1100;

/// Result of [`PanicState::enter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// First entry: build and send the full panic record.
    First,
    /// A panic happened while panicking: write [`REENTRANT_LINE`] and halt.
    Reentrant,
}

/// Once-only guard for the panic handler.
pub struct PanicState {
    entered: AtomicBool,
}

impl PanicState {
    /// A guard that has not been entered.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entered: AtomicBool::new(false),
        }
    }

    /// Returns [`Entry::First`] exactly once, [`Entry::Reentrant`] afterwards.
    pub fn enter(&self) -> Entry {
        match self
            .entered
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => Entry::First,
            Err(_) => Entry::Reentrant,
        }
    }
}

impl Default for PanicState {
    fn default() -> Self {
        Self::new()
    }
}

/// `core::fmt::Write` over a byte slice. Output that does not fit is dropped
/// silently; `write_str` never returns `Err`.
pub struct SliceWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> SliceWriter<'a> {
    /// Write into `buf` from the start.
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Bytes stored so far.
    #[must_use]
    pub fn written(&self) -> usize {
        self.pos
    }

    fn put(&mut self, b: &[u8]) {
        let n = b.len().min(self.remaining());
        self.buf[self.pos..self.pos + n].copy_from_slice(&b[..n]);
        self.pos += n;
    }

    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }
}

impl Write for SliceWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.put(s.as_bytes());
        Ok(())
    }
}

/// Copy `bytes` into `w`, replacing `\n` and `\r` with literal `\x0a`/`\x0d`.
fn put_one_line(w: &mut SliceWriter<'_>, bytes: &[u8]) {
    for &b in bytes {
        match b {
            b'\n' => w.put(b"\\x0a"),
            b'\r' => w.put(b"\\x0d"),
            _ => w.put(&[b]),
        }
    }
}

/// Write `\nbt=0x<hex>` only if the whole line fits.
fn put_frame(w: &mut SliceWriter<'_>, frame: u64) {
    let digits = ((64 - frame.leading_zeros() as usize).div_ceil(4)).max(1);
    if w.remaining() >= 6 + digits {
        let _ = write!(w, "\nbt=0x{frame:x}");
    }
}

/// Assemble a panic record into `out` and return its length. Never allocates.
///
/// Body lines: `msg=<message>`, `loc=<file>:<line>` when `location` is given,
/// then one `bt=0x<hex>` line per frame in the given order. If it does not
/// fit, trailing frames are dropped and the record encoder adds its
/// truncation marker when the whole record exceeds `out` or `MAX_RECORD`.
#[allow(clippy::too_many_arguments)]
pub fn build_panic_record(
    out: &mut [u8],
    cpu: u8,
    pid: u32,
    mono_ns: u64,
    comm: &[u8],
    message: &fmt::Arguments<'_>,
    location: Option<(&str, u32)>,
    frames: &[u64],
) -> usize {
    let mut msg_buf = [0u8; MSG_CAP];
    let mut mw = SliceWriter::new(&mut msg_buf);
    let _ = mw.write_fmt(*message);
    let msg_len = mw.written();

    let mut body_buf = [0u8; BODY_CAP];
    let mut bw = SliceWriter::new(&mut body_buf);
    let _ = bw.write_str("msg=");
    put_one_line(&mut bw, &msg_buf[..msg_len]);
    if let Some((file, line)) = location {
        let _ = bw.write_str("\nloc=");
        put_one_line(&mut bw, file.as_bytes());
        let _ = write!(bw, ":{line}");
    }
    for &f in frames {
        put_frame(&mut bw, f);
    }
    let body_len = bw.written();

    let rec = Record {
        kind: Kind::Panic,
        severity: Severity::Fatal,
        cpu,
        pid,
        tid: pid,
        mono_ns,
        comm,
        body: &body_buf[..body_len],
    };
    record::encode(&rec, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(
        msg: &fmt::Arguments<'_>,
        loc: Option<(&str, u32)>,
        frames: &[u64],
    ) -> (Vec<u8>, usize) {
        let mut out = vec![0u8; MAX_REC];
        let n = build_panic_record(&mut out, 1, 7, 99, b"init", msg, loc, frames);
        (out, n)
    }
    const MAX_REC: usize = record::MAX_RECORD;

    #[test]
    fn second_enter_is_reentrant() {
        let s = PanicState::new();
        assert_eq!(s.enter(), Entry::First);
        assert_eq!(s.enter(), Entry::Reentrant);
        assert_eq!(s.enter(), Entry::Reentrant);
    }

    #[test]
    fn reentrant_line_ends_with_newline_and_has_no_nul() {
        assert_eq!(REENTRANT_LINE.last(), Some(&b'\n'));
        assert!(!REENTRANT_LINE.contains(&0));
    }

    #[test]
    fn panic_record_contains_message_location_and_frames() {
        let (out, n) = build(
            &format_args!("boom {}", 5),
            Some(("a/b.rs", 42)),
            &[0x1000, 0xdead_beef],
        );
        let s = core::str::from_utf8(&out[..n]).unwrap();
        assert!(s.starts_with("HATOS1 kind=panic sev=fatal"));
        assert!(s.contains("\nmsg=boom 5\n"));
        assert!(s.contains("\nloc=a/b.rs:42\n"));
        assert!(s.contains("\nbt=0x1000\nbt=0xdeadbeef"));
    }

    #[test]
    fn message_with_newline_is_escaped() {
        let (out, n) = build(&format_args!("one\ntwo\r"), None, &[1]);
        let s = core::str::from_utf8(&out[..n]).unwrap();
        let lines: Vec<&str> = s.lines().collect();
        assert!(lines[1].starts_with("msg=one"));
        assert!(lines[1].contains("x0a") && lines[1].contains("two"));
        assert_eq!(lines[2], "bt=0x1");
        assert!(!s.contains("loc="));
    }

    #[test]
    fn record_fits_max_record_with_64_frames() {
        let frames: Vec<u64> = (0..64).map(|i| 0xffff_0000_0000_0000 + i).collect();
        let (out, n) = build(&format_args!("many"), Some(("f.rs", 1)), &frames);
        assert!(n > 0 && n <= record::MAX_RECORD);
        let s = core::str::from_utf8(&out[..n]).unwrap();
        assert!(s.contains("bt=0xffff000000000000\n"));
    }

    #[test]
    fn slice_writer_truncates_instead_of_erroring() {
        let mut buf = [0u8; 4];
        let mut w = SliceWriter::new(&mut buf);
        assert!(w.write_str("abcdefgh").is_ok());
        assert!(w.write_str("x").is_ok());
        assert_eq!(w.written(), 4);
        assert_eq!(&buf, b"abcd");
    }

    #[test]
    fn record_decodes() {
        let (out, n) = build(&format_args!("hi"), Some(("x.rs", 3)), &[0xabc]);
        let d = record::decode(&out[..n]).unwrap();
        assert_eq!(d.kind, Kind::Panic);
        assert_eq!(d.severity, Severity::Fatal);
        assert!(d.body.contains("msg=") && d.body.contains("bt="));
    }
}
