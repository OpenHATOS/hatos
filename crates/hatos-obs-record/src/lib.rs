//! Wire format for HATOS observability records.
//!
//! A record is UTF-8 text: one header line
//! `HATOS1 kind=<kind> sev=<sev> cpu=<n> pid=<n> tid=<n> t=<mono_ns> comm=<comm>`
//! followed by body lines. Bytes outside printable ASCII (and `\` itself) are
//! written as `\xNN`, so `comm` never contains a raw `\n`, `\r` or NUL. In the
//! body only `\n` is kept raw, as the line separator. A record that does not
//! fit ends with `\n...truncated\n`.
//!
//! [`encode`] never allocates. [`decode`] (feature `alloc`, on by default)
//! allocates and is for host and userland use.
//!
//! The kernel uses this crate through `kernel_core::obs::record`; the host
//! gateway (`hatos-otel-gateway`) uses it directly to decode panic datagrams.
#![cfg_attr(not(test), no_std)]

#[cfg(feature = "alloc")]
extern crate alloc;

#[cfg(feature = "alloc")]
use alloc::string::String;
#[cfg(feature = "alloc")]
use alloc::vec::Vec;

/// Current wire schema version (the `1` in `HATOS1`).
pub const SCHEMA_VERSION: u8 = 1;
/// Largest encoded record; fits one Ethernet-frame datagram.
pub const MAX_RECORD: usize = 1200;

const MAGIC: &str = "HATOS";
/// Suffix of a record that did not fit.
pub const MARKER: &[u8] = b"\n...truncated\n";

/// What kind of event a record describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Kernel panic.
    Panic,
    /// Unrecoverable fault.
    Fault,
    /// Stall or hang detected.
    Stall,
    /// Out of memory.
    Oom,
    /// Gap in the record stream.
    Gap,
    /// Ordinary log line.
    Log,
}

impl Kind {
    /// Wire name of the kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Panic => "panic",
            Self::Fault => "fault",
            Self::Stall => "stall",
            Self::Oom => "oom",
            Self::Gap => "gap",
            Self::Log => "log",
        }
    }

    /// Parse a wire name.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "panic" => Self::Panic,
            "fault" => Self::Fault,
            "stall" => Self::Stall,
            "oom" => Self::Oom,
            "gap" => Self::Gap,
            "log" => Self::Log,
            _ => return None,
        })
    }
}

/// Severity of a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Debug detail.
    Debug,
    /// Informational.
    Info,
    /// Warning.
    Warn,
    /// Error.
    Error,
    /// Fatal.
    Fatal,
}

impl Severity {
    /// Wire name of the severity.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Fatal => "fatal",
        }
    }

    /// Parse a wire name.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "debug" => Self::Debug,
            "info" => Self::Info,
            "warn" => Self::Warn,
            "error" => Self::Error,
            "fatal" => Self::Fatal,
            _ => return None,
        })
    }
}

/// A record to encode. `comm` and `body` are raw bytes; the encoder escapes them.
#[derive(Clone, Copy, Debug)]
pub struct Record<'a> {
    /// Event kind.
    pub kind: Kind,
    /// Severity.
    pub severity: Severity,
    /// CPU that produced the record.
    pub cpu: u8,
    /// Process id.
    pub pid: u32,
    /// Thread id.
    pub tid: u32,
    /// Monotonic time in nanoseconds.
    pub mono_ns: u64,
    /// Task name (raw bytes).
    pub comm: &'a [u8],
    /// Body text; lines are separated by `\n`.
    pub body: &'a [u8],
}

/// An owned, decoded record.
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedRecord {
    /// Event kind.
    pub kind: Kind,
    /// Severity.
    pub severity: Severity,
    /// CPU that produced the record.
    pub cpu: u8,
    /// Process id.
    pub pid: u32,
    /// Thread id.
    pub tid: u32,
    /// Monotonic time in nanoseconds.
    pub mono_ns: u64,
    /// Task name. Unescaped; if the unescaped bytes are not valid UTF-8 the
    /// escaped (`\xNN`) text is kept as is.
    pub comm: String,
    /// Body text, treated like `comm`, without the truncation marker.
    pub body: String,
    /// The encoder cut the record short.
    pub truncated: bool,
}

/// Why `decode` failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Header is a HATOS record of an unsupported schema version.
    Schema,
    /// Not a well-formed record.
    Malformed,
}

