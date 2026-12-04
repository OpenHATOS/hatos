//! Byte-at-a-time line assembly for the UART command channel.

/// Longest accepted line, in bytes, not counting the newline.
pub const LINE_MAX: usize = 128;

/// What `LineBuffer::push` reports at a newline.
#[derive(Debug, PartialEq, Eq)]
pub enum Line<'a> {
    /// A complete line (the newline removed, any `\r` kept).
    Text(&'a str),
    /// The line exceeded [`LINE_MAX`]; its bytes were discarded.
    TooLong,
    /// The line was not valid UTF-8.
    NotUtf8,
}

/// Accumulates UART bytes into lines and resynchronizes at the next newline.
#[derive(Debug)]
pub struct LineBuffer {
    buf: [u8; LINE_MAX],
    len: usize,
    overflow: bool,
    done: bool,
}

impl LineBuffer {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buf: [0; LINE_MAX],
            len: 0,
            overflow: false,
            done: false,
        }
    }

    /// Bytes were lost (a UART read error): the partial line can no longer be
    /// trusted, so report it as too long at the next newline.
    pub fn poison(&mut self) {
        if self.done {
            self.len = 0;
            self.done = false;
        }
        self.overflow = true;
    }

    /// Feed one byte. Returns a [`Line`] when the byte is a newline.
    pub fn push(&mut self, byte: u8) -> Option<Line<'_>> {
        if self.done {
            self.len = 0;
            self.overflow = false;
            self.done = false;
        }
        if byte != b'\n' {
            if self.len < LINE_MAX {
                self.buf[self.len] = byte;
                self.len += 1;
            } else {
                self.overflow = true;
            }
            return None;
        }
        self.done = true;
        if self.overflow {
            return Some(Line::TooLong);
        }
        Some(match core::str::from_utf8(&self.buf[..self.len]) {
            Ok(text) => Line::Text(text),
            Err(_) => Line::NotUtf8,
        })
    }
}

impl Default for LineBuffer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed<'a>(b: &'a mut LineBuffer, s: &[u8]) -> Option<Line<'a>> {
        let (head, tail) = s.split_at(s.len() - 1);
        for (i, byte) in head.iter().enumerate() {
            assert!(b.push(*byte).is_none(), "line ended early at byte {i}");
        }
        b.push(tail[0])
    }

    #[test]
    fn complete_line_is_returned_at_newline() {
        let mut b = LineBuffer::new();
        assert_eq!(feed(&mut b, b"PING\n"), Some(Line::Text("PING")));
    }

    #[test]
    fn crlf_keeps_the_carriage_return_for_the_parser_to_trim() {
        let mut b = LineBuffer::new();
        assert_eq!(feed(&mut b, b"PING\r\n"), Some(Line::Text("PING\r")));
    }

    #[test]
    fn empty_line_is_an_empty_text() {
        let mut b = LineBuffer::new();
        assert_eq!(feed(&mut b, b"\n"), Some(Line::Text("")));
    }

    #[test]
    fn next_line_starts_clean() {
        let mut b = LineBuffer::new();
        assert_eq!(feed(&mut b, b"KEY a\n"), Some(Line::Text("KEY a")));
        assert_eq!(feed(&mut b, b"PING\n"), Some(Line::Text("PING")));
    }

    #[test]
    fn exactly_max_bytes_is_accepted_and_one_more_is_too_long() {
        let mut b = LineBuffer::new();
        let mut ok = [b'a'; LINE_MAX + 1];
        ok[LINE_MAX] = b'\n';
        assert!(matches!(feed(&mut b, &ok), Some(Line::Text(t)) if t.len() == LINE_MAX));

        let mut long = [b'a'; LINE_MAX + 2];
        long[LINE_MAX + 1] = b'\n';
        assert_eq!(feed(&mut b, &long), Some(Line::TooLong));
    }

    #[test]
    fn resynchronizes_after_a_too_long_line() {
        let mut b = LineBuffer::new();
        let mut long = [b'x'; 300];
        long[299] = b'\n';
        assert_eq!(feed(&mut b, &long), Some(Line::TooLong));
        assert_eq!(feed(&mut b, b"PING\n"), Some(Line::Text("PING")));
    }

    #[test]
    fn invalid_utf8_is_reported() {
        let mut b = LineBuffer::new();
        assert_eq!(feed(&mut b, &[0xFF, 0xFE, b'\n']), Some(Line::NotUtf8));
        assert_eq!(feed(&mut b, b"PING\n"), Some(Line::Text("PING")));
    }

    #[test]
    fn poison_discards_the_partial_line_so_fragments_never_join() {
        let mut b = LineBuffer::new();
        for byte in b"TYPE hel" {
            assert!(b.push(*byte).is_none());
        }
        b.poison(); // a UART read error lost bytes
        assert_eq!(feed(&mut b, b"lo\n"), Some(Line::TooLong));
        assert_eq!(feed(&mut b, b"PING\n"), Some(Line::Text("PING")));
    }
}
