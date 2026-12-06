//! Argument validation and query construction. Pure: no I/O.
//!
//! Every value is validated against a closed character set before it is placed in a query,
//! so nothing needs escaping and a quote can never reach the SQL or `PromQL` text.

use std::fmt;

const MAX_WINDOW_MIN: u32 = 7 * 24 * 60;
const MAX_POINTS: i64 = 11_000;
const MAX_PROMQL: usize = 512;
const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;
const US_PER_MIN: i64 = 60_000_000;
const US_PER_S: i64 = 1_000_000;

/// A rejected tool argument. The message names the argument and never echoes its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgError {
    Instance,
    TraceId,
    Operation,
    Service,
    Limit,
    Window,
    Duration,
    Promql,
    Step,
    Host,
    Unit,
    Text,
}

impl fmt::Display for ArgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Instance => "invalid instance: use 1-32 of a-z, 0-9, '-'",
            Self::TraceId => "invalid trace_id: use 32 lowercase hex digits",
            Self::Operation => "invalid operation: use 1-64 of A-Z, a-z, 0-9, '.', '_', '-'",
            Self::Service => "invalid service: use 1-64 of A-Z, a-z, 0-9, '.', '_', '-'",
            Self::Limit => "invalid limit: use 1 to 200",
            Self::Window => "invalid time window: 1 minute to 7 days, start before end",
            Self::Duration => "invalid min_duration_ms: use a finite number of 0 or more",
            Self::Promql => "invalid promql: 1-512 characters from a restricted set",
            Self::Step => "invalid step_seconds: 1 to 3600 and at most 11000 points",
            Self::Host => "invalid host: use hatos- followed by 32 lowercase hex digits",
            Self::Unit => "invalid unit: use 1-64 of A-Z, a-z, 0-9, '.', '_', '-', '@', ':'",
            Self::Text => {
                "invalid text: use 1-64 of A-Z, a-z, 0-9, space, '.', '_', '-', ':', '/', '@', '='"
            }
        })
    }
}

impl std::error::Error for ArgError {}

fn all_bytes(s: &str, min: usize, max: usize, ok: impl Fn(u8) -> bool) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(ok)
}

/// An instance (`host.name`) such as `qemu-2222` or `pi3-uart0`.
///
/// # Errors
/// [`ArgError::Instance`] unless 1-32 of `a-z0-9-`.
pub fn instance(s: &str) -> Result<&str, ArgError> {
    all_bytes(s, 1, 32, |b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
    })
    .then_some(s)
    .ok_or(ArgError::Instance)
}

/// A 32-digit lowercase hexadecimal trace id.
///
/// # Errors
/// [`ArgError::TraceId`] otherwise.
pub fn trace_id(s: &str) -> Result<&str, ArgError> {
    all_bytes(s, 32, 32, |b| {
        b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
    })
    .then_some(s)
    .ok_or(ArgError::TraceId)
}

fn name_ok(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

/// A span operation name such as `input.key`.
///
/// # Errors
/// [`ArgError::Operation`] otherwise.
pub fn operation(s: &str) -> Result<&str, ArgError> {
    all_bytes(s, 1, 64, name_ok)
        .then_some(s)
        .ok_or(ArgError::Operation)
}

/// A service name.
///
/// # Errors
/// [`ArgError::Service`] otherwise.
pub fn service(s: &str) -> Result<&str, ArgError> {
    all_bytes(s, 1, 64, name_ok)
        .then_some(s)
        .ok_or(ArgError::Service)
}

/// Row limit, 1 to 200, default 50.
///
/// # Errors
/// [`ArgError::Limit`] when outside 1..=200.
pub fn limit(n: Option<u32>) -> Result<u32, ArgError> {
    match n {
        None => Ok(DEFAULT_LIMIT),
        Some(n) if (1..=MAX_LIMIT).contains(&n) => Ok(n),
        Some(_) => Err(ArgError::Limit),
    }
}

/// A search window in microseconds since the epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start_us: i64,
    pub end_us: i64,
}

