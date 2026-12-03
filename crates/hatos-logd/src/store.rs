use flate2::{Compression, write::GzEncoder};
use rusqlite::{Connection, params};
use std::{
    fs::{self, File},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const RECENT_SECONDS: i64 = 7 * 86_400;
const RECENT_ROWS: i64 = 50_000;
const ARCHIVE_AGE: Duration = Duration::from_hours(30 * 24);
const ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub struct Store {
    db: Connection,
    archives: PathBuf,
}

pub fn now() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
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
        // Limit each pass so an archive backlog leaves time for ingestion.
        for _ in 0..8 {
            let Some((first, last)) = self.archive_range()? else {
                break;
            };
            self.archive(first, last)?;
        }
        self.db.execute_batch("PRAGMA incremental_vacuum(256)")?;
        self.prune_archives()
    }

    fn archive_range(&self) -> Result<Option<(i64, i64)>> {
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
             ORDER BY id LIMIT 2000",
            params![now().saturating_sub(RECENT_SECONDS), RECENT_ROWS],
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

    fn prune_archives(&self) -> Result<()> {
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
        let now = SystemTime::now();
        for (modified, size, path) in files {
            if now.duration_since(modified).unwrap_or_default() > ARCHIVE_AGE
                || bytes > ARCHIVE_BYTES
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
    let sequence = host
        .strip_prefix("hatos-")
        .filter(|id| {
            id.len() == 36
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        })
        .and_then(|_| structured.strip_prefix("[meta sequenceId=\""))
        .and_then(|data| data.strip_suffix("\"]"))
        .and_then(|sequence| sequence.parse().ok());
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
