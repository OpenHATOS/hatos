//! Read-only MCP endpoint for HATOS telemetry in `OpenObserve` (host-only).

pub mod openobserve;
pub mod query;
mod tools;

use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use std::net::SocketAddr;
use std::sync::Arc;

/// Parse `HATOS_MCP_BIND`; only loopback addresses are accepted.
///
/// # Errors
/// A fixed message when the text is not a socket address or the address is not loopback.
pub fn parse_bind(text: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = text
        .parse()
        .map_err(|_| "HATOS_MCP_BIND must be IP:PORT".to_owned())?;
    if addr.ip().is_loopback() {
        Ok(addr)
    } else {
        Err("HATOS_MCP_BIND must be a loopback address (127.0.0.1 or ::1)".to_owned())
    }
}

/// Serve the MCP endpoint at `/mcp` on `listener` until the process ends.
///
/// # Errors
/// I/O errors from the listener.
pub async fn serve(
    listener: tokio::net::TcpListener,
    client: openobserve::Client,
) -> std::io::Result<()> {
    let client = Arc::new(client);
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .enforce_origin_validation();
    let service = StreamableHttpService::new(
        move || Ok(tools::HatosTools::new(Arc::clone(&client))),
        Arc::new(NeverSessionManager::default()),
        config,
    );
    let app = axum::Router::new().nest_service("/mcp", service);
    axum::serve(listener, app).await
}
