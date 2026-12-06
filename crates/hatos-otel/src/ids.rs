//! Deterministic trace identifiers shared by compositor and clients.

use opentelemetry::trace::{SpanId, TraceId};
use sha2::{Digest, Sha256};

/// Random 128-bit identifier of one compositor run.
pub type SessionId = [u8; 16];

/// Which user-visible latency a trace follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Key,
    Switch,
}

pub(crate) fn parse_session(text: &str) -> Option<SessionId> {
    let bytes = text.as_bytes();
    if bytes.len() != 32 {
        return None;
    }
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let mut id = [0u8; 16];
    for (out, pair) in id.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *out = nibble(pair[0])? << 4 | nibble(pair[1])?;
    }
    Some(id)
}

/// Evdev codes of keys that change state without producing output (Ctrl, Shift, Alt, Caps
/// Lock and Super). They never repaint on their own, so they are not latency samples.
#[must_use]
pub fn is_modifier_key(code: u16) -> bool {
    matches!(code, 29 | 42 | 54 | 56 | 58 | 97 | 100 | 125 | 126)
}

/// A fresh random session identifier.
#[must_use]
pub fn new_session() -> SessionId {
    crate::telemetry::rand_bytes()
}

/// Read the session from `HATOS_SESSION_ID` (32 lowercase hex characters).
#[must_use]
pub fn session_from_env() -> Option<SessionId> {
    parse_session(&std::env::var("HATOS_SESSION_ID").ok()?)
}

#[must_use]
pub fn session_to_hex(id: &SessionId) -> String {
    use std::fmt::Write;
    id.iter().fold(String::with_capacity(32), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn digest(session: &SessionId, flow: Flow, serial: u32) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(session);
    hasher.update([match flow {
        Flow::Key => 0u8,
        Flow::Switch => 1u8,
    }]);
    hasher.update(serial.to_le_bytes());
    hasher.finalize().into()
}

#[must_use]
pub fn trace_id(session: &SessionId, flow: Flow, serial: u32) -> TraceId {
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest(session, flow, serial)[..16]);
    if id == [0; 16] {
        id[15] = 1;
    }
    TraceId::from_bytes(id)
}

#[must_use]
pub fn root_span_id(session: &SessionId, flow: Flow, serial: u32) -> SpanId {
    let mut id = [0u8; 8];
    id.copy_from_slice(&digest(session, flow, serial)[16..24]);
    if id == [0; 8] {
        id[7] = 1;
    }
    SpanId::from_bytes(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_stable_and_distinct() {
        let s = [7u8; 16];
        assert_eq!(trace_id(&s, Flow::Key, 5), trace_id(&s, Flow::Key, 5));
        assert_ne!(trace_id(&s, Flow::Key, 5), trace_id(&s, Flow::Switch, 5));
        assert_ne!(
            trace_id(&s, Flow::Key, u32::MAX),
            trace_id(&s, Flow::Key, 0)
        );
        assert_ne!(
            trace_id(&s, Flow::Key, 5),
            trace_id(&[8u8; 16], Flow::Key, 5)
        );
        assert_ne!(
            root_span_id(&s, Flow::Key, 5),
            opentelemetry::trace::SpanId::INVALID
        );
    }

    #[test]
    fn modifier_keys_are_recognised() {
        for code in [29, 42, 54, 56, 58, 97, 100, 125, 126] {
            assert!(is_modifier_key(code), "{code}");
        }
        for code in [1, 30, 28, 57, 103] {
            assert!(!is_modifier_key(code), "{code}");
        }
    }

    #[test]
    fn new_sessions_differ_and_are_nonzero() {
        let (a, b) = (new_session(), new_session());
        assert_ne!(a, b);
        assert_ne!(a, [0u8; 16]);
    }

    #[test]
    fn session_hex_round_trips() {
        let s: SessionId = *b"\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\xff";
        let hex = session_to_hex(&s);
        assert_eq!(hex, "000102030405060708090a0b0c0d0eff");
        assert_eq!(parse_session(&hex), Some(s));
    }

    #[test]
    fn session_rejects_bad_hex() {
        for bad in [
            "000102030405060708090a0b0c0d0ef",
            "000102030405060708090a0b0c0d0eFF",
            "000102030405060708090a0b0c0d0egg",
            "000102030405060708090a0b0c0d0eff0",
            "",
        ] {
            assert_eq!(parse_session(bad), None, "{bad}");
        }
    }
}
