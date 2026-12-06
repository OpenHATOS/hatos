use flate2::{Compression, write::GzEncoder};
use rusqlite::{Connection, params};
use std::{
    fs::{self, File},
    io::{self, BufWriter, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const ARCHIVE_AGE: Duration = Duration::from_hours(30 * 24);
const ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

struct Retention {
    recent_seconds: i64,
    recent_rows: i64,
    batch_rows: i64,
    passes: usize,
    archive_age: Duration,
    archive_bytes: u64,
}

impl Retention {
    const DEFAULT: Self = Self {
        recent_seconds: 7 * 86_400,
        recent_rows: 50_000,
        batch_rows: 2000,
        passes: 8,
        archive_age: ARCHIVE_AGE,
        archive_bytes: ARCHIVE_BYTES,
    };
}

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub struct Store {
    db: Connection,
    archives: PathBuf,
}

pub fn now() -> i64 {
    unix_seconds(SystemTime::now())
}

fn unix_seconds(time: SystemTime) -> i64 {
    i64::try_from(
        time.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
    .unwrap_or(i64::MAX)
}

fn current_euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn validate_directory(
    path: &Path,
    metadata: &fs::Metadata,
    expected_uid: u32,
    label: &str,
) -> io::Result<()> {
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} directory {} must not be a symlink", path.display()),
        ));
    }
    if !metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("{label} path {} is not a directory", path.display()),
        ));
    }
    if metadata.uid() != expected_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{label} directory {} is owned by uid {}, expected {expected_uid}",
                path.display(),
                metadata.uid()
            ),
        ));
    }
    let mode = metadata.permissions().mode() & 0o7777;
    if mode & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{label} directory {} has mode {mode:#05o}; group and other write bits must be clear",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn ensure_managed_dir(
    path: &Path,
    expected_uid: u32,
    label: &str,
    create_parents: bool,
) -> io::Result<()> {
    // Strip trailing slashes/dots so lstat checks the leaf itself rather than following a symlink.
    let path = path.components().as_path();
    match fs::symlink_metadata(path) {
        Ok(metadata) => validate_directory(path, &metadata, expected_uid, label),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if create_parents
                && let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)?;
            }
            match fs::DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => {}
                Err(create_err) if create_err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(create_err) => return Err(create_err),
            }
            let metadata = fs::symlink_metadata(path)?;
            validate_directory(path, &metadata, expected_uid, label)
        }
        Err(error) => Err(error),
    }
}

impl Store {
    pub fn open(directory: &Path) -> Result<Self> {
        Self::open_for_uid(directory, current_euid())
    }

    fn open_for_uid(directory: &Path, expected_uid: u32) -> Result<Self> {
        let state = directory.components().as_path();
        ensure_managed_dir(state, expected_uid, "state", true)?;
        let archives = state.join("archives");
        ensure_managed_dir(&archives, expected_uid, "archive", false)?;
        let db = Connection::open(state.join("recent.sqlite3"))?;
        db.execute_batch(include_str!("schema.sql"))?;
        Ok(Self { db, archives })
    }

    pub fn insert(&mut self, frames: &[Vec<u8>]) -> Result<()> {
        self.insert_at(frames, now())
    }

