//! `hatos-obsd`: drain the kernel event ring and apply the panic-target file.
//!
//! The service reads `/proc/hatos/events` (one `HATOS1` record per `read`,
//! `# lost N` lines for gaps) and ships each record as an OTLP log through the
//! guest collector socket. When the collector does not answer, records go to
//! the journal instead. It also copies a valid panic-target file to the
//! write-only `/proc/hatos/panic-target`.

pub mod ship;

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

pub use hatos_obs_record::{DecodedRecord, Kind, Severity};

/// Kernel event ring file (both Rust kernels).
pub const EVENTS: &str = "/proc/hatos/events";
/// Write-only panic-target control file (x86-64 Rust kernel).
pub const PANIC_TARGET_PROC: &str = "/proc/hatos/panic-target";
/// Panic-target files, first match wins: the data volume copy, then the image copy.
pub const PANIC_TARGET_FILES: [&str; 2] =
    ["/etc/local/hatos/panic-target", "/etc/hatos/panic-target"];
/// Last shipped record time, kept across service restarts within one boot.
pub const CURSOR_FILE: &str = "/run/hatos-obsd.cursor";
/// Longest panic-target text the kernel accepts in one write.
pub const PANIC_TARGET_MAX: usize = 256;
/// Read buffer: larger than any ring line (the kernel fails smaller reads).
const READ_BUF: usize = 4096;
/// Reads per drain; the ring holds 256 records.
const MAX_READS: usize = 1024;

/// Split drained text into records. `# lost N` lines become `gap` records.
#[must_use]
pub fn parse_events(buf: &str) -> Vec<DecodedRecord> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    for line in buf.split_inclusive('\n') {
        if let Some(count) = line.trim_end().strip_prefix("# lost ") {
            flush(&mut current, &mut out);
            if let Ok(count) = count.parse() {
                out.push(gap(count));
            }
        } else if is_header(line) {
            flush(&mut current, &mut out);
            current = Some(line.to_owned());
        } else if let Some(text) = &mut current {
            text.push_str(line);
        }
    }
    flush(&mut current, &mut out);
    out
}

/// `HATOSn kind=...`: the first line of a record.
fn is_header(line: &str) -> bool {
    line.strip_prefix("HATOS")
        .and_then(|rest| rest.split_once(' '))
        .is_some_and(|(version, rest)| {
            !version.is_empty()
                && version.bytes().all(|b| b.is_ascii_digit())
                && rest.starts_with("kind=")
        })
}

/// Decode the record collected in `current`, if any. The kernel ends every
/// record with a newline; drop it unless it belongs to the truncation marker.
fn flush(current: &mut Option<String>, out: &mut Vec<DecodedRecord>) {
    let Some(text) = current.take() else {
        return;
    };
    let marker = std::str::from_utf8(hatos_obs_record::MARKER).unwrap_or_default();
    let text = match text.split_once('\n') {
        Some((_, body)) if !body.is_empty() && !body.ends_with(marker) => {
            text.strip_suffix('\n').unwrap_or(&text)
        }
        _ => &text,
    };
    if let Ok(record) = hatos_obs_record::decode(text.as_bytes()) {
        out.push(record);
    }
}

/// The `gap` record for a `# lost N` line.
fn gap(count: u64) -> DecodedRecord {
    DecodedRecord {
        kind: Kind::Gap,
        severity: Severity::Warn,
        cpu: 0,
        pid: 0,
        tid: 0,
        mono_ns: 0,
        comm: "kernel".to_owned(),
        body: format!("lost={count}"),
        truncated: false,
    }
}

/// Decide whether a replayed `record` is new to a drainer that already
/// shipped everything up to `cursor` (a kernel monotonic time).
///
/// Returns whether to ship the record and the cursor after it.
#[must_use]
pub fn next_cursor(cursor: Option<u64>, record: &DecodedRecord) -> (bool, Option<u64>) {
    if record.kind == Kind::Gap {
        return (true, cursor);
    }
    match cursor {
        Some(last) if record.mono_ns <= last => (false, Some(last)),
        _ => (true, Some(record.mono_ns)),
    }
}

/// Parse panic-target text the way the kernel does.
#[must_use]
pub fn parse_panic_target(text: &str) -> Option<(Ipv4Addr, u16)> {
    if text.len() > PANIC_TARGET_MAX {
        return None;
    }
    let mut ip = None;
    let mut port = None;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "ip" => ip = value.parse::<Ipv4Addr>().ok(),
            "port" => port = parse_port(value),
            _ => {}
        }
    }
    let (ip, port) = (ip?, port?);
    (port != 0 && !ip.is_unspecified() && !ip.is_broadcast()).then_some((ip, port))
}

