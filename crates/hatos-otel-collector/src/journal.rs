//! Export bounded pages of the PID 1 service journal as OTLP logs.

use hatos_otel::{COMMIT, Config, MtlsClient};
use hatos_service::{JournalEntry, JournalPage, Request, Response};
use opentelemetry_http::{Bytes, HttpClient};
use opentelemetry_proto::tonic::{
    collector::logs::v1::{ExportLogsServiceRequest, ExportLogsServiceResponse},
    common::v1::{AnyValue, KeyValue, any_value::Value},
    logs::v1::{LogRecord, ResourceLogs, ScopeLogs},
    resource::v1::Resource,
};
use prost::Message;
use std::{io, os::unix::net::UnixDatagram, path::Path, thread, time::Duration};

const UNIT: &str = "otel-collector.service";
const INTERVAL: Duration = Duration::from_secs(1);
type Error = Box<dyn std::error::Error + Send + Sync>;

pub(super) fn run(config: &Config, endpoint: &str, client: &MtlsClient) {
    let mut cursor = 0;
    let mut failure = false;
    let session = hatos_otel::session_to_hex(&hatos_otel::new_session());
    loop {
        match read_page(Path::new(hatos_service::RUNTIME), cursor).and_then(|page| {
            if page.skipped && !failure {
                eprintln!("HATOS OTLP collector: journal entries expired before export");
            }
            export(config, &session, endpoint, client, page.entries)?;
            Ok(page.cursor)
        }) {
            Ok(next) => {
                failure = false;
                if next != cursor {
                    cursor = next;
                    continue;
                }
            }
            Err(error) if !failure => {
                eprintln!("HATOS OTLP collector: journal export failed: {error}");
                failure = true;
            }
            Err(_) => {}
        }
        thread::sleep(INTERVAL);
    }
}