/// Resolve a window: explicit `start_us`/`end_us`, else the last `last_minutes` (default 60).
///
/// # Errors
/// [`ArgError::Window`] when empty, inverted or longer than 7 days.
pub fn window(
    now_us: i64,
    last_minutes: Option<u32>,
    start_us: Option<i64>,
    end_us: Option<i64>,
) -> Result<Window, ArgError> {
    let w = match (start_us, end_us) {
        (None, None) => {
            let minutes = last_minutes.unwrap_or(60);
            if !(1..=MAX_WINDOW_MIN).contains(&minutes) {
                return Err(ArgError::Window);
            }
            Window {
                start_us: now_us - i64::from(minutes) * US_PER_MIN,
                end_us: now_us,
            }
        }
        (start, end) => Window {
            start_us: start.unwrap_or(now_us - 60 * US_PER_MIN),
            end_us: end.unwrap_or(now_us),
        },
    };
    let span = w.end_us.checked_sub(w.start_us).ok_or(ArgError::Window)?;
    if span <= 0 || span > i64::from(MAX_WINDOW_MIN) * US_PER_MIN {
        return Err(ArgError::Window);
    }
    Ok(w)
}

/// Optional filters for a span search. Construct through [`TraceFilter::new`].
#[derive(Clone, Debug, PartialEq)]
pub struct TraceFilter {
    instance: Option<String>,
    operation: Option<String>,
    service: Option<String>,
    min_duration_us: Option<i64>,
}

impl TraceFilter {
    /// Validate every filter.
    ///
    /// # Errors
    /// The [`ArgError`] of the first invalid filter.
    pub fn new(
        instance_name: Option<&str>,
        operation_name: Option<&str>,
        service_name: Option<&str>,
        min_duration_ms: Option<f64>,
    ) -> Result<Self, ArgError> {
        let floor_us = match min_duration_ms {
            None => None,
            Some(ms) if ms.is_finite() && (0.0..=3_600_000.0).contains(&ms) =>
            {
                #[expect(clippy::cast_possible_truncation, reason = "bounded to one hour above")]
                Some((ms * 1000.0).round() as i64)
            }
            Some(_) => return Err(ArgError::Duration),
        };
        Ok(Self {
            instance: instance_name
                .map(|s| instance(s).map(str::to_owned))
                .transpose()?,
            operation: operation_name
                .map(|s| operation(s).map(str::to_owned))
                .transpose()?,
            service: service_name
                .map(|s| service(s).map(str::to_owned))
                .transpose()?,
            min_duration_us: floor_us,
        })
    }
}

/// Optional filters for a log search. Construct through [`LogFilter::new`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogFilter {
    host: Option<String>,
    unit: Option<String>,
    text: Option<String>,
}

impl LogFilter {
    /// Validate every filter. `host` is the guest's per-boot name (`hatos-` and 32 hex digits),
    /// `unit` a service unit, `text` words for full-text match on the message.
    ///
    /// # Errors
    /// The [`ArgError`] of the first invalid filter.
    pub fn new(
        host: Option<&str>,
        unit: Option<&str>,
        text: Option<&str>,
    ) -> Result<Self, ArgError> {
        let host = host
            .map(|h| {
                h.strip_prefix("hatos-")
                    .and_then(|id| trace_id(id).ok())
                    .map(|_| h.to_owned())
                    .ok_or(ArgError::Host)
            })
            .transpose()?;
        let unit = unit
            .map(|u| {
                all_bytes(u, 1, 64, |b| name_ok(b) || matches!(b, b'@' | b':'))
                    .then(|| u.to_owned())
                    .ok_or(ArgError::Unit)
            })
            .transpose()?;
        let text = text
            .map(|t| {
                all_bytes(t, 1, 64, |b| {
                    name_ok(b) || matches!(b, b' ' | b':' | b'/' | b'@' | b'=')
                })
                .then(|| t.to_owned())
                .ok_or(ArgError::Text)
            })
            .transpose()?;
        Ok(Self { host, unit, text })
    }
}

/// SQL for a log search over the `hatos_logs` stream, newest first. The row limit is the
/// search call's `size`.
#[must_use]
pub fn search_logs_sql(f: &LogFilter) -> String {
    let mut clauses = Vec::new();
    if let Some(v) = &f.host {
        clauses.push(format!("host_name = '{v}'"));
    }
    if let Some(v) = &f.unit {
        clauses.push(format!("unit = '{v}'"));
    }
    if let Some(v) = &f.text {
        clauses.push(format!("match_all('{v}')"));
    }
    let filter = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    format!(
        "SELECT _timestamp, host_name, unit, pid, kind, message FROM \"hatos_logs\"{filter} ORDER BY _timestamp DESC"
    )
}

