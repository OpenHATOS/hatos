//! The bounded subset of ustar used by offline catalog bundles.

use std::io::{self, Read};

const BLOCK: usize = 512;
const MAX_BUNDLE: u64 = 1 << 30;

pub(crate) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) size: u64,
    pub(crate) mode: u64,
    pub(crate) directory: bool,
}

pub(crate) struct Archive<R> {
    source: io::Take<R>,
}

impl<R: Read> Archive<R> {
    pub(crate) fn new(reader: R) -> Self {
        Self::bounded(reader, MAX_BUNDLE)
    }

    pub(crate) fn bounded(reader: R, limit: u64) -> Self {
        Self {
            source: reader.take(limit),
        }
    }

    pub(crate) fn entry(&mut self, expected: &str, max_size: u64) -> io::Result<u64> {
        let entry = self.header()?;
        let entry = entry.ok_or_else(|| invalid("missing ustar entry"))?;
        if entry.directory || entry.name != expected || entry.size > max_size {
            return Err(invalid("unexpected ustar entry name, kind or size"));
        }
        Ok(entry.size)
    }

    pub(crate) fn next_entry(&mut self) -> io::Result<Option<Entry>> {
        let entry = self.header()?;
        if entry.is_none() {
            let mut zero = [0; BLOCK];
            self.source.read_exact(&mut zero)?;
            if zero.iter().any(|byte| *byte != 0) {
                return Err(invalid("missing second ustar end block"));
            }
        }
        Ok(entry)
    }

    fn header(&mut self) -> io::Result<Option<Entry>> {
        let mut header = [0; BLOCK];
        self.source.read_exact(&mut header)?;
        if header.iter().all(|byte| *byte == 0) {
            return Ok(None);
        }
        if &header[257..265] != b"ustar\0\x30\x30"
            || !matches!(header[156], b'0' | b'5' | 0)
            || header[157..257].iter().any(|byte| *byte != 0)
        {
            return Err(invalid("expected a regular file or directory in ustar"));
        }
        let name = std::str::from_utf8(terminated(&header[..100])?).map_err(io::Error::other)?;
        let prefix =
            std::str::from_utf8(terminated(&header[345..500])?).map_err(io::Error::other)?;
        let name = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let checksum = header
            .iter()
            .enumerate()
            .map(|(index, &byte)| {
                u64::from(if (148..156).contains(&index) {
                    b' '
                } else {
                    byte
                })
            })
            .sum::<u64>();
        if checksum != octal(&header[148..156])? {
            return Err(invalid("invalid ustar header checksum"));
        }
        Ok(Some(Entry {
            name,
            size: octal(&header[124..136])?,
            mode: octal(&header[100..108])?,
            directory: header[156] == b'5',
        }))
    }

    pub(crate) fn contents(&mut self, output: &mut impl io::Write, size: u64) -> io::Result<()> {
        let copied = io::copy(&mut (&mut self.source).take(size), output)?;
        if copied != size {
            return Err(invalid("truncated archive entry"));
        }
        let mut padding = [0; BLOCK];
        let count =
            (BLOCK - usize::try_from(size % BLOCK as u64).map_err(io::Error::other)?) % BLOCK;
        self.source.read_exact(&mut padding[..count])?;
        if padding[..count].iter().any(|byte| *byte != 0) {
            return Err(invalid("nonzero ustar padding"));
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> io::Result<R> {
        let mut zeros = [0; BLOCK * 2];
        self.source.read_exact(&mut zeros)?;
        if zeros.iter().any(|byte| *byte != 0) {
            return Err(invalid("missing ustar end marker"));
        }
        self.finish_padding()
    }

    pub(crate) fn finish_padding(mut self) -> io::Result<R> {
        let mut padding = [0; 8192];
        loop {
            let count = self.source.read(&mut padding)?;
            if padding[..count].iter().any(|byte| *byte != 0) {
                return Err(invalid("unexpected data after ustar end marker"));
            }
            if count == 0 {
                break;
            }
        }
        let at_limit = self.source.limit() == 0;
        let mut source = self.source.into_inner();
        if at_limit && source.read(&mut padding[..1])? != 0 {
            return Err(invalid("archive exceeds its decoded size limit"));
        }
        Ok(source)
    }
}

fn terminated(field: &[u8]) -> io::Result<&[u8]> {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    if field[end..].iter().any(|byte| *byte != 0) {
        return Err(invalid("invalid ustar string padding"));
    }
    Ok(&field[..end])
}

fn octal(field: &[u8]) -> io::Result<u64> {
    let field = field.trim_ascii_start();
    let end = field
        .iter()
        .position(|byte| *byte == 0 || *byte == b' ')
        .unwrap_or(field.len());
    if end == 0 || field[end..].iter().any(|byte| *byte != 0 && *byte != b' ') {
        return Err(invalid("invalid ustar numeric field"));
    }
    field[..end].iter().try_fold(0_u64, |value, byte| {
        if !(b'0'..=b'7').contains(byte) {
            return Err(invalid("invalid octal digit in ustar field"));
        }
        value
            .checked_mul(8)
            .and_then(|value| value.checked_add(u64::from(byte - b'0')))
            .ok_or_else(|| invalid("ustar numeric field overflow"))
    })
}
