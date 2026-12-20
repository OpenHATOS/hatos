//! Local OTLP/HTTP receiver and HTTPS forwarder.

mod boot_log;
mod journal;

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::State,
    http::{Request, Response, StatusCode, header},
    routing::post,
};
use hatos_otel::{Config, Endpoint, LOCAL_RECEIVER, MtlsClient};
use opentelemetry_http::HttpClient;
use std::{
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::UnixListener as StdUnixListener,
    },
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{net::UnixListener, sync::Semaphore, task::spawn_blocking, time::timeout};

const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_IN_FLIGHT: usize = 4;
const BODY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct Forwarder {
    base: String,
    client: Arc<dyn HttpClient>,
    permits: Arc<Semaphore>,
}

impl Forwarder {
    fn router(self) -> Router {
        Router::new()
            .route("/v1/logs", post(forward))
            .route("/v1/metrics", post(forward))
            .route("/v1/traces", post(forward))
            .with_state(self)
    }
}

async fn forward(
    State(upstream): State<Forwarder>,
    request: Request<Body>,
) -> Result<Response<Body>, StatusCode> {
    let permit = upstream
        .permits
        .try_acquire_owned()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let (parts, body) = request.into_parts();
    let body = timeout(BODY_TIMEOUT, to_bytes(body, MAX_BODY))
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;

    let mut request = Request::post(format!("{}{}", upstream.base, parts.uri.path()));
    for name in [header::CONTENT_TYPE, header::CONTENT_ENCODING] {
        if let Some(value) = parts.headers.get(&name) {
            request = request.header(name, value);
        }
    }
    let request = request.body(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let response = spawn_blocking(move || {
        let _permit = permit;
        futures_executor::block_on(upstream.client.send_bytes(request))
    })
    .await
    .map_err(|_| StatusCode::BAD_GATEWAY)?
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;

    let mut outgoing = Response::builder().status(response.status());
    for name in [
        header::CONTENT_TYPE,
        header::RETRY_AFTER,
        header::CONTENT_ENCODING,
    ] {
        if let Some(value) = response.headers().get(&name) {
            outgoing = outgoing.header(name, value);
        }
    }
    outgoing
        .body(Body::from(response.into_body()))
        .map_err(|_| StatusCode::BAD_GATEWAY)
}

type Startup = (Config, Forwarder, MtlsClient);

fn configure(cmdline: &str, tls_dir: &Path) -> Result<Option<Startup>, Box<dyn std::error::Error>> {
    let Some((config, _)) = Config::from_cmdline(cmdline)? else {
        return Ok(None);
    };
    let Endpoint::Https(uri) = &config.endpoint else {
        return Ok(None);
    };
    let base = uri.to_string().trim_end_matches('/').to_owned();
    let client = MtlsClient::for_receiver(uri.clone(), tls_dir)?;
    let forwarder = Forwarder {
        base,
        client: Arc::new(client.clone()),
        permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
    };
    Ok(Some((config, forwarder, client)))
}

fn bind_receiver(path: &Path) -> std::io::Result<StdUnixListener> {
    // PID 1 only runs one instance. Remove the stale pathname after a restart.
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => std::fs::remove_file(path)?,
        Ok(_) => return Err(std::io::Error::other("OTLP socket path already exists")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = StdUnixListener::bind(path)?;
    // HATOS service and application processes run as root.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `--forward-boot-log` is a one-shot run for a oneshot unit: it exits instead of idling.
    let forward_only = std::env::args().any(|arg| arg == "--forward-boot-log");
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let (config, forwarder, client) = match configure(&cmdline, Path::new("/etc/hatos/otlp")) {
        Ok(Some(startup)) => startup,
        Ok(None) if forward_only => return Ok(()),
        Ok(None) => return idle(),
        Err(error) if forward_only => return Err(error),
        Err(error) => {
            eprintln!("HATOS OTLP collector disabled: {error}");
            return idle();
        }
    };
    if forward_only {
        let endpoint = format!("{}/v1/logs", forwarder.base);
        let count = boot_log::forward(
            &config,
            Path::new(boot_log::BOOT_LOG_DIR),
            &endpoint,
            &client,
        )
        .map_err(|error| -> Box<dyn std::error::Error> { error })?;
        eprintln!("HATOS boot log: forwarded {count} previous boot log(s)");
        return Ok(());
    }
    let listener = bind_receiver(Path::new(LOCAL_RECEIVER))?;
    hatos_service::ready()?;
    let journal_endpoint = format!("{}/v1/logs", forwarder.base);
    std::thread::Builder::new()
        .name("otel-journal".into())
        .spawn(move || {
            journal::run(&config, &journal_endpoint, &client);
        })?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async move {
            axum::serve(UnixListener::from_std(listener)?, forwarder.router()).await
        })?;
    Ok(())
}

/// Disabled or unprovisioned telemetry must not hold up other services.
fn idle() -> Result<(), Box<dyn std::error::Error>> {
    hatos_service::ready()?;
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use tokio::net::UnixStream;

    #[derive(Debug)]
    struct Upstream;

    #[async_trait::async_trait]
    impl HttpClient for Upstream {
        async fn send_bytes(
            &self,
            request: Request<Bytes>,
        ) -> Result<Response<Bytes>, opentelemetry_http::HttpError> {
            assert!(matches!(
                request.uri().path(),
                "/otlp/v1/logs" | "/otlp/v1/metrics" | "/otlp/v1/traces"
            ));
            assert!(!request.headers().contains_key(header::AUTHORIZATION));
            assert_eq!(
                request.headers()[header::CONTENT_TYPE],
                "application/x-protobuf"
            );
            Ok(Response::builder()
                .status(StatusCode::TOO_MANY_REQUESTS)
                .header(header::RETRY_AFTER, "1")
                .body(request.into_body())?)
        }
    }

    #[test]
    fn receiver_socket_is_private_and_replaces_only_stale_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("otlp.sock");
        std::fs::write(&path, b"keep").unwrap();
        assert!(bind_receiver(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
        std::fs::remove_file(&path).unwrap();

        drop(bind_receiver(&path).unwrap());
        let _listener = bind_receiver(&path).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn configuration_disables_when_unselected_and_rejects_unprovisioned_receivers() {
        let dir = tempfile::tempdir().unwrap();
        assert!(configure("", dir.path()).unwrap().is_none());
        assert!(
            configure("hatos.otel=10.0.2.2:4318", dir.path())
                .unwrap()
                .is_none()
        );
        assert!(configure("hatos.otel=https://receiver.example.test", dir.path()).is_err());
        assert!(configure("hatos.otel=invalid", dir.path()).is_err());
    }

    #[tokio::test]
    async fn forwards_all_signals_from_a_unix_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("receiver.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let forwarder = Forwarder {
            base: "https://receiver.example.test/otlp".into(),
            client: Arc::new(Upstream),
            permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
        };
        let collector_task = tokio::spawn(async move {
            axum::serve(listener, forwarder.router()).await.unwrap();
        });
        let socket = UnixStream::connect(path).await.unwrap();
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(socket))
                .await
                .unwrap();
        tokio::spawn(conn);
        for signal in ["logs", "metrics", "traces"] {
            let incoming = Request::post(format!("/v1/{signal}"))
                .header(header::HOST, "localhost")
                .header(header::AUTHORIZATION, "Bearer ignored")
                .header(header::CONTENT_TYPE, "application/x-protobuf")
                .body(http_body_util::Full::new(Bytes::from_static(b"batch")))
                .unwrap();
            let response = sender.send_request(incoming).await.unwrap();
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(response.headers()[header::RETRY_AFTER], "1");
            let body = http_body_util::BodyExt::collect(response.into_body())
                .await
                .unwrap();
            assert_eq!(body.to_bytes(), "batch");
        }
        collector_task.abort();
    }
}
