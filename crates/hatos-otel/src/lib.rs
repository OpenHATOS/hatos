//! OpenTelemetry latency export for HATOS guest processes.

mod config;

pub use config::{Config, ConfigError, ConfigWarning, RunKind};

/// Git description of the build, set through `HATOS_BUILD_COMMIT`.
pub const COMMIT: &str = match option_env!("HATOS_BUILD_COMMIT") {
    Some(commit) => commit,
    None => "unknown",
};
