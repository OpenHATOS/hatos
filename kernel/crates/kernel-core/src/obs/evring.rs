//! Lock-free, drop-oldest event ring: the kernel flight recorder.
//!
//! [`EventRing`] holds the last `N` records in fixed slots of [`SLOT`] bytes.
//! All state lives inside the struct, so the ring can be a `static` in `.bss`.
//! [`EventRing::push`] never allocates, never takes a lock and never waits for
//! another writer, so it is safe from any context: normal code, interrupt,
//! fault and panic handlers, on any CPU, and re-entrantly on the same CPU.
//! A record longer than [`SLOT`] is stored truncated and ends with the record
//! format's truncation marker (`\n...truncated\n`); the panic path writes the
//! full record to serial and screen separately.
//!
//! # Protocol (per-slot seqlock)
//!
//! A global counter `head` hands out sequence numbers. Sequence `seq` lives in
//! slot `seq % N`. Each slot has a stamp: `0` is empty, `2 * (seq + 1)` (even)
//! means `seq` is published, and `2 * (seq + 1) + 1` (odd) means the writer of
//! `seq` is copying.
//!
//! Writer:
//! 1. `seq = head.fetch_add(1)`.
//! 2. Claim the slot: compare-and-swap the stamp from an *even* stamp of an
//!    older sequence to `writing(seq)`. If the stamp is odd (another writer is
//!    still copying into this slot, for example the code this fault handler
//!    interrupted) or already belongs to a newer sequence, the writer does not
//!    wait: it drops its record and raises the slot's `dropped` mark so
//!    readers report [`ReadResult::Lost`]. A claim retries at most
//!    [`CLAIM_ATTEMPTS`] times, and only when another writer published in
//!    between, so `push` is bounded.
//! 3. Copy length and payload words, then store `published(seq)`.
//!
//! Only the claiming writer touches a slot's payload, so payload stores never
//! interleave between writers.
//!
//! Reader of `seq`: load the stamp; if it is `published(seq)`, copy the
//! payload, then load the stamp again. Equal stamps mean the copy is intact.
//! A stamp of a newer sequence (or a `dropped` mark at or past `seq`) means
//! [`ReadResult::Lost`]; an odd stamp for `seq`, or an older stamp with no
//! drop mark, means [`ReadResult::NotYet`]. A torn slot therefore never reads
//! as data.
//!
//! # Memory orderings
//!
//! The payload is stored in `AtomicU64` words (and an `AtomicUsize` length),
//! so concurrent reads during a write are not data races and the module needs
//! no `unsafe`. Orderings follow the standard fence-based seqlock:
//!
//! * Claim CAS: `Acquire` on success, so this writer's payload stores come
//!   after the previous owner's payload stores (which precede its `Release`
//!   publish) in each word's modification order. `Relaxed` on failure: the
//!   writer only inspects the value.
//! * `fence(Release)` after the claim: a reader that observes any of this
//!   writer's payload stores and then runs `fence(Acquire)` is guaranteed to
//!   see the odd stamp (or a later one) on its second stamp load, so it
//!   rejects the copy.
//! * Payload stores and loads: `Relaxed`; the fences and stamps order them.
//! * Publish: `Release` store of the even stamp, paired with the reader's
//!   `Acquire` first stamp load, so a reader that sees `published(seq)` sees
//!   the whole payload of `seq`.
//! * Reader: `fence(Acquire)` between the payload loads and the second
//!   (`Relaxed`) stamp load, completing the pairing above.
//! * `dropped`: `fetch_max` with `Release`, loaded with `Acquire`. It is only
//!   advisory (it turns `NotYet` into `Lost`), never used to accept data.
//! * `head`: `Relaxed`. Uniqueness of sequence numbers comes from the atomic
//!   read-modify-write itself; no data is published through `head`.
//!
//! On `AArch64` without LSE atomics, `fetch_add` and the CAS are LL/SC loops.
//! An interrupt between the load-exclusive and store-exclusive only makes the
//! store-exclusive fail and retry, so the same-CPU re-entrant case stays
//! lock-free.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};

use super::record::MARKER;

/// Bytes stored per record. Longer records are truncated with the marker.
pub const SLOT: usize = 256;

