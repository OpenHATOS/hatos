//! Read-only client for the local `OpenObserve`. Only the paths in [`ALLOWED`] are ever requested.
//!
//! Errors carry fixed text only: nothing from the upstream body, the URL or the credentials.

use crate::query::{PromRange, Window};
use base64::Engine as _;
use serde_json::{Value, json};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Largest text handed back to an agent.
pub const MAX_TEXT: usize = 256 * 1024;
/// Largest upstream body that is read at all.
const MAX_BODY: u64 = 8 * 1024 * 1024;
/// Every (method, path prefix after `/api/{org}`) this client may request.
pub const ALLOWED: [(&str, &str); 3] = [
    ("POST", "/api/default/_search?type="),
    ("GET", "/api/default/prometheus/api/v1/query_range?"),
    ("GET", "/api/default/dashboards"),
];

/// Which `OpenObserve` stream family a search reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Traces,
    Metrics,
    Logs,
}

/// A failed upstream call. Display text is fixed and safe to show an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientError {
    Unreachable,
    Rejected(u16),
    BadResponse,
    TooLarge,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable => f.write_str("OpenObserve is not reachable"),
            Self::Rejected(code) => write!(f, "OpenObserve rejected the request (status {code})"),
            Self::BadResponse => f.write_str("OpenObserve returned an unreadable response"),
            Self::TooLarge => f.write_str("OpenObserve response is too large; narrow the query"),
        }
    }
}

impl std::error::Error for ClientError {}

/// Credentials-file or setup problem, reported once at startup.
#[derive(Debug)]
pub struct SetupError(String);

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SetupError {}

/// Read the root user's email and password from a `credentials.env` file.
///
/// # Errors
/// [`SetupError`] naming the file (never its contents) when it is missing or incomplete.
pub fn read_credentials(path: &Path) -> Result<(String, String), SetupError> {
    let text = std::fs::read_to_string(path).map_err(|_| {
        SetupError(format!(
            "cannot read OpenObserve credentials at {}",
            path.display()
        ))
    })?;
    let find = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(|v| v.trim().trim_matches('"').to_owned())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| SetupError(format!("{key} missing in {}", path.display())))
    };
    Ok((find("ZO_ROOT_USER_EMAIL")?, find("ZO_ROOT_USER_PASSWORD")?))
}

fn credentials_path() -> PathBuf {
    if let Some(p) = std::env::var_os("HATOS_OTEL_CREDENTIALS") {
        return p.into();
    }
    let config = std::env::var_os("XDG_CONFIG_HOME").map_or_else(
        || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
        PathBuf::from,
    );
    config.join("hatos-openobserve").join("credentials.env")
}

/// A read-only `OpenObserve` client.
pub struct Client {
    base: String,
    org: String,
    auth: String,
    agent: ureq::Agent,
}

impl Client {
    /// Build from the environment: credentials file, `HATOS_OTEL_UPSTREAM` (default
    /// `127.0.0.1:5080`) and `HATOS_OTEL_ORG` (default `default`).
    ///
    /// # Errors
    /// [`SetupError`] when the credentials cannot be read.
    pub fn from_env() -> Result<Self, SetupError> {
        let (email, password) = read_credentials(&credentials_path())?;
        let upstream =
            std::env::var("HATOS_OTEL_UPSTREAM").unwrap_or_else(|_| "127.0.0.1:5080".to_owned());
        let org = std::env::var("HATOS_OTEL_ORG").unwrap_or_else(|_| "default".to_owned());
        Ok(Self::with(
            &format!("http://{upstream}"),
            &org,
            &email,
            &password,
        ))
    }

