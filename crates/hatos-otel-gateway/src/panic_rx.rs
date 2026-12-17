//! UDP receiver for HATOS kernel panic datagrams.
//!
//! A panicking HATOS kernel sends each `HATOS1` record (see
//! `hatos_obs_record`) as one UDP datagram to `hatos.panic=IP:PORT`
//! (port [`PANIC_PORT`] by convention). This module checks and decodes the
//! datagram and turns it into a [`LogRecord`] for the `OpenObserve`
//! [`STREAM`] stream. Datagrams over [`MAX_DATAGRAM`] bytes, without the
//! `HATOS` magic, of another schema version, malformed, or beyond
//! [`RATE_PER_SECOND`] per second from one peer address are dropped and
//! counted in [`Stats`].
//!
//! The rate limit is keyed on the source address, which UDP does not
//! authenticate. It bounds load, not abuse: a spoofed source can use up a
//! real sender's budget, and spoofing at least `MAX_PEERS` addresses in one
//! window fills the table so that new senders are dropped until it ends.

use hatos_obs_record::{self as record, DecodeError, DecodedRecord, SCHEMA_VERSION};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// UDP port the gateway receives panic datagrams on.
pub const PANIC_PORT: u16 = 6600;
/// Largest datagram accepted (one Ethernet MTU).
pub const MAX_DATAGRAM: usize = 1500;
/// Datagrams accepted per second from one peer address.
pub const RATE_PER_SECOND: u32 = 20;
/// `OpenObserve` stream that accepted records go to.
pub const STREAM: &str = "hatos_events";
/// Peers tracked by the rate limiter; datagrams from further peers are dropped.
const MAX_PEERS: usize = 4096;
const WINDOW: Duration = Duration::from_secs(1);

/// Why a datagram was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    /// Larger than [`MAX_DATAGRAM`].
    Oversize,
    /// Does not start with `HATOS`.
    BadMagic,
    /// A `HATOS` record of a schema version other than [`SCHEMA_VERSION`].
    Schema,
    /// A `HATOS1` header that does not decode.
    Malformed,
    /// Over [`RATE_PER_SECOND`] from this peer in the current second.
    RateLimited,
}

impl Reject {
    /// Short name used in log lines.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Oversize => "oversize",
            Self::BadMagic => "bad magic",
            Self::Schema => "unsupported schema",
            Self::Malformed => "malformed",
            Self::RateLimited => "rate limited",
        }
    }
}

/// One accepted panic record, ready for the [`STREAM`] stream.
///
/// `comm` and `body` hold no raw control characters: they are written as
/// `\xNN` (the body keeps `\n` as its line separator).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogRecord {
    /// Peer IP address the datagram came from.
    pub host_name: String,
    /// Receipt time, microseconds since the Unix epoch.
    pub received_us: u64,
    /// The decoded record, with `comm` and `body` sanitised.
    pub record: DecodedRecord,
}

impl LogRecord {
    /// The record as one JSON object for `OpenObserve`'s `_json` ingest API.
    #[must_use]
    pub fn to_json(&self) -> String {
        let r = &self.record;
        serde_json::json!({
            "_timestamp": self.received_us,
            "host_name": self.host_name,
            "source": "kernel",
            "schema": SCHEMA_VERSION,
            "kind": r.kind.as_str(),
            "severity": r.severity.as_str(),
            "cpu": r.cpu,
            "pid": r.pid,
            "tid": r.tid,
            "mono_ns": r.mono_ns,
            "comm": r.comm,
            "body": r.body,
            "truncated": r.truncated,
        })
        .to_string()
    }
}