const SPAN_COLUMNS: &str = "trace_id, span_id, operation_name, service_host_name, service_service_version, start_time, duration";

/// SQL for a span search, newest first. The row limit is passed to the search call as `size`.
#[must_use]
pub fn search_traces_sql(f: &TraceFilter) -> String {
    let mut clauses = Vec::new();
    if let Some(v) = &f.instance {
        clauses.push(format!("service_host_name = '{v}'"));
    }
    if let Some(v) = &f.operation {
        clauses.push(format!("operation_name = '{v}'"));
    }
    if let Some(v) = &f.service {
        clauses.push(format!("service_service_name = '{v}'"));
    }
    if let Some(us) = f.min_duration_us {
        clauses.push(format!("duration >= {us}"));
    }
    let filter = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    format!("SELECT {SPAN_COLUMNS} FROM \"default\"{filter} ORDER BY start_time DESC")
}

/// SQL for every span of one trace, in start order.
///
/// # Errors
/// [`ArgError::TraceId`] for a malformed id.
pub fn get_trace_sql(id: &str) -> Result<String, ArgError> {
    let id = trace_id(id)?;
    Ok(format!(
        "SELECT {SPAN_COLUMNS} FROM \"default\" WHERE trace_id = '{id}' ORDER BY start_time ASC"
    ))
}

/// SQL listing every reporting instance with its last span time and commit.
#[must_use]
pub fn list_instances_sql() -> String {
    "SELECT service_host_name, service_service_version, max(start_time) AS last_seen, count(*) AS spans FROM \"default\" GROUP BY service_host_name, service_service_version ORDER BY last_seen DESC".to_owned()
}

/// SQL for p50/p95 span duration (microseconds) by operation, instance and commit.
///
/// # Errors
/// [`ArgError::Instance`] for a malformed instance.
pub fn latency_summary_sql(instance_name: Option<&str>) -> Result<String, ArgError> {
    let filter = match instance_name {
        Some(i) => format!(" WHERE service_host_name = '{}'", instance(i)?),
        None => String::new(),
    };
    Ok(format!(
        "SELECT operation_name, service_host_name, service_service_version, count(*) AS n, approx_percentile_cont(duration, 0.5) AS p50_us, approx_percentile_cont(duration, 0.95) AS p95_us FROM \"default\"{filter} GROUP BY operation_name, service_host_name, service_service_version ORDER BY operation_name, service_host_name"
    ))
}

/// A validated `PromQL` range query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromRange {
    pub query: String,
    pub start_s: i64,
    pub end_s: i64,
    pub step_s: u32,
}