fn read_page(runtime: &Path, cursor: u64) -> Result<JournalPage, Error> {
    let directory = tempfile::tempdir_in(runtime)?;
    let socket = UnixDatagram::bind(directory.path().join("journal"))?;
    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
    socket.send_to(
        &serde_json::to_vec(&Request {
            command: "logs".into(),
            unit: None,
            cursor,
        })?,
        runtime.join("control.sock"),
    )?;
    let mut bytes = vec![0; 65_536];
    let size = socket.recv(&mut bytes)?;
    let response: Response = serde_json::from_slice(&bytes[..size])?;
    response
        .journal
        .ok_or_else(|| io::Error::other("missing journal page").into())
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

fn to_request(
    config: &Config,
    session: &str,
    entries: Vec<JournalEntry>,
) -> ExportLogsServiceRequest {
    let records: Vec<_> = entries
        .into_iter()
        .filter(|entry| entry.unit != UNIT)
        .map(|entry| LogRecord {
            time_unix_nano: entry.unix_ms.saturating_mul(1_000_000),
            attributes: vec![
                attr("hatos.unit", entry.unit),
                attr("process.pid", entry.pid.to_string()),
                attr("hatos.journal.stream", entry.stream),
                attr("hatos.journal.sequence", entry.sequence.to_string()),
                attr("hatos.journal.truncated", entry.truncated.to_string()),
            ],
            body: Some(AnyValue {
                value: Some(Value::StringValue(entry.message)),
            }),
            ..Default::default()
        })
        .collect();
    if records.is_empty() {
        return ExportLogsServiceRequest::default();
    }
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![
                    attr("host.name", &config.instance),
                    attr("service.name", "hatos-journal"),
                    attr("service.version", COMMIT),
                    attr("service.instance.id", session),
                    attr("hatos.board", &config.target),
                    attr("hatos.kernel", &config.kernel),
                    attr("hatos.run", config.run.as_str()),
                ],
                ..Default::default()
            }),
            scope_logs: vec![ScopeLogs {
                log_records: records,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}

fn export(
    config: &Config,
    session: &str,
    endpoint: &str,
    client: &impl HttpClient,
    entries: Vec<JournalEntry>,
) -> Result<(), Error> {
    let request = to_request(config, session, entries);
    if request.resource_logs.is_empty() {
        return Ok(());
    }
    let request = opentelemetry_http::Request::post(endpoint)
        .header("content-type", "application/x-protobuf")
        .body(Bytes::from(request.encode_to_vec()))?;
    let response = futures_executor::block_on(client.send_bytes(request))?;
    let status = response.status();
    if !status.is_success() {
        // OTLP/HTTP permits retries for these four response codes.
        if matches!(status.as_u16(), 429 | 502 | 503 | 504) {
            return Err(io::Error::other(format!("HTTP {status}")).into());
        }
        eprintln!("HATOS OTLP collector: dropping journal page rejected with HTTP {status}");
        return Ok(());
    }
    let result = ExportLogsServiceResponse::decode(response.into_body())?;
    if let Some(partial) = result.partial_success
        && partial.rejected_log_records > 0
    {
        // OTLP partial success must not be retried because some records already arrived.
        eprintln!(
            "HATOS OTLP collector: receiver rejected {} journal records",
            partial.rejected_log_records
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_page_over_the_service_manager_socket() {
        let runtime = tempfile::tempdir().unwrap();
        let socket = UnixDatagram::bind(runtime.path().join("control.sock")).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let worker = thread::spawn(move || {
            let mut bytes = [0; 512];
            let (size, peer) = socket.recv_from(&mut bytes).unwrap();
            let request: Request = serde_json::from_slice(&bytes[..size]).unwrap();
            assert_eq!(request.command, "logs");
            assert_eq!(request.cursor, 7);
            socket.send_to(
                br#"{"ok":true,"message":"","units":[],"journal":{"entries":[],"cursor":9,"latest":9,"skipped":true}}"#,
                peer.as_pathname().unwrap(),
            ).unwrap();
        });
        let page = read_page(runtime.path(), 7).unwrap();
        assert_eq!(page.cursor, 9);
        assert!(page.skipped);
        worker.join().unwrap();
    }

    #[derive(Debug)]
    struct Receiver(u16);

    #[async_trait::async_trait]
    impl HttpClient for Receiver {
        async fn send_bytes(
            &self,
            request: opentelemetry_http::Request<Bytes>,
        ) -> Result<opentelemetry_http::Response<Bytes>, opentelemetry_http::HttpError> {
            use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsPartialSuccess;
            assert_eq!(request.uri().path(), "/otlp/v1/logs");
            assert_eq!(request.headers()["content-type"], "application/x-protobuf");
            let payload = ExportLogsServiceRequest::decode(request.into_body())?;
            assert_eq!(payload.resource_logs[0].scope_logs[0].log_records.len(), 1);
            let response = ExportLogsServiceResponse {
                partial_success: Some(ExportLogsPartialSuccess {
                    rejected_log_records: 1,
                    error_message: String::new(),
                }),
            };
            Ok(opentelemetry_http::Response::builder()
                .status(self.0)
                .body(Bytes::from(response.encode_to_vec()))?)
        }
    }

    #[test]
    fn exports_a_page_and_handles_receiver_status() {
        let (config, _) = Config::from_cmdline("hatos.otel=https://receiver.example.test")
            .unwrap()
            .unwrap();
        let record = JournalEntry {
            sequence: 7,
            unix_ms: 42,
            unit: "network.service".into(),
            pid: 2,
            stream: "stderr".into(),
            message: "ready".into(),
            truncated: false,
        };
        let endpoint = "https://receiver.example.test/otlp/v1/logs";
        assert!(export(&config, "session", endpoint, &Receiver(200), Vec::new()).is_ok());
        assert!(
            export(
                &config,
                "session",
                endpoint,
                &Receiver(200),
                vec![record.clone()]
            )
            .is_ok()
        );
        for status in [400, 401, 404, 413, 500] {
            assert!(
                export(
                    &config,
                    "session",
                    endpoint,
                    &Receiver(status),
                    vec![record.clone()]
                )
                .is_ok()
            );
        }
        for status in [429, 502, 503, 504] {
            let error = export(
                &config,
                "session",
                endpoint,
                &Receiver(status),
                vec![record.clone()],
            )
            .unwrap_err();
            assert!(error.to_string().contains(&status.to_string()));
        }
    }

    #[test]
    fn converts_journal_lines_and_excludes_own_diagnostics() {
        let (config, _) = Config::from_cmdline(
            "hatos.otel=https://receiver.example.test/otlp hatos.instance=test",
        )
        .unwrap()
        .unwrap();
        let record = JournalEntry {
            sequence: 7,
            unix_ms: 42,
            unit: "network.service".into(),
            pid: 2,
            stream: "stderr".into(),
            message: "ready".into(),
            truncated: false,
        };
        let request = to_request(
            &config,
            "journal-session",
            vec![
                record.clone(),
                JournalEntry {
                    unit: UNIT.into(),
                    ..record
                },
            ],
        );
        let decoded = ExportLogsServiceRequest::decode(request.encode_to_vec().as_slice()).unwrap();
        let records = &decoded.resource_logs[0].scope_logs[0].log_records;
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].time_unix_nano, 42_000_000);
        assert_eq!(
            records[0].attributes[0],
            attr("hatos.unit", "network.service")
        );
        assert_eq!(
            records[0].body.as_ref().unwrap().value,
            Some(Value::StringValue("ready".into()))
        );
    }
}
