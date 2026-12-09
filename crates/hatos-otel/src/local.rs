//! OTLP/HTTP transport over the guest collector Unix socket.

use async_trait::async_trait;
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use opentelemetry_http::{Bytes, HttpClient, HttpError, Request, Response};
use std::time::Duration;
use tokio::{net::UnixStream, runtime::Builder, time::timeout};

#[derive(Clone, Debug)]
pub(crate) struct LocalClient;

#[async_trait]
impl HttpClient for LocalClient {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        // The SDK calls this from a dedicated exporter thread.
        let runtime = Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async { timeout(Duration::from_secs(5), send(request)).await? })
    }
}

async fn send(request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
    let socket = UnixStream::connect(crate::LOCAL_RECEIVER).await?;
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
