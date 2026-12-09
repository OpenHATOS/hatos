//! OTLP/HTTP transport over the guest collector Unix socket.

use async_trait::async_trait;
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use opentelemetry_http::{Bytes, HttpClient, HttpError, Request, Response};
use std::time::Duration;
use tokio::{net::UnixStream, runtime::Builder, time::timeout};

#[derive(Clone, Debug)]
pub(crate) struct LocalClient(pub(crate) std::path::PathBuf);

#[async_trait]
impl HttpClient for LocalClient {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        // The SDK calls this from a dedicated exporter thread.
        let runtime = Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async { timeout(Duration::from_secs(5), send(&self.0, request)).await? })
    }
}

async fn send(
    path: &std::path::Path,
    request: Request<Bytes>,
) -> Result<Response<Bytes>, HttpError> {
    let socket = UnixStream::connect(path).await?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(socket)).await?;
    tokio::spawn(connection);
    let (mut parts, body) = request.into_parts();
    parts.headers.insert("host", "localhost".parse()?);
    parts.uri = parts.uri.path().parse()?;
    let response = sender
        .send_request(Request::from_parts(parts, Full::new(body)))
        .await?;
    let (parts, body) = response.into_parts();
    let body = Limited::new(body, 1024 * 1024).collect().await?.to_bytes();
    Ok(Response::from_parts(parts, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        thread,
    };

    #[test]
    fn sends_otlp_http_to_socket_and_reads_response() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("otlp.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut data = Vec::new();
            while !data.ends_with(b"batch") {
                let mut byte = [0];
                peer.read_exact(&mut byte).unwrap();
                data.push(byte[0]);
            }
            assert!(data.starts_with(b"POST /v1/metrics HTTP/1.1\r\n"));
            peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
        });
        let request = Request::post("http://localhost/v1/metrics")
            .body(Bytes::from_static(b"batch"))
            .unwrap();
        let response = futures_executor::block_on(LocalClient(path).send_bytes(request)).unwrap();
        assert_eq!(response.into_body(), "ok");
        server.join().unwrap();
    }
}
