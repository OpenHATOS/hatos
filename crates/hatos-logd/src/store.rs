use flate2::{Compression, write::GzEncoder};
use rusqlite::{Connection, params};
use std::{
    fs::{self, File},
    io::{self, BufWriter, Write},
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

impl Store {
    pub fn open(directory: &Path) -> Result<Self> {
        let archives = directory.join("archives");
        fs::create_dir_all(&archives)?;
        let db = Connection::open(directory.join("recent.sqlite3"))?;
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
        let temporary = self.archives.join(".archive.partial");
        if !destination.try_exists()? {
            let mut output = GzEncoder::new(
                BufWriter::new(File::create(&temporary)?),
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
            fs::rename(&temporary, destination)?;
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

fn parse(frame: &[u8]) -> io::Result<ParsedFrame> {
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

struct ParsedFrame {
    timestamp: String,
    host: String,
    unit: String,
    pid: String,
    kind: String,
    message: String,
    sequence: Option<u32>,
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
mod tests {
    use super::*;
    use proptest::prelude::*;

    const HOST: &str = "hatos-00112233445566778899aabbccddeeff";

    fn frame(host: &str, sequence: u32) -> Vec<u8> {
        format!("<14>1 2023-11-14T22:13:20.000Z {host} sshd.service 42 stdout [meta sequenceId=\"{sequence}\"] \u{feff}hello").into_bytes()
    }

    fn stored_sequences(store: &Store) -> Vec<Option<u32>> {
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

    mod positive {
        use super::*;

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
    }

    mod negative {
        use super::*;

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
                .insert_at(&[frame(HOST, 1), b"garbage".to_vec()], 0)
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
