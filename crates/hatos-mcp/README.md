# hatos-mcp

Host-only, read-only MCP server (streamable HTTP, `127.0.0.1:5090/mcp`) over the HATOS telemetry in
OpenObserve. Tools: `list_instances`, `latency_summary`, `search_traces`, `get_trace`, `search_logs`,
`query_metrics`, `list_dashboards`. It reads the OpenObserve credentials itself; arguments are
validated and no raw SQL is accepted. Never shipped in a guest image. See
[docs/telemetry.md](../../docs/telemetry.md#mcp-endpoint-for-ai-agents).

Run: `just telemetry-install` (service), `cargo nextest run -p hatos-mcp`, `just smoke-mcp`.

## Configuration and testing

`HATOS_MCP_BIND` can change the listening address, but the server accepts loopback addresses only. The [telemetry guide](../../docs/telemetry.md#mcp-endpoint-for-ai-agents) documents OpenObserve configuration and the installed service. The live smoke test needs that service and its credentials; host tests can run independently.

From the repository root, run `cargo nextest run --locked -p hatos-mcp`.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