const WORDS: usize = SLOT / 8;
const _: () = assert!(SLOT.is_multiple_of(8) && SLOT > MARKER.len());

/// Most claim attempts per push before the record is dropped. A retry only
/// happens when another writer published into the slot between our load and
/// our CAS, so this bounds `push` without affecting normal operation.
pub const CLAIM_ATTEMPTS: u32 = 4;

/// Result of [`EventRing::read`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadResult {
    /// The record was copied; the value is its length in bytes.
    Ok(usize),
    /// The record was overwritten by a newer one or dropped. Read this as
    /// "may be lost": the `dropped` mark is per slot, so a record that a
    /// stalled writer still publishes later can also read as `Lost`.
    Lost,
    /// The record has not been written yet or is being written. If
    /// [`EventRing::head`] is already past `seq + N`, its writer stalled and
    /// the slot has moved on: treat the record as lost, as
    /// `procfs::read_event` does, or a reader waits forever.
    NotYet,
}

const fn published(seq: u64) -> u64 {
    // Sequence numbers would need 2^63 pushes to wrap this; wrapping keeps
    // the panic path free of an overflow check.
    seq.wrapping_add(1).wrapping_mul(2)
}

const fn writing(seq: u64) -> u64 {
    published(seq) | 1
}

/// Sequence a non-empty stamp belongs to.
const fn stamp_seq(stamp: u64) -> Option<u64> {
    if stamp == 0 {
        None
    } else {
        Some((stamp / 2).wrapping_sub(1))
    }
}

struct Slot {
    stamp: AtomicU64,
    /// `seq + 1` of the newest record dropped for this slot; `0` for none.
    dropped: AtomicU64,
    len: AtomicUsize,
    words: [AtomicU64; WORDS],
}

impl Slot {
    const fn new() -> Self {
        Self {
            stamp: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            len: AtomicUsize::new(0),
            words: [const { AtomicU64::new(0) }; WORDS],
        }
    }

    /// Claim this slot for `seq`, or `false` if the record must be dropped.
    fn claim(&self, seq: u64) -> bool {
        let mine = writing(seq);
        let mut cur = self.stamp.load(Ordering::Relaxed);
        for _ in 0..CLAIM_ATTEMPTS {
            // Odd: another writer is copying. >= mine: a newer record (or a
            // stale duplicate) owns the slot. Never wait; drop instead.
            if cur & 1 == 1 || cur >= mine {
                break;
            }
            match self
                .stamp
                .compare_exchange(cur, mine, Ordering::Acquire, Ordering::Relaxed)
            {
                Ok(_) => {
                    fence(Ordering::Release);
                    return true;
                }
                Err(now) => cur = now,
            }
        }
        self.dropped
            .fetch_max(seq.wrapping_add(1), Ordering::Release);
        false
    }

    /// Copy `data` (at most [`SLOT`] bytes) into the payload words.
    fn store_payload(&self, data: &[u8]) {
        self.len.store(data.len(), Ordering::Relaxed);
        for (word, chunk) in self.words.iter().zip(data.chunks(8)) {
            let mut le = [0u8; 8];
            le[..chunk.len()].copy_from_slice(chunk);
            word.store(u64::from_le_bytes(le), Ordering::Relaxed);
        }
    }

    fn classify(&self, stamp: u64, seq: u64) -> ReadResult {
        match stamp_seq(stamp) {
            Some(s) if s > seq => ReadResult::Lost,
            Some(s) if s == seq => ReadResult::NotYet,
            _ if self.dropped.load(Ordering::Acquire) > seq => ReadResult::Lost,
            _ => ReadResult::NotYet,
        }
    }
}

/// Where to cut an encoded record so that at most `max` bytes are kept and no
/// `\xNN` escape is split (a split escape would make the record undecodable).
/// The record encoder writes `\` only as the start of an escape.
fn cut_point(bytes: &[u8], max: usize) -> usize {
    let start = max.saturating_sub(3);
    match bytes[start..max].iter().rposition(|&b| b == b'\\') {
        Some(i) => start + i,
        None => max,
    }
}

/// Fixed-capacity, lock-free, drop-oldest ring of `N` records.
pub struct EventRing<const N: usize> {
    head: AtomicU64,
    slots: [Slot; N],
}