/// Validate a `PromQL` range query; the default step gives about 240 points.
///
/// # Errors
/// [`ArgError::Promql`] for text outside the allowed set, [`ArgError::Step`] for a step that is
/// out of range or yields more than 11 000 points.
pub fn promql_range(query: &str, w: &Window, step_s: Option<u32>) -> Result<PromRange, ArgError> {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b" _:{}()[]=\",.~!<>+*/-".contains(&b);
    if !all_bytes(query, 1, MAX_PROMQL, allowed) {
        return Err(ArgError::Promql);
    }
    let span_s = (w.end_us - w.start_us) / US_PER_S;
    let step_s = match step_s {
        Some(s) if (1..=3600).contains(&s) => s,
        Some(_) => return Err(ArgError::Step),
        None => u32::try_from((span_s / 240).clamp(15, 3600)).map_err(|_| ArgError::Step)?,
    };
    if span_s / i64::from(step_s) > MAX_POINTS {
        return Err(ArgError::Step);
    }
    Ok(PromRange {
        query: query.to_owned(),
        start_s: w.start_us / US_PER_S,
        end_s: w.end_us / US_PER_S,
        step_s,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000_000;
    const MIN: i64 = 60_000_000;

    mod logs {
        use super::*;

        const HOST: &str = "hatos-00112233445566778899aabbccddeeff";

        #[test]
        fn no_filters_selects_newest_first_from_the_logs_stream() {
            let sql = search_logs_sql(&LogFilter::new(None, None, None).unwrap());
            assert_eq!(
                sql,
                "SELECT _timestamp, host_name, unit, pid, kind, message FROM \"hatos_logs\" ORDER BY _timestamp DESC"
            );
        }

        #[test]
        fn filters_are_anded() {
            let f =
                LogFilter::new(Some(HOST), Some("sshd.service"), Some("Failed to start")).unwrap();
            let sql = search_logs_sql(&f);
            assert!(sql.contains(&format!("host_name = '{HOST}'")), "{sql}");
            assert!(sql.contains("unit = 'sshd.service'"), "{sql}");
            assert!(sql.contains("match_all('Failed to start')"), "{sql}");
            assert_eq!(sql.matches(" AND ").count(), 2);
        }

        #[test]
        fn rejects_bad_host_unit_and_text_without_echo() {
            for host in [
                "",
                "qemu-2222",
                "hatos-ABC",
                "hatos-00112233445566778899aabbccddeeff0",
                "x' OR '1'='1",
            ] {
                assert_eq!(
                    LogFilter::new(Some(host), None, None),
                    Err(ArgError::Host),
                    "{host}"
                );
            }
            for unit in ["", "a'b", "a b", "a;b", &"u".repeat(65)] {
                assert_eq!(
                    LogFilter::new(None, Some(unit), None),
                    Err(ArgError::Unit),
                    "{unit}"
                );
            }
            for text in ["", "a'b", "a\"b", "a\\b", "a%b", "a\nb", &"t".repeat(65)] {
                assert_eq!(
                    LogFilter::new(None, None, Some(text)),
                    Err(ArgError::Text),
                    "{text}"
                );
            }
            for e in [ArgError::Host, ArgError::Unit, ArgError::Text] {
                let m = e.to_string();
                assert!(m.starts_with("invalid "), "{m}");
            }
        }
    }

    mod positive {
        use super::*;

        #[test]
        fn window_defaults_to_last_hour() {
            let w = window(NOW, None, None, None).unwrap();
            assert_eq!((w.start_us, w.end_us), (NOW - 60 * MIN, NOW));
        }

        #[test]
        fn instance_accepts_qemu_2222_and_pi3_uart0() {
            assert_eq!(instance("qemu-2222").unwrap(), "qemu-2222");
            assert_eq!(instance("pi3-uart0").unwrap(), "pi3-uart0");
        }

        #[test]
        fn search_traces_sql_filters_by_service_host_name() {
            let f = TraceFilter::new(Some("qemu-2222"), Some("input.key"), None, None).unwrap();
            assert_eq!(
                search_traces_sql(&f),
                "SELECT trace_id, span_id, operation_name, service_host_name, service_service_version, start_time, duration FROM \"default\" WHERE service_host_name = 'qemu-2222' AND operation_name = 'input.key' ORDER BY start_time DESC"
            );
        }

        #[test]
        fn search_traces_sql_without_filters_has_no_where() {
            let f = TraceFilter::new(None, None, None, None).unwrap();
            assert!(!search_traces_sql(&f).contains("WHERE"));
        }

        #[test]
        fn min_duration_converts_ms_to_us() {
            let f = TraceFilter::new(None, None, None, Some(25.5)).unwrap();
            assert!(search_traces_sql(&f).contains("duration >= 25500"));
        }

        #[test]
        fn get_trace_sql_selects_one_trace() {
            let id = "0123456789abcdef0123456789abcdef";
            assert!(
                get_trace_sql(id)
                    .unwrap()
                    .contains(&format!("trace_id = '{id}'"))
            );
        }

        #[test]
        fn latency_summary_sql_groups_by_operation_instance_commit() {
            let sql = latency_summary_sql(Some("qemu-2222")).unwrap();
            assert!(
                sql.contains("approx_percentile_cont(duration, 0.5)"),
                "{sql}"
            );
            assert!(
                sql.contains("approx_percentile_cont(duration, 0.95)"),
                "{sql}"
            );
            assert!(
                sql.contains("GROUP BY operation_name, service_host_name, service_service_version"),
                "{sql}"
            );
            assert!(sql.contains("service_host_name = 'qemu-2222'"), "{sql}");
        }

        #[test]
        fn list_instances_sql_reports_last_seen_and_commit() {
            let sql = list_instances_sql();
            assert!(
                sql.contains("max(start_time)") && sql.contains("service_host_name"),
                "{sql}"
            );
        }

        #[test]
        fn promql_range_accepts_a_histogram_quantile() {
            let w = window(NOW, Some(60), None, None).unwrap();
            let p = promql_range(
                "histogram_quantile(0.95, sum(increase(hatos_input_latency_bucket{kind=\"key\"}[5m])) by (le))",
                &w,
                Some(60),
            )
            .unwrap();
            assert_eq!(p.step_s, 60);
        }
    }

    mod negative {
        use super::*;

        #[test]
        fn window_rejects_over_seven_days_and_inverted() {
            assert!(window(NOW, Some(7 * 24 * 60 + 1), None, None).is_err());
            assert!(window(NOW, None, Some(NOW), Some(NOW - 1)).is_err());
            assert!(window(NOW, None, Some(NOW - 8 * 24 * 60 * MIN), Some(NOW)).is_err());
            assert!(window(NOW, Some(0), None, None).is_err());
        }

        #[test]
        fn limit_bounds_0_1_200_201() {
            assert!(limit(Some(0)).is_err());
            assert_eq!(limit(Some(1)).unwrap(), 1);
            assert_eq!(limit(Some(200)).unwrap(), 200);
            assert!(limit(Some(201)).is_err());
            assert_eq!(limit(None).unwrap(), 50);
        }

        #[test]
        fn trace_id_must_be_32_lowercase_hex() {
            assert!(trace_id("0123456789ABCDEF0123456789ABCDEF").is_err());
            assert!(trace_id("0123").is_err());
        }

        #[test]
        fn min_duration_must_be_finite_and_non_negative() {
            for bad in [f64::NAN, f64::INFINITY, -1.0] {
                assert!(TraceFilter::new(None, None, None, Some(bad)).is_err());
            }
        }

        #[test]
        fn promql_rejects_newline_and_overlong() {
            let w = window(NOW, None, None, None).unwrap();
            assert!(promql_range("up\nup", &w, None).is_err());
            assert!(promql_range(&"a".repeat(513), &w, None).is_err());
            assert!(promql_range("", &w, None).is_err());
        }

        #[test]
        fn error_messages_do_not_echo_values() {
            let e = instance("evil'value").unwrap_err().to_string();
            assert!(!e.contains("evil"), "{e}");
        }
    }

    mod robustness {
        use super::*;

        #[test]
        fn rejects_injection_attempts() {
            for bad in [
                "qemu'--",
                "a\" or \"1\"=\"1",
                "x;drop",
                "a\nb",
                "a\\",
                "\u{ff41}",
                "",
                "a b",
                "'",
            ] {
                assert!(instance(bad).is_err(), "instance {bad:?}");
                assert!(operation(bad).is_err(), "operation {bad:?}");
                assert!(service(bad).is_err(), "service {bad:?}");
                assert!(trace_id(bad).is_err(), "trace {bad:?}");
                assert!(TraceFilter::new(Some(bad), None, None, None).is_err());
                assert!(get_trace_sql(bad).is_err());
                assert!(latency_summary_sql(Some(bad)).is_err());
            }
        }

        #[test]
        fn instance_rejects_uppercase_and_overlong() {
            assert!(instance("Qemu").is_err());
            assert!(instance(&"a".repeat(33)).is_err());
        }

        #[test]
        fn promql_caps_points() {
            let w = window(NOW, Some(7 * 24 * 60), None, None).unwrap();
            assert!(promql_range("up", &w, Some(1)).is_err());
            assert!(promql_range("up", &w, Some(0)).is_err());
            assert!(promql_range("up", &w, Some(3601)).is_err());
            assert!(promql_range("up", &w, Some(60)).is_ok());
        }

        #[test]
        fn promql_rejects_unusual_characters() {
            let w = window(NOW, None, None, None).unwrap();
            for bad in ["up;", "up`", "up\\", "up'x'", "up\t"] {
                assert!(promql_range(bad, &w, None).is_err(), "{bad:?}");
            }
        }
    }
}
