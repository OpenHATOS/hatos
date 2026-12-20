//! Bounded per-boot service history and nonblocking output capture.
use hatos_service::{JournalEntry, JournalPage};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{fd::OwnedFd, unix::fs::MetadataExt, unix::net::UnixStream},
    path::{Path, PathBuf},
    process::Stdio,
    time::{SystemTime, UNIX_EPOCH},
};

const RETENTION: usize = 4096;
const LINE_LIMIT: usize = 1024;
/// Boot logs kept on `hatos-data`: this boot's file plus the three before it.
pub const KEPT_BOOT_LOGS: usize = 4;
/// Timestamps tried for this boot's file before giving up on the disk log.
const BOOT_LOG_NAME_ATTEMPTS: u64 = 16;
/// Where the boot logs live once the data volume is mounted (`/var` is bound to `/data/var`).
pub const BOOT_LOG_DIR: &str = "/data/var/log/hatos";
// Eight maximally escaped records still fit the control client's 64 KiB buffer.
pub const CONTROL_PAGE_SIZE: usize = 8;

/// A per-boot file on the data volume, written after each journal record.
struct Sink {
    file: File,
    /// Sequence of the last record written to `file`.
    written: u64,
}

#[derive(Default)]
pub struct Journal {
    entries: VecDeque<JournalEntry>,
    latest: u64,
    sink: Option<Sink>,
    attempted: bool,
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
        self.persist_pending();
    }

    pub fn latest(&self) -> u64 {
        self.latest
    }

    /// Whether this boot's records are being written to disk.
    pub fn persisting(&self) -> bool {
        self.sink.is_some()
    }

    /// Write what is pending and close this boot's file. Call this before `/data` is
    /// released: an open file keeps the volume busy. Records after this point stay in RAM.
    pub fn close_disk(&mut self) {
        self.persist_pending();
        self.sink = None;
    }

    /// Start a log file for this boot in `dir` and write every record still in memory to it.
    /// Records made before the data volume existed are included. Only the first call does
    /// anything; a failed attempt is not retried, so the console is not flooded.
    pub fn attach(&mut self, dir: &Path, boot_ms: u64) {
        if self.attempted {
            return;
        }
        self.attempted = true;
        match open_boot_log(dir, boot_ms) {
            Ok((file, path)) => {
                eprintln!("HATOS boot log: {}", path.display());
                self.sink = Some(Sink { file, written: 0 });
                self.persist_pending();
            }
            Err(error) => eprintln!("HATOS boot log: {}: {error}", dir.display()),
        }
    }

    // Appends records newer than the sink's last write and syncs them to disk.
    fn persist_pending(&mut self) {
        let Some(sink) = self.sink.as_mut() else {
            return;
        };
        let mut lines = String::new();
        for entry in self
            .entries
            .iter()
            .filter(|entry| entry.sequence > sink.written)
        {
            lines.push_str(&boot_log_line(entry));
        }
        if lines.is_empty() {
            return;
        }
        let result = sink
            .file
            .write_all(lines.as_bytes())
            .and_then(|()| sink.file.sync_data());
        match result {
            Ok(()) => sink.written = self.latest,
            Err(error) => {
                eprintln!("HATOS boot log: write failed, stopping: {error}");
                self.sink = None;
            }
        }
    }
}

/// Whether `/data` is a separate mount, not the root volume's directory.
pub fn data_mounted() -> bool {
    match (fs::metadata("/data"), fs::metadata("/")) {
        (Ok(data), Ok(root)) => data.dev() != root.dev(),
        _ => false,
    }
}

// Creates this boot's file, `boot-<sequence>-<unix-ms>.log`. The sequence follows the newest
// existing log, so retention follows boot order even when the clock has moved backwards.
fn open_boot_log(dir: &Path, boot_ms: u64) -> io::Result<(File, PathBuf)> {
    fs::create_dir_all(dir)?;
    let mut sequence = last_boot_sequence(dir)?.saturating_add(1);
    for _ in 0..BOOT_LOG_NAME_ATTEMPTS {
        let path = dir.join(format!("boot-{sequence:06}-{boot_ms:020}.log"));
        match OpenOptions::new().create_new(true).append(true).open(&path) {
            Ok(file) => {
                // Pruning is housekeeping: a failure is reported and the log still opens.
                if let Err(error) = prune_boot_logs(dir, KEPT_BOOT_LOGS, &path) {
                    eprintln!("HATOS boot log: pruning old logs failed: {error}");
                }
                return Ok((file, path));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => sequence += 1,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free boot log name",
    ))
}

// The highest sequence number among the boot logs in `dir`, or 0 when there are none.
fn last_boot_sequence(dir: &Path) -> io::Result<u64> {
    let mut highest = 0;
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        if let Some(sequence) = boot_log_sequence(&name.to_string_lossy()) {
            highest = highest.max(sequence);
        }
    }
    Ok(highest)
}

// The sequence number of a boot log name, `boot-<6 digits>-<20 digits>.log`, if it is one.
fn boot_log_sequence(name: &str) -> Option<u64> {
    let (sequence, unix_ms) = name
        .strip_prefix("boot-")?
        .strip_suffix(".log")?
        .split_once('-')?;
    if sequence.len() != 6 || unix_ms.len() != 20 {
        return None;
    }
    sequence.parse().ok()
}

