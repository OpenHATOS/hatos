//! Forwards the previous boot's on-disk log (`hatos-init` boot logs on `hatos-data`) as OTLP logs.
//!
//! The newest boot log belongs to the running boot and is never forwarded here. Each older log is
//! sent in order, in chunks, and the forwarded sequence number is recorded only after the receiver
//! accepts that log. A failed run therefore leaves the marker unchanged and the next run retries.

use hatos_otel::{COMMIT, Config};
use opentelemetry_http::{Bytes, HttpClient};
use opentelemetry_proto::tonic::{
    collector::logs::v1::{ExportLogsServiceRequest, ExportLogsServiceResponse},
    common::v1::{AnyValue, KeyValue, any_value::Value},
    logs::v1::{LogRecord, ResourceLogs, ScopeLogs},
    resource::v1::Resource,
};
use prost::Message;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Where `hatos-init` writes boot logs once `hatos-data` is mounted.
pub const BOOT_LOG_DIR: &str = "/data/var/log/hatos";
/// Records per export request, to stay well under the receiver's payload limit.
const CHUNK: usize = 500;
type Error = Box<dyn std::error::Error + Send + Sync>;

/// A boot log on disk and its sequence number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootLog {
    pub sequence: u64,
    pub path: PathBuf,
}

/// One decoded record line: time, unit, pid, stream, truncated flag, message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub unix_ms: u64,
    pub unit: String,
    pub pid: String,
    pub stream: String,
    pub truncated: bool,
    pub message: String,
}

/// The sequence number of `boot-<6 digits>-<20 digits>.log`, if the name has that shape.
#[must_use]
pub fn sequence_of(name: &str) -> Option<u64> {
    let (sequence, unix_ms) = name
        .strip_prefix("boot-")?
        .strip_suffix(".log")?
        .split_once('-')?;
    if sequence.len() != 6 || unix_ms.len() != 20 {
        return None;
    }
    sequence.parse().ok()
}

/// Boot logs in `dir` that are older than the newest one and newer than `forwarded`, oldest first.
pub fn pending(dir: &Path, forwarded: u64) -> io::Result<Vec<BootLog>> {
    let mut logs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(sequence) = name.to_str().and_then(sequence_of) {
            logs.push(BootLog {
                sequence,
                path: entry.path(),
            });
        }
    }
    logs.sort_by_key(|log| log.sequence);
    // The newest log is the running boot's, which this run must not forward.
    logs.pop();
    logs.retain(|log| log.sequence > forwarded);
    Ok(logs)
}

/// The sequence recorded by the last accepted forward, or 0 when none is recorded.
pub fn read_marker(dir: &Path) -> io::Result<u64> {
    match fs::read_to_string(dir.join(MARKER)) {
        Ok(text) => text
            .trim()
            .parse()
            .map_err(|_| io::Error::other("corrupt forwarded boot marker")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

const MARKER: &str = "forwarded-boot-sequence";

/// Writes the marker through a temporary file so a power cut cannot leave a partial value.
pub fn write_marker(dir: &Path, sequence: u64) -> io::Result<()> {
    let temporary = dir.join(format!("{MARKER}.tmp"));
    fs::write(&temporary, format!("{sequence}\n"))?;
    fs::rename(temporary, dir.join(MARKER))
}

/// Decodes the lines of one boot log. Lines that do not have six fields are skipped.
#[must_use]
pub fn parse(text: &str) -> Vec<Record> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(6, '\t');
            let unix_ms = fields.next()?.parse().ok()?;
            let unit = unescape(fields.next()?);
            let pid = fields.next()?.to_owned();
            let stream = unescape(fields.next()?);
            let truncated = fields.next()? == "true";
            let message = unescape(fields.next()?);
            Some(Record {
                unix_ms,
                unit,
                pid,
                stream,
                truncated,
                message,
            })
        })
        .collect()
}

// Reverses the escaping in `hatos-init`: backslash, newline, carriage return and tab.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(character) = chars.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('\\') | None => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

