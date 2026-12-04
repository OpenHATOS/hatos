//! Read-only MCP endpoint for HATOS telemetry in `OpenObserve` (host-only).

#![cfg_attr(
    not(test),
    expect(dead_code, reason = "wired into the MCP tools in the server task")
)]

mod query;

fn main() {}
