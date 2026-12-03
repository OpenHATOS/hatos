//! Replay retained journal entries over RFC 5424 syslog and RFC 5425 TLS.
use crate::journal::Journal;
use chrono::{DateTime, SecondsFormat, Utc};
use hatos_service::JournalEntry;
use hatos_syslog::{
    rustls::{ClientConfig, ClientConnection, StreamOwned, pki_types::ServerName},
    write_frame,
};
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const RETRY: Duration = Duration::from_secs(1);
const IO_TIMEOUT: Duration = Duration::from_secs(2);

pub fn start(endpoint: SocketAddr, journal: Arc<Mutex<Journal>>) -> io::Result<Arc<AtomicU64>> {
    let config = Arc::new(hatos_syslog::client_config(Path::new("/etc/hatos/syslog"))?);
    let random = config.crypto_provider().secure_random;
    let delivered = Arc::new(AtomicU64::new(0));
    let progress = Arc::clone(&delivered);
    thread::Builder::new()
        .name("hatos-syslog".into())
        .spawn(move || {
            let mut id = [0; 16];
            if random.fill(&mut id).is_err() {
                eprintln!("HATOS syslog: could not generate a boot identifier");
                return;
            }
            let hostname = format!("hatos-{:032x}", u128::from_be_bytes(id));
            let mut cursor = 0;
            let mut failed = false;
            loop {
                let page = journal
                    .lock()
                    .expect("journal available")
                    .page(cursor, None, 64);
                if page.entries.is_empty() {
                    thread::sleep(Duration::from_millis(200));
                    continue;
                }
                match send(endpoint, &config, &hostname, &page.entries) {
                    Ok(()) => {
                        if page.skipped || (cursor == 0 && page.entries[0].sequence != 1) {
                            eprintln!("HATOS syslog: retained history expired before forwarding");
                        }
                        if failed {
                            eprintln!("HATOS syslog: forwarding resumed");
                        }
                        failed = false;
                        cursor = page.cursor;
                        progress.store(cursor, Ordering::Release);
                    }
                    Err(error) => {
                        if !failed {
                            eprintln!("HATOS syslog: {error}; retrying");
                        }
                        failed = true;
                        thread::sleep(RETRY);
                    }
                }
            }
        })?;
    Ok(delivered)
}

fn send(
    endpoint: SocketAddr,
    config: &Arc<ClientConfig>,
    hostname: &str,
    entries: &[JournalEntry],
) -> io::Result<()> {
    let socket = TcpStream::connect_timeout(&endpoint, IO_TIMEOUT)?;
    socket.set_read_timeout(Some(IO_TIMEOUT))?;
    socket.set_write_timeout(Some(IO_TIMEOUT))?;
    let connection = ClientConnection::new(
        Arc::clone(config),
        ServerName::IpAddress(endpoint.ip().into()),
    )
    .map_err(io::Error::other)?;
    let mut stream = StreamOwned::new(connection, socket);
    for entry in entries {
        write_frame(&mut stream, &message(entry, hostname))?;
    }
    stream.conn.send_close_notify();
    stream.flush()?;
    // Kudzu closes TLS after committing its final batch. A standard syslog
    // peer's close alert alone does not guarantee durable storage.
    if stream.read(&mut [0])? != 0 {
        return Err(io::Error::other("unexpected data from syslog receiver"));
    }
    Ok(())
}

fn message(entry: &JournalEntry, hostname: &str) -> String {
    let timestamp = i64::try_from(entry.unix_ms)
        .ok()
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .filter(|date| date.timestamp() >= 1_577_836_800)
        .map_or_else(
            || "-".into(),
            |date| date.to_rfc3339_opts(SecondsFormat::Millis, true),
        );
    let priority = if entry.stream == "stderr" { 11 } else { 14 };
    let app_end = entry.unit.floor_char_boundary(entry.unit.len().min(48));
    let app = &entry.unit[..app_end];
    let unit_prefix = if app.len() == entry.unit.len() {
        String::new()
    } else {
        format!("{}: ", entry.unit)
    };
    let suffix = if entry.truncated { " [truncated]" } else { "" };
    let sequence = (entry.sequence - 1) % 2_147_483_647 + 1;
    format!(
        "<{priority}>1 {timestamp} {hostname} {app} {} {} [meta sequenceId=\"{sequence}\"] \u{feff}{unit_prefix}{}{suffix}",
        entry.pid, entry.stream, entry.message,
    )
}

pub fn flush(progress: &AtomicU64, sequence: u64) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while progress.load(Ordering::Acquire) < sequence {
        if Instant::now() >= deadline {
            eprintln!("HATOS syslog: shutdown forwarding deadline expired");
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}
