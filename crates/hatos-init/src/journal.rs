//! Bounded per-boot service history and nonblocking output capture.
use hatos_service::{JournalEntry, JournalPage};
use std::{
    collections::VecDeque,
    io::{self, Read},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::Stdio,
    time::{SystemTime, UNIX_EPOCH},
};

const RETENTION: usize = 4096;
const LINE_LIMIT: usize = 1024;
// Eight maximally escaped records still fit the control client's 64 KiB buffer.
pub const CONTROL_PAGE_SIZE: usize = 8;

#[derive(Default)]
pub struct Journal {
    entries: VecDeque<JournalEntry>,
    latest: u64,
}

impl Journal {
    pub fn record(&mut self, unit: &str, pid: u32, stream: &str, bytes: &[u8], truncated: bool) {
        self.latest += 1;
        if self.entries.len() == RETENTION {
            self.entries.pop_front();
        }
        self.entries.push_back(JournalEntry {
            sequence: self.latest,
            unix_ms: u64::try_from(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis(),
            )
            .unwrap_or(u64::MAX),
            unit: unit.into(),
            pid,
            stream: stream.into(),
            message: String::from_utf8_lossy(bytes).into_owned(),
            truncated,
        });
    }

    pub fn latest(&self) -> u64 {
        self.latest
    }

    pub fn page(&self, after: u64, unit: Option<&str>, limit: usize) -> JournalPage {
        let oldest = self.entries.front().map_or(1, |entry| entry.sequence);
        let entries: Vec<_> = self
            .entries
            .iter()
            .skip(usize::try_from(after.saturating_sub(oldest - 1)).unwrap_or(usize::MAX))
            .filter(|entry| unit.is_none_or(|unit| entry.unit == unit))
            .take(limit)
            .cloned()
            .collect();
        let cursor = if entries.len() == limit {
            entries.last().expect("full page").sequence
        } else {
            self.latest
        };
        JournalPage {
            entries,
            cursor,
            latest: self.latest,
            skipped: after != 0 && after < oldest - 1,
        }
    }
}

pub fn import_stage1(manager: &super::services::Manager, path: &std::path::Path) {
    let records = match std::fs::read_to_string(path) {
        Ok(records) => records,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            eprintln!("HATOS stage-1 journal: {error}");
            return;
        }
    };
    if let Err(error) = std::fs::remove_file(path) {
        eprintln!("HATOS stage-1 journal: {error}");
        return;
    }
    for line in records.lines() {
        manager.system_event(line);
    }
}

pub struct Capture {
    reader: UnixStream,
    stream: &'static str,
    line: Vec<u8>,
    truncated: bool,
}

impl Capture {
    pub fn pair(stream: &'static str) -> io::Result<(Self, Stdio)> {
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        Ok((
            Self {
                reader,
                stream,
                line: Vec::new(),
                truncated: false,
            },
            Stdio::from(OwnedFd::from(writer)),
        ))
    }

    // Returns true while this stream should stay registered.
    pub fn drain(&mut self, journal: &mut Journal, unit: &str, pid: u32, final_read: bool) -> bool {
        let mut buffer = [0; 4096];
        for _ in 0..if final_read { 64 } else { 4 } {
            let size = match self.reader.read(&mut buffer) {
                Ok(0) => return self.finish(journal, unit, pid),
                Ok(size) => size,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock && !final_read => {
                    return true;
                }
                Err(_) => return self.finish(journal, unit, pid),
            };
            for &byte in &buffer[..size] {
                if byte == b'\n' {
                    self.flush(journal, unit, pid);
                } else if self.line.len() < LINE_LIMIT {
                    self.line.push(byte);
                } else {
                    self.truncated = true;
                }
            }
        }
        !final_read || self.finish(journal, unit, pid)
    }

    fn finish(&mut self, journal: &mut Journal, unit: &str, pid: u32) -> bool {
        if !self.line.is_empty() {
            self.flush(journal, unit, pid);
        }
        false
    }

    fn flush(&mut self, journal: &mut Journal, unit: &str, pid: u32) {
        let message = self.line.strip_suffix(b"\r").unwrap_or(&self.line);
        journal.record(unit, pid, self.stream, message, self.truncated);
        self.line.clear();
        self.truncated = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn capture_frames_partial_and_oversized_lines() -> io::Result<()> {
        let (reader, mut writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        let mut capture = Capture {
            reader,
            stream: "stdout",
            line: Vec::new(),
            truncated: false,
        };
        let mut journal = Journal::default();
        writer.write_all(b"first")?;
        assert!(capture.drain(&mut journal, "test.service", 42, false));
        assert!(journal.entries.is_empty());
        writer.write_all(b" line\r\n")?;
        writer.write_all(&[b'x'; LINE_LIMIT + 1])?;
        writer.write_all(b"\nlast\xff")?;
        drop(writer);
        assert!(!capture.drain(&mut journal, "test.service", 42, false));
        let page = journal.page(0, Some("test.service"), CONTROL_PAGE_SIZE);
        assert_eq!(page.entries.len(), 3);
        assert_eq!(page.entries[0].message, "first line");
        assert_eq!(page.entries[0].pid, 42);
        assert_eq!(page.entries[0].stream, "stdout");
        assert_eq!(page.entries[1].message.len(), LINE_LIMIT);
        assert!(page.entries[1].truncated);
        assert_eq!(page.entries[2].message, "last\u{fffd}");
        Ok(())
    }

    #[test]
    fn pages_advance_across_filtered_entries_and_detect_eviction() {
        let mut journal = Journal::default();
        for index in 0..RETENTION + 2 {
            let unit = if index % 2 == 0 {
                "even.service"
            } else {
                "odd.service"
            };
            journal.record(unit, 1, "manager", b"message", false);
        }
        assert_eq!(journal.entries.len(), RETENTION);
        let first = journal.page(1, Some("even.service"), CONTROL_PAGE_SIZE);
        assert!(first.skipped);
        assert_eq!(first.entries.len(), CONTROL_PAGE_SIZE);
        assert_eq!(first.entries[0].sequence, 3);
        let second = journal.page(first.cursor, Some("even.service"), CONTROL_PAGE_SIZE);
        assert!(!second.skipped);
        assert_eq!(second.entries[0].sequence, first.cursor + 2);
        let empty = journal.page(second.cursor, Some("other.service"), CONTROL_PAGE_SIZE);
        assert!(empty.entries.is_empty());
        assert_eq!(empty.cursor, empty.latest);
    }
}

#[cfg(test)]
#[test]
fn stage_one_records_are_imported_once() {
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("stage1.log");
    let manager = super::services::Manager::new(std::collections::BTreeMap::new(), runtime.path());
    import_stage1(&manager, &path);
    assert_eq!(manager.journal.lock().unwrap().latest(), 0);
    std::fs::write(&path, "Root mounted\nPreflight passed\n").unwrap();
    import_stage1(&manager, &path);
    import_stage1(&manager, &path);
    assert!(!path.exists());
    let journal = manager.journal.lock().unwrap();
    let entries = journal.page(0, None, 10).entries;
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.message.as_str())
            .collect::<Vec<_>>(),
        ["Root mounted", "Preflight passed"]
    );
}