    /// Build with explicit values (tests).
    #[must_use]
    pub fn with(base: &str, org: &str, email: &str, password: &str) -> Self {
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{email}:{password}"));
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .proxy(None)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(3)))
            .timeout_global(Some(Duration::from_secs(20)))
            .build()
            .into();
        Self {
            base: base.trim_end_matches('/').to_owned(),
            org: org.to_owned(),
            auth: format!("Basic {token}"),
            agent,
        }
    }

    fn finish(mut response: ureq::http::Response<ureq::Body>) -> Result<Value, ClientError> {
        let code = response.status().as_u16();
        if code >= 300 {
            return Err(ClientError::Rejected(code));
        }
        let text = response
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_string()
            .map_err(|e| match e {
                ureq::Error::BodyExceedsLimit(_) => ClientError::TooLarge,
                _ => ClientError::Unreachable,
            })?;
        serde_json::from_str(&text).map_err(|_| ClientError::BadResponse)
    }

    /// Run an SQL search over `window`, returning at most `limit` rows.
    ///
    /// # Errors
    /// [`ClientError`] with fixed text.
    pub fn search(
        &self,
        stream: Stream,
        sql: &str,
        w: &Window,
        limit: u32,
    ) -> Result<Value, ClientError> {
        let kind = match stream {
            Stream::Traces => "traces",
            Stream::Metrics => "metrics",
            Stream::Logs => "logs",
        };
        let body = json!({"query": {"sql": sql, "start_time": w.start_us, "end_time": w.end_us, "from": 0, "size": limit}});
        let response = self
            .agent
            .post(&format!(
                "{}/api/{}/_search?type={kind}",
                self.base, self.org
            ))
            .header("Authorization", &self.auth)
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(|_| ClientError::Unreachable)?;
        Self::finish(response)
    }

    /// Run a `PromQL` range query.
    ///
    /// # Errors
    /// [`ClientError`] with fixed text.
    pub fn prom_range(&self, p: &PromRange) -> Result<Value, ClientError> {
        let response = self
            .agent
            .get(&format!(
                "{}/api/{}/prometheus/api/v1/query_range",
                self.base, self.org
            ))
            .header("Authorization", &self.auth)
            .query("query", &p.query)
            .query("start", p.start_s.to_string())
            .query("end", p.end_s.to_string())
            .query("step", p.step_s.to_string())
            .call()
            .map_err(|_| ClientError::Unreachable)?;
        Self::finish(response)
    }

    /// List dashboards.
    ///
    /// # Errors
    /// [`ClientError`] with fixed text.
    pub fn dashboards(&self) -> Result<Value, ClientError> {
        let response = self
            .agent
            .get(&format!("{}/api/{}/dashboards", self.base, self.org))
            .header("Authorization", &self.auth)
            .call()
            .map_err(|_| ClientError::Unreachable)?;
        let full = Self::finish(response)?;
        let rows: Vec<Value> = full["dashboards"].as_array().map_or_else(Vec::new, |list| {
            list.iter()
                .map(|d| {
                    json!({
                        "dashboard_id": d["dashboard_id"],
                        "title": d["title"],
                        "description": d["description"],
                        "folder_name": d["folder_name"],
                    })
                })
                .collect()
        });
        Ok(json!({ "dashboards": rows }))
    }
}