// Removes the oldest boot logs other than `active` so that at most `keep` remain in total.
// Logs are ordered by sequence number, not by time, and `active` is never removed.
fn prune_boot_logs(dir: &Path, keep: usize, active: &Path) -> io::Result<()> {
    let mut logs: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.as_path() != active
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| boot_log_sequence(name).is_some())
        })
        .collect();
    logs.sort();
    let excess = logs.len().saturating_sub(keep.saturating_sub(1));
    for path in logs.into_iter().take(excess) {
        fs::remove_file(path)?;
    }
    Ok(())
}

// One tab-separated record per line: time, unit, pid, stream, truncated flag, message.
// Backslash, newline, carriage return and tab are escaped so each record stays on one line.
fn boot_log_line(entry: &JournalEntry) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\n",
        entry.unix_ms,
        escape(&entry.unit),
        entry.pid,
        escape(&entry.stream),
        entry.truncated,
        escape(&entry.message),
    )
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

impl Journal {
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
    fn records_before_and_after_attach_reach_the_boot_log() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("hatos-boot-log-{}-write", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut journal = Journal::default();
        journal.record("early.service", 1, "stdout", b"before mount", false);
        journal.attach(&dir, 1_700_000_000_000);
        assert!(journal.persisting());
        journal.record("late.service", 2, "stderr", b"tab\there\nline", true);

        let logs: Vec<_> = fs::read_dir(&dir)?.collect::<Result<_, _>>()?;
        assert_eq!(logs.len(), 1);
        let text = fs::read_to_string(logs[0].path())?;
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with("\tearly.service\t1\tstdout\tfalse\tbefore mount"));
        assert!(lines[1].ends_with("\tlate.service\t2\tstderr\ttrue\ttab\\there\\nline"));
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn attach_keeps_only_the_newest_boot_logs() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("hatos-boot-log-{}-prune", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        for sequence in 1..=KEPT_BOOT_LOGS + 2 {
            let name = format!("boot-{sequence:06}-{:020}.log", 1_000 + sequence);
            fs::write(dir.join(name), b"old\n")?;
        }
        let mut journal = Journal::default();
        journal.attach(&dir, 100);
        let mut names: Vec<String> = fs::read_dir(&dir)?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()?;
        names.sort();
        assert_eq!(names.len(), KEPT_BOOT_LOGS);
        assert_eq!(
            names.last().map(String::as_str),
            Some("boot-000007-00000000000000000100.log")
        );
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn close_disk_writes_pending_records_then_keeps_later_ones_in_ram() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("hatos-boot-log-{}-close", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut journal = Journal::default();
        journal.attach(&dir, 300);
        journal.record("late.service", 3, "stdout", b"before close", false);
        journal.close_disk();
        assert!(!journal.persisting());
        journal.record("after.service", 4, "stdout", b"after close", false);
        let text = fs::read_to_string(dir.join(format!("boot-000001-{:020}.log", 300)))?;
        assert!(text.contains("before close"));
        assert!(!text.contains("after close"));
        assert_eq!(
            journal
                .page(0, Some("after.service"), CONTROL_PAGE_SIZE)
                .entries
                .len(),
            1
        );
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn a_new_boot_takes_the_sequence_after_the_newest_log() -> io::Result<()> {
        let dir =
            std::env::temp_dir().join(format!("hatos-boot-log-{}-sequence", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join(format!("boot-000005-{:020}.log", 500)),
            b"earlier boot\n",
        )?;
        let mut journal = Journal::default();
        journal.attach(&dir, 500);
        assert!(journal.persisting());
        assert!(dir.join(format!("boot-000006-{:020}.log", 500)).is_file());
        assert_eq!(
            fs::read(dir.join(format!("boot-000005-{:020}.log", 500)))?,
            b"earlier boot\n"
        );
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn boot_log_names_parse_only_the_expected_shape() {
        assert_eq!(
            boot_log_sequence("boot-000012-00000000000000000345.log"),
            Some(12)
        );
        assert_eq!(boot_log_sequence("boot-12-345.log"), None);
        assert_eq!(boot_log_sequence("boot-000012-345.log"), None);
        assert_eq!(
            boot_log_sequence("boot-000012-00000000000000000345.txt"),
            None
        );
        assert_eq!(
            boot_log_sequence("other-000012-00000000000000000345.log"),
            None
        );
    }

    #[test]
    fn pruning_keeps_the_preceding_boots_when_the_clock_moved_backwards() -> io::Result<()> {
        let dir =
            std::env::temp_dir().join(format!("hatos-boot-log-{}-backwards", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        // Earlier boots carry later timestamps: the clock was wrong when the newest one started.
        for sequence in 1..=4 {
            let name = format!("boot-{sequence:06}-{:020}.log", 200 + sequence);
            fs::write(dir.join(name), b"older\n")?;
        }
        let mut journal = Journal::default();
        journal.attach(&dir, 100);
        assert!(journal.persisting());
        let mut names: Vec<String> = fs::read_dir(&dir)?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()?;
        names.sort();
        assert_eq!(names.len(), KEPT_BOOT_LOGS);
        assert_eq!(
            names.first().map(String::as_str),
            Some("boot-000002-00000000000000000202.log")
        );
        assert_eq!(
            names.last().map(String::as_str),
            Some("boot-000005-00000000000000000100.log")
        );
        fs::remove_dir_all(&dir)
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