fn attr(key: &str, value: impl Into<String>) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue {
            value: Some(Value::StringValue(value.into())),
        }),
        ..Default::default()
    }
}

/// OTLP request for one chunk of a boot log.
#[must_use]
pub fn to_request(config: &Config, sequence: u64, records: &[Record]) -> ExportLogsServiceRequest {
    let log_records = records
        .iter()
        .map(|record| LogRecord {
            time_unix_nano: record.unix_ms.saturating_mul(1_000_000),
            attributes: vec![
                attr("hatos.unit", &record.unit),
                attr("process.pid", &record.pid),
                attr("hatos.journal.stream", &record.stream),
                attr("hatos.journal.truncated", record.truncated.to_string()),
                attr("hatos.boot.sequence", sequence.to_string()),
            ],
            body: Some(AnyValue {
                value: Some(Value::StringValue(record.message.clone())),
            }),
            ..Default::default()
        })
        .collect();
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![
                    attr("host.name", &config.instance),
                    attr("service.name", "hatos-boot-log"),
                    attr("service.version", COMMIT),
                    attr("service.instance.id", format!("boot-{sequence:06}")),
                    attr("hatos.board", &config.target),
                    attr("hatos.kernel", &config.kernel),
                    attr("hatos.run", config.run.as_str()),
                ],
                ..Default::default()
            }),
            scope_logs: vec![ScopeLogs {
                log_records,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}

/// Sends one chunk. Retryable responses are errors. Other rejections are reported and dropped,
/// as the live journal export does, so that a permanently rejected record cannot block the queue.
fn export(
    endpoint: &str,
    client: &impl HttpClient,
    request: &ExportLogsServiceRequest,
) -> Result<(), Error> {
    let request = opentelemetry_http::Request::post(endpoint)
        .header("content-type", "application/x-protobuf")
        .body(Bytes::from(request.encode_to_vec()))?;
    let response = futures_executor::block_on(client.send_bytes(request))?;
    let status = response.status();
    if !status.is_success() {
        if matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504) {
            return Err(io::Error::other(format!("HTTP {status}")).into());
        }
        eprintln!("HATOS boot log: receiver rejected a chunk with HTTP {status}");
        return Ok(());
    }
    let result = ExportLogsServiceResponse::decode(response.into_body())?;
    if let Some(partial) = result.partial_success
        && partial.rejected_log_records > 0
    {
        // Partial success must not be retried: some records already arrived.
        eprintln!(
            "HATOS boot log: receiver rejected {} records",
            partial.rejected_log_records
        );
    }
    Ok(())
}