/// Unicode bidirectional controls: they reorder how a viewer shows the text
/// around them, so a stored record could display differently from its bytes.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Write every control character (other than `\n` when `keep_newline`) and
/// every bidirectional control as `\xNN` (one per UTF-8 byte).
fn sanitise(text: &str, keep_newline: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if (c.is_control() && !(keep_newline && c == '\n')) || is_bidi_control(c) {
            let mut bytes = [0u8; 4];
            for b in c.encode_utf8(&mut bytes).bytes() {
                let _ = write!(out, "\\x{b:02x}");
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Check and decode one datagram from `peer`.
///
/// # Errors
/// [`Reject::Oversize`], [`Reject::BadMagic`], [`Reject::Schema`] or
/// [`Reject::Malformed`]; rate limiting is the caller's job ([`RateLimiter`]).
pub fn handle_datagram(buf: &[u8], peer: SocketAddr) -> Result<LogRecord, Reject> {
    if buf.len() > MAX_DATAGRAM {
        return Err(Reject::Oversize);
    }
    if !buf.starts_with(b"HATOS") {
        return Err(Reject::BadMagic);
    }
    let mut decoded = record::decode(buf).map_err(|e| match e {
        DecodeError::Schema => Reject::Schema,
        DecodeError::Malformed => Reject::Malformed,
    })?;
    decoded.comm = sanitise(&decoded.comm, false);
    decoded.body = sanitise(&decoded.body, true);
    let received_us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
    Ok(LogRecord {
        host_name: peer.ip().to_string(),
        received_us,
        record: decoded,
    })
}

/// Fixed one-second window per peer address, for at most `MAX_PEERS` peers
/// (see the module docs on spoofed sources).
#[derive(Debug, Default)]
pub struct RateLimiter {
    peers: HashMap<IpAddr, (Instant, u32)>,
}

impl RateLimiter {
    /// Whether one more datagram from `ip` at `now` is allowed.
    pub fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        if !self.peers.contains_key(&ip) && self.peers.len() >= MAX_PEERS {
            self.peers
                .retain(|_, (start, _)| now.saturating_duration_since(*start) < WINDOW);
            if self.peers.len() >= MAX_PEERS {
                return false;
            }
        }
        let (start, count) = self.peers.entry(ip).or_insert((now, 0));
        if now.saturating_duration_since(*start) >= WINDOW {
            *start = now;
            *count = 0;
        }
        if *count >= RATE_PER_SECOND {
            return false;
        }
        *count += 1;
        true
    }
}

/// Counts of accepted and dropped datagrams.
#[derive(Debug, Default)]
pub struct Stats {
    /// Datagrams decoded and handed to the exporter.
    pub accepted: AtomicU64,
    /// Dropped as [`Reject::Oversize`].
    pub oversize: AtomicU64,
    /// Dropped as [`Reject::BadMagic`].
    pub bad_magic: AtomicU64,
    /// Dropped as [`Reject::Schema`].
    pub schema: AtomicU64,
    /// Dropped as [`Reject::Malformed`].
    pub malformed: AtomicU64,
    /// Dropped as [`Reject::RateLimited`].
    pub rate_limited: AtomicU64,
    /// Accepted but not stored by `OpenObserve`.
    pub export_failed: AtomicU64,
}

impl Stats {
    /// Count one drop; returns the new count for that reason.
    pub fn count(&self, reject: Reject) -> u64 {
        let counter = match reject {
            Reject::Oversize => &self.oversize,
            Reject::BadMagic => &self.bad_magic,
            Reject::Schema => &self.schema,
            Reject::Malformed => &self.malformed,
            Reject::RateLimited => &self.rate_limited,
        };
        counter.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// Receive and handle one datagram. `export` returns whether the record was stored.
fn receive_one(
    socket: &UdpSocket,
    limiter: &mut RateLimiter,
    stats: &Stats,
    export: &mut impl FnMut(&LogRecord) -> bool,
) -> std::io::Result<()> {
    // One byte over the limit is enough to see that a datagram is oversize.
    let mut buf = [0u8; MAX_DATAGRAM + 1];
    let (len, peer) = socket.recv_from(&mut buf)?;
    let result = if limiter.allow(peer.ip(), Instant::now()) {
        handle_datagram(&buf[..len], peer)
    } else {
        Err(Reject::RateLimited)
    };
    match result {
        Ok(record) => {
            stats.accepted.fetch_add(1, Ordering::Relaxed);
            eprintln!(
                "hatos-otel-gateway: {} record from {peer}",
                record.record.kind.as_str()
            );
            if !export(&record) {
                let n = stats.export_failed.fetch_add(1, Ordering::Relaxed) + 1;
                eprintln!(
                    "hatos-otel-gateway: could not store panic record from {peer} ({n} failed)"
                );
            }
        }
        Err(reject) => {
            let n = stats.count(reject);
            // Log the 1st, 2nd, 4th, 8th, ... drop of each kind so a flood cannot fill the journal.
            if n.is_power_of_two() {
                eprintln!(
                    "hatos-otel-gateway: dropped panic datagram from {peer}: {} ({n} so far)",
                    reject.as_str()
                );
            }
        }
    }
    Ok(())
}

/// Receive panic datagrams on `socket` forever, passing accepted records to `export`.
pub fn serve(socket: &UdpSocket, stats: &Stats, mut export: impl FnMut(&LogRecord) -> bool) {
    let mut limiter = RateLimiter::default();
    loop {
        if let Err(error) = receive_one(socket, &mut limiter, stats, &mut export) {
            eprintln!("hatos-otel-gateway: panic receiver: {error}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hatos_obs_record::{Kind, Record, Severity, encode};
    use std::sync::{Arc, mpsc};

    fn peer() -> SocketAddr {
        "192.0.2.7:40000".parse().unwrap()
    }

    fn datagram(comm: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = [0u8; record::MAX_RECORD];
        let n = encode(
            &Record {
                kind: Kind::Panic,
                severity: Severity::Fatal,
                cpu: 1,
                pid: 42,
                tid: 43,
                mono_ns: 987_654_321,
                comm,
                body,
            },
            &mut out,
        );
        out[..n].to_vec()
    }

    #[test]
    fn valid_panic_datagram_becomes_event() {
        let buf = datagram(b"init", b"msg=boom\nloc=src/main.rs:1:1\nbt=0xffff0000");
        let event = handle_datagram(&buf, peer()).unwrap();
        assert_eq!(event.host_name, "192.0.2.7");
        assert_eq!(event.record.kind, Kind::Panic);
        assert_eq!(event.record.comm, "init");
        let json: serde_json::Value = serde_json::from_str(&event.to_json()).unwrap();
        assert_eq!(json["host_name"], "192.0.2.7");
        assert_eq!(json["kind"], "panic");
        assert_eq!(json["severity"], "fatal");
        assert_eq!(json["schema"], 1);
        assert_eq!(
            (json["cpu"].as_u64(), json["pid"].as_u64()),
            (Some(1), Some(42))
        );
        assert_eq!(json["tid"], 43);
        assert_eq!(json["mono_ns"], 987_654_321_u64);
        assert_eq!(json["comm"], "init");
        assert_eq!(json["body"], "msg=boom\nloc=src/main.rs:1:1\nbt=0xffff0000");
        assert_eq!(json["truncated"], false);
        assert!(json["_timestamp"].as_u64().unwrap() > 0);
    }

    #[test]
    fn oversize_datagram_rejected() {
        let mut buf = datagram(b"init", b"msg=x");
        buf.resize(MAX_DATAGRAM + 1, b'x');
        assert_eq!(handle_datagram(&buf, peer()), Err(Reject::Oversize));
        buf.truncate(MAX_DATAGRAM);
        assert_ne!(handle_datagram(&buf, peer()), Err(Reject::Oversize));
    }

    #[test]
    fn bad_magic_rejected() {
        assert_eq!(
            handle_datagram(b"hello world\n", peer()),
            Err(Reject::BadMagic)
        );
        assert_eq!(handle_datagram(b"", peer()), Err(Reject::BadMagic));
        assert_eq!(
            handle_datagram(
                b"HATOS9 kind=panic sev=fatal cpu=0 pid=0 tid=0 t=0 comm=x\n",
                peer()
            ),
            Err(Reject::Schema)
        );
        assert_eq!(
            handle_datagram(b"HATOS1 kind=bogus\n", peer()),
            Err(Reject::Malformed)
        );
    }

    #[test]
    fn rate_limit_drops_excess_per_peer() {
        let mut limiter = RateLimiter::default();
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        let t0 = Instant::now();
        for _ in 0..RATE_PER_SECOND {
            assert!(limiter.allow(a, t0));
        }
        assert!(!limiter.allow(a, t0 + Duration::from_millis(999)));
        // Another peer has its own budget.
        assert!(limiter.allow(b, t0));
        // The next second starts a new window.
        assert!(limiter.allow(a, t0 + WINDOW));
    }

    #[test]
    fn rate_limiter_bounds_tracked_peers() {
        let mut limiter = RateLimiter::default();
        let t0 = Instant::now();
        for i in 0..MAX_PEERS {
            let ip = IpAddr::from(u32::try_from(i).unwrap().to_be_bytes());
            assert!(limiter.allow(ip, t0));
        }
        let extra: IpAddr = "198.51.100.1".parse().unwrap();
        assert!(!limiter.allow(extra, t0), "table full within the window");
        assert!(
            limiter.allow(extra, t0 + WINDOW),
            "expired peers are pruned"
        );
    }

    #[test]
    fn control_bytes_in_comm_do_not_reach_stream_field_unescaped() {
        let buf = datagram(b"evil\n\r\x00\x1b[2Jname", b"msg=a\x07b\nline2\r");
        let event = handle_datagram(&buf, peer()).unwrap();
        assert_eq!(event.record.comm, r"evil\x0a\x0d\x00\x1b[2Jname");
        assert_eq!(event.record.body, "msg=a\\x07b\nline2\\x0d");
        let json: serde_json::Value = serde_json::from_str(&event.to_json()).unwrap();
        let comm = json["comm"].as_str().unwrap();
        assert!(!comm.chars().any(char::is_control), "{comm:?}");
        let body = json["body"].as_str().unwrap();
        assert!(
            !body.chars().any(|c| c.is_control() && c != '\n'),
            "{body:?}"
        );
    }

    #[test]
    fn bidi_controls_are_escaped() {
        // U+202E RIGHT-TO-LEFT OVERRIDE and U+2066 LEFT-TO-RIGHT ISOLATE.
        let buf = datagram("a\u{202e}b".as_bytes(), "msg=x\u{2066}y\u{e9}".as_bytes());
        let event = handle_datagram(&buf, peer()).unwrap();
        assert_eq!(event.record.comm, r"a\xe2\x80\xaeb");
        // Other non-ASCII text is kept.
        assert_eq!(event.record.body, "msg=x\\xe2\\x81\\xa6y\u{e9}");
    }

    #[test]
    fn stats_count_each_reject() {
        let stats = Stats::default();
        for reject in [
            Reject::Oversize,
            Reject::BadMagic,
            Reject::Schema,
            Reject::Malformed,
            Reject::RateLimited,
        ] {
            assert_eq!(stats.count(reject), 1, "{}", reject.as_str());
        }
        assert_eq!(stats.count(Reject::Oversize), 2);
    }

    #[test]
    fn listener_exports_accepted_and_counts_dropped() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        let stats = Arc::new(Stats::default());
        let (tx, rx) = mpsc::channel();
        let served = Arc::clone(&stats);
        std::thread::spawn(move || {
            let mut first = true;
            serve(&socket, &served, move |record| {
                tx.send(record.clone()).unwrap();
                // The first export fails, as if OpenObserve were down.
                !std::mem::take(&mut first)
            });
        });
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(b"not a record", addr).unwrap();
        sender.send_to(&[b'H'; MAX_DATAGRAM + 100], addr).unwrap();
        let good = datagram(b"init", b"msg=boom");
        for _ in 0..=RATE_PER_SECOND {
            sender.send_to(&good, addr).unwrap();
        }
        let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(first.host_name, "127.0.0.1");
        let deadline = Instant::now() + Duration::from_secs(5);
        while stats.rate_limited.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(stats.bad_magic.load(Ordering::Relaxed), 1);
        assert_eq!(stats.oversize.load(Ordering::Relaxed), 1);
        assert_eq!(stats.export_failed.load(Ordering::Relaxed), 1);
        // The two rejected datagrams share the peer's budget.
        assert_eq!(
            stats.accepted.load(Ordering::Relaxed),
            u64::from(RATE_PER_SECOND - 2)
        );
        assert_eq!(stats.rate_limited.load(Ordering::Relaxed), 3);
    }
}
