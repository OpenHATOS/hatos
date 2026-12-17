//! OTLP log export over the guest collector socket ([`hatos_otel::LOCAL_RECEIVER`]).

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hatos_obs::Standard;
use hatos_obs_record::{DecodedRecord, Severity};
use opentelemetry_proto::tonic::{
    collector::logs::v1::ExportLogsServiceRequest,
    common::v1::{AnyValue, KeyValue, any_value::Value},
    logs::v1::{LogRecord, ResourceLogs, ScopeLogs},
    resource::v1::Resource,
};
use prost::Message;

use crate::Sink;

/// Socket timeout for one export.
const TIMEOUT: Duration = Duration::from_secs(5);

fn attr(key: &str, value: impl Into<String>) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue {
            value: Some(Value::StringValue(value.into())),
        }),
        ..Default::default()
    }
}

/// OTLP severity number for a record severity.
#[must_use]
pub fn severity_number(severity: Severity) -> i32 {
    match severity {
        Severity::Debug => 5,
        Severity::Info => 9,
        Severity::Warn => 13,
        Severity::Error => 17,
        Severity::Fatal => 21,
    }
}

/// Build the OTLP logs request for `records`, observed at `observed_ns`
/// (Unix nanoseconds). Kernel records carry only monotonic time, which goes
/// in `hatos.event.mono_ns`.
#[must_use]
pub fn to_request(
    standard: &Standard,
    records: &[DecodedRecord],
    observed_ns: u64,
) -> ExportLogsServiceRequest {
    let log_records = records
        .iter()
        .map(|record| LogRecord {
            observed_time_unix_nano: observed_ns,
            severity_number: severity_number(record.severity),
            severity_text: record.severity.as_str().into(),
            attributes: vec![
                attr("hatos.event.source", "kernel"),
                attr("hatos.event.kind", record.kind.as_str()),
                attr("hatos.event.cpu", record.cpu.to_string()),
                attr("hatos.event.mono_ns", record.mono_ns.to_string()),
                attr("hatos.event.truncated", record.truncated.to_string()),
                attr("process.pid", record.pid.to_string()),
                attr("thread.id", record.tid.to_string()),
                attr("process.command", &record.comm),
            ],
            body: Some(AnyValue {
                value: Some(Value::StringValue(record.body.clone())),
            }),
            ..Default::default()
        })
        .collect();
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![
                    attr("service.name", standard.service),
                    attr("service.version", standard.commit),
                    attr("hatos.board", &standard.board),
                    attr("hatos.kernel", &standard.kernel),
                    attr("hatos.run", &standard.run),
                    attr("hatos.boot_id", &standard.boot_id),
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

/// POST `body` to `path` over the Unix socket `socket` and require a 2xx answer.
///
/// # Errors
/// The socket cannot be reached, times out, or answers with another status.
pub fn post(socket: &std::path::Path, path: &str, body: &[u8]) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-protobuf\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    let mut head = [0u8; 12];
    stream.read_exact(&mut head)?;
    match &head {
        [b'H', b'T', b'T', b'P', b'/', _, _, _, b' ', b'2', _, _] => Ok(()),
        _ => Err(io::Error::other(format!(
            "collector answered {}",
            String::from_utf8_lossy(&head).trim()
        ))),
    }
}

/// Ships records as OTLP logs to the guest collector.
pub struct OtlpSink {
    socket: PathBuf,
    standard: Standard,
}

impl OtlpSink {
    /// Sink posting to the collector socket at `socket`.
    #[must_use]
    pub fn new(socket: impl Into<PathBuf>, standard: Standard) -> Self {
        Self {
            socket: socket.into(),
            standard,
        }
    }
}

impl Sink for OtlpSink {
    fn ship(&mut self, records: &[DecodedRecord]) -> io::Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        let body = to_request(&self.standard, records, now).encode_to_vec();
        post(&self.socket, "/v1/logs", &body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hatos_obs_record::Kind;
    use std::os::unix::net::UnixListener;
    use std::thread;

    fn standard() -> Standard {
        Standard::from_cmdline("hatos-obsd", "hatos.board=x86 hatos.kernel=rust", "boot-7")
    }

    fn record() -> DecodedRecord {
        DecodedRecord {
            kind: Kind::Panic,
            severity: Severity::Fatal,
            cpu: 1,
            pid: 2,
            tid: 3,
            mono_ns: 44,
            comm: "init".into(),
            body: "msg=boom".into(),
            truncated: false,
        }
    }

    fn value(kv: &KeyValue) -> &str {
        match kv.value.as_ref().and_then(|v| v.value.as_ref()) {
            Some(Value::StringValue(s)) => s,
            _ => "",
        }
    }

    #[test]
    fn request_carries_record_fields_and_resource() {
        let request = to_request(&standard(), &[record()], 9);
        let logs = &request.resource_logs[0];
        let resource: Vec<_> = logs.resource.as_ref().unwrap().attributes.iter().collect();
        assert!(
            resource
                .iter()
                .any(|kv| kv.key == "service.name" && value(kv) == "hatos-obsd")
        );
        assert!(
            resource
                .iter()
                .any(|kv| kv.key == "hatos.board" && value(kv) == "x86")
        );
        assert!(
            resource
                .iter()
                .any(|kv| kv.key == "hatos.boot_id" && value(kv) == "boot-7")
        );
        let log = &logs.scope_logs[0].log_records[0];
        assert_eq!(log.observed_time_unix_nano, 9);
        assert_eq!(log.severity_number, 21);
        assert_eq!(log.severity_text, "fatal");
        let attr = |key: &str| value(log.attributes.iter().find(|kv| kv.key == key).unwrap());
        assert_eq!(attr("hatos.event.kind"), "panic");
        assert_eq!(attr("hatos.event.mono_ns"), "44");
        assert_eq!(attr("process.command"), "init");
        assert_eq!(
            log.body.as_ref().and_then(|b| b.value.clone()),
            Some(Value::StringValue("msg=boom".into()))
        );
    }

    #[test]
    fn severity_numbers_follow_otlp_ranges() {
        let all = [
            Severity::Debug,
            Severity::Info,
            Severity::Warn,
            Severity::Error,
            Severity::Fatal,
        ];
        assert_eq!(all.map(severity_number), [5, 9, 13, 17, 21]);
    }

    fn serve(status: &'static str) -> (tempfile::TempDir, PathBuf, thread::JoinHandle<Vec<u8>>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("otlp.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            let mut data = Vec::new();
            let mut byte = [0];
            while !data.ends_with(b"\r\n\r\n") {
                peer.read_exact(&mut byte).unwrap();
                data.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&data).to_string();
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let mut body = vec![0; len];
            peer.read_exact(&mut body).unwrap();
            peer.write_all(status.as_bytes()).unwrap();
            data.extend_from_slice(&body);
            data
        });
        (dir, path, server)
    }

    #[test]
    fn sink_posts_protobuf_logs_to_socket() {
        let (_dir, path, server) = serve("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        let mut sink = OtlpSink::new(&path, standard());
        sink.ship(&[record()]).unwrap();
        let data = server.join().unwrap();
        let text = String::from_utf8_lossy(&data);
        assert!(text.starts_with("POST /v1/logs HTTP/1.1\r\n"), "{text}");
        assert!(
            text.contains("Content-Type: application/x-protobuf"),
            "{text}"
        );
        let split = data.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let request = ExportLogsServiceRequest::decode(&data[split..]).unwrap();
        assert_eq!(request.resource_logs[0].scope_logs[0].log_records.len(), 1);
    }

    #[test]
    fn non_2xx_answer_is_an_error() {
        let (_dir, path, server) = serve("HTTP/1.1 503 Service Unavailable\r\n\r\n");
        let error = post(&path, "/v1/logs", b"x").unwrap_err();
        assert!(error.to_string().contains("503"), "{error}");
        server.join().unwrap();
    }

    #[test]
    fn missing_socket_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = OtlpSink::new(dir.path().join("absent.sock"), standard());
        assert!(sink.ship(&[record()]).is_err());
    }
}