/// Forwards every pending boot log, updating the marker after each accepted log. Returns the
/// number of logs forwarded.
pub fn forward(
    config: &Config,
    dir: &Path,
    endpoint: &str,
    client: &impl HttpClient,
) -> Result<usize, Error> {
    let forwarded = read_marker(dir)?;
    let logs = pending(dir, forwarded)?;
    for log in &logs {
        let records = parse(&fs::read_to_string(&log.path)?);
        for chunk in records.chunks(CHUNK) {
            export(endpoint, client, &to_request(config, log.sequence, chunk))?;
        }
        write_marker(dir, log.sequence)?;
    }
    Ok(logs.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hatos_otel::{Endpoint, RunKind};
    use opentelemetry_http::HttpClient;

    fn config() -> Config {
        Config {
            endpoint: Endpoint::Gateway("127.0.0.1:4318".parse().unwrap()),
            instance: "unnamed".into(),
            run: RunKind::Interactive,
            target: "x86-64".into(),
            kernel: "rust".into(),
        }
    }

    #[test]
    fn names_parse_only_the_boot_log_shape() {
        assert_eq!(sequence_of("boot-000007-00000000001766000000.log"), Some(7));
        assert_eq!(sequence_of("boot-7-00000000001766000000.log"), None);
        assert_eq!(sequence_of("boot-000007-0000000000176600000.log"), None);
        assert_eq!(sequence_of("forwarded-boot-sequence"), None);
    }

    #[test]
    fn records_decode_escapes_and_skip_malformed_lines() {
        let text = "1766000000000\tearly.service\t1\tstdout\tfalse\ttab\\there\\nline\n\
                    garbage\n\
                    1766000000005\tlate.service\t2\tstderr\ttrue\tback\\\\slash\n";
        let records = parse(text);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].message, "tab\there\nline");
        assert_eq!(records[0].unix_ms, 1_766_000_000_000);
        assert!(records[1].truncated);
        assert_eq!(records[1].message, "back\\slash");
    }

    #[test]
    fn only_older_logs_newer_than_the_marker_are_pending() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "boot-000001-00000000001766000000.log",
            "boot-000002-00000000001766000100.log",
            "boot-000003-00000000001766000200.log",
            "unrelated.txt",
        ] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        let sequences = |logs: Vec<BootLog>| logs.iter().map(|l| l.sequence).collect::<Vec<_>>();
        assert_eq!(sequences(pending(dir.path(), 0).unwrap()), vec![1, 2]);
        assert_eq!(sequences(pending(dir.path(), 1).unwrap()), vec![2]);
        assert_eq!(
            sequences(pending(dir.path(), 2).unwrap()),
            Vec::<u64>::new()
        );
    }

    #[test]
    fn marker_round_trips_and_defaults_to_zero() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_marker(dir.path()).unwrap(), 0);
        write_marker(dir.path(), 5).unwrap();
        assert_eq!(read_marker(dir.path()).unwrap(), 5);
        fs::write(dir.path().join(MARKER), "x").unwrap();
        assert!(read_marker(dir.path()).is_err());
    }

    #[derive(Debug)]
    struct Receiver {
        status: u16,
        requests: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl HttpClient for Receiver {
        async fn send_bytes(
            &self,
            _request: opentelemetry_http::Request<Bytes>,
        ) -> Result<opentelemetry_http::Response<Bytes>, opentelemetry_http::HttpError> {
            self.requests
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(opentelemetry_http::Response::builder()
                .status(self.status)
                .body(Bytes::new())?)
        }
    }

    #[test]
    fn marker_advances_only_after_the_receiver_accepts_a_log() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("boot-000001-00000000001766000000.log"),
            "1766000000000\tunit\t1\tstdout\tfalse\thello\n",
        )
        .unwrap();
        // The newest log belongs to the running boot and is not forwarded.
        fs::write(dir.path().join("boot-000002-00000000001766000100.log"), "").unwrap();
        let endpoint = "https://receiver.example.test/v1/logs";
        let down = Receiver {
            status: 503,
            requests: std::sync::atomic::AtomicUsize::default(),
        };
        assert!(forward(&config(), dir.path(), endpoint, &down).is_err());
        assert_eq!(read_marker(dir.path()).unwrap(), 0);
        let up = Receiver {
            status: 200,
            requests: std::sync::atomic::AtomicUsize::default(),
        };
        assert_eq!(forward(&config(), dir.path(), endpoint, &up).unwrap(), 1);
        assert_eq!(read_marker(dir.path()).unwrap(), 1);
        assert_eq!(forward(&config(), dir.path(), endpoint, &up).unwrap(), 0);
        assert_eq!(up.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn request_carries_sequence_and_record_fields() {
        let records = parse("1766000000000\tsshd.service\t9\tstdout\tfalse\thello\n");
        let request = to_request(&config(), 3, &records);
        let resource = request.resource_logs[0].resource.as_ref().unwrap();
        assert!(resource.attributes.iter().any(|a| a.key == "service.instance.id"
            && matches!(&a.value.as_ref().unwrap().value, Some(Value::StringValue(v)) if v == "boot-000003")));
        let record = &request.resource_logs[0].scope_logs[0].log_records[0];
        assert_eq!(record.time_unix_nano, 1_766_000_000_000_000_000);
        assert_eq!(record.attributes.len(), 5);
    }
}