    pub(super) fn insert_at(&mut self, frames: &[Vec<u8>], received: i64) -> Result<()> {
        let transaction = self.db.transaction()?;
        {
            let mut insert = transaction.prepare_cached(
                "INSERT INTO logs(received_at, timestamp, host, unit, pid, kind, message, raw, sequence)
                 VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(host, sequence) DO NOTHING",
            )?;
            for frame in frames {
                let log = parse(frame)?;
                insert.execute(params![
                    received,
                    log.timestamp,
                    log.host,
                    log.unit,
                    log.pid,
                    log.kind,
                    log.message,
                    frame,
                    log.sequence,
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn maintain(&mut self) -> Result<()> {
        self.maintain_with(&Retention::DEFAULT, &SystemTime::now)
    }

    fn maintain_with(
        &mut self,
        retention: &Retention,
        clock: &dyn Fn() -> SystemTime,
    ) -> Result<()> {
        // Limit each pass so an archive backlog leaves time for ingestion.
        for _ in 0..retention.passes {
            let Some((first, last)) = self.archive_range(retention, clock)? else {
                break;
            };
            self.archive(first, last)?;
        }
        self.db.execute_batch("PRAGMA incremental_vacuum(256)")?;
        self.prune_archives(retention, clock)
    }

    fn archive_range(
        &self,
        retention: &Retention,
        clock: &dyn Fn() -> SystemTime,
    ) -> Result<Option<(i64, i64)>> {
        // Persist membership before publishing an archive. Retrying after a crash
        // uses the same rows and filename, even when eligible IDs are interleaved.
        let pending = || {
            self.db.query_row(
                "SELECT min(log_id), max(log_id) FROM archive_queue",
                [],
                |row| {
                    let first: Option<i64> = row.get(0)?;
                    let last: Option<i64> = row.get(1)?;
                    Ok(first.zip(last))
                },
            )
        };
        if let Some(range) = pending()? {
            return Ok(Some(range));
        }
        self.db.execute(
            "INSERT INTO archive_queue
             SELECT id FROM logs
             WHERE received_at < ?1 OR id <= coalesce(
                 (SELECT id FROM logs ORDER BY id DESC LIMIT 1 OFFSET ?2), 0)
             ORDER BY id LIMIT ?3",
            params![
                unix_seconds(clock()).saturating_sub(retention.recent_seconds),
                retention.recent_rows,
                retention.batch_rows
            ],
        )?;
        Ok(pending()?)
    }

    fn archive(&mut self, first: i64, last: i64) -> Result<()> {
        let destination = self
            .archives
            .join(format!("logs-{first:016}-{last:016}.jsonl.gz"));
        if !destination.try_exists()? {
            // tempfile uses a random name and exclusive creation in this directory.
            let mut temporary = tempfile::NamedTempFile::new_in(&self.archives)?;
            let mut output = GzEncoder::new(
                BufWriter::new(temporary.as_file_mut()),
                Compression::default(),
            );
            let mut query = self.db.prepare(
                "SELECT id, received_at, timestamp, host, unit, pid, kind, message, hex(raw)
                 FROM archive_queue JOIN logs ON logs.id = archive_queue.log_id ORDER BY id",
            )?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                serde_json::to_writer(
                    &mut output,
                    &serde_json::json!({
                        "id": row.get::<_, i64>(0)?,
                        "received_at": row.get::<_, i64>(1)?,
                        "timestamp": row.get::<_, String>(2)?,
                        "host": row.get::<_, String>(3)?,
                        "unit": row.get::<_, String>(4)?,
                        "pid": row.get::<_, String>(5)?,
                        "kind": row.get::<_, String>(6)?,
                        "message": row.get::<_, String>(7)?,
                        "wire_hex": row.get::<_, String>(8)?,
                    }),
                )?;
                output.write_all(b"\n")?;
            }
            let mut file = output.finish()?;
            file.flush()?;
            file.get_ref().sync_all()?;
            drop(file);
            temporary.persist(destination)?;
        }
        File::open(&self.archives)?.sync_all()?;
        let transaction = self.db.transaction()?;
        transaction.execute(
            "DELETE FROM logs WHERE id IN (SELECT log_id FROM archive_queue)",
            [],
        )?;
        transaction.execute("DELETE FROM archive_queue", [])?;
        transaction.commit()?;
        Ok(())
    }

    fn prune_archives(&self, retention: &Retention, clock: &dyn Fn() -> SystemTime) -> Result<()> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.archives)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("logs-")
                && name.ends_with(".jsonl.gz")
                && entry.file_type()?.is_file()
            {
                let metadata = entry.metadata()?;
                files.push((metadata.modified()?, metadata.len(), entry.path()));
            }
        }
        files.sort_unstable();
        let mut bytes: u64 = files.iter().map(|(_, size, _)| size).sum();
        let now = clock();
        for (modified, size, path) in files {
            if now.duration_since(modified).unwrap_or_default() > retention.archive_age
                || bytes > retention.archive_bytes
            {
                fs::remove_file(path)?;
                bytes -= size;
            }
        }
        Ok(())
    }
}

pub(crate) fn parse(frame: &[u8]) -> io::Result<ParsedFrame> {
    let wire = String::from_utf8_lossy(frame);
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid RFC 5424 syslog header");
    let mut fields = wire.splitn(7, ' ');
    let priority = fields
        .next()
        .and_then(|field| field.strip_prefix('<'))
        .and_then(|field| field.strip_suffix(">1"))
        .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|value| value.parse::<u8>().ok());
    if priority.is_none_or(|value| value > 191) {
        return Err(invalid());
    }
    let mut header = |maximum: usize| {
        fields
            .next()
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= maximum
                    && value.bytes().all(|byte| byte.is_ascii_graphic())
            })
            .ok_or_else(invalid)
    };
    let timestamp = header(32)?;
    let host = header(255)?;
    let unit = header(48)?;
    let pid = header(128)?;
    let kind = header(32)?;
    let (structured, message) =
        split_data(fields.next().ok_or_else(invalid)?).ok_or_else(invalid)?;
    // The HATOS sender uses a per-boot random hostname and RFC 5424 meta sequenceId.
    let sequence = Some(host)
        .filter(|host| hatos_syslog::is_boot_hostname(host))
        .and_then(|_| structured.strip_prefix("[meta sequenceId=\""))
        .and_then(|data| data.strip_suffix("\"]"))
        .filter(|sequence| sequence.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|sequence| sequence.parse().ok())
        .filter(|sequence| (1..=2_147_483_647).contains(sequence));
    Ok(ParsedFrame {
        timestamp: timestamp.into(),
        host: host.into(),
        unit: unit.into(),
        pid: pid.into(),
        kind: kind.into(),
        message: message.strip_prefix('\u{feff}').unwrap_or(message).into(),
        sequence,
    })
}

pub(crate) struct ParsedFrame {
    pub(crate) timestamp: String,
    pub(crate) host: String,
    pub(crate) unit: String,
    pub(crate) pid: String,
    pub(crate) kind: String,
    pub(crate) message: String,
    pub(crate) sequence: Option<u32>,
}

