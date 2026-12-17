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
/// Most frames recorded; more are dropped and the record is marked truncated.
const MAX_FRAMES: usize = 64;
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
    overflow: bool,
}

impl<'a> SliceWriter<'a> {
    /// Write into `buf` from the start.
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            overflow: false,
        }
    }

    /// Bytes stored so far.
    #[must_use]
    pub fn written(&self) -> usize {
        self.pos
    }

    fn put(&mut self, b: &[u8]) {
        let n = b.len().min(self.remaining());
        if n < b.len() {
            self.overflow = true;
        }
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
    } else {
        w.overflow = true;
    }
}

/// Write `\nbuild=<16 hex digits>` only if the whole line fits.
fn put_build(w: &mut SliceWriter<'_>, build: u64) {
    if w.remaining() >= 7 + 16 {
        let _ = write!(w, "\nbuild={build:016x}");
    } else {
        w.overflow = true;
    }
}

/// Assemble a panic record into `out` and return its length. Never allocates.
///
/// The header's `tid` is `pid`: the panic path has only the current process
/// ID, not a thread ID.
///
/// Body lines: `msg=<message>`, `loc=<file>:<line>` when `location` is given,
/// `build=<16 hex digits>` (the kernel build ID, see [`super::buildid`]),
/// then one `bt=0x<hex>` line per frame in the given order. If it does not
/// fit, or the message exceeds 256 bytes, or more than 64 frames are given,
/// the record ends with the visible `\n...truncated\n` marker (the same one
/// the encoder uses), so [`record::decode`] reports `truncated`.
#[expect(
    clippy::too_many_arguments,
    reason = "the record header fields come from separate arch-specific sources"
)]
pub fn build_panic_record(
    out: &mut [u8],
    cpu: u8,
    pid: u32,
    mono_ns: u64,
    comm: &[u8],
    build: u64,
    message: &fmt::Arguments<'_>,
    location: Option<(&str, u32)>,
    frames: &[u64],
) -> usize {
    let mut msg_buf = [0u8; MSG_CAP];
    let mut mw = SliceWriter::new(&mut msg_buf);
    let _ = mw.write_fmt(*message);
    let msg_len = mw.written();
    let mut lost = mw.overflow;

    let mut body_buf = [0u8; BODY_CAP];
    let mut bw = SliceWriter::new(&mut body_buf);
    let _ = bw.write_str("msg=");
    put_one_line(&mut bw, &msg_buf[..msg_len]);
    if let Some((file, line)) = location {
        let _ = bw.write_str("\nloc=");
        put_one_line(&mut bw, file.as_bytes());
        let _ = write!(bw, ":{line}");
    }
    put_build(&mut bw, build);
    lost |= frames.len() > MAX_FRAMES;
    for &f in frames.iter().take(MAX_FRAMES) {
        put_frame(&mut bw, f);
    }
    lost |= bw.overflow;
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
    let n = record::encode(&rec, out);
    if lost && !out[..n].ends_with(record::MARKER) {
        // Information was dropped before encoding: add the same visible
        // marker the encoder uses, cutting the tail if there is no room.
        let marker = record::MARKER;
        let cap = out.len().min(record::MAX_RECORD);
        if cap < marker.len() {
            return n;
        }
        let at = n.min(cap - marker.len());
        out[at..at + marker.len()].copy_from_slice(marker);
        return at + marker.len();
    }
    n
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
        let n = build_panic_record(&mut out, 1, 7, 99, b"init", BUILD, msg, loc, frames);
        (out, n)
    }
    const MAX_REC: usize = record::MAX_RECORD;
    const BUILD: u64 = 0x0011_2233_aabb_ccdd;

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
        assert!(s.contains("\nloc=a/b.rs:42\nbuild=00112233aabbccdd\n"));
        assert!(s.contains("\nbt=0x1000\nbt=0xdeadbeef"));
    }

    #[test]
    fn message_with_newline_is_escaped() {
        let (out, n) = build(&format_args!("one\ntwo\r"), None, &[1]);
        let s = core::str::from_utf8(&out[..n]).unwrap();
        let lines: Vec<&str> = s.lines().collect();
        assert_eq!(lines[1], "msg=one\\x5cx0atwo\\x5cx0d");
        let d = record::decode(&out[..n]).unwrap();
        assert!(d.body.starts_with("msg=one\\x0atwo\\x0d\n"));
        assert_eq!(lines[2], "build=00112233aabbccdd");
        assert_eq!(lines[3], "bt=0x1");
        assert!(!s.contains("loc="));
    }

    #[test]
    fn record_fits_max_record_with_64_frames() {
        let frames: Vec<u64> = (0..64).map(|i| 0xffff_0000_0000_0000 + i).collect();
        let (out, n) = build(&format_args!("many"), Some(("f.rs", 1)), &frames);
        assert!(n > 0 && n <= record::MAX_RECORD);
        let s = core::str::from_utf8(&out[..n]).unwrap();
        assert!(s.contains("bt=0xffff000000000000\n"));
        let d = record::decode(&out[..n]).unwrap();
        assert!(d.truncated);
        assert!(d.body.matches("bt=").count() < 64);
    }

    #[test]
    fn exactly_fitting_frames_are_all_kept() {
        let frames: Vec<u64> = (0..20).map(|i| 0x1000 + i).collect();
        let (out, n) = build(&format_args!("m"), None, &frames);
        let d = record::decode(&out[..n]).unwrap();
        assert!(!d.truncated);
        assert_eq!(d.body.matches("bt=").count(), 20);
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
    fn body_overflow_is_marked_truncated() {
        let frames: Vec<u64> = (0..64).map(|i| 0xffff_0000_0000_0000 + i).collect();
        let (out, n) = build(&format_args!("many"), Some(("f.rs", 1)), &frames);
        assert!(out[..n].ends_with(b"\n...truncated\n"));
        let d = record::decode(&out[..n]).unwrap();
        assert!(d.truncated);
        assert!(n <= record::MAX_RECORD);
    }

    #[test]
    fn long_message_is_marked_truncated() {
        let long = "x".repeat(400);
        let (out, n) = build(&format_args!("{long}"), Some(("f.rs", 1)), &[1, 2]);
        assert!(out[..n].ends_with(b"\n...truncated\n"));
        assert!(record::decode(&out[..n]).unwrap().truncated);
    }

    #[test]
    fn long_message_without_location_is_marked_truncated() {
        let long = "y".repeat(300);
        let (out, n) = build(&format_args!("{long}"), None, &[]);
        assert!(record::decode(&out[..n]).unwrap().truncated);
    }

    #[test]
    fn small_record_is_not_truncated() {
        let (out, n) = build(&format_args!("ok"), Some(("f.rs", 1)), &[1, 2, 3]);
        let d = record::decode(&out[..n]).unwrap();
        assert!(!d.truncated);
        assert_eq!(d.body.matches("bt=").count(), 3);
    }

    #[test]
    fn more_than_64_frames_is_marked_truncated() {
        let frames = [1u64; 70];
        let (out, n) = build(&format_args!("m"), None, &frames);
        assert!(record::decode(&out[..n]).unwrap().truncated);
    }

    #[test]
    fn enter_is_first_exactly_once_across_threads() {
        use std::sync::atomic::AtomicUsize;
        let state = PanicState::new();
        let firsts = AtomicUsize::new(0);
        std::thread::scope(|sc| {
            for _ in 0..8 {
                sc.spawn(|| {
                    for _ in 0..100 {
                        if state.enter() == Entry::First {
                            firsts.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                });
            }
        });
        assert_eq!(firsts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn build_line_is_whole_or_absent() {
        let long = "z\n".repeat(200);
        let file = "f".repeat(300);
        let (out, n) = build(&format_args!("{long}"), Some((&file, 1)), &[1]);
        let d = record::decode(&out[..n]).unwrap();
        assert!(d.truncated);
        let line = d.body.lines().find(|l| l.starts_with("build="));
        assert!(
            line.is_none_or(|l| l == "build=00112233aabbccdd"),
            "{line:?}"
        );
    }

    #[test]
    fn build_line_present_or_absent_never_cut() {
        // Long `loc=` values move the end of the body across the point where
        // `build=` stops fitting; both outcomes must occur and neither may
        // leave a partial build line.
        let (mut whole, mut absent) = (false, false);
        for len in 1040..1100 {
            let file = "f".repeat(len);
            let (out, n) = build(&format_args!("hi"), Some((&file, 1)), &[]);
            let d = record::decode(&out[..n]).unwrap();
            match d.body.lines().find(|l| l.starts_with("build")) {
                Some(line) => {
                    assert_eq!(line, "build=00112233aabbccdd", "loc length {len}");
                    whole = true;
                }
                None => {
                    assert!(d.truncated, "loc length {len}");
                    absent = true;
                }
            }
        }
        assert!(whole && absent, "whole={whole} absent={absent}");
    }

    #[test]
    fn record_decodes() {
        let (out, n) = build(&format_args!("hi"), Some(("x.rs", 3)), &[0xabc]);
        let d = record::decode(&out[..n]).unwrap();
        assert_eq!(d.kind, Kind::Panic);
        assert_eq!(d.severity, Severity::Fatal);
        assert_eq!(d.cpu, 1);
        assert_eq!(d.pid, 7);
        assert_eq!(d.comm, "init");
        assert!(!d.truncated);
        assert_eq!(
            d.body,
            "msg=hi\nloc=x.rs:3\nbuild=00112233aabbccdd\nbt=0xabc"
        );
    }
}