/// Two-pass writer: counts the full length, writes only what fits `cap`.
struct Writer<'a> {
    out: &'a mut [u8],
    pos: usize,
    cap: usize,
    total: usize,
    full: bool,
}

impl Writer<'_> {
    fn put(&mut self, b: &[u8]) {
        self.total += b.len();
        if !self.full && self.pos + b.len() <= self.cap {
            self.out[self.pos..self.pos + b.len()].copy_from_slice(b);
            self.pos += b.len();
        } else {
            self.full = true;
        }
    }

    fn put_num(&mut self, mut v: u64) {
        let mut buf = [0u8; 20];
        let mut i = buf.len();
        loop {
            i -= 1;
            buf[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        self.put(&buf[i..]);
    }

    fn put_escaped(&mut self, bytes: &[u8], keep_newline: bool) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for &b in bytes {
            if (0x20..0x7f).contains(&b) && b != b'\\' || (keep_newline && b == b'\n') {
                self.put(&[b]);
            } else {
                self.put(&[b'\\', b'x', HEX[(b >> 4) as usize], HEX[(b & 15) as usize]]);
            }
        }
    }
}

fn emit(rec: &Record<'_>, w: &mut Writer<'_>) {
    w.put(b"HATOS");
    w.put_num(u64::from(SCHEMA_VERSION));
    w.put(b" kind=");
    w.put(rec.kind.as_str().as_bytes());
    w.put(b" sev=");
    w.put(rec.severity.as_str().as_bytes());
    w.put(b" cpu=");
    w.put_num(u64::from(rec.cpu));
    w.put(b" pid=");
    w.put_num(u64::from(rec.pid));
    w.put(b" tid=");
    w.put_num(u64::from(rec.tid));
    w.put(b" t=");
    w.put_num(rec.mono_ns);
    w.put(b" comm=");
    w.put_escaped(rec.comm, false);
    w.put(b"\n");
    w.put_escaped(rec.body, true);
}

/// Encode `rec` into `out` without allocating. Returns the bytes written,
/// never more than `out.len()` or [`MAX_RECORD`]. If the record does not fit,
/// the output is cut and ends with `\n...truncated\n`. Returns 0 if the limit
/// is too small even for the marker.
pub fn encode(rec: &Record<'_>, out: &mut [u8]) -> usize {
    let limit = out.len().min(MAX_RECORD);
    let mut count = Writer {
        out: &mut [],
        pos: 0,
        cap: 0,
        total: 0,
        full: false,
    };
    emit(rec, &mut count);
    let total = count.total;
    let cap = if total <= limit {
        limit
    } else {
        limit.saturating_sub(MARKER.len())
    };
    if total > limit && limit < MARKER.len() {
        return 0;
    }
    let mut w = Writer {
        out,
        pos: 0,
        cap,
        total: 0,
        full: false,
    };
    emit(rec, &mut w);
    if total > limit {
        let end = w.pos + MARKER.len();
        w.out[w.pos..end].copy_from_slice(MARKER);
        return end;
    }
    w.pos
}

#[cfg(feature = "alloc")]
fn unescape(s: &str) -> Result<String, DecodeError> {
    let b = s.as_bytes();
    let mut raw = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' {
            let hex = b.get(i + 2..i + 4).ok_or(DecodeError::Malformed)?;
            if b[i + 1] != b'x' {
                return Err(DecodeError::Malformed);
            }
            let h = core::str::from_utf8(hex).map_err(|_| DecodeError::Malformed)?;
            raw.push(u8::from_str_radix(h, 16).map_err(|_| DecodeError::Malformed)?);
            i += 4;
        } else {
            raw.push(b[i]);
            i += 1;
        }
    }
    Ok(String::from_utf8(raw).unwrap_or_else(|_| String::from(s)))
}

#[cfg(feature = "alloc")]
fn field<'a>(tok: Option<&'a str>, key: &str) -> Result<&'a str, DecodeError> {
    tok.and_then(|t| t.strip_prefix(key))
        .and_then(|t| t.strip_prefix('='))
        .ok_or(DecodeError::Malformed)
}

#[cfg(feature = "alloc")]
fn num<T: core::str::FromStr>(tok: Option<&str>, key: &str) -> Result<T, DecodeError> {
    field(tok, key)?.parse().map_err(|_| DecodeError::Malformed)
}