fn parse_port(value: &str) -> Option<u16> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// Destination for drained records.
pub trait Sink {
    /// Deliver `records`.
    ///
    /// # Errors
    /// Any delivery failure; the drainer then writes the records to the journal.
    fn ship(&mut self, records: &[DecodedRecord]) -> io::Result<()>;
}

/// Result of one panic-target check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetOutcome {
    /// No panic-target file exists.
    Absent,
    /// The file text was already handled.
    Unchanged,
    /// The kernel accepted the target.
    Applied,
    /// The file does not hold a valid target; nothing was written.
    Invalid,
    /// The kernel has no panic-target control file.
    Unsupported,
    /// Writing the control file failed.
    Failed,
}

/// File locations, replaceable in tests.
#[derive(Clone, Debug)]
pub struct Paths {
    /// Kernel event ring.
    pub events: PathBuf,
    /// Panic-target control file.
    pub panic_proc: PathBuf,
    /// Panic-target files, first match wins.
    pub target_files: Vec<PathBuf>,
    /// Cursor file.
    pub cursor: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Self {
            events: EVENTS.into(),
            panic_proc: PANIC_TARGET_PROC.into(),
            target_files: PANIC_TARGET_FILES.iter().map(PathBuf::from).collect(),
            cursor: CURSOR_FILE.into(),
        }
    }
}

/// Reads the event ring and applies the panic-target file.
pub struct Drainer<S> {
    paths: Paths,
    sink: S,
    events: Option<File>,
    cursor: Option<u64>,
    replaying: bool,
    ship_failed: bool,
    drain_failed: bool,
    last_target: Option<Vec<u8>>,
}