impl<const N: usize> Default for EventRing<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> EventRing<N> {
    /// An empty ring. `const`, so it can initialise a `static`.
    ///
    /// # Panics
    ///
    /// At compile time when used in a `static` (or at run time otherwise) if
    /// `N` is zero.
    #[must_use]
    pub const fn new() -> Self {
        assert!(N > 0, "EventRing needs at least one slot");
        Self {
            head: AtomicU64::new(0),
            slots: [const { Slot::new() }; N],
        }
    }

    /// Next sequence number to be handed out.
    #[must_use]
    pub fn head(&self) -> u64 {
        self.head.load(Ordering::Relaxed)
    }

    fn slot(&self, seq: u64) -> &Slot {
        // `usize` is at most 64 bits on every supported target, so `N` fits
        // in u64, and the remainder is below `N`, so it fits back in usize.
        let n = N as u64;
        let idx = usize::try_from(seq % n).unwrap_or(0);
        &self.slots[idx]
    }

    /// Append `bytes` and return its sequence number. Never blocks or
    /// allocates. If the slot is still held by an older, unfinished writer the
    /// record is dropped (readers see [`ReadResult::Lost`]) but the sequence
    /// number is still consumed and returned.
    pub fn push(&self, bytes: &[u8]) -> u64 {
        let seq = self.head.fetch_add(1, Ordering::Relaxed);
        let slot = self.slot(seq);
        if slot.claim(seq) {
            if bytes.len() <= SLOT {
                slot.store_payload(bytes);
            } else {
                let mut buf = [0u8; SLOT];
                let keep = cut_point(bytes, SLOT - MARKER.len());
                buf[..keep].copy_from_slice(&bytes[..keep]);
                buf[keep..keep + MARKER.len()].copy_from_slice(MARKER);
                slot.store_payload(&buf[..keep + MARKER.len()]);
            }
            slot.stamp.store(published(seq), Ordering::Release);
        }
        seq
    }

    /// Copy record `seq` into `out`.
    pub fn read(&self, seq: u64, out: &mut [u8; SLOT]) -> ReadResult {
        let slot = self.slot(seq);
        let first = slot.stamp.load(Ordering::Acquire);
        if first != published(seq) {
            return slot.classify(first, seq);
        }
        let len = slot.len.load(Ordering::Relaxed).min(SLOT);
        for (word, chunk) in slot.words.iter().zip(out.chunks_mut(8)) {
            chunk.copy_from_slice(&word.load(Ordering::Relaxed).to_le_bytes());
        }
        fence(Ordering::Acquire);
        let second = slot.stamp.load(Ordering::Relaxed);
        if second == first {
            ReadResult::Ok(len)
        } else {
            slot.classify(second, seq)
        }
    }

