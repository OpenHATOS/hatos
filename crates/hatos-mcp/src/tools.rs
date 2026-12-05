//! The MCP tools. Each validates its arguments, builds a fixed query and returns capped JSON text.

#![expect(
    clippy::doc_markdown,
    reason = "field docs are the agent-facing JSON schema descriptions; backticks would show up in them"
)]

use crate::openobserve::{Client, ClientError, Stream, truncate};
use crate::query::{self, ArgError, LogFilter, TraceFilter, Window};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ErrorData};
use rmcp::{schemars, tool, tool_handler, tool_router};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone)]
pub struct HatosTools {
    client: Arc<Client>,
}

impl HatosTools {
    pub fn new(client: Arc<Client>) -> Self {
        Self { client }
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct SummaryArgs {
    /// Instance (host.name), for example qemu-2222. Omit for all instances.
    pub instance: Option<String>,
    /// Look back this many minutes from now (default 60, at most 10080).
    pub last_minutes: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct SearchArgs {
    /// Instance (host.name), for example qemu-2222.
    pub instance: Option<String>,
    /// Span operation, for example input.key, app.switch, compositor.read, ui.update_render.
    pub operation: Option<String>,
    /// Service name, for example hatos-compositor.
    pub service: Option<String>,
    /// Only spans at least this long, in milliseconds.
    pub min_duration_ms: Option<f64>,
    /// Look back this many minutes from now (default 60, at most 10080).
    pub last_minutes: Option<u32>,
    /// Maximum rows, 1 to 200 (default 50).
    pub limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct LogArgs {
    /// Boot hostname of one guest session: hatos- followed by 32 lowercase hex digits.
    pub host: Option<String>,
    /// Service unit, for example sshd.service.
    pub unit: Option<String>,
    /// Words to match in the message (full-text), for example failed to start.
    pub text: Option<String>,
    /// Look back this many minutes from now (default 60, at most 10080).
    pub last_minutes: Option<u32>,
    /// Maximum rows, 1 to 200 (default 50).
    pub limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct TraceArgs {
    /// Trace id: 32 lowercase hex digits.
    pub trace_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct MetricsArgs {
    /// A PromQL expression, for example
    /// histogram_quantile(0.95, sum(increase(hatos_input_latency_bucket[5m])) by (le, kind)).
    pub promql: String,
    /// Look back this many minutes from now (default 60, at most 10080).
    pub last_minutes: Option<u32>,
    /// Step in seconds, 1 to 3600 (default about 240 points).
    pub step_seconds: Option<u32>,
}

fn now_us() -> i64 {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(d.as_micros()).unwrap_or(i64::MAX)
}

fn ok(value: &Value) -> CallToolResult {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned());
    CallToolResult::success(vec![ContentBlock::text(truncate(text))])
}

fn fail(message: impl std::fmt::Display) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.to_string())])
}

impl HatosTools {
    /// Run a blocking upstream call off the async runtime and shape the outcome.
    async fn upstream<F>(&self, call: F) -> Result<CallToolResult, ErrorData>
    where
        F: FnOnce(&Client) -> Result<Value, ClientError> + Send + 'static,
    {
        let client = Arc::clone(&self.client);
        match tokio::task::spawn_blocking(move || call(&client)).await {
            Ok(Ok(value)) => Ok(ok(&value)),
            Ok(Err(error)) => Ok(fail(error)),
            Err(_) => Ok(fail("internal error")),
        }
    }

