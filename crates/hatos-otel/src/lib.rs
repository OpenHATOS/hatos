//! OpenTelemetry latency export for HATOS guest processes.

mod config;
mod ids;
mod local;
mod telemetry;
mod transport;

pub use transport::MtlsClient;

/// Guest OTLP/HTTP Unix socket.
pub const LOCAL_RECEIVER: &str = "/run/hatos-otlp.sock";

pub use config::{Config, ConfigError, ConfigWarning, Endpoint, RunKind};
pub use ids::{
    Flow, SessionId, is_modifier_key, new_session, root_span_id, session_from_env, session_to_hex,
    trace_id,
};
pub use telemetry::{Telemetry, monotonic_ns};

/// Git description of the build, set through `HATOS_BUILD_COMMIT`.
pub const COMMIT: &str = match option_env!("HATOS_BUILD_COMMIT") {
    Some(commit) => commit,
    None => "unknown",
};
