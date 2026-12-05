//! Minimal HTTP/1.1 request-head handling for the OTLP gateway.

use std::fmt::Write as _;
use std::io::Read;
use std::time::{Duration, Instant};

/// Largest accepted request head.
pub const MAX_HEAD: usize = 16 * 1024;
/// Largest accepted request body.
pub const MAX_BODY: usize = 4 * 1024 * 1024;

/// Why a request is refused. `Closed` means the peer went away: no response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    BadRequest,
    NotFound,
    LengthRequired,
    TooLarge,
    Unavailable,
    Closed,
}

impl Reject {
    #[must_use]
    pub fn response(self) -> Option<&'static [u8]> {
        Some(match self {
            Self::BadRequest => b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            Self::NotFound => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            Self::LengthRequired => b"HTTP/1.1 411 Length Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            Self::TooLarge => b"HTTP/1.1 413 Content Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            Self::Unavailable => b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            Self::Closed => return None,
        })
    }
}

/// Read up to and including the blank line. Returns the head and any body bytes
/// already read. `set_timeout` is told how long the next read may block, so the
/// whole head must arrive before `deadline` (slowloris defence).
///
/// # Errors
/// `Closed` on EOF/IO error before a complete head, `BadRequest` when the head
/// exceeds [`MAX_HEAD`] or the deadline passes.
pub fn read_head(
    input: &mut impl Read,
    deadline: Instant,
    mut set_timeout: impl FnMut(Duration),
) -> Result<(Vec<u8>, Vec<u8>), Reject> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let extra = buf.split_off(end + 4);
            return Ok((buf, extra));
        }
        if buf.len() >= MAX_HEAD {
            return Err(Reject::BadRequest);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(if buf.is_empty() {
                Reject::Closed
            } else {
                Reject::BadRequest
            });
        }
        set_timeout(remaining);
        match input.read(&mut chunk) {
            Ok(0) | Err(_) => return Err(Reject::Closed),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

fn clean(value: &str) -> bool {
    !value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

/// Validate a request head and build the upstream head for `OpenObserve`.
///
/// Accepts only `POST /v1/{traces,metrics,logs}` over HTTP/1.1 with a bounded
/// `Content-Length` and no `Transfer-Encoding`. Only `Host`, `Content-Type` and
/// `Content-Encoding` are carried over; the client's `Authorization` is dropped.
///
/// # Errors
/// Returns the [`Reject`] to answer with.
pub fn rewrite_head(head: &[u8], org: &str, basic_auth: &str) -> Result<(Vec<u8>, usize), Reject> {
    let text = std::str::from_utf8(head).map_err(|_| Reject::BadRequest)?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or(Reject::BadRequest)?;
    let mut parts = request_line.split(' ');
    let (method, path, version) = (parts.next(), parts.next(), parts.next());
    let (Some(method), Some(path), Some(version), None) = (method, path, version, parts.next())
    else {
        return Err(Reject::BadRequest);
    };
    if version != "HTTP/1.1" {
        return Err(Reject::BadRequest);
    }
    let signal = match (method, path) {
        ("POST", "/v1/traces") => "traces",
        ("POST", "/v1/metrics") => "metrics",
        ("POST", "/v1/logs") => "logs",
        _ => return Err(Reject::NotFound),
    };
    let mut length: Option<usize> = None;
    let mut chunked = false;
    let mut host = None;
    let mut content_type = None;
    let mut content_encoding = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line.split_once(':').ok_or(Reject::BadRequest)?;
        let value = value.trim();
        if !clean(name) || !clean(value) {
            return Err(Reject::BadRequest);
        }
        match name.to_ascii_lowercase().as_str() {
            "content-length" => {
                if length.is_some()
                    || value.is_empty()
                    || !value.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(Reject::BadRequest);
                }
                length = Some(value.parse().map_err(|_| Reject::TooLarge)?);
            }
            "transfer-encoding" => chunked = true,
            "host" => host = Some(value),
            "content-type" => content_type = Some(value),
            "content-encoding" => content_encoding = Some(value),
            _ => {}
        }
    }
    if chunked {
        return Err(Reject::LengthRequired);
    }
    let length = length.ok_or(Reject::LengthRequired)?;
    if length > MAX_BODY {
        return Err(Reject::TooLarge);
    }
    let mut out = format!(
        "POST /api/{org}/v1/{signal} HTTP/1.1\r\nHost: {}\r\nAuthorization: Basic {basic_auth}\r\n",
        host.unwrap_or("localhost")
    );
    if let Some(v) = content_type {
        let _ = write!(out, "Content-Type: {v}\r\n");
    }
    if let Some(v) = content_encoding {
        let _ = write!(out, "Content-Encoding: {v}\r\n");
    }
    let _ = write!(out, "Content-Length: {length}\r\nConnection: close\r\n\r\n");
    Ok((out.into_bytes(), length))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::time::{Duration, Instant};

    fn req(path: &str, extra: &str) -> Vec<u8> {
        format!("POST {path} HTTP/1.1\r\nHost: kudzu\r\n{extra}\r\n").into_bytes()
    }
    fn text(v: &[u8]) -> String {
        String::from_utf8(v.to_vec()).unwrap()
    }

    #[test]
    fn rewrites_traces_path_and_auth() {
        let head = req(
            "/v1/traces",
            "Content-Type: application/x-protobuf\r\nContent-Length: 12\r\nContent-Encoding: gzip\r\n",
        );
        let (out, len) = rewrite_head(&head, "default", "dXNlcjpwdw==").unwrap();
        let out = text(&out);
        assert_eq!(len, 12);
        assert!(
            out.starts_with("POST /api/default/v1/traces HTTP/1.1\r\n"),
            "{out}"
        );
        assert!(out.contains("Authorization: Basic dXNlcjpwdw==\r\n"));
        assert!(out.contains("Content-Type: application/x-protobuf\r\n"));
        assert!(out.contains("Content-Encoding: gzip\r\n"));
        assert!(out.contains("Content-Length: 12\r\n"));
        assert!(out.ends_with("\r\n\r\n"));
    }

    #[test]
    fn drops_client_authorization() {
        let head = req(
            "/v1/metrics",
            "Authorization: Basic evil\r\nContent-Length: 1\r\nX-Other: y\r\n",
        );
        let (out, _) = rewrite_head(&head, "org", "good").unwrap();
        let out = text(&out);
        assert!(!out.contains("evil"));
        assert!(!out.contains("X-Other"));
        assert_eq!(out.matches("Authorization").count(), 1);
    }

    #[test]
    fn rejects_get_and_unknown_path() {
        let get = b"GET /v1/traces HTTP/1.1\r\nContent-Length: 1\r\n\r\n".to_vec();
        assert_eq!(rewrite_head(&get, "o", "a").unwrap_err(), Reject::NotFound);
        let other = req("/api/default/v1/traces", "Content-Length: 1\r\n");
        assert_eq!(
            rewrite_head(&other, "o", "a").unwrap_err(),
            Reject::NotFound
        );
        let traversal = req("/v1/traces/../x", "Content-Length: 1\r\n");
        assert_eq!(
            rewrite_head(&traversal, "o", "a").unwrap_err(),
            Reject::NotFound
        );
    }

    #[test]
    fn rejects_chunked_and_missing_length() {
        let chunked = req("/v1/traces", "Transfer-Encoding: chunked\r\n");
        assert_eq!(
            rewrite_head(&chunked, "o", "a").unwrap_err(),
            Reject::LengthRequired
        );
        let both = req(
            "/v1/traces",
            "Content-Length: 5\r\nTransfer-Encoding: chunked\r\n",
        );
        assert_eq!(
            rewrite_head(&both, "o", "a").unwrap_err(),
            Reject::LengthRequired
        );
        let none = req("/v1/traces", "");
        assert_eq!(
            rewrite_head(&none, "o", "a").unwrap_err(),
            Reject::LengthRequired
        );
    }

    #[test]
    fn rejects_oversized_body() {
        let big = req(
            "/v1/traces",
            &format!("Content-Length: {}\r\n", 4 * 1024 * 1024 + 1),
        );
        assert_eq!(rewrite_head(&big, "o", "a").unwrap_err(), Reject::TooLarge);
        let ok = req(
            "/v1/traces",
            &format!("Content-Length: {}\r\n", 4 * 1024 * 1024),
        );
        assert!(rewrite_head(&ok, "o", "a").is_ok());
    }

    #[test]
    fn rejects_malformed_length_and_version() {
        for extra in [
            "Content-Length: x\r\n",
            "Content-Length: -1\r\n",
            "Content-Length: 1\r\nContent-Length: 1\r\n",
        ] {
            assert_eq!(
                rewrite_head(&req("/v1/traces", extra), "o", "a").unwrap_err(),
                Reject::BadRequest,
                "{extra}"
            );
        }
        let old = b"POST /v1/traces HTTP/1.0\r\nContent-Length: 1\r\n\r\n".to_vec();
        assert_eq!(
            rewrite_head(&old, "o", "a").unwrap_err(),
            Reject::BadRequest
        );
    }

    #[test]
    fn rejects_oversized_head() {
        let mut input = Cursor::new(vec![b'a'; MAX_HEAD + 10]);
        let deadline = Instant::now() + Duration::from_secs(5);
        assert_eq!(
            read_head(&mut input, deadline, |_| {}).unwrap_err(),
            Reject::BadRequest
        );
    }

    #[test]
    fn read_head_returns_head_and_leaves_body() {
        let mut input =
            Cursor::new(b"POST /v1/traces HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc".to_vec());
        let deadline = Instant::now() + Duration::from_secs(5);
        let (head, extra) = read_head(&mut input, deadline, |_| {}).unwrap();
        assert!(head.ends_with(b"\r\n\r\n"));
        assert_eq!(extra, b"abc");
    }
}