    async fn search(
        &self,
        stream: Stream,
        sql: Result<String, ArgError>,
        window: Result<Window, ArgError>,
        limit: Result<u32, ArgError>,
    ) -> Result<CallToolResult, ErrorData> {
        let (sql, window, limit) = match (sql, window, limit) {
            (Ok(s), Ok(w), Ok(l)) => (s, w, l),
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return Ok(fail(e)),
        };
        self.upstream(move |c| c.search(stream, &sql, &window, limit))
            .await
    }
}

#[tool_router]
impl HatosTools {
    #[tool(
        description = "List the instances that reported spans (qemu-2222, pi3-uart0, ...) with their commit, last-seen time and span count over the last 24 hours."
    )]
    async fn list_instances(&self) -> Result<CallToolResult, ErrorData> {
        let window = query::window(now_us(), Some(24 * 60), None, None);
        self.search(
            Stream::Traces,
            Ok(query::list_instances_sql()),
            window,
            Ok(200),
        )
        .await
    }

    #[tool(
        description = "p50 and p95 span duration (microseconds) and count by operation, instance and commit. Operations: input.key (key press to pixels), app.switch, compositor.read, client, compositor.present, ui.update_render, ui.transfer."
    )]
    async fn latency_summary(
        &self,
        Parameters(a): Parameters<SummaryArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let window = query::window(now_us(), a.last_minutes, None, None);
        self.search(
            Stream::Traces,
            query::latency_summary_sql(a.instance.as_deref()),
            window,
            Ok(200),
        )
        .await
    }

    #[tool(
        description = "Search spans, newest first, filtered by instance, operation, service and minimum duration. Returns trace_id, span_id, operation_name, service_host_name, service_service_version, start_time and duration (microseconds)."
    )]
    async fn search_traces(
        &self,
        Parameters(a): Parameters<SearchArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let sql = TraceFilter::new(
            a.instance.as_deref(),
            a.operation.as_deref(),
            a.service.as_deref(),
            a.min_duration_ms,
        )
        .map(|f| query::search_traces_sql(&f));
        let window = query::window(now_us(), a.last_minutes, None, None);
        self.search(Stream::Traces, sql, window, query::limit(a.limit))
            .await
    }

    #[tool(
        description = "Search guest log records forwarded by hatos-logd, newest first, by boot hostname, unit and message text. Returns _timestamp (microseconds, host receive time), host_name, unit, pid, kind and message."
    )]
    async fn search_logs(
        &self,
        Parameters(a): Parameters<LogArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let sql = LogFilter::new(a.host.as_deref(), a.unit.as_deref(), a.text.as_deref())
            .map(|f| query::search_logs_sql(&f));
        let window = query::window(now_us(), a.last_minutes, None, None);
        self.search(Stream::Logs, sql, window, query::limit(a.limit))
            .await
    }

    #[tool(
        description = "All spans of one trace by trace_id (from search_traces), in start order: the per-stage split of one key press or app switch."
    )]
    async fn get_trace(
        &self,
        Parameters(a): Parameters<TraceArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let window = query::window(now_us(), Some(7 * 24 * 60), None, None);
        self.search(
            Stream::Traces,
            query::get_trace_sql(&a.trace_id),
            window,
            Ok(200),
        )
        .await
    }

    #[tool(
        description = "Run a PromQL range query over the latency histograms (hatos_input_latency_*, hatos_ui_frame_*; labels host_name, service_version, kind, le)."
    )]
    async fn query_metrics(
        &self,
        Parameters(a): Parameters<MetricsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let range = query::window(now_us(), a.last_minutes, None, None)
            .and_then(|w| query::promql_range(&a.promql, &w, a.step_seconds));
        match range {
            Ok(range) => self.upstream(move |c| c.prom_range(&range)).await,
            Err(error) => Ok(fail(error)),
        }
    }

    #[tool(description = "List the saved OpenObserve dashboards (titles and ids).")]
    async fn list_dashboards(&self) -> Result<CallToolResult, ErrorData> {
        self.upstream(Client::dashboards).await
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "generated by rmcp's tool_handler"
)]
#[tool_handler(
    instructions = "Read-only access to HATOS latency telemetry stored in OpenObserve. Span columns carry resource attributes with a service_ prefix (service_host_name, service_service_version, service_hatos_app); span durations are microseconds. Metric labels are plain (host_name, service_version, kind, le); metrics are hatos_input_latency_* and hatos_ui_frame_* (milliseconds). Instances look like qemu-2222 or pi3-uart0. Logs are in the hatos_logs stream (host_name is the per-boot guest hostname, not the instance). Tools take structured arguments only; there is no raw SQL."
)]
impl rmcp::ServerHandler for HatosTools {}