fn split_data(rest: &str) -> Option<(&str, &str)> {
    if rest == "-" || rest.starts_with("- ") {
        return Some(("-", rest.get(2..).unwrap_or_default()));
    }
    let mut offset = 0;
    while rest.as_bytes().get(offset) == Some(&b'[') {
        offset += 1;
        let mut escaped = false;
        let mut quoted = false;
        let mut closed = false;
        for &byte in &rest.as_bytes()[offset..] {
            offset += 1;
            match byte {
                _ if escaped => escaped = false,
                b'\\' if quoted => escaped = true,
                b'"' => quoted = !quoted,
                b']' if !quoted => {
                    closed = true;
                    break;
                }
                _ => {}
            }
        }
        if !closed {
            return None;
        }
    }
    if offset == 0 {
        return None;
    }
    let (structured, remainder) = rest.split_at(offset);
    let message = if remainder.is_empty() {
        ""
    } else {
        remainder.strip_prefix(' ')?
    };
    Some((structured, message))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proptest::prelude::*;

    const HOST: &str = "hatos-00112233445566778899aabbccddeeff";

    fn frame(host: &str, sequence: u32) -> Vec<u8> {
        format!("<14>1 2023-11-14T22:13:20.000Z {host} sshd.service 42 stdout [meta sequenceId=\"{sequence}\"] \u{feff}hello").into_bytes()
    }

    pub(crate) fn stored_sequences(store: &Store) -> Vec<Option<u32>> {
        let mut query = store
            .db
            .prepare("SELECT sequence FROM logs ORDER BY id")
            .unwrap();
        query
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(|row| row.unwrap())
            .collect()
    }

    fn count(store: &Store, table: &str) -> i64 {
        store
            .db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    fn limits() -> Retention {
        Retention {
            recent_seconds: i64::MAX / 2,
            recent_rows: 1_000_000,
            batch_rows: 2000,
            passes: 8,
            archive_age: Duration::from_hours(36_500 * 24),
            archive_bytes: u64::MAX,
        }
    }

    fn rows(store: &Store) -> Vec<i64> {
        let mut query = store.db.prepare("SELECT id FROM logs ORDER BY id").unwrap();
        query
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(|row| row.unwrap())
            .collect()
    }

    fn lines(path: &Path) -> Vec<serde_json::Value> {
        use std::io::{BufRead, BufReader};
        BufReader::new(flate2::read::GzDecoder::new(File::open(path).unwrap()))
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect()
    }

    fn members(path: &Path) -> Vec<i64> {
        lines(path)
            .iter()
            .map(|line| line["id"].as_i64().unwrap())
            .collect()
    }

    fn insert_rows(store: &mut Store, n: u32, at: i64) {
        for sequence in 1..=n {
            store.insert_at(&[frame(HOST, sequence)], at).unwrap();
        }
    }

    fn archive(store: &Store, first: i64, last: i64) -> PathBuf {
        store
            .archives
            .join(format!("logs-{first:016}-{last:016}.jsonl.gz"))
    }

    fn file_at(path: &Path, size: u64, modified: SystemTime) {
        let file = File::create(path).unwrap();
        file.set_len(size).unwrap();
        file.set_modified(modified).unwrap();
    }

    mod positive {
        use super::*;

        #[test]
        fn default_retention_matches_documented_limits() {
            let r = Retention::DEFAULT;
            assert_eq!(
                (
                    r.recent_seconds,
                    r.recent_rows,
                    r.batch_rows,
                    r.passes,
                    r.archive_age.as_secs(),
                    r.archive_bytes
                ),
                (604_800, 50_000, 2000, 8, 2_592_000, 268_435_456)
            );
        }

        #[test]
        fn rows_beyond_the_row_limit_are_archived_oldest_first() {
            let clock = || UNIX_EPOCH + Duration::from_secs(10_000);
            let retention = Retention {
                recent_rows: 3,
                ..limits()
            };
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            insert_rows(&mut store, 3, 10_000);
            store.maintain_with(&retention, &clock).unwrap();
            assert_eq!(rows(&store), vec![1, 2, 3]);
            assert_eq!(fs::read_dir(&store.archives).unwrap().count(), 0);
            store.insert_at(&[frame(HOST, 4)], 10_000).unwrap();
            store.maintain_with(&retention, &clock).unwrap();
            assert_eq!(members(&archive(&store, 1, 1)), vec![1]);
            assert_eq!(fs::read_dir(&store.archives).unwrap().count(), 1);
            assert_eq!(rows(&store), vec![2, 3, 4]);
        }

        #[test]
        fn rows_older_than_the_age_limit_are_archived() {
            let clock = || UNIX_EPOCH + Duration::from_secs(10_000);
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            store.insert_at(&[frame(HOST, 1)], 9_899).unwrap();
            store.insert_at(&[frame(HOST, 2)], 9_900).unwrap();
            store
                .maintain_with(
                    &Retention {
                        recent_seconds: 100,
                        ..limits()
                    },
                    &clock,
                )
                .unwrap();
            assert_eq!(members(&archive(&store, 1, 1)), vec![1]);
            assert_eq!(rows(&store), vec![2]);
        }

        #[test]
        fn archive_lines_hold_every_column() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let wire = frame(HOST, 1);
            store
                .insert_at(std::slice::from_ref(&wire), 10_000)
                .unwrap();
            store
                .maintain_with(
                    &Retention {
                        recent_rows: 0,
                        ..limits()
                    },
                    &|| UNIX_EPOCH + Duration::from_secs(10_000),
                )
                .unwrap();
            let values = lines(&archive(&store, 1, 1));
            assert_eq!(values.len(), 1);
            let object = values[0].as_object().unwrap();
            let mut keys: Vec<_> = object.keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                vec![
                    "host",
                    "id",
                    "kind",
                    "message",
                    "pid",
                    "received_at",
                    "timestamp",
                    "unit",
                    "wire_hex"
                ]
            );
            assert_eq!(values[0]["id"], 1);
            assert_eq!(values[0]["received_at"], 10_000);
            assert_eq!(values[0]["timestamp"], "2023-11-14T22:13:20.000Z");
            assert_eq!(values[0]["host"], HOST);
            assert_eq!(values[0]["unit"], "sshd.service");
            assert_eq!(values[0]["pid"], "42");
            assert_eq!(values[0]["kind"], "stdout");
            assert_eq!(values[0]["message"], "hello");
            let hex = values[0]["wire_hex"].as_str().unwrap();
            let decoded: Vec<u8> = hex
                .as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    let digit = |c: u8| match c {
                        b'0'..=b'9' => c - b'0',
                        b'A'..=b'F' => c - b'A' + 10,
                        _ => panic!("invalid hex"),
                    };
                    digit(pair[0]) * 16 + digit(pair[1])
                })
                .collect();
            assert_eq!(hex.len(), wire.len() * 2);
            assert_eq!(decoded, wire);
        }

        #[test]
        fn archiving_removes_rows_from_full_text_search() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            insert_rows(&mut store, 1, 10_000);
            store
                .maintain_with(
                    &Retention {
                        recent_rows: 0,
                        ..limits()
                    },
                    &|| UNIX_EPOCH + Duration::from_secs(10_000),
                )
                .unwrap();
            let found: i64 = store
                .db
                .query_row(
                    "SELECT count(*) FROM logs_fts WHERE logs_fts MATCH 'hello'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(found, 0);
            assert_eq!(members(&archive(&store, 1, 1)), vec![1]);
        }

        #[test]
        fn excess_archive_bytes_are_pruned_oldest_first() {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(dir.path()).unwrap();
            let time = UNIX_EPOCH + Duration::from_secs(10_000_000);
            let a = archive(&store, 1, 1);
            let b = archive(&store, 2, 2);
            let c = archive(&store, 3, 3);
            file_at(&a, 100 * 1024 * 1024, time - Duration::from_secs(3600));
            file_at(&b, 100 * 1024 * 1024, time - Duration::from_hours(2));
            file_at(&c, 100 * 1024 * 1024, time - Duration::from_hours(3));
            store
                .prune_archives(
                    &Retention {
                        archive_bytes: 268_435_456,
                        ..limits()
                    },
                    &|| time,
                )
                .unwrap();
            assert!(a.exists());
            assert!(b.exists());
            assert!(!c.exists());
        }

        #[test]
        fn archives_older_than_the_age_limit_are_pruned() {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(dir.path()).unwrap();
            let time = UNIX_EPOCH + Duration::from_secs(10_000_000);
            let a = archive(&store, 1, 1);
            let b = archive(&store, 2, 2);
            file_at(&a, 1, time - Duration::from_hours(31 * 24));
            file_at(&b, 1, time - Duration::from_hours(29 * 24));
            store
                .prune_archives(
                    &Retention {
                        archive_age: Duration::from_hours(30 * 24),
                        ..limits()
                    },
                    &|| time,
                )
                .unwrap();
            assert!(!a.exists());
            assert!(b.exists());
        }

        #[test]
        fn sequence_endpoints_are_stored_as_given() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            store
                .insert_at(&[frame(HOST, 1), frame(HOST, 2_147_483_647)], 0)
                .unwrap();
            let values = stored_sequences(&store);
            assert_eq!(values, vec![Some(1), Some(2_147_483_647)]);
        }

        #[test]
        fn a_retried_frame_from_a_boot_hostname_is_stored_once() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let host = hatos_syslog::boot_hostname([
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff,
            ]);
            let wire = frame(&host, 7);
            store.insert_at(std::slice::from_ref(&wire), 0).unwrap();
            store.insert_at(&[wire], 0).unwrap();
            let sequences = stored_sequences(&store);
            assert_eq!(sequences, vec![Some(7)]);
        }

        #[test]
        fn open_creates_schema_and_archive_directory() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            assert!(dir.path().join("archives").is_dir());
            for name in ["logs", "logs_fts", "archive_queue"] {
                let found: i64 = store
                    .db
                    .query_row(
                        "SELECT count(*) FROM sqlite_master WHERE name = ?1",
                        [name],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(found, 1, "{name}");
            }
            store.insert_at(&[frame(HOST, 7)], 0).unwrap();
            drop(store);
            let reopened = Store::open(dir.path()).unwrap();
            assert_eq!(count(&reopened, "logs"), 1);
        }

        #[test]
        fn insert_stores_each_header_field() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let wire = frame(HOST, 7);
            store
                .insert_at(std::slice::from_ref(&wire), 1_700_000_000)
                .unwrap();
            let row: (i64, String, String, String, String, String, String, i64, Vec<u8>) = store.db.query_row("SELECT received_at, timestamp, host, unit, pid, kind, message, sequence, raw FROM logs", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))).unwrap();
            assert_eq!(
                row,
                (
                    1_700_000_000,
                    "2023-11-14T22:13:20.000Z".into(),
                    HOST.into(),
                    "sshd.service".into(),
                    "42".into(),
                    "stdout".into(),
                    "hello".into(),
                    7,
                    wire
                )
            );
        }

        #[test]
        fn messages_are_full_text_searchable() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            store.insert_at(&[frame(HOST, 7)], 0).unwrap();
            let id: i64 = store
                .db
                .query_row("SELECT id FROM logs", [], |r| r.get(0))
                .unwrap();
            let found: i64 = store
                .db
                .query_row(
                    "SELECT rowid FROM logs_fts WHERE logs_fts MATCH 'hello'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(found, id);
        }

        #[test]
        fn nil_structured_data_and_message_forms_parse() {
            for (suffix, expected) in [("-", ""), ("- text", "text")] {
                let input = format!(
                    "<14>1 2023-11-14T22:13:20.000Z {HOST} sshd.service 42 stdout {suffix}"
                );
                assert_eq!(parse(input.as_bytes()).unwrap().message, expected);
            }
        }

        #[test]
        fn split_data_returns_the_structured_data_bytes() {
            assert_eq!(
                split_data(r#"[a x="\]"][b] tail"#),
                Some((r#"[a x="\]"][b]"#, "tail"))
            );
            assert_eq!(
                split_data(r#"[a x="\""] tail"#),
                Some((r#"[a x="\""]"#, "tail"))
            );
            assert_eq!(
                split_data(r#"[meta sequenceId="7"]"#),
                Some((r#"[meta sequenceId="7"]"#, ""))
            );
        }

        #[test]
        fn a_duplicate_host_and_sequence_is_ignored() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            store
                .insert_at(&[frame(HOST, 7), frame(HOST, 7)], 0)
                .unwrap();
            assert_eq!(count(&store, "logs"), 1);
        }

        #[test]
        fn maximum_field_lengths_are_accepted() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let timestamp = "t".repeat(32);
            let host = "h".repeat(255);
            let unit = "u".repeat(48);
            let pid = "p".repeat(128);
            let kind = "k".repeat(32);
            let frames: Vec<_> = ["191", "0"]
                .into_iter()
                .map(|pri| {
                    format!("<{pri}>1 {timestamp} {host} {unit} {pid} {kind} - text").into_bytes()
                })
                .collect();
            store.insert_at(&frames, 0).unwrap();
            assert_eq!(count(&store, "logs"), 2);
        }

        #[test]
        fn open_creates_new_state_and_archive_directories_with_private_mode() {
            let dir = tempfile::tempdir().unwrap();
            let nested = dir.path().join("nested");
            let state = nested.join("state");
            let _store = Store::open(&state).unwrap();
            let uid = current_euid();
            for path in [&nested, &state, &state.join("archives")] {
                let meta = fs::symlink_metadata(path).unwrap();
                assert!(meta.is_dir());
                assert_eq!(meta.uid(), uid);
                let mode = meta.permissions().mode() & 0o7777;
                assert_eq!(mode & 0o077, 0, "{path:?} has group/other bits {mode:#o}");
                assert_eq!(mode & 0o700, 0o700, "{path:?} missing owner rwx {mode:#o}");
            }
        }

        #[test]
        fn open_accepts_existing_non_writable_modes_without_chmod() {
            for mode in [0o700, 0o750, 0o755] {
                let dir = tempfile::tempdir().unwrap();
                let state = dir.path().join("state");
                let archives = state.join("archives");
                fs::create_dir_all(&archives).unwrap();
                fs::set_permissions(&state, fs::Permissions::from_mode(mode)).unwrap();
                fs::set_permissions(&archives, fs::Permissions::from_mode(mode)).unwrap();

                let _store = Store::open(&state).unwrap();

                assert_eq!(fs::symlink_metadata(&state).unwrap().mode() & 0o777, mode);
                assert_eq!(
                    fs::symlink_metadata(&archives).unwrap().mode() & 0o777,
                    mode
                );
            }

            let dir = tempfile::tempdir().unwrap();
            let state = dir.path().join("state");
            fs::create_dir(&state).unwrap();
            fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
            let _store = Store::open(&state).unwrap();
            assert_eq!(fs::symlink_metadata(&state).unwrap().mode() & 0o777, 0o755);
            let archives_mode =
                fs::symlink_metadata(state.join("archives")).unwrap().mode() & 0o777;
            assert_eq!(archives_mode & 0o077, 0);
        }
    }

    mod negative {
        use super::*;

        #[test]
        fn open_fails_when_the_state_path_is_a_file() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("state");
            File::create(&path).unwrap();
            let error = Store::open(&path).err().unwrap();
            assert!(matches!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::NotADirectory
            ));
        }

        #[test]
        fn open_rejects_group_or_other_writable_state_directory_without_touching_contents() {
            for bad_mode in [0o770, 0o775, 0o702, 0o757, 0o777] {
                let dir = tempfile::tempdir().unwrap();
                let state = dir.path().join("state");
                fs::create_dir(&state).unwrap();
                let sentinel = state.join("keep");
                fs::write(&sentinel, b"intact").unwrap();
                fs::set_permissions(&state, fs::Permissions::from_mode(bad_mode)).unwrap();

                let error = Store::open(&state).err().unwrap();
                assert_eq!(
                    error.downcast_ref::<io::Error>().unwrap().kind(),
                    io::ErrorKind::PermissionDenied
                );
                assert!(!state.join("archives").exists());
                assert!(!state.join("recent.sqlite3").exists());
                assert_eq!(fs::read(&sentinel).unwrap(), b"intact");
                assert_eq!(
                    fs::symlink_metadata(&state).unwrap().mode() & 0o777,
                    bad_mode
                );
            }
        }

        #[test]
        fn open_rejects_group_or_other_writable_archive_directory_without_touching_contents() {
            for bad_mode in [0o770, 0o775, 0o702, 0o757, 0o777] {
                let dir = tempfile::tempdir().unwrap();
                let state = dir.path().join("state");
                let archives = state.join("archives");
                fs::create_dir_all(&archives).unwrap();
                fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
                let sentinel = archives.join("logs-0001.jsonl.gz");
                fs::write(&sentinel, b"archive-bytes").unwrap();
                fs::set_permissions(&archives, fs::Permissions::from_mode(bad_mode)).unwrap();

                let error = Store::open(&state).err().unwrap();
                assert_eq!(
                    error.downcast_ref::<io::Error>().unwrap().kind(),
                    io::ErrorKind::PermissionDenied
                );
                assert!(!state.join("recent.sqlite3").exists());
                assert_eq!(fs::read(&sentinel).unwrap(), b"archive-bytes");
                assert_eq!(
                    fs::symlink_metadata(&archives).unwrap().mode() & 0o777,
                    bad_mode
                );
            }
        }

        #[test]
        fn open_rejects_symlink_state_directory_including_trailing_slash() {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("target");
            fs::create_dir(&target).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();

            let link = dir.path().join("state-link");
            std::os::unix::fs::symlink(&target, &link).unwrap();

            for candidate in [link.clone(), PathBuf::from(format!("{}/", link.display()))] {
                let error = Store::open(&candidate).err().unwrap();
                assert_eq!(
                    error.downcast_ref::<io::Error>().unwrap().kind(),
                    io::ErrorKind::InvalidInput
                );
                assert!(!target.join("archives").exists());
                assert!(!target.join("recent.sqlite3").exists());
            }

            let dangling = dir.path().join("dangling-link");
            std::os::unix::fs::symlink(dir.path().join("missing"), &dangling).unwrap();
            let error = Store::open(&dangling).err().unwrap();
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::InvalidInput
            );
        }

        #[test]
        fn open_rejects_symlink_or_non_directory_archive_path_without_opening_sqlite() {
            let dir = tempfile::tempdir().unwrap();
            let state = dir.path().join("state");
            fs::create_dir(&state).unwrap();
            fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();

            let target = dir.path().join("target-archives");
            fs::create_dir(&target).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
            let archives = state.join("archives");
            std::os::unix::fs::symlink(&target, &archives).unwrap();

            let error = Store::open(&state).err().unwrap();
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::InvalidInput
            );
            assert!(!state.join("recent.sqlite3").exists());
            assert_eq!(fs::read_dir(&target).unwrap().count(), 0);

            fs::remove_file(&archives).unwrap();
            std::os::unix::fs::symlink(dir.path().join("missing"), &archives).unwrap();
            let error = Store::open(&state).err().unwrap();
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::InvalidInput
            );
            assert!(!state.join("recent.sqlite3").exists());

            fs::remove_file(&archives).unwrap();
            fs::write(&archives, b"not-a-dir").unwrap();
            let error = Store::open(&state).err().unwrap();
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::NotADirectory
            );
            assert!(!state.join("recent.sqlite3").exists());
            assert_eq!(fs::read(&archives).unwrap(), b"not-a-dir");
        }

        #[test]
        fn open_rejects_foreign_owner_uid_without_creating_archives_or_sqlite() {
            let dir = tempfile::tempdir().unwrap();
            let state = dir.path().join("state");
            fs::create_dir(&state).unwrap();
            fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
            let sentinel = state.join("keep");
            fs::write(&sentinel, b"intact").unwrap();
            let foreign_uid = current_euid().wrapping_add(1);

            let error = Store::open_for_uid(&state, foreign_uid).err().unwrap();
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::PermissionDenied
            );
            assert!(!state.join("archives").exists());
            assert!(!state.join("recent.sqlite3").exists());
            assert_eq!(fs::read(&sentinel).unwrap(), b"intact");

            let archives = state.join("archives");
            fs::create_dir(&archives).unwrap();
            fs::set_permissions(&archives, fs::Permissions::from_mode(0o700)).unwrap();
            let archive_sentinel = archives.join("logs-0001.jsonl.gz");
            fs::write(&archive_sentinel, b"archive-bytes").unwrap();
            let error = ensure_managed_dir(&archives, foreign_uid, "archive", false).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(fs::read(&archive_sentinel).unwrap(), b"archive-bytes");
        }

        #[test]
        fn sequence_ids_outside_the_rfc_range_are_not_used() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            store
                .insert_at(
                    &[frame(HOST, 7), frame(HOST, 0), frame(HOST, 2_147_483_648)],
                    0,
                )
                .unwrap();
            let sequences = stored_sequences(&store);
            assert_eq!(sequences, vec![Some(7), None, None]);
        }

        #[test]
        fn signed_numeric_fields_are_rejected() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let valid = String::from_utf8(frame(HOST, 7)).unwrap();
            store.insert_at(&[valid.clone().into_bytes()], 0).unwrap();
            let signed_sequence = valid.replace("sequenceId=\"7\"", "sequenceId=\"+7\"");
            store.insert_at(&[signed_sequence.into_bytes()], 0).unwrap();
            let sequences = stored_sequences(&store);
            let signed_pri = valid.replacen("<14>1", "<+14>1", 1);
            let error = parse(signed_pri.as_bytes())
                .err()
                .map(|error| (error.kind(), error.to_string()));
            assert_eq!(
                (error, sequences),
                (
                    Some((
                        io::ErrorKind::InvalidData,
                        "invalid RFC 5424 syslog header".to_owned()
                    )),
                    vec![Some(7), None]
                )
            );
        }

        #[test]
        fn malformed_headers_are_rejected() {
            let base = format!(
                "<14>1 2023-11-14T22:13:20.000Z {HOST} sshd.service 42 stdout [meta sequenceId=\"7\"] hello"
            );
            let cases = [
                base.replacen("<14>1", "<192>1", 1),
                base.replacen("<14>1", "14>1", 1),
                base.replacen("<14>1", "<14>2", 1),
                base.replacen("<14>1", "<14>10", 1),
                base.replacen(" sshd.service ", "  ", 1),
                base.replacen("2023-11-14T22:13:20.000Z", &"t".repeat(33), 1),
                base.replacen(HOST, &"h".repeat(256), 1),
                base.replacen("sshd.service", &"u".repeat(49), 1),
                base.replacen(" 42 ", &format!(" {} ", "p".repeat(129)), 1),
                base.replacen("stdout", &"k".repeat(33), 1),
                base.replacen("sshd.service", "sshd\tservice", 1),
                base.replacen("sshd.service", "sshd\u{7f}service", 1),
                base.replacen(" [meta sequenceId=\"7\"] hello", "", 1),
                base.replacen("[meta sequenceId=\"7\"] hello", "[meta", 1),
                base.replacen("[meta sequenceId=\"7\"] hello", "[a]x", 1),
                base.replacen("[meta sequenceId=\"7\"] hello", "meta", 1),
            ];
            for input in cases {
                let Err(error) = parse(input.as_bytes()) else {
                    panic!("accepted {input:?}");
                };
                assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{input:?}");
                assert_eq!(
                    error.to_string(),
                    "invalid RFC 5424 syslog header",
                    "{input:?}"
                );
            }
        }

        #[test]
        fn one_invalid_frame_rejects_its_whole_batch() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let error = store
                .insert_at(
                    &[
                        frame(HOST, 1),
                        String::from_utf8(frame(HOST, 2))
                            .unwrap()
                            .replacen("<14>1", "<192>1", 1)
                            .into_bytes(),
                    ],
                    0,
                )
                .unwrap_err();
            let error = error.downcast_ref::<io::Error>().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), "invalid RFC 5424 syslog header");
            assert_eq!(count(&store, "logs"), 0);
            assert_eq!(count(&store, "logs_fts"), 0);
            let matches: i64 = store
                .db
                .query_row(
                    "SELECT count(*) FROM logs_fts WHERE logs_fts MATCH 'hello'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(matches, 0);
        }
    }

    mod robustness {
        use super::*;

        #[test]
        fn the_uuid_form_is_no_longer_deduplicated() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let wire = frame("hatos-00112233-4455-6677-8899-aabbccddeeff", 7);
            store.insert_at(std::slice::from_ref(&wire), 0).unwrap();
            store.insert_at(&[wire], 0).unwrap();
            assert_eq!(count(&store, "logs"), 2);
            let nulls: i64 = store
                .db
                .query_row(
                    "SELECT count(*) FROM logs WHERE sequence IS NULL",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(nulls, 2);
        }

        #[test]
        fn a_pending_queue_is_resumed_with_the_same_rows_and_name() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            insert_rows(&mut store, 5, 10_000);
            store
                .db
                .execute_batch("INSERT INTO archive_queue(log_id) VALUES (1), (3)")
                .unwrap();
            store
                .maintain_with(&limits(), &|| UNIX_EPOCH + Duration::from_secs(10_000))
                .unwrap();
            assert_eq!(members(&archive(&store, 1, 3)), vec![1, 3]);
            assert_eq!(count(&store, "archive_queue"), 0);
            assert_eq!(rows(&store), vec![2, 4, 5]);
        }

        #[test]
        fn an_already_published_archive_is_not_rewritten() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            insert_rows(&mut store, 2, 10_000);
            store
                .db
                .execute_batch("INSERT INTO archive_queue(log_id) VALUES (1), (2)")
                .unwrap();
            let path = archive(&store, 1, 2);
            let mut output = GzEncoder::new(File::create(&path).unwrap(), Compression::default());
            output
                .write_all(
                    b"{\"id\":1,\"message\":\"published\"}\n{\"id\":2,\"message\":\"published\"}\n",
                )
                .unwrap();
            let file = output.finish().unwrap();
            let time = UNIX_EPOCH + Duration::from_secs(10_000);
            file.set_modified(time).unwrap();
            let before = fs::read(&path).unwrap();
            store.maintain_with(&limits(), &|| time).unwrap();
            assert_eq!(fs::read(&path).unwrap(), before);
            assert_eq!(members(&path), vec![1, 2]);
            assert_eq!(count(&store, "archive_queue"), 0);
            assert_eq!(rows(&store), Vec::<i64>::new());
        }

        #[test]
        fn a_stale_partial_symlink_is_not_followed() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            insert_rows(&mut store, 1, 10_000);
            let partial = store.archives.join(".archive.partial");
            let victim = dir.path().join("victim");
            fs::write(&victim, b"junk").unwrap();
            std::os::unix::fs::symlink(&victim, &partial).unwrap();
            store
                .maintain_with(
                    &Retention {
                        recent_rows: 0,
                        ..limits()
                    },
                    &|| UNIX_EPOCH + Duration::from_secs(10_000),
                )
                .unwrap();
            assert_eq!(members(&archive(&store, 1, 1)), vec![1]);
            assert_eq!(lines(&archive(&store, 1, 1))[0]["message"], "hello");
            assert_eq!(fs::read(&victim).unwrap(), b"junk");
            assert!(partial.is_symlink());
        }

        #[test]
        fn each_maintenance_call_archives_at_most_passes_times_batch_rows() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            insert_rows(&mut store, 10, 10_000);
            let retention = Retention {
                batch_rows: 2,
                passes: 3,
                recent_rows: 0,
                ..limits()
            };
            let clock = || UNIX_EPOCH + Duration::from_secs(10_000);
            store.maintain_with(&retention, &clock).unwrap();
            assert_eq!(rows(&store), vec![7, 8, 9, 10]);
            store.maintain_with(&retention, &clock).unwrap();
            assert_eq!(rows(&store), Vec::<i64>::new());
        }

        #[test]
        fn prune_ignores_foreign_names_directories_and_future_mtimes() {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(dir.path()).unwrap();
            let time = UNIX_EPOCH + Duration::from_secs(10_000_000);
            let notes = store.archives.join("notes.txt");
            let directory = store.archives.join("logs-x.jsonl.gz");
            let future = archive(&store, 1, 1);
            file_at(&notes, 1, time - Duration::from_secs(100));
            fs::create_dir(&directory).unwrap();
            File::open(&directory)
                .unwrap()
                .set_modified(time - Duration::from_secs(100))
                .unwrap();
            file_at(&future, 1, time + Duration::from_hours(24));
            store
                .prune_archives(
                    &Retention {
                        archive_age: Duration::from_secs(1),
                        ..limits()
                    },
                    &|| time,
                )
                .unwrap();
            assert!(notes.is_file());
            assert!(directory.is_dir());
            assert!(future.is_file());
        }

        #[test]
        fn a_leading_zero_in_pri_is_tolerated() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let wire = String::from_utf8(frame(HOST, 7))
                .unwrap()
                .replacen("<14>1", "<014>1", 1);
            store.insert_at(&[wire.into_bytes()], 0).unwrap();
            let sequence: Option<u32> = store
                .db
                .query_row("SELECT sequence FROM logs", [], |row| row.get(0))
                .unwrap();
            assert_eq!(sequence, Some(7));
        }

        #[test]
        fn a_bare_bracket_inside_a_quoted_value_is_tolerated() {
            assert_eq!(
                split_data(r#"[a x="]"][b] tail"#),
                Some((r#"[a x="]"][b]"#, "tail"))
            );
        }

        #[test]
        fn frames_from_other_hosts_are_never_deduplicated() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            store
                .insert_at(&[frame("collector", 7), frame("collector", 7)], 0)
                .unwrap();
            assert_eq!(count(&store, "logs"), 2);
            let nulls: i64 = store
                .db
                .query_row(
                    "SELECT count(*) FROM logs WHERE sequence IS NULL",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(nulls, 2);
        }

        #[test]
        fn non_utf8_messages_are_stored_lossily_with_exact_raw_bytes() {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let mut wire =
                format!("<14>1 2023-11-14T22:13:20.000Z {HOST} sshd.service 42 stdout - ")
                    .into_bytes();
            wire.extend_from_slice(b"bad\xff");
            store.insert_at(std::slice::from_ref(&wire), 0).unwrap();
            let row: (String, Vec<u8>) = store
                .db
                .query_row("SELECT message, raw FROM logs", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(row, ("bad\u{fffd}".into(), wire));
        }

        proptest! {
            #![proptest_config(ProptestConfig { failure_persistence: None, .. ProptestConfig::default() })]
            #[test]
            fn arbitrary_frames_parse_or_fail_with_the_header_error(
                bytes in prop_oneof![Just(0usize), Just(1), Just(8192), Just(9000), 0usize..=9000].prop_flat_map(|size| prop::collection::vec(any::<u8>(), size)),
                prefixed in any::<bool>(),
            ) {
                let mut input = if prefixed { b"<14>1 2023-11-14T22:13:20.000Z collector sshd.service 42 stdout - ".to_vec() } else { Vec::new() };
                input.extend(bytes.into_iter().take(9000 - input.len()));
                if let Err(error) = parse(&input) {
                    prop_assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                    prop_assert_eq!(error.to_string(), "invalid RFC 5424 syslog header");
                }
            }
        }
    }
}
