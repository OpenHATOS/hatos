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

/// Decode one `read` of `/proc/hatos/events`.
///
/// The kernel returns exactly one line per `read`: a `# lost N` line or one
/// whole record. The chunk is never split further, because record bodies keep
/// raw newlines and a body line may itself look like a header or a gap line.
/// `# lost N` becomes a `gap` record; anything undecodable is `None`.
#[must_use]
pub fn parse_event(chunk: &str) -> Option<DecodedRecord> {
    if let Some(count) = chunk.strip_prefix("# lost ") {
        return count
            .strip_suffix('\n')
            .unwrap_or(count)
            .parse()
            .ok()
            .map(gap);
    }
    // The kernel ends every record with a newline; drop it unless it belongs
    // to the truncation marker (or is the header's own line end).
    let marker = std::str::from_utf8(hatos_obs_record::MARKER).unwrap_or_default();
    let text = match chunk.split_once('\n') {
        Some((_, body)) if !body.is_empty() && !body.ends_with(marker) => {
            chunk.strip_suffix('\n').unwrap_or(chunk)
        }
        _ => chunk,
    };
    hatos_obs_record::decode(text.as_bytes()).ok()
}

/// Decode a sequence of `read` chunks with [`parse_event`], skipping bad ones.
#[must_use]
pub fn parse_events<'a>(chunks: impl IntoIterator<Item = &'a str>) -> Vec<DecodedRecord> {
    chunks.into_iter().filter_map(parse_event).collect()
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

/// Parse panic-target text the way the kernel does
/// (`kernel_core::obs::target::from_file`): a repeated key takes its last
/// valid value. `tests/fixtures/panic-target-cases.txt` holds the cases both
/// parsers are tested against.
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
            "ip" => ip = value.parse::<Ipv4Addr>().ok().or(ip),
            "port" => port = parse_port(value).or(port),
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

/// Which operations failed last time, so each failure is logged once.
#[derive(Clone, Copy, Debug, Default)]
struct Failed {
    ship: bool,
    read: bool,
}

/// Reads the event ring and applies the panic-target file.
pub struct Drainer<S> {
    paths: Paths,
    sink: S,
    events: Option<Box<dyn Read + Send>>,
    cursor: Option<u64>,
    replaying: bool,
    failed: Failed,
    last_target: Option<Vec<u8>>,
    /// File text whose write to the control file last failed: the failure
    /// is logged once per text, and again when the text changes.
    failed_target: Option<Vec<u8>>,
}

impl<S: Sink> Drainer<S> {
    /// Open the event ring. Without a usable ring (Linux fallback, or an
    /// open error, which is logged) the drainer still handles the
    /// panic-target file.
    pub fn open(paths: Paths, sink: S) -> Self {
        let events: Option<Box<dyn Read + Send>> = match File::open(&paths.events) {
            Ok(file) => Some(Box::new(file)),
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    hatos_obs::report_error("events", &error);
                }
                None
            }
        };
        Self::with_events(paths, sink, events)
    }

    /// Drainer reading records from `events`, one record per `read` call.
    pub fn with_events(paths: Paths, sink: S, events: Option<Box<dyn Read + Send>>) -> Self {
        let cursor = std::fs::read_to_string(&paths.cursor)
            .ok()
            .and_then(|text| text.trim().parse().ok());
        Self {
            paths,
            sink,
            events,
            cursor,
            replaying: true,
            failed: Failed::default(),
            failed_target: None,
            last_target: None,
        }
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

    /// First pass: read the replay and apply the panic-target file, call
    /// `ready`, then deliver the replay. Readiness never waits on the collector.
    pub fn start(&mut self, ready: impl FnOnce()) {
        if !self.has_events() {
            tracing::info!("no {EVENTS}: kernel event ring absent (Linux fallback)");
        }
        let replay = self.read_new();
        self.check_panic_target();
        ready();
        self.finish(replay);
    }

    /// One poll: deliver new records and check the panic-target file.
    /// Errors are logged once until the next success.
    pub fn tick(&mut self) {
        let records = self.read_new();
        self.finish(records);
        self.check_panic_target();
    }

    /// Deliver what [`Self::read_new`] returned and log a read error once.
    fn finish(&mut self, read: (Vec<DecodedRecord>, Option<io::Error>)) {
        let (records, failure) = read;
        if !records.is_empty() {
            self.deliver(&records);
        }
        match failure {
            None => self.failed.read = false,
            Some(error) => {
                if !self.failed.read {
                    hatos_obs::report_error("events", &error);
                }
                self.failed.read = true;
            }
        }
    }

    /// Read every record available now and deliver the new ones.
    ///
    /// # Errors
    /// Reading the ring failed; records read before the failure are still
    /// delivered.
    pub fn drain(&mut self) -> io::Result<Vec<DecodedRecord>> {
        let (records, failure) = self.read_new();
        if !records.is_empty() {
            self.deliver(&records);
        }
        failure.map_or(Ok(records), Err)
    }

    /// Read until the ring returns 0 and keep the records not yet delivered.
    /// A read error stops reading but keeps the records already read, since
    /// the kernel cursor has moved past them.
    fn read_new(&mut self) -> (Vec<DecodedRecord>, Option<io::Error>) {
        let Some(events) = &mut self.events else {
            return (Vec::new(), None);
        };
        let mut buf = vec![0u8; READ_BUF];
        let mut failure = None;
        let mut fresh = Vec::new();
        let before = self.cursor;
        // Bounded so a busy ring cannot starve the panic-target check.
        for _ in 0..MAX_READS {
            let n = match events.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            };
            let Some(record) = parse_event(&String::from_utf8_lossy(&buf[..n])) else {
                continue;
            };
            let (new, cursor) = next_cursor(self.cursor, &record);
            self.cursor = cursor;
            // Only a replay can repeat records an earlier run already shipped.
            if new || !self.replaying {
                fresh.push(record);
            }
        }
        self.replaying = false;
        if let (Some(cursor), true) = (self.cursor, self.cursor != before) {
            // Best effort: without it a restart ships some records twice.
            let _ = std::fs::write(&self.paths.cursor, format!("{cursor}\n"));
        }
        (fresh, failure)
    }

    fn deliver(&mut self, records: &[DecodedRecord]) {
        match self.sink.ship(records) {
            Ok(()) => {
                if self.failed.ship {
                    tracing::info!("collector reachable; shipping kernel events");
                }
                self.failed.ship = false;
            }
            Err(error) => {
                if !self.failed.ship {
                    tracing::info!(error = %error, "collector unavailable; kernel events go to the journal");
                }
                self.failed.ship = true;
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
        let failed_before = self.failed_target.take();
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
                if failed_before.as_deref() != Some(bytes.as_slice()) {
                    hatos_obs::report_error("panic-target", &error);
                }
                // Retry on the next poll (the failure may be transient); log
                // once per file text.
                self.failed_target = Some(bytes);
                self.last_target = None;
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
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Default)]
    struct Recorder {
        shipped: Vec<DecodedRecord>,
        fail: bool,
        ready: Option<Arc<AtomicBool>>,
        ready_at_ship: Vec<bool>,
    }

    impl Sink for Recorder {
        fn ship(&mut self, records: &[DecodedRecord]) -> io::Result<()> {
            if let Some(ready) = &self.ready {
                self.ready_at_ship.push(ready.load(Ordering::SeqCst));
            }
            if self.fail {
                return Err(io::Error::other("collector down"));
            }
            self.shipped.extend_from_slice(records);
            Ok(())
        }
    }

    /// Stand-in for `/proc/hatos/events`: each `read` returns one queued
    /// chunk (a record or a `# lost N` line) or error, then 0 when empty.
    #[derive(Clone, Default)]
    struct Ring(Arc<Mutex<VecDeque<Result<String, io::ErrorKind>>>>);

    impl Ring {
        fn push(&self, chunk: String) {
            self.0.lock().unwrap().push_back(Ok(chunk));
        }
        fn fail(&self, kind: io::ErrorKind) {
            self.0.lock().unwrap().push_back(Err(kind));
        }
        fn reader(&self) -> Box<dyn Read + Send> {
            Box::new(self.clone())
        }
    }

    impl Read for Ring {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.0.lock().unwrap().pop_front() {
                None => Ok(0),
                Some(Err(kind)) => Err(kind.into()),
                Some(Ok(chunk)) => {
                    // Like the kernel: the whole line fits, or EINVAL.
                    let dst = buf
                        .get_mut(..chunk.len())
                        .ok_or(io::ErrorKind::InvalidInput)?;
                    dst.copy_from_slice(chunk.as_bytes());
                    Ok(chunk.len())
                }
            }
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

    /// One record as the kernel returns it from a `read`.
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
        _dir: tempfile::TempDir,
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
        Fixture { _dir: dir, paths }
    }

    fn bodies(records: &[DecodedRecord]) -> Vec<&str> {
        records.iter().map(|r| r.body.as_str()).collect()
    }

    fn cursor_file(fx: &Fixture) -> String {
        std::fs::read_to_string(&fx.paths.cursor)
            .unwrap()
            .trim()
            .to_owned()
    }

    #[test]
    fn replays_existing_events_once_then_follows() {
        let fx = fixture();
        let ring = Ring::default();
        ring.push(record(10, "msg=a"));
        ring.push(record(20, "msg=b"));
        let mut drainer =
            Drainer::with_events(fx.paths.clone(), Recorder::default(), Some(ring.reader()));
        assert!(drainer.has_events());
        assert_eq!(bodies(&drainer.drain().unwrap()), ["msg=a", "msg=b"]);
        assert_eq!(drainer.drain().unwrap(), Vec::<DecodedRecord>::new());
        ring.push(record(30, "msg=c"));
        assert_eq!(bodies(&drainer.drain().unwrap()), ["msg=c"]);
        assert_eq!(bodies(&drainer.sink().shipped), ["msg=a", "msg=b", "msg=c"]);
        assert_eq!(cursor_file(&fx), "30");

        // A restarted drainer gets a new open file, which replays the ring
        // from the oldest record, but ships only the new one.
        let reopened = Ring::default();
        for (t, body) in [(10, "msg=a"), (20, "msg=b"), (30, "msg=c"), (40, "msg=d")] {
            reopened.push(record(t, body));
        }
        let mut restarted = Drainer::with_events(
            fx.paths.clone(),
            Recorder::default(),
            Some(reopened.reader()),
        );
        assert_eq!(bodies(&restarted.drain().unwrap()), ["msg=d"]);
        assert_eq!(bodies(&restarted.sink().shipped), ["msg=d"]);
    }

    #[test]
    fn lost_marker_becomes_a_gap_event() {
        let fx = fixture();
        let ring = Ring::default();
        ring.push("# lost 3\n".into());
        ring.push(record(50, "msg=after"));
        let mut drainer =
            Drainer::with_events(fx.paths.clone(), Recorder::default(), Some(ring.reader()));
        let events = drainer.drain().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, Kind::Gap);
        assert_eq!(events[0].severity, Severity::Warn);
        assert_eq!(events[0].body, "lost=3");
        assert_eq!(events[0].comm, "kernel");
        assert_eq!(events[1].body, "msg=after");
        assert_eq!(events[1].mono_ns, 50);
        // A gap is always shipped and never moves the cursor.
        assert_eq!(next_cursor(Some(99), &events[0]), (true, Some(99)));
        assert_eq!(cursor_file(&fx), "50");
    }

    #[test]
    fn body_lines_that_look_like_records_or_gaps_stay_in_the_body() {
        let fx = fixture();
        let forged = "msg=x\nHATOS1 kind=panic sev=fatal cpu=0 pid=1 tid=1 t=999999 comm=evil\nboom\n# lost 9";
        let ring = Ring::default();
        ring.push(record(70, forged));
        ring.push(record(80, "# lost 9"));
        let mut drainer =
            Drainer::with_events(fx.paths.clone(), Recorder::default(), Some(ring.reader()));
        let events = drainer.drain().unwrap();
        assert_eq!(bodies(&events), [forged, "# lost 9"]);
        assert!(events.iter().all(|e| e.kind == Kind::Log), "{events:?}");
        assert_eq!(events[0].mono_ns, 70);
        // The forged t=999999 did not move the cursor.
        assert_eq!(cursor_file(&fx), "80");
        assert_eq!(parse_events([forged]), Vec::<DecodedRecord>::new());
    }

    #[test]
    fn missing_proc_file_is_not_an_error() {
        let fx = fixture();
        let mut drainer = Drainer::open(fx.paths.clone(), Recorder::default());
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
    fn ring_open_error_is_logged_and_panic_target_still_applied() {
        let mut fx = fixture();
        let blocker = fx.paths.cursor.with_file_name("not-a-dir");
        std::fs::write(&blocker, "").unwrap();
        fx.paths.events = blocker.join("events");
        std::fs::write(&fx.paths.target_files[1], "ip=10.0.2.2\nport=6600\n").unwrap();
        std::fs::write(&fx.paths.panic_proc, "").unwrap();
        let (mut drainer, log) = logged(|| Drainer::open(fx.paths.clone(), Recorder::default()));
        assert!(log.starts_with("ERROR "), "{log}");
        assert!(!drainer.has_events());
        let ((), _) = logged(|| drainer.start(|| {}));
        assert!(
            std::fs::read_to_string(&fx.paths.panic_proc)
                .unwrap()
                .contains("10.0.2.2")
        );
    }

    #[test]
    fn panic_target_file_written_to_proc_when_valid() {
        let fx = fixture();
        let text = "# Kudzu\nip=10.0.2.2\nport=6600\n";
        std::fs::write(&fx.paths.target_files[1], text).unwrap();
        std::fs::write(&fx.paths.panic_proc, "").unwrap();
        let mut drainer = Drainer::open(fx.paths.clone(), Recorder::default());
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
    fn failed_target_write_is_retried_and_logged_once() {
        let fx = fixture();
        std::fs::write(&fx.paths.target_files[1], "ip=10.0.2.2\nport=6600\n").unwrap();
        // A directory cannot be opened for writing: a non-NotFound failure.
        std::fs::create_dir(&fx.paths.panic_proc).unwrap();
        let mut drainer = Drainer::open(fx.paths.clone(), Recorder::default());
        let ((a, b), log) = logged(|| (drainer.check_panic_target(), drainer.check_panic_target()));
        assert_eq!((a, b), (TargetOutcome::Failed, TargetOutcome::Failed));
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.starts_with("ERROR "), "{log}");
        // New file text that also fails: logged again, once.
        std::fs::write(&fx.paths.target_files[1], "ip=10.0.2.3\nport=6600\n").unwrap();
        let ((a, b), log) = logged(|| (drainer.check_panic_target(), drainer.check_panic_target()));
        assert_eq!((a, b), (TargetOutcome::Failed, TargetOutcome::Failed));
        assert_eq!(log.lines().count(), 1, "{log}");
        std::fs::write(&fx.paths.target_files[1], "ip=10.0.2.2\nport=6600\n").unwrap();
        let _ = logged(|| drainer.check_panic_target());
        // Same file text, but the control file now works: the retry applies it.
        std::fs::remove_dir(&fx.paths.panic_proc).unwrap();
        std::fs::write(&fx.paths.panic_proc, "").unwrap();
        assert_eq!(drainer.check_panic_target(), TargetOutcome::Applied);
        assert!(
            std::fs::read_to_string(&fx.paths.panic_proc)
                .unwrap()
                .contains("10.0.2.2")
        );
    }

    #[test]
    fn invalid_target_file_is_logged_not_applied() {
        let fx = fixture();
        std::fs::write(&fx.paths.target_files[1], "ip=0.0.0.0\nport=0\n").unwrap();
        std::fs::write(&fx.paths.panic_proc, "").unwrap();
        let mut drainer = Drainer::open(fx.paths.clone(), Recorder::default());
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
    fn parse_panic_target_agrees_with_the_shared_cases() {
        let cases = include_str!("../../../tests/fixtures/panic-target-cases.txt");
        let mut checked = 0;
        for case in cases.split("\n== ").skip(1) {
            let (expected, text) = case.split_once('\n').unwrap_or((case, ""));
            let want = (expected != "none").then(|| {
                let (ip, port) = expected.split_once(':').unwrap();
                (
                    ip.parse::<Ipv4Addr>().unwrap(),
                    port.parse::<u16>().unwrap(),
                )
            });
            assert_eq!(parse_panic_target(text), want, "case {expected}:\n{text}");
            checked += 1;
        }
        assert!(checked >= 10, "only {checked} cases");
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
    fn parse_event_handles_multiline_empty_truncated_and_garbage_chunks() {
        let multi = record(5, "line one\nline two");
        let empty = record(6, "");
        let events = parse_events([multi.as_str(), "noise\n", empty.as_str(), "# lost x\n"]);
        assert_eq!(bodies(&events), ["line one\nline two", ""]);
        let cut = format!("{}\n...truncated\n", record(7, "partial").trim_end());
        assert!(parse_event(&cut).unwrap().truncated, "{cut:?}");
        assert_eq!(parse_event(""), None);
        assert_eq!(parse_event("# lost 4").unwrap().body, "lost=4");
    }

    #[test]
    fn next_cursor_skips_records_at_or_before_cursor() {
        let rec = &parse_event(&record(20, "x")).unwrap();
        assert_eq!(next_cursor(None, rec), (true, Some(20)));
        assert_eq!(next_cursor(Some(10), rec), (true, Some(20)));
        assert_eq!(next_cursor(Some(20), rec), (false, Some(20)));
        assert_eq!(next_cursor(Some(30), rec), (false, Some(30)));
    }

    #[test]
    fn failed_ship_keeps_records_in_journal() {
        let fx = fixture();
        let ring = Ring::default();
        ring.push(record(10, "msg=kept"));
        let sink = Recorder {
            fail: true,
            ..Recorder::default()
        };
        let mut drainer = Drainer::with_events(fx.paths.clone(), sink, Some(ring.reader()));
        let (records, log) = logged(|| drainer.drain().unwrap());
        assert_eq!(bodies(&records), ["msg=kept"]);
        assert!(log.contains("collector unavailable"), "{log}");
        assert!(log.contains("kernel event"), "{log}");
        assert!(log.contains("msg=kept"), "{log}");
        // The cursor still moves: a restart does not ship the record again.
        assert_eq!(cursor_file(&fx), "10");
        // Recovery is logged once.
        drainer.sink.fail = false;
        ring.push(record(11, "msg=sent"));
        let (_, log) = logged(|| drainer.drain().unwrap());
        assert!(log.contains("collector reachable"), "{log}");
    }

    #[test]
    fn read_error_keeps_records_already_read_and_logs_once() {
        let fx = fixture();
        let ring = Ring::default();
        ring.push(record(10, "msg=before"));
        ring.fail(io::ErrorKind::Other);
        ring.push(record(20, "msg=after"));
        ring.fail(io::ErrorKind::Other);
        ring.fail(io::ErrorKind::Interrupted);
        let mut drainer =
            Drainer::with_events(fx.paths.clone(), Recorder::default(), Some(ring.reader()));
        assert!(drainer.drain().is_err());
        assert_eq!(bodies(&drainer.sink().shipped), ["msg=before"]);
        let ((), log) = logged(|| {
            drainer.tick();
            drainer.tick();
        });
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.starts_with("ERROR "), "{log}");
        assert_eq!(bodies(&drainer.sink().shipped), ["msg=before", "msg=after"]);
    }

    #[test]
    fn start_signals_ready_before_shipping_the_replay() {
        let fx = fixture();
        let ring = Ring::default();
        ring.push(record(10, "msg=early"));
        let ready = Arc::new(AtomicBool::new(false));
        let sink = Recorder {
            ready: Some(ready.clone()),
            ..Recorder::default()
        };
        let mut drainer = Drainer::with_events(fx.paths.clone(), sink, Some(ring.reader()));
        drainer.start(|| ready.store(true, Ordering::SeqCst));
        assert_eq!(drainer.sink().ready_at_ship, [true]);
        assert_eq!(bodies(&drainer.sink().shipped), ["msg=early"]);
    }

    #[test]
    fn start_reports_absent_ring() {
        let fx = fixture();
        let mut drainer = Drainer::open(fx.paths.clone(), Recorder::default());
        let mut called = false;
        let ((), log) = logged(|| drainer.start(|| called = true));
        assert!(called);
        assert!(log.contains("kernel event ring absent"), "{log}");
    }
}
