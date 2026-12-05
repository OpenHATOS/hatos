//! `hatos-mcp`: serve the read-only `OpenObserve` MCP endpoint on loopback.

use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let bind = std::env::var("HATOS_MCP_BIND").unwrap_or_else(|_| "127.0.0.1:5090".to_owned());
    let addr = match hatos_mcp::parse_bind(&bind) {
        Ok(addr) => addr,
        Err(message) => {
            eprintln!("hatos-mcp: {message}");
            return ExitCode::from(2);
        }
    };
    let client = match hatos_mcp::openobserve::Client::from_env() {
        Ok(client) => client,
        Err(error) => {
            eprintln!("hatos-mcp: {error}");
            return ExitCode::FAILURE;
        }
    };
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("hatos-mcp: cannot listen on {addr}: {error}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!("hatos-mcp: listening on http://{addr}/mcp");
    if let Err(error) = hatos_mcp::serve(listener, client).await {
        eprintln!("hatos-mcp: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