    /// Test hook: claim the next sequence and copy part of `bytes` without
    /// publishing, as a writer interrupted mid-copy would leave it.
    #[cfg(test)]
    fn claim_without_publish(&self, bytes: &[u8]) -> u64 {
        let seq = self.head.fetch_add(1, Ordering::Relaxed);
        let slot = self.slot(seq);
        if slot.claim(seq) {
            slot.store_payload(&bytes[..bytes.len() / 2]);
        }
        seq
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::vec::Vec;

    fn record(thread: u8, i: u16) -> Vec<u8> {
        // Self-checking payload: tag line plus a filler derived from the tag.
        let mut v = std::format!("t={thread} i={i}\n").into_bytes();
        let fill = thread.wrapping_mul(31).wrapping_add(i.to_le_bytes()[0]);
        let extra = usize::from(i % 200);
        v.extend(core::iter::repeat_n(b'a' + fill % 26, extra));
        v
    }

    fn check(bytes: &[u8]) -> bool {
        let Some(nl) = bytes.iter().position(|&b| b == b'\n') else {
            return false;
        };
        let head = core::str::from_utf8(&bytes[..nl]).unwrap();
        let mut parts = head.split(' ');
        let t: u8 = parts
            .next()
            .unwrap()
            .strip_prefix("t=")
            .unwrap()
            .parse()
            .unwrap();
        let i: u16 = parts
            .next()
            .unwrap()
            .strip_prefix("i=")
            .unwrap()
            .parse()
            .unwrap();
        record(t, i) == bytes
    }

    #[test]
    fn empty_read_not_yet() {
        let ring = EventRing::<8>::new();
        let mut out = [0u8; SLOT];
        assert_eq!(ring.head(), 0);
        assert_eq!(ring.read(0, &mut out), ReadResult::NotYet);
        assert_eq!(ring.read(5, &mut out), ReadResult::NotYet);
    }

    #[test]
    fn push_then_read_in_order() {
        let ring = EventRing::<8>::new();
        let mut out = [0u8; SLOT];
        for i in 0..5u64 {
            let msg = std::format!("record {i}");
            assert_eq!(ring.push(msg.as_bytes()), i);
        }
        assert_eq!(ring.head(), 5);
        for i in 0..5u64 {
            let msg = std::format!("record {i}");
            assert_eq!(ring.read(i, &mut out), ReadResult::Ok(msg.len()));
            assert_eq!(&out[..msg.len()], msg.as_bytes());
        }
        assert_eq!(ring.read(5, &mut out), ReadResult::NotYet);
    }

    #[test]
    fn long_record_is_truncated_with_marker() {
        let ring = EventRing::<4>::new();
        let mut out = [0u8; SLOT];
        let long = [b'x'; SLOT + 100];
        let seq = ring.push(&long);
        assert_eq!(ring.read(seq, &mut out), ReadResult::Ok(SLOT));
        assert!(out.ends_with(crate::obs::record::MARKER));
        assert!(
            out[..SLOT - crate::obs::record::MARKER.len()]
                .iter()
                .all(|&b| b == b'x')
        );
    }

    #[test]
    fn cut_never_splits_an_escape() {
        let ring = EventRing::<8>::new();
        let mut out = [0u8; SLOT];
        let header = b"HATOS1 kind=log sev=info cpu=0 pid=0 tid=0 t=0 comm=k\nmsg=";
        // Shift the escapes across the cut point one byte at a time.
        for pad in 0..4 {
            let mut rec = header.to_vec();
            rec.extend(core::iter::repeat_n(b'a', pad));
            while rec.len() < SLOT + 40 {
                rec.extend_from_slice(b"\\x01");
            }
            let seq = ring.push(&rec);
            let ReadResult::Ok(n) = ring.read(seq, &mut out) else {
                panic!("pad {pad}: not readable");
            };
            assert!(n <= SLOT && out[..n].ends_with(MARKER), "pad {pad}");
            let d = crate::obs::record::decode(&out[..n]).expect("decodable");
            assert!(d.truncated, "pad {pad}");
            assert!(d.body.starts_with("msg="), "pad {pad}");
        }
        assert_eq!(cut_point(b"abcdef", 6), 6);
        assert_eq!(cut_point(b"ab\\x01", 4), 2);
        assert_eq!(cut_point(b"\\x", 2), 0);
    }

    #[test]
    fn overflow_drops_oldest_and_reports_lost() {
        let ring = EventRing::<4>::new();
        let mut out = [0u8; SLOT];
        for i in 0..10u64 {
            ring.push(&i.to_le_bytes());
        }
        for i in 0..6u64 {
            assert_eq!(ring.read(i, &mut out), ReadResult::Lost, "seq {i}");
        }
        for i in 6..10u64 {
            assert_eq!(ring.read(i, &mut out), ReadResult::Ok(8));
            assert_eq!(out[..8], i.to_le_bytes());
        }
        assert_eq!(ring.read(10, &mut out), ReadResult::NotYet);
    }

    #[test]
    fn torn_slot_reads_not_yet() {
        let ring = EventRing::<4>::new();
        let mut out = [0u8; SLOT];
        ring.push(b"zero");
        // A writer that claimed seq 1 and is mid-copy (never published).
        let torn = ring.claim_without_publish(b"half");
        assert_eq!(torn, 1);
        assert_eq!(ring.read(1, &mut out), ReadResult::NotYet);
        // Publication of later records is not blocked by the torn writer.
        ring.push(b"two");
        assert_eq!(ring.read(2, &mut out), ReadResult::Ok(3));
        // A torn slot overwritten by a stale-older writer: a writer that
        // claimed seq 1 + N while seq 1 is still torn drops its record and
        // readers of that sequence see Lost, never the torn bytes.
        ring.push(b"three");
        assert_eq!(ring.push(b"four"), 4);
        let five = ring.push(b"five");
        assert_eq!(five, 5);
        assert_eq!(ring.read(5, &mut out), ReadResult::Lost);
        assert_eq!(ring.read(1, &mut out), ReadResult::NotYet);
        assert_eq!(ring.read(0, &mut out), ReadResult::Lost);
        assert_eq!(ring.read(4, &mut out), ReadResult::Ok(4));
    }

    #[test]
    fn concurrent_push_loses_no_published_record() {
        const THREADS: u8 = 4;
        const PER: u16 = 1000;
        let ring = Arc::new(EventRing::<64>::new());
        let reader = {
            let ring = Arc::clone(&ring);
            std::thread::spawn(move || {
                let mut out = [0u8; SLOT];
                let mut ok = 0usize;
                let mut seq = 0u64;
                while seq < u64::from(THREADS) * u64::from(PER) {
                    match ring.read(seq, &mut out) {
                        ReadResult::Ok(n) => {
                            assert!(check(&out[..n]), "corrupt record at {seq}");
                            ok += 1;
                            seq += 1;
                        }
                        ReadResult::Lost => seq += 1,
                        ReadResult::NotYet => {
                            if ring.head() > seq + 64 {
                                seq += 1;
                            } else {
                                std::thread::yield_now();
                            }
                        }
                    }
                }
                ok
            })
        };
        let writers: Vec<_> = (0..THREADS)
            .map(|t| {
                let ring = Arc::clone(&ring);
                std::thread::spawn(move || {
                    for i in 0..PER {
                        ring.push(&record(t, i));
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let ok = reader.join().unwrap();
        assert_eq!(ring.head(), u64::from(THREADS) * u64::from(PER));
        // After all writers finish, nothing in the last N is still pending:
        // each record is either published intact or was dropped (Lost)
        // because an older writer still held its slot.
        let mut out = [0u8; SLOT];
        let head = ring.head();
        let mut tail_ok = 0usize;
        for seq in head - 64..head {
            match ring.read(seq, &mut out) {
                ReadResult::Ok(n) => {
                    assert!(check(&out[..n]), "corrupt record at {seq}");
                    tail_ok += 1;
                }
                ReadResult::Lost => {}
                ReadResult::NotYet => panic!("seq {seq} still pending after quiescence"),
            }
        }
        assert!(ok > 0 && tail_ok > 0);
    }

    #[test]
    fn two_slots_under_four_writers_never_tear() {
        const THREADS: u8 = 4;
        const PER: u16 = 2000;
        const N: u64 = 2;
        let ring = Arc::new(EventRing::<2>::new());
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader = {
            let (ring, stop) = (Arc::clone(&ring), Arc::clone(&stop));
            std::thread::spawn(move || {
                let mut out = [0u8; SLOT];
                let mut ok = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    let head = ring.head();
                    for seq in head.saturating_sub(N)..head {
                        if let ReadResult::Ok(n) = ring.read(seq, &mut out) {
                            assert!(check(&out[..n]), "corrupt record at {seq}");
                            ok += 1;
                        }
                    }
                }
                ok
            })
        };
        let writers: Vec<_> = (0..THREADS)
            .map(|t| {
                let ring = Arc::clone(&ring);
                std::thread::spawn(move || {
                    for i in 0..PER {
                        ring.push(&record(t, i));
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        stop.store(true, Ordering::Relaxed);
        reader.join().unwrap();
        let head = ring.head();
        assert_eq!(head, u64::from(THREADS) * u64::from(PER));
        // Quiescent: each of the last N is published intact or was dropped.
        let mut out = [0u8; SLOT];
        for seq in head - N..head {
            match ring.read(seq, &mut out) {
                ReadResult::Ok(n) => assert!(check(&out[..n]), "corrupt record at {seq}"),
                ReadResult::Lost => {}
                ReadResult::NotYet => panic!("seq {seq} still pending after quiescence"),
            }
        }
    }

    #[test]
    fn stamps_wrap_instead_of_overflowing() {
        assert_eq!(published(u64::MAX), 0);
        assert_eq!(stamp_seq(published(5)), Some(5));
        assert_eq!(stamp_seq(writing(5)), Some(5));
        assert_eq!(stamp_seq(0), None);
    }
}