/// Cap `text` at [`MAX_TEXT`] bytes on a character boundary, marking the cut.
#[must_use]
pub fn truncate(mut text: String) -> String {
    if text.len() <= MAX_TEXT {
        return text;
    }
    let mut cut = MAX_TEXT;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text.push_str("\n[truncated]");
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{Window, promql_range, window};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    type Seen = Arc<Mutex<Vec<String>>>;

    /// Serve `replies` (raw HTTP responses) one per connection; record each request head.
    fn fake(replies: Vec<&'static str>) -> (String, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen: Seen = Arc::default();
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for reply in replies {
                let Ok((mut s, _)) = listener.accept() else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let want = text[..head_end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= head_end + 4 + want {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                log.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).to_string());
                let _ = s.write_all(reply.as_bytes());
            }
        });
        (base, seen)
    }

    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"hits\":[1]}";
    const NOW: i64 = 1_800_000_000_000_000;

    fn win() -> Window {
        window(NOW, Some(60), None, None).unwrap()
    }

    mod positive {
        use super::*;

        #[test]
        fn search_posts_to_search_path_with_basic_auth_and_times() {
            let (base, seen) = fake(vec![OK]);
            let c = Client::with(&base, "default", "admin@hatos.local", "pw");
            let v = c.search(Stream::Traces, "SELECT 1", &win(), 7).unwrap();
            assert_eq!(v["hits"][0], 1);
            let req = seen.lock().unwrap()[0].clone();
            assert!(
                req.starts_with("POST /api/default/_search?type=traces HTTP/1.1"),
                "{req}"
            );
            assert!(
                req.to_ascii_lowercase()
                    .contains("authorization: basic ywrtaw5aagf0"),
                "{req}"
            );
            let body: serde_json::Value =
                serde_json::from_str(req.split("\r\n\r\n").nth(1).unwrap()).unwrap();
            assert_eq!(body["query"]["sql"], "SELECT 1");
            assert_eq!(body["query"]["size"], 7);
            assert_eq!(body["query"]["start_time"], NOW - 3_600_000_000);
            assert_eq!(body["query"]["end_time"], NOW);
        }

        #[test]
        fn metrics_search_uses_metrics_type() {
            let (base, seen) = fake(vec![OK]);
            Client::with(&base, "default", "a", "b")
                .search(Stream::Metrics, "SELECT 1", &win(), 1)
                .unwrap();
            assert!(seen.lock().unwrap()[0].starts_with("POST /api/default/_search?type=metrics "));
        }

        #[test]
        fn prom_range_encodes_the_query() {
            let (base, seen) = fake(vec![OK]);
            let p = promql_range("up{kind=\"key\"}", &win(), Some(60)).unwrap();
            Client::with(&base, "default", "a", "b")
                .prom_range(&p)
                .unwrap();
            let line = seen.lock().unwrap()[0].lines().next().unwrap().to_owned();
            assert!(
                line.starts_with("GET /api/default/prometheus/api/v1/query_range?"),
                "{line}"
            );
            assert!(
                line.contains("step=60") && line.contains("query=up%7Bkind%3D%22key%22%7D"),
                "{line}"
            );
        }

        #[test]
        fn only_read_paths_are_used() {
            let (base, seen) = fake(vec![OK, OK, OK]);
            let c = Client::with(&base, "default", "a", "b");
            c.search(Stream::Traces, "SELECT 1", &win(), 1).unwrap();
            c.prom_range(&promql_range("up", &win(), None).unwrap())
                .unwrap();
            c.dashboards().unwrap();
            for req in seen.lock().unwrap().iter() {
                let line = req.lines().next().unwrap();
                assert!(
                    ALLOWED
                        .iter()
                        .any(|(m, p)| line.starts_with(&format!("{m} {p}"))),
                    "{line}"
                );
            }
        }

        #[test]
        fn caps_response_size() {
            let big = truncate("x".repeat(1024 * 1024));
            assert!(big.len() <= MAX_TEXT + 32, "{}", big.len());
            assert!(big.ends_with("[truncated]"));
            assert_eq!(truncate("short".into()), "short");
        }

        #[test]
        fn truncate_respects_char_boundaries() {
            let s = "é".repeat(MAX_TEXT);
            assert!(truncate(s).ends_with("[truncated]"));
        }

        #[test]
        fn reads_credentials_file() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("c.env");
            std::fs::write(
                &path,
                "ZO_ROOT_USER_EMAIL=a@b\nZO_ROOT_USER_PASSWORD=\"pw_1\"\n",
            )
            .unwrap();
            assert_eq!(
                read_credentials(&path).unwrap(),
                ("a@b".to_owned(), "pw_1".to_owned())
            );
        }
    }

    mod negative {
        use super::*;

        #[test]
        fn upstream_rejection_reports_status_only() {
            let (base, _) = fake(vec![
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope",
            ]);
            let e = Client::with(&base, "default", "a", "b")
                .dashboards()
                .unwrap_err();
            assert_eq!(
                e.to_string(),
                "OpenObserve rejected the request (status 401)"
            );
        }

        #[test]
        fn missing_credentials_file_names_the_path_only() {
            let e = read_credentials(std::path::Path::new("/nonexistent/c.env")).unwrap_err();
            assert!(e.to_string().contains("/nonexistent/c.env"));
        }

        #[test]
        fn non_json_body_is_a_bad_response() {
            let (base, _) = fake(vec![
                "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc",
            ]);
            let e = Client::with(&base, "default", "a", "b")
                .dashboards()
                .unwrap_err();
            assert_eq!(e, ClientError::BadResponse);
        }
    }

    mod robustness {
        use super::*;

        #[test]
        fn proxy_env_is_ignored() {
            const TEST: &str = "openobserve::tests::robustness::proxy_env_is_ignored";
            if std::env::var_os("HATOS_PROXY_CHILD").is_some() {
                let c = Client::with("http://127.0.0.1:1", "default", "a", "b");
                assert!(
                    c.agent.config().proxy().is_none(),
                    "proxy environment variables were honoured"
                );
                return;
            }
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env("HATOS_PROXY_CHILD", "1")
                .env("ALL_PROXY", "http://127.0.0.1:9")
                .status()
                .unwrap();
            assert!(status.success());
        }

        #[test]
        fn dashboards_are_projected_to_titles_and_ids() {
            let body: &'static str = "{\"dashboards\":[{\"dashboard_id\":\"d1\",\"title\":\"HATOS latency\",\"description\":\"\",\"folder_name\":\"default\",\"owner\":\"x@y\",\"v8\":{\"tabs\":[1,2,3]},\"hash\":\"h\"}]}";
            let reply: &'static str = Box::leak(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .into_boxed_str(),
            );
            let (base, _) = fake(vec![reply]);
            let v = Client::with(&base, "default", "a", "b")
                .dashboards()
                .unwrap();
            let rows = v["dashboards"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            let mut keys: Vec<&String> = rows[0].as_object().unwrap().keys().collect();
            keys.sort();
            assert_eq!(
                keys,
                ["dashboard_id", "description", "folder_name", "title"]
            );
            assert_eq!(rows[0]["title"], "HATOS latency");
        }

        #[test]
        fn errors_never_contain_credentials() {
            let (base, _) = fake(vec![
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 40\r\nConnection: close\r\n\r\nAuthorization: Basic c2VjcmV0OnBhc3N3b3Jk",
                "HTTP/1.1 200 OK\r\nContent-Length: 500\r\nConnection: close\r\n\r\npartial",
            ]);
            let c = Client::with(&base, "default", "secret", "password");
            for e in [c.dashboards().unwrap_err(), c.dashboards().unwrap_err()] {
                let text = format!("{e} {e:?}");
                assert!(
                    !text.contains("password")
                        && !text.contains("c2VjcmV0")
                        && !text.contains("secret"),
                    "{text}"
                );
            }
        }

        #[test]
        fn upstream_down_is_an_error_not_a_panic() {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", l.local_addr().unwrap());
            drop(l);
            let e = Client::with(&base, "default", "a", "b")
                .dashboards()
                .unwrap_err();
            assert_eq!(e, ClientError::Unreachable);
        }
    }
}