impl<S: Sink> Drainer<S> {
    /// Open the event ring. A missing ring (Linux fallback) is not an error.
    ///
    /// # Errors
    /// Opening the ring failed for a reason other than its absence.
    pub fn open(paths: Paths, sink: S) -> io::Result<Self> {
        let events = match File::open(&paths.events) {
            Ok(file) => Some(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let cursor = std::fs::read_to_string(&paths.cursor)
            .ok()
            .and_then(|text| text.trim().parse().ok());
        Ok(Self {
            paths,
            sink,
            events,
            cursor,
            replaying: true,
            ship_failed: false,
            drain_failed: false,
            last_target: None,
        })
    }

    /// Whether the kernel has an event ring.
    #[must_use]
    pub fn has_events(&self) -> bool {
        self.events.is_some()
    }

    /// The sink.
    #[must_use]
    pub fn sink(&self) -> &S {
        &self.sink
    }

    /// First pass: replay the ring and apply the panic-target file.
    pub fn start(&mut self) {
        if !self.has_events() {
            tracing::info!("no {EVENTS}: kernel event ring absent (Linux fallback)");
        }
        self.tick();
    }

    /// One poll: deliver new records and check the panic-target file.
    /// Errors are logged once until the next success.
    pub fn tick(&mut self) {
        match self.drain() {
            Ok(_) => self.drain_failed = false,
            Err(error) => {
                if !self.drain_failed {
                    hatos_obs::report_error("events", &error);
                }
                self.drain_failed = true;
            }
        }
        self.check_panic_target();
    }

    /// Read every record available now and deliver the new ones.
    ///
    /// # Errors
    /// Reading the ring failed.
    pub fn drain(&mut self) -> io::Result<Vec<DecodedRecord>> {
        let Some(file) = &mut self.events else {
            return Ok(Vec::new());
        };
        let mut text = Vec::new();
        let mut buf = vec![0u8; READ_BUF];
        let mut failure = None;
        // Bounded so a busy ring cannot starve the panic-target check.
        for _ in 0..MAX_READS {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => text.extend_from_slice(&buf[..n]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    // Keep the records already read: the kernel cursor moved past them.
                    failure = Some(error);
                    break;
                }
            }
        }
        let before = self.cursor;
        let mut fresh = Vec::new();
        for record in parse_events(&String::from_utf8_lossy(&text)) {
            let (new, cursor) = next_cursor(self.cursor, &record);
            self.cursor = cursor;
            // Only a replay can repeat records an earlier run already shipped.
            if new || !self.replaying {
                fresh.push(record);
            }
        }
        self.replaying = false;
        if !fresh.is_empty() {
            self.deliver(&fresh);
        }
        if let (Some(cursor), true) = (self.cursor, self.cursor != before) {
            // Best effort: without it a restart ships some records twice.
            let _ = std::fs::write(&self.paths.cursor, format!("{cursor}\n"));
        }
        failure.map_or(Ok(fresh), Err)
    }

    fn deliver(&mut self, records: &[DecodedRecord]) {
        match self.sink.ship(records) {
            Ok(()) => {
                if self.ship_failed {
                    tracing::info!("collector reachable; shipping kernel events");
                }
                self.ship_failed = false;
            }
            Err(error) => {
                if !self.ship_failed {
                    tracing::info!(error = %error, "collector unavailable; kernel events go to the journal");
                }
                self.ship_failed = true;
                for record in records {
                    journal(record);
                }
            }
        }
    }

    /// Copy a changed, valid panic-target file to the kernel.
    pub fn check_panic_target(&mut self) -> TargetOutcome {
        let found = self
            .paths
            .target_files
            .iter()
            .find_map(|path| read_limited(path).map(|bytes| (path, bytes)));
        let Some((path, bytes)) = found else {
            self.last_target = None;
            return TargetOutcome::Absent;
        };
        if self.last_target.as_deref() == Some(bytes.as_slice()) {
            return TargetOutcome::Unchanged;
        }
        self.last_target = Some(bytes.clone());
        let path = path.display().to_string();
        let Some((ip, port)) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(parse_panic_target)
        else {
            tracing::warn!(path, "invalid panic-target file; not applied");
            return TargetOutcome::Invalid;
        };
        let written = OpenOptions::new()
            .write(true)
            .open(&self.paths.panic_proc)
            .and_then(|mut proc| proc.write_all(&bytes));
        match written {
            Ok(()) => {
                tracing::info!(path, target = %format!("{ip}:{port}"), "panic target applied");
                TargetOutcome::Applied
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                tracing::info!(
                    path,
                    "kernel has no panic-target control file; file not applied"
                );
                TargetOutcome::Unsupported
            }
            Err(error) => {
                hatos_obs::report_error("panic-target", &error);
                TargetOutcome::Failed
            }
        }
    }
}

/// Read at most one byte more than the kernel accepts, so an oversized
/// file is still rejected without reading all of it.
fn read_limited(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(PANIC_TARGET_MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

/// Write one record to the journal.
fn journal(record: &DecodedRecord) {
    tracing::info!(
        kind = record.kind.as_str(),
        sev = record.severity.as_str(),
        cpu = record.cpu,
        pid = record.pid,
        tid = record.tid,
        t = record.mono_ns,
        comm = record.comm.as_str(),
        body = record.body.as_str(),
        truncated = record.truncated,
        "kernel event"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use hatos_obs::{JournalLayer, Standard};
    use hatos_obs_record::{MAX_RECORD, Record, encode};
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Default)]
    struct Recorder {
        shipped: Vec<DecodedRecord>,
        fail: bool,
    }

    impl Sink for Recorder {
        fn ship(&mut self, records: &[DecodedRecord]) -> io::Result<()> {
            if self.fail {
                return Err(io::Error::other("collector down"));
            }
            self.shipped.extend_from_slice(records);
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Log {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn logged<T>(f: impl FnOnce() -> T) -> (T, String) {
        let log = Log::default();
        let layer = JournalLayer::new(Standard::from_cmdline("hatos-obsd", "", ""), {
            let log = log.clone();
            move || log.clone()
        });
        let out = tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), f);
        let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        (out, text)
    }

    fn record(t: u64, body: &str) -> String {
        let mut out = [0u8; MAX_RECORD];
        let n = encode(
            &Record {
                kind: Kind::Log,
                severity: Severity::Info,
                cpu: 1,
                pid: 0,
                tid: 0,
                mono_ns: t,
                comm: b"kernel",
                body: body.as_bytes(),
            },
            &mut out,
        );
        let mut text = String::from_utf8(out[..n].to_vec()).unwrap();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text
    }

    struct Fixture {
        dir: tempfile::TempDir,
        paths: Paths,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            events: dir.path().join("events"),
            panic_proc: dir.path().join("panic-target-proc"),
            target_files: vec![dir.path().join("local-target"), dir.path().join("target")],
            cursor: dir.path().join("cursor"),
        };
        Fixture { dir, paths }
    }

    fn append(path: &Path, text: &str) {
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    fn bodies(records: &[DecodedRecord]) -> Vec<&str> {
        records.iter().map(|r| r.body.as_str()).collect()
    }

    #[test]
    fn replays_existing_events_once_then_follows() {
        let fx = fixture();
        append(
            &fx.paths.events,
            &(record(10, "msg=a") + &record(20, "msg=b")),
        );
        let mut drainer = Drainer::open(fx.paths.clone(), Recorder::default()).unwrap();
        assert!(drainer.has_events());
        assert_eq!(bodies(&drainer.drain().unwrap()), ["msg=a", "msg=b"]);
        assert_eq!(drainer.drain().unwrap(), Vec::<DecodedRecord>::new());
        append(&fx.paths.events, &record(30, "msg=c"));
        assert_eq!(bodies(&drainer.drain().unwrap()), ["msg=c"]);
        assert_eq!(bodies(&drainer.sink().shipped), ["msg=a", "msg=b", "msg=c"]);

        // A restarted drainer replays the ring from the start but ships only new records.
        append(&fx.paths.events, &record(40, "msg=d"));
        let mut restarted = Drainer::open(fx.paths.clone(), Recorder::default()).unwrap();
        assert_eq!(bodies(&restarted.drain().unwrap()), ["msg=d"]);
        assert_eq!(bodies(&restarted.sink().shipped), ["msg=d"]);
        drop(fx.dir);
    }

    #[test]
    fn lost_marker_becomes_a_gap_event() {
        let text = format!("# lost 3\n{}", record(50, "msg=after"));
        let events = parse_events(&text);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, Kind::Gap);
        assert_eq!(events[0].severity, Severity::Warn);
        assert_eq!(events[0].body, "lost=3");
        assert_eq!(events[0].comm, "kernel");
        assert_eq!(events[1].body, "msg=after");
        assert_eq!(events[1].mono_ns, 50);
        // A gap is always shipped and never moves the cursor.
        assert_eq!(next_cursor(Some(99), &events[0]), (true, Some(99)));
    }

    #[test]
    fn missing_proc_file_is_not_an_error() {
        let fx = fixture();
        let mut drainer = Drainer::open(fx.paths.clone(), Recorder::default()).unwrap();
        assert!(!drainer.has_events());
        assert_eq!(drainer.drain().unwrap(), Vec::<DecodedRecord>::new());
        assert_eq!(drainer.check_panic_target(), TargetOutcome::Absent);
        // A valid file with no control file (AArch64, Linux) is reported, not fatal.
        std::fs::write(&fx.paths.target_files[1], "ip=10.0.2.2\nport=6600\n").unwrap();
        let (outcome, log) = logged(|| drainer.check_panic_target());
        assert_eq!(outcome, TargetOutcome::Unsupported);
        assert!(log.contains("no panic-target control file"), "{log}");
    }

    #[test]
    fn panic_target_file_written_to_proc_when_valid() {
        let fx = fixture();
        let text = "# Kudzu\nip=10.0.2.2\nport=6600\n";
        std::fs::write(&fx.paths.target_files[1], text).unwrap();
        std::fs::write(&fx.paths.panic_proc, "").unwrap();
        let mut drainer = Drainer::open(fx.paths.clone(), Recorder::default()).unwrap();
        let (outcome, log) = logged(|| drainer.check_panic_target());
        assert_eq!(outcome, TargetOutcome::Applied);
        assert!(log.contains("panic target applied"), "{log}");
        assert!(log.contains("10.0.2.2:6600"), "{log}");
        assert_eq!(std::fs::read_to_string(&fx.paths.panic_proc).unwrap(), text);
        assert_eq!(drainer.check_panic_target(), TargetOutcome::Unchanged);

        // The data-volume copy wins over the image copy.
        std::fs::write(&fx.paths.panic_proc, "").unwrap();
        std::fs::write(&fx.paths.target_files[0], "ip=192.168.1.5\nport=7000\n").unwrap();
        assert_eq!(drainer.check_panic_target(), TargetOutcome::Applied);
        assert!(
            std::fs::read_to_string(&fx.paths.panic_proc)
                .unwrap()
                .contains("192.168.1.5")
        );
    }

    #[test]
    fn invalid_target_file_is_logged_not_applied() {
        let fx = fixture();
        std::fs::write(&fx.paths.target_files[1], "ip=0.0.0.0\nport=0\n").unwrap();
        std::fs::write(&fx.paths.panic_proc, "").unwrap();
        let mut drainer = Drainer::open(fx.paths.clone(), Recorder::default()).unwrap();
        let (outcome, log) = logged(|| drainer.check_panic_target());
        assert_eq!(outcome, TargetOutcome::Invalid);
        assert!(log.starts_with("WARN "), "{log}");
        assert!(log.contains("invalid panic-target file"), "{log}");
        assert_eq!(std::fs::read_to_string(&fx.paths.panic_proc).unwrap(), "");
        // Logged once per file text, not on every poll.
        let (outcome, log) = logged(|| drainer.check_panic_target());
        assert_eq!(outcome, TargetOutcome::Unchanged);
        assert!(log.is_empty(), "{log}");
        // Text that is not UTF-8 is invalid too and never crashes the service.
        std::fs::write(&fx.paths.target_files[1], [0xff, 0xfe]).unwrap();
        assert_eq!(drainer.check_panic_target(), TargetOutcome::Invalid);
    }

    #[test]
    fn parse_panic_target_follows_kernel_rules() {
        let ok = Some((Ipv4Addr::new(10, 0, 2, 2), 6600));
        assert_eq!(parse_panic_target("ip=10.0.2.2\nport=6600"), ok);
        assert_eq!(
            parse_panic_target(" ip = 10.0.2.2 # c\nport=1\nport=6600\nx=y"),
            ok
        );
        assert_eq!(parse_panic_target("ip=10.0.2.2"), None);
        assert_eq!(parse_panic_target("port=6600"), None);
        assert_eq!(parse_panic_target("ip=255.255.255.255\nport=1"), None);
        assert_eq!(parse_panic_target("ip=10.0.2.2\nport=+1"), None);
        assert_eq!(parse_panic_target("ip=10.0.2.2\nport=70000"), None);
        assert_eq!(parse_panic_target("ip=10.0.2\nport=1"), None);
        let long = format!("ip=10.0.2.2\nport=6600\n#{}", "x".repeat(PANIC_TARGET_MAX));
        assert_eq!(parse_panic_target(&long), None);
    }

    #[test]
    fn parse_events_keeps_multiline_bodies_and_skips_garbage() {
        let text = format!(
            "noise\n{}{}# lost x\n",
            record(5, "line one\nline two"),
            record(6, "")
        );
        let events = parse_events(&text);
        assert_eq!(bodies(&events), ["line one\nline two", ""]);
        let cut = format!("{}...truncated\n", record(7, "partial").trim_end());
        let cut = cut.replace("partial...", "partial\n...");
        let events = parse_events(&cut);
        assert!(events[0].truncated, "{cut:?}");
        assert_eq!(parse_events(""), Vec::<DecodedRecord>::new());
    }

    #[test]
    fn next_cursor_skips_records_at_or_before_cursor() {
        let rec = &parse_events(&record(20, "x"))[0];
        assert_eq!(next_cursor(None, rec), (true, Some(20)));
        assert_eq!(next_cursor(Some(10), rec), (true, Some(20)));
        assert_eq!(next_cursor(Some(20), rec), (false, Some(20)));
        assert_eq!(next_cursor(Some(30), rec), (false, Some(30)));
    }

    #[test]
    fn failed_ship_keeps_records_in_journal() {
        let fx = fixture();
        append(&fx.paths.events, &record(10, "msg=kept"));
        let sink = Recorder {
            fail: true,
            ..Recorder::default()
        };
        let mut drainer = Drainer::open(fx.paths.clone(), sink).unwrap();
        let (records, log) = logged(|| drainer.drain().unwrap());
        assert_eq!(bodies(&records), ["msg=kept"]);
        assert!(log.contains("collector unavailable"), "{log}");
        assert!(log.contains("kernel event"), "{log}");
        assert!(log.contains("msg=kept"), "{log}");
        // The cursor still moves: a restart does not ship the record again.
        assert_eq!(
            std::fs::read_to_string(&fx.paths.cursor).unwrap().trim(),
            "10"
        );
    }

    #[test]
    fn unreadable_ring_is_an_error() {
        let fx = fixture();
        std::fs::create_dir(&fx.paths.events).unwrap();
        let mut drainer = Drainer::open(fx.paths.clone(), Recorder::default()).unwrap();
        assert!(drainer.drain().is_err());
        let ((), log) = logged(|| {
            drainer.tick();
            drainer.tick();
        });
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.starts_with("ERROR "), "{log}");
    }

    #[test]
    fn start_reports_absent_ring() {
        let fx = fixture();
        let mut drainer = Drainer::open(fx.paths.clone(), Recorder::default()).unwrap();
        let ((), log) = logged(|| drainer.start());
        assert!(log.contains("kernel event ring absent"), "{log}");
    }
}
