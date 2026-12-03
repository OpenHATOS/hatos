//! Replay retained journal entries over RFC 5424 syslog and RFC 5425 TLS.
use crate::journal::Journal;
use chrono::{DateTime, SecondsFormat, Utc};
use hatos_service::{JournalEntry, JournalPage};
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
            let hostname = hatos_syslog::boot_hostname(id);
            let mut cursor = 0;
            let mut failed = false;
            loop {
                let page = journal
                    .lock()
                    .expect("journal available")
                    .page(cursor, None, 64);
                match step(cursor, &page, |entries| {
                    send(endpoint, &config, &hostname, entries)
                }) {
                    Step::Idle => thread::sleep(Duration::from_millis(200)),
                    Step::Delivered {
                        cursor: next,
                        expired,
                    } => {
                        if expired {
                            eprintln!("HATOS syslog: retained history expired before forwarding");
                        }
                        if failed {
                            eprintln!("HATOS syslog: forwarding resumed");
                        }
                        failed = false;
                        cursor = next;
                        progress.store(cursor, Ordering::Release);
                    }
                    Step::Failed(error) => {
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

enum Step {
    Idle,
    Delivered { cursor: u64, expired: bool },
    Failed(io::Error),
}

/// One loop pass: an empty page sends nothing; the cursor advances only after a successful send.
fn step(
    cursor: u64,
    page: &JournalPage,
    send: impl FnOnce(&[JournalEntry]) -> io::Result<()>,
) -> Step {
    if page.entries.is_empty() {
        return Step::Idle;
    }
    match send(&page.entries) {
        Ok(()) => Step::Delivered {
            cursor: page.cursor,
            expired: page.skipped || (cursor == 0 && page.entries[0].sequence != 1),
        },
        Err(error) => Step::Failed(error),
    }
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

fn wait_delivered(
    progress: &AtomicU64,
    sequence: u64,
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut pause: impl FnMut(),
) -> bool {
    while progress.load(Ordering::Acquire) < sequence {
        if now() >= deadline {
            return false;
        }
        pause();
    }
    true
}

pub fn flush(progress: &AtomicU64, sequence: u64) {
    if !wait_delivered(
        progress,
        sequence,
        Instant::now() + Duration::from_secs(8),
        Instant::now,
        || thread::sleep(Duration::from_millis(50)),
    ) {
        eprintln!("HATOS syslog: shutdown forwarding deadline expired");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hatos_syslog::boot_hostname;

    const HOST: &str = "hatos-00112233445566778899aabbccddeeff";

    fn entry(sequence: u64) -> JournalEntry {
        JournalEntry {
            sequence,
            unix_ms: 1_700_000_000_000,
            unit: "sshd.service".into(),
            pid: 42,
            stream: "stdout".into(),
            message: "hello".into(),
            truncated: false,
        }
    }

    fn page(entries: Vec<JournalEntry>, cursor: u64, skipped: bool) -> JournalPage {
        JournalPage {
            entries,
            cursor,
            latest: cursor,
            skipped,
        }
    }

    mod positive {
        use super::*;

        #[test]
        fn message_formats_an_rfc5424_frame() {
            assert_eq!(
                message(&entry(7), HOST),
                "<14>1 2023-11-14T22:13:20.000Z hatos-00112233445566778899aabbccddeeff sshd.service 42 stdout [meta sequenceId=\"7\"] \u{feff}hello"
            );
        }

        #[test]
        fn stderr_is_priority_11_and_truncation_is_marked() {
            let mut e = entry(7);
            e.stream = "stderr".into();
            e.truncated = true;
            let result = message(&e, HOST);
            assert!(result.starts_with("<11>1 "));
            assert!(result.ends_with("hello [truncated]"));
        }

        #[test]
        fn the_first_timestamp_in_2020_is_formatted() {
            let mut e = entry(7);
            e.unix_ms = 1_577_836_800_000;
            assert_eq!(
                message(&e, HOST).split_whitespace().nth(1),
                Some("2020-01-01T00:00:00.000Z")
            );
        }

        #[test]
        fn a_48_byte_unit_is_used_whole() {
            let mut e = entry(7);
            e.unit = "a".repeat(48);
            let result = message(&e, HOST);
            assert_eq!(result.split_whitespace().nth(3), Some(e.unit.as_str()));
            assert!(result.ends_with("\u{feff}hello"));
            e.unit.push('a');
            let result = message(&e, HOST);
            assert_eq!(
                result.split_whitespace().nth(3),
                Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            );
            assert!(result.ends_with(&format!("\u{feff}{}: hello", e.unit)));
        }

        #[test]
        fn a_successful_send_advances_to_the_page_cursor() {
            let p = page((1..=3).map(entry).collect(), 3, false);
            let mut received = Vec::new();
            let result = step(0, &p, |entries| {
                received = entries.iter().map(|e| e.sequence).collect();
                Ok(())
            });
            assert_eq!(received, [1, 2, 3]);
            assert!(matches!(
                result,
                Step::Delivered {
                    cursor: 3,
                    expired: false
                }
            ));
        }
    }

    mod negative {
        use super::*;

        #[test]
        fn pre_2020_and_unrepresentable_times_use_the_nil_timestamp() {
            let mut e = entry(7);
            for timestamp in [0, 1_577_836_799_999, u64::MAX] {
                e.unix_ms = timestamp;
                assert_eq!(message(&e, HOST).split_whitespace().nth(1), Some("-"));
            }
        }
    }

    mod robustness {
        use super::*;

        #[test]
        fn a_failed_send_keeps_the_cursor() {
            let cursor = 4;
            let result = step(cursor, &page(vec![entry(5)], 5, false), |_| {
                Err(io::Error::other("down"))
            });
            match result {
                Step::Failed(error) => assert_eq!(error.to_string(), "down"),
                _ => panic!("expected failed send"),
            }
            assert_eq!(cursor, 4);
        }

        #[test]
        fn an_empty_page_sends_nothing() {
            let mut called = false;
            let result = step(4, &page(vec![], 4, false), |_| {
                called = true;
                Ok(())
            });
            assert!(matches!(result, Step::Idle));
            assert!(!called);
        }

        #[test]
        fn expired_history_is_reported_after_a_successful_send() {
            assert!(matches!(
                step(0, &page(vec![entry(5)], 5, false), |_| Ok(())),
                Step::Delivered {
                    cursor: 5,
                    expired: true
                }
            ));
            assert!(matches!(
                step(10, &page(vec![entry(11)], 11, true), |_| Ok(())),
                Step::Delivered {
                    cursor: 11,
                    expired: true
                }
            ));
        }

        #[test]
        fn a_real_journal_page_with_evicted_entries_reports_expired_history() {
            let mut journal = Journal::default();
            for _ in 0..4096 + 3 {
                journal.record("sshd.service", 42, "stdout", b"hello", false);
            }
            let p = journal.page(0, None, 64);
            assert_eq!(p.entries[0].sequence, 4);
            assert!(matches!(
                step(0, &p, |_| Ok(())),
                Step::Delivered {
                    cursor: 67,
                    expired: true
                }
            ));
        }

        #[test]
        fn sequence_ids_stay_within_the_rfc_range() {
            assert!(message(&entry(2_147_483_647), HOST).contains("sequenceId=\"2147483647\""));
            assert!(message(&entry(2_147_483_648), HOST).contains("sequenceId=\"1\""));
            assert!(message(&entry(u64::MAX), HOST).contains("sequenceId=\"3\""));
        }

        #[test]
        fn a_unit_is_cut_on_the_char_boundary_before_byte_48() {
            let mut e = entry(7);
            e.unit = format!("{}éx", "a".repeat(47));
            let result = message(&e, HOST);
            assert_eq!(
                result.split_whitespace().nth(3),
                Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            );
            assert!(result.ends_with(&format!("\u{feff}{}: hello", e.unit)));
        }

        #[test]
        fn the_largest_journal_entry_still_fits_one_frame() {
            let mut e = entry(7);
            e.unit = "a".repeat(96);
            e.message = String::from_utf8_lossy(&[0xff; 1024]).into_owned();
            e.truncated = true;
            let host = boot_hostname([
                0, 17, 34, 51, 68, 85, 102, 119, 136, 153, 170, 187, 204, 221, 238, 255,
            ]);
            let result = message(&e, &host);
            assert!(result.len() <= 8192);
            assert!(write_frame(&mut Vec::new(), &result).is_ok());
        }

        #[test]
        fn wait_delivered_returns_at_once_when_already_delivered() {
            let progress = AtomicU64::new(9);
            let t0 = Instant::now();
            let mut pauses = 0;
            assert!(wait_delivered(&progress, 9, t0, || t0, || pauses += 1));
            assert_eq!(pauses, 0);
        }

        #[test]
        fn wait_delivered_sees_progress_made_between_polls() {
            let progress = AtomicU64::new(0);
            let t0 = Instant::now();
            let mut pauses = 0;
            let mut readings = 0;
            assert!(wait_delivered(
                &progress,
                3,
                t0 + Duration::from_millis(200),
                || {
                    readings += 1;
                    assert!(readings <= 4, "polling exceeded the deadline");
                    t0 + Duration::from_millis(50 * readings)
                },
                || {
                    pauses += 1;
                    progress.fetch_add(1, Ordering::Release);
                }
            ));
            assert_eq!(pauses, 3);
            assert_eq!(readings, 3);
        }

        #[test]
        fn wait_delivered_gives_up_at_the_deadline() {
            let progress = AtomicU64::new(0);
            let t0 = Instant::now();
            let mut readings = 0;
            let mut pauses = 0;
            assert!(!wait_delivered(
                &progress,
                1,
                t0 + Duration::from_millis(200),
                || {
                    readings += 1;
                    assert!(readings <= 4, "polling exceeded the deadline");
                    t0 + Duration::from_millis(50 * readings)
                },
                || pauses += 1
            ));
            assert_eq!(pauses, 3);
            assert_eq!(readings, 4);
        }
    }
}
