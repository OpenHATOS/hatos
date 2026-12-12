//! Kernel command-line configuration for telemetry export.

use std::fmt;
use std::net::SocketAddr;

/// Why a run is being measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunKind {
    Interactive,
    Smoke,
    Bench,
}

impl RunKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Smoke => "smoke",
            Self::Bench => "bench",
        }
    }
}

/// Receiver selected at boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Gateway(SocketAddr),
    Https(ureq::http::Uri),
}

impl Endpoint {
    fn parse(value: &str) -> Option<Self> {
        if let Ok(address) = value.parse() {
            return Some(Self::Gateway(address));
        }
        let uri: ureq::http::Uri = value.parse().ok()?;
        if uri.scheme_str() == Some("https")
            && uri.host().is_some_and(|host| !host.is_empty())
            && uri
                .authority()
                .is_some_and(|authority| !authority.as_str().contains('@'))
            && uri.query().is_none()
            && !value.contains('#')
        {
            return Some(Self::Https(uri));
        }
        None
    }
}

/// Telemetry settings taken from `hatos.*` kernel command-line options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub endpoint: Endpoint,
    pub instance: String,
    pub run: RunKind,
    pub target: String,
    pub kernel: String,
}

/// A problem that does not disable export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigWarning {
    Instance,
}

impl fmt::Display for ConfigWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Instance => f.write_str(
                "hatos.instance= missing or invalid (want 1-32 of a-z0-9-); using \"unnamed\"",
            ),
        }
    }
}

/// A problem that disables export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    Endpoint,
    DuplicateEndpoint,
    Value { key: &'static str, value: String },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Endpoint => f.write_str("hatos.otel= requires IP:PORT or an HTTPS base URL without credentials, query, or fragment"),
            Self::DuplicateEndpoint => f.write_str("hatos.otel= given more than once"),
            Self::Value { key, value } => write!(f, "{key}{value:?} is not a valid value"),
        }
    }
}

impl std::error::Error for ConfigError {}

fn valid_instance(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Config {
    /// Parse `/proc/cmdline` contents. `Ok(None)` when `hatos.otel=` is absent.
    ///
    /// # Errors
    /// Returns an error for a malformed or repeated `hatos.otel=` and for unknown
    /// `hatos.run=`, `hatos.board=` or `hatos.kernel=` values.
    pub fn from_cmdline(cmdline: &str) -> Result<Option<(Self, Vec<ConfigWarning>)>, ConfigError> {
        let mut endpoint = None;
        let mut instance = None;
        let mut run = RunKind::Interactive;
        let mut target = "qemu";
        let mut kernel = "rust";
        for word in cmdline.split_whitespace() {
            if let Some(v) = word.strip_prefix("hatos.otel=") {
                if endpoint.is_some() {
                    return Err(ConfigError::DuplicateEndpoint);
                }
                endpoint = Some(Endpoint::parse(v).ok_or(ConfigError::Endpoint)?);
            } else if let Some(v) = word.strip_prefix("hatos.instance=") {
                instance = Some(v);
            } else if let Some(v) = word.strip_prefix("hatos.run=") {
                run = match v {
                    "interactive" => RunKind::Interactive,
                    "smoke" => RunKind::Smoke,
                    "bench" => RunKind::Bench,
                    _ => {
                        return Err(ConfigError::Value {
                            key: "hatos.run=",
                            value: v.to_owned(),
                        });
                    }
                };
            } else if let Some(v) = word.strip_prefix("hatos.board=") {
                target = match v {
                    "qemu" | "pi3" => v,
                    _ => {
                        return Err(ConfigError::Value {
                            key: "hatos.board=",
                            value: v.to_owned(),
                        });
                    }
                };
            } else if let Some(v) = word.strip_prefix("hatos.kernel=") {
                kernel = match v {
                    "rust" | "linux" => v,
                    _ => {
                        return Err(ConfigError::Value {
                            key: "hatos.kernel=",
                            value: v.to_owned(),
                        });
                    }
                };
            }
        }
        let Some(endpoint) = endpoint else {
            return Ok(None);
        };
        let mut warnings = Vec::new();
        let instance = match instance {
            Some(name) if valid_instance(name) => name.to_owned(),
            _ => {
                warnings.push(ConfigWarning::Instance);
                "unnamed".to_owned()
            }
        };
        Ok(Some((
            Self {
                endpoint,
                instance,
                run,
                target: target.to_owned(),
                kernel: kernel.to_owned(),
            },
            warnings,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_option_is_disabled() {
        assert_eq!(Config::from_cmdline("rdinit=/init").unwrap(), None);
    }
    #[test]
    fn parses_endpoint_and_defaults() {
        let (c, _) = Config::from_cmdline("x hatos.otel=10.0.2.2:4318 y")
            .unwrap()
            .unwrap();
        assert_eq!(
            c.endpoint,
            Endpoint::Gateway("10.0.2.2:4318".parse().unwrap())
        );
        assert_eq!(
            (c.run, c.target.as_str(), c.kernel.as_str()),
            (RunKind::Interactive, "qemu", "rust")
        );
    }
    #[test]
    fn parses_https_receiver() {
        let url = "https://receiver.example.test/otlp";
        let (config, _) = Config::from_cmdline(&format!("hatos.otel={url}"))
            .unwrap()
            .unwrap();
        assert_eq!(config.endpoint, Endpoint::Https(url.parse().unwrap()));
    }

    #[test]
    fn parses_run_board_kernel() {
        let (c, _) = Config::from_cmdline(
            "hatos.otel=192.168.1.199:4318 hatos.run=bench hatos.board=pi3 hatos.kernel=linux",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (c.run, c.target.as_str(), c.kernel.as_str()),
            (RunKind::Bench, "pi3", "linux")
        );
    }
    #[test]
    fn rejects_malformed_endpoint() {
        for bad in [
            "hatos.otel=",
            "hatos.otel=10.0.2.2",
            "hatos.otel=receiver.example.test:4318",
            "hatos.otel=http://receiver.example.test",
            "hatos.otel=https://user:secret@receiver.example.test",
            "hatos.otel=https://receiver.example.test?token=secret",
            "hatos.otel=https://receiver.example.test/#fragment",
            "hatos.otel=1.2.3.4:4318 hatos.otel=1.2.3.4:4319",
        ] {
            assert!(Config::from_cmdline(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn parses_instance() {
        let (c, w) = Config::from_cmdline("hatos.otel=1.2.3.4:4318 hatos.instance=pi3-uart0")
            .unwrap()
            .unwrap();
        assert_eq!((c.instance.as_str(), w.len()), ("pi3-uart0", 0));
    }
    #[test]
    fn bad_or_missing_instance_is_unnamed() {
        for line in [
            "hatos.otel=1.2.3.4:4318",
            "hatos.otel=1.2.3.4:4318 hatos.instance=Pi_1",
            "hatos.otel=1.2.3.4:4318 hatos.instance=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ] {
            let (c, w) = Config::from_cmdline(line).unwrap().unwrap();
            assert_eq!((c.instance.as_str(), w.len()), ("unnamed", 1), "{line}");
        }
    }
    #[test]
    fn rejects_unknown_run_kind() {
        assert!(Config::from_cmdline("hatos.otel=1.2.3.4:4318 hatos.run=x").is_err());
    }
}