/// Decode a record produced by [`encode`].
#[cfg(feature = "alloc")]
///
/// # Errors
/// [`DecodeError::Schema`] for a `HATOSn` header with `n` other than
/// [`SCHEMA_VERSION`]; [`DecodeError::Malformed`] for anything else invalid.
pub fn decode(buf: &[u8]) -> Result<DecodedRecord, DecodeError> {
    let text = core::str::from_utf8(buf).map_err(|_| DecodeError::Malformed)?;
    let (header, rest) = text.split_once('\n').ok_or(DecodeError::Malformed)?;
    let mut it = header.splitn(8, ' ');
    let magic = it
        .next()
        .and_then(|m| m.strip_prefix(MAGIC))
        .ok_or(DecodeError::Malformed)?;
    let ver: u8 = magic.parse().map_err(|_| DecodeError::Malformed)?;
    if ver != SCHEMA_VERSION {
        return Err(DecodeError::Schema);
    }
    let kind = Kind::parse(field(it.next(), "kind")?).ok_or(DecodeError::Malformed)?;
    let severity = Severity::parse(field(it.next(), "sev")?).ok_or(DecodeError::Malformed)?;
    let cpu = num(it.next(), "cpu")?;
    let pid = num(it.next(), "pid")?;
    let tid = num(it.next(), "tid")?;
    let mono_ns = num(it.next(), "t")?;
    let comm = unescape(field(it.next(), "comm")?)?;
    let marker = core::str::from_utf8(MARKER).unwrap_or("");
    let (body, truncated) = match rest.strip_suffix(marker) {
        Some(b) => (b, true),
        None if rest == &marker[1..] => ("", true),
        None => (rest, false),
    };
    Ok(DecodedRecord {
        kind,
        severity,
        cpu,
        pid,
        tid,
        mono_ns,
        comm,
        body: unescape(body)?,
        truncated,
    })
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use super::*;

    fn rec<'a>(comm: &'a [u8], body: &'a [u8]) -> Record<'a> {
        Record {
            kind: Kind::Panic,
            severity: Severity::Fatal,
            cpu: 2,
            pid: 7,
            tid: 8,
            mono_ns: 123_456,
            comm,
            body,
        }
    }

    #[test]
    fn encode_decode_roundtrip() {
        let mut out = [0u8; MAX_RECORD];
        let n = encode(&rec(b"init", b"line one\nline two"), &mut out);
        let d = decode(&out[..n]).unwrap();
        assert_eq!(d.kind, Kind::Panic);
        assert_eq!(d.severity, Severity::Fatal);
        assert_eq!((d.cpu, d.pid, d.tid, d.mono_ns), (2, 7, 8, 123_456));
        assert_eq!(d.comm, "init");
        assert_eq!(d.body, "line one\nline two");
        assert!(!d.truncated);
    }

    #[test]
    fn comm_with_newline_is_escaped() {
        let mut out = [0u8; MAX_RECORD];
        let n = encode(&rec(b"a\nb\x00\xff", b""), &mut out);
        let header = &out[..n];
        let s = core::str::from_utf8(header).unwrap();
        assert!(s.contains(r"comm=a\x0ab\x00\xff"));
        assert_eq!(header.split(|&b| b == b'\n').count(), 2);
        assert!(!header.contains(&0));
        assert!(!header.contains(&b'\r'));
    }

    #[test]
    fn oversize_body_truncates_with_marker() {
        let body = [b'x'; 4000];
        let mut out = [0u8; 5000];
        let n = encode(&rec(b"c", &body), &mut out);
        assert!(n <= MAX_RECORD);
        assert!(out[..n].ends_with(b"...truncated\n"));
        assert!(decode(&out[..n]).unwrap().truncated);
    }

    #[test]
    fn decode_rejects_unknown_schema() {
        let r = decode(b"HATOS9 kind=panic sev=fatal cpu=0 pid=0 tid=0 t=0 comm=x\n");
        assert_eq!(r.unwrap_err(), DecodeError::Schema);
    }

    #[test]
    fn decode_rejects_garbage() {
        assert_eq!(decode(b"hello world").unwrap_err(), DecodeError::Malformed);
        assert_eq!(decode(b"").unwrap_err(), DecodeError::Malformed);
        assert_eq!(
            decode(b"HATOS1 kind=bogus sev=fatal cpu=0 pid=0 tid=0 t=0 comm=x\n").unwrap_err(),
            DecodeError::Malformed
        );
    }
}
