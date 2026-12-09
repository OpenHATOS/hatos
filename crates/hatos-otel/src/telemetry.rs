//! Recording API: finished spans and latency histograms.

use crate::Config;
use crate::ids::{Flow, SessionId, root_span_id, session_to_hex, trace_id};
use crate::transport::MtlsClient;
use opentelemetry::metrics::{Histogram, MeterProvider as _};
use opentelemetry::trace::{
    Span as _, SpanContext, SpanId, TraceContextExt as _, TraceFlags, TraceId, TraceState,
    Tracer as _,
};
use opentelemetry::{Context, KeyValue};
use opentelemetry_otlp::{
    MetricExporter, Protocol, SpanExporter, WithExportConfig as _, WithHttpConfig as _,
};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::metrics::{PeriodicReader, Temporality};
use opentelemetry_sdk::trace::{BatchConfigBuilder, BatchSpanProcessor};
use opentelemetry_sdk::trace::{IdGenerator, SdkTracer, SdkTracerProvider};
use std::cell::Cell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Histogram bounds in ms. The SDK defaults (0, 5, 10, 25, 50, 75, 100, ...) cannot tell a 29 ms
/// key from a 40 ms one or resolve a few-millisecond UI frame.
pub(crate) const LATENCY_BOUNDARIES_MS: [f64; 16] = [
    1.0, 2.0, 4.0, 8.0, 12.0, 16.0, 24.0, 33.0, 50.0, 75.0, 100.0, 150.0, 250.0, 500.0, 1000.0,
    5000.0,
];
const MAX_SPAN_NS: u64 = 60_000_000_000;

/// `CLOCK_MONOTONIC` in nanoseconds.
#[must_use]
pub fn monotonic_ns() -> u64 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(ts.tv_sec)
        .unwrap_or(0)
        .saturating_mul(1_000_000_000)
        + u64::try_from(ts.tv_nsec).unwrap_or(0)
}

thread_local! {
    static FORCED: Cell<Option<(TraceId, SpanId)>> = const { Cell::new(None) };
}

/// Lets a root span use the identifiers derived from the session and serial.
#[derive(Debug)]
struct ForcedIds;

impl IdGenerator for ForcedIds {
    fn new_trace_id(&self) -> TraceId {
        FORCED
            .with(Cell::get)
            .map_or_else(|| TraceId::from_bytes(rand_bytes()), |(t, _)| t)
    }
    fn new_span_id(&self) -> SpanId {
        FORCED
            .with(Cell::get)
            .map_or_else(|| SpanId::from_bytes(rand_bytes()), |(_, s)| s)
    }
}

pub(crate) fn rand_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    let _ = rustix::rand::getrandom(&mut out, rustix::rand::GetRandomFlags::empty());
    if out == [0; N] {
        out[N - 1] = 1;
    }
    out
}

struct Inner {
    tracer: SdkTracer,
    tracer_provider: SdkTracerProvider,
    meter_provider: SdkMeterProvider,
    session: SessionId,
    anchor_mono_ns: u64,
    anchor_unix_ns: u128,
    histograms: Mutex<HashMap<&'static str, Histogram<f64>>>,
}

/// Cheap-to-clone handle; every call is a no-op when disabled.
#[derive(Clone, Default)]
pub struct Telemetry(Option<Arc<Inner>>);

fn resource_for(
    service: &'static str,
    app: Option<&str>,
    config: &Config,
    session: &SessionId,
) -> Resource {
    let mut attributes = vec![
        KeyValue::new("host.name", config.instance.clone()),
        KeyValue::new("service.name", service),
        KeyValue::new("service.version", crate::COMMIT),
        KeyValue::new(
            "service.instance.id",
            format!("{}/{}", config.instance, std::process::id()),
        ),
        KeyValue::new("hatos.session.id", session_to_hex(session)),
        KeyValue::new("hatos.run", config.run.as_str()),
        KeyValue::new("hatos.board", config.target.clone()),
        KeyValue::new("hatos.kernel", config.kernel.clone()),
    ];
    if let Some(app) = app {
        attributes.push(KeyValue::new("hatos.app", app.to_owned()));
    }
    Resource::builder_empty()
        .with_attributes(attributes)
        .build()
}

impl Telemetry {
    #[must_use]
    pub fn disabled() -> Self {
        Self(None)
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.0.is_some()
    }

    /// Build from providers; the id generator is replaced so roots use derived ids.
    #[must_use]
    pub fn from_providers(
        tracer: SdkTracerProvider,
        meter: SdkMeterProvider,
        session: SessionId,
    ) -> Self {
        // Providers are built by callers; ids are forced through `ForcedIds` there.
        let anchor_mono_ns = monotonic_ns();
        let anchor_unix_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tracer_handle = opentelemetry::trace::TracerProvider::tracer(&tracer, "hatos-otel");
        Self(Some(Arc::new(Inner {
            tracer: tracer_handle,
            tracer_provider: tracer,
            meter_provider: meter,
            session,
            anchor_mono_ns,
            anchor_unix_ns,
            histograms: Mutex::new(HashMap::new()),
        })))
    }

    /// Id generator that honours derived root identifiers.
    #[must_use]
    pub fn id_generator() -> impl IdGenerator + 'static {
        ForcedIds
    }

    /// Read `/proc/cmdline` and `HATOS_SESSION_ID`, then call [`Telemetry::init`].
    #[must_use]
    pub fn init_from_proc(service: &'static str) -> Self {
        let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
        Self::init(service, &cmdline, crate::ids::session_from_env())
    }

    /// Like [`Telemetry::init_from_proc`], tagging every reading with the app id (`hatos.app`).
    #[must_use]
    pub fn init_from_proc_for_app(service: &'static str, app: &str) -> Self {
        let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
        Self::init_with_tls_dir(
            service,
            Some(app),
            &cmdline,
            crate::ids::session_from_env(),
            Path::new("/etc/hatos/syslog"),
        )
    }

    /// Like [`Telemetry::init_from_proc`] with an explicit session (the compositor makes its own).
    #[must_use]
    pub fn init_from_proc_with_session(service: &'static str, session: SessionId) -> Self {
        let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
        Self::init(service, &cmdline, Some(session))
    }

    /// Enable export when the command line has `hatos.otel=`; otherwise disabled.
    /// Prints one `HATOS otel:` line to stderr when export cannot start.
    #[must_use]
    pub fn init(service: &'static str, cmdline: &str, session: Option<SessionId>) -> Self {
        Self::init_with_tls_dir(
            service,
            None,
            cmdline,
            session,
            Path::new("/etc/hatos/syslog"),
        )
    }

    pub(crate) fn init_with_tls_dir(
        service: &'static str,
        app: Option<&str>,
        cmdline: &str,
        session: Option<SessionId>,
        tls_dir: &Path,
    ) -> Self {
        let (config, warnings) = match Config::from_cmdline(cmdline) {
            Ok(Some(found)) => found,
            Ok(None) => return Self::disabled(),
            Err(error) => {
                eprintln!("HATOS otel: disabled: {error}");
                return Self::disabled();
            }
        };
        for warning in warnings {
            eprintln!("HATOS otel: {warning}");
        }
        match Self::build(
            service,
            app,
            &config,
            session.unwrap_or_else(rand_bytes),
            tls_dir,
        ) {
            Ok(telemetry) => telemetry,
            Err(error) => {
                eprintln!("HATOS otel: disabled: {error}");
                Self::disabled()
            }
        }
    }

    fn build(
        service: &'static str,
        app: Option<&str>,
        config: &Config,
        session: SessionId,
        tls_dir: &Path,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        match &config.endpoint {
            crate::Endpoint::Gateway(address) => Self::build_with_client(
                service,
                app,
                config,
                session,
                MtlsClient::new(tls_dir)?,
                &format!("https://{address}"),
            ),
            crate::Endpoint::Https(_) => Self::build_with_client(
                service,
                app,
                config,
                session,
                crate::local::LocalClient(crate::LOCAL_RECEIVER.into()),
                "http://localhost",
            ),
        }
    }

    fn build_with_client(
        service: &'static str,
        app: Option<&str>,
        config: &Config,
        session: SessionId,
        client: impl opentelemetry_http::HttpClient + Clone + 'static,
        base: &str,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let endpoint = |signal: &str| format!("{}/v1/{signal}", base.trim_end_matches('/'));
        let span_exporter = SpanExporter::builder()
            .with_http()
            .with_http_client(client.clone())
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint(endpoint("traces"))
            .with_timeout(Duration::from_secs(5))
            .build()?;
        let metric_exporter = MetricExporter::builder()
            .with_http()
            .with_http_client(client)
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint(endpoint("metrics"))
            .with_timeout(Duration::from_secs(5))
            .with_temporality(Temporality::Delta)
            .build()?;
        let resource = resource_for(service, app, config, &session);
        let batch = BatchConfigBuilder::default()
            .with_max_queue_size(512)
            .with_max_export_batch_size(128)
            .with_scheduled_delay(Duration::from_secs(5))
            .build();
        let tracer = SdkTracerProvider::builder()
            .with_id_generator(Self::id_generator())
            .with_resource(resource.clone())
            .with_span_processor(
                BatchSpanProcessor::builder(span_exporter)
                    .with_batch_config(batch)
                    .build(),
            )
            .build();
        let meter = SdkMeterProvider::builder()
            .with_resource(resource)
            .with_reader(
                PeriodicReader::builder(metric_exporter)
                    .with_interval(Duration::from_secs(10))
                    .build(),
            )
            .build();
        Ok(Self::from_providers(tracer, meter, session))
    }

    fn wall(inner: &Inner, ns: u64) -> SystemTime {
        let unix = if ns < inner.anchor_mono_ns {
            inner
                .anchor_unix_ns
                .saturating_sub(u128::from(inner.anchor_mono_ns - ns))
        } else {
            inner.anchor_unix_ns + u128::from(ns - inner.anchor_mono_ns)
        };
        UNIX_EPOCH + Duration::from_nanos(u64::try_from(unix).unwrap_or(u64::MAX))
    }

    /// Record a finished span. `root` spans take the derived id; others are its children.
    #[allow(clippy::too_many_arguments)]
    pub fn span(
        &self,
        name: &'static str,
        flow: Flow,
        serial: u32,
        root: bool,
        start_ns: u64,
        end_ns: u64,
        attrs: &[(&'static str, i64)],
    ) {
        let Some(inner) = &self.0 else { return };
        if end_ns < start_ns || end_ns - start_ns > MAX_SPAN_NS {
            return;
        }
        let trace = trace_id(&inner.session, flow, serial);
        let root_id = root_span_id(&inner.session, flow, serial);
        let builder = inner
            .tracer
            .span_builder(name)
            .with_start_time(Self::wall(inner, start_ns))
            .with_attributes(attrs.iter().map(|&(k, v)| KeyValue::new(k, v)));
        let mut span = if root {
            FORCED.with(|f| f.set(Some((trace, root_id))));
            let span = inner.tracer.build_with_context(builder, &Context::new());
            FORCED.with(|f| f.set(None));
            span
        } else {
            let parent = SpanContext::new(
                trace,
                root_id,
                TraceFlags::SAMPLED,
                true,
                TraceState::default(),
            );
            inner
                .tracer
                .build_with_context(builder, &Context::new().with_remote_span_context(parent))
        };
        span.end_with_timestamp(Self::wall(inner, end_ns));
    }

    /// Record a latency in milliseconds into histogram `name`, attribute `kind`.
    pub fn latency_ms(&self, name: &'static str, kind: &'static str, value: f64) {
        let Some(inner) = &self.0 else { return };
        if !value.is_finite() || value < 0.0 {
            return;
        }
        let Ok(mut map) = inner.histograms.lock() else {
            return;
        };
        let histogram = map.entry(name).or_insert_with(|| {
            inner
                .meter_provider
                .meter("hatos-otel")
                .f64_histogram(name)
                .with_unit("ms")
                .with_boundaries(LATENCY_BOUNDARIES_MS.to_vec())
                .build()
        });
        histogram.record(value, &[KeyValue::new("kind", kind)]);
    }

    /// Flush and stop exporters, waiting at most `timeout`.
    pub fn shutdown(&self, timeout: Duration) {
        if let Some(inner) = &self.0 {
            let _ = inner.tracer_provider.shutdown_with_timeout(timeout);
            let _ = inner.meter_provider.shutdown_with_timeout(timeout);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};

    fn recording() -> (Telemetry, InMemorySpanExporter) {
        let exporter = InMemorySpanExporter::default();
        let tracer = SdkTracerProvider::builder()
            .with_id_generator(Telemetry::id_generator())
            .with_simple_exporter(exporter.clone())
            .build();
        let meter = opentelemetry_sdk::metrics::SdkMeterProvider::builder().build();
        (
            Telemetry::from_providers(tracer, meter, [3u8; 16]),
            exporter,
        )
    }

    #[test]
    fn disabled_is_noop() {
        let t = Telemetry::disabled();
        assert!(!t.is_enabled());
        t.span("x", Flow::Key, 1, true, 10, 20, &[]);
        t.latency_ms("x", "key", 1.0);
    }

    #[test]
    fn latency_histogram_resolves_frame_scale_values() {
        use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData};
        use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader};
        let exporter = InMemoryMetricExporter::default();
        let meter = SdkMeterProvider::builder()
            .with_reader(PeriodicReader::builder(exporter.clone()).build())
            .build();
        let tracer = SdkTracerProvider::builder().build();
        let t = Telemetry::from_providers(tracer, meter.clone(), [3u8; 16]);
        t.latency_ms("hatos.input.latency", "key", 29.0);
        meter.force_flush().unwrap();
        let finished = exporter.get_finished_metrics().unwrap();
        let metric = finished
            .iter()
            .flat_map(opentelemetry_sdk::metrics::data::ResourceMetrics::scope_metrics)
            .flat_map(opentelemetry_sdk::metrics::data::ScopeMetrics::metrics)
            .next()
            .unwrap();
        let AggregatedMetrics::F64(MetricData::Histogram(h)) = metric.data() else {
            panic!("not an f64 histogram")
        };
        let bounds: Vec<f64> = h.data_points().next().unwrap().bounds().collect();
        assert_eq!(bounds, LATENCY_BOUNDARIES_MS.to_vec());
        let below = bounds.iter().filter(|b| **b < 50.0 && **b >= 16.0).count();
        assert!(
            below >= 3,
            "need several bounds between 16 and 50 ms: {bounds:?}"
        );
    }

    #[test]
    fn rejects_bad_durations() {
        let (t, exporter) = recording();
        let now = monotonic_ns();
        t.span("backwards", Flow::Key, 9, true, now, now - 1, &[]);
        t.span("long", Flow::Key, 9, true, now, now + 61_000_000_000, &[]);
        assert_eq!(exporter.get_finished_spans().unwrap().len(), 0);
        t.span("ok", Flow::Key, 9, true, now, now + 5_000_000, &[("n", 4)]);
        let spans = exporter.get_finished_spans().unwrap();
        assert_eq!(spans.len(), 1);
        assert_eq!(
            spans[0].span_context.trace_id(),
            trace_id(&[3u8; 16], Flow::Key, 9)
        );
        assert_eq!(
            spans[0].span_context.span_id(),
            root_span_id(&[3u8; 16], Flow::Key, 9)
        );
        assert_eq!(spans[0].attributes.len(), 1);
    }

    #[test]
    fn child_shares_trace_and_points_at_root() {
        let (t, exporter) = recording();
        let now = monotonic_ns();
        t.span("child", Flow::Switch, 2, false, now, now + 1_000, &[]);
        t.span("root", Flow::Switch, 2, true, now, now + 2_000, &[]);
        let spans = exporter.get_finished_spans().unwrap();
        let root = root_span_id(&[3u8; 16], Flow::Switch, 2);
        assert_eq!(spans[0].parent_span_id, root);
        assert_eq!(
            spans[0].span_context.trace_id(),
            spans[1].span_context.trace_id()
        );
        assert_ne!(spans[0].span_context.span_id(), root);
    }
}

#[cfg(test)]
mod init_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn missing_tls_dir_disables() {
        let t = Telemetry::init_with_tls_dir(
            "svc",
            None,
            "hatos.otel=127.0.0.1:4318 hatos.instance=t",
            Some([1u8; 16]),
            std::path::Path::new("/nonexistent/hatos-otel-test"),
        );
        assert!(!t.is_enabled());
    }

    #[test]
    fn resource_carries_instance_session_and_app() {
        let (config, _) = Config::from_cmdline(
            "hatos.otel=1.2.3.4:4318 hatos.instance=pi3-uart0 hatos.board=pi3 hatos.run=bench",
        )
        .unwrap()
        .unwrap();
        let resource = resource_for("hatos-ui", Some("notes"), &config, &[0xab; 16]);
        let get = |k: &'static str| {
            resource
                .get(&opentelemetry::Key::from_static_str(k))
                .map(|v| v.to_string())
        };
        assert_eq!(get("host.name").as_deref(), Some("pi3-uart0"));
        assert_eq!(get("service.name").as_deref(), Some("hatos-ui"));
        assert_eq!(get("hatos.app").as_deref(), Some("notes"));
        assert_eq!(get("hatos.board").as_deref(), Some("pi3"));
        assert_eq!(get("hatos.run").as_deref(), Some("bench"));
        assert_eq!(
            get("hatos.session.id").as_deref(),
            Some("abababababababababababababababab")
        );
        let without = resource_for("hatos-compositor", None, &config, &[0; 16]);
        assert!(
            without
                .get(&opentelemetry::Key::from_static_str("hatos.app"))
                .is_none()
        );
    }

    #[test]
    fn absent_option_disables_init() {
        let dir = tempfile::tempdir().unwrap();
        let t = Telemetry::init_with_tls_dir("svc", None, "rdinit=/init", None, dir.path());
        assert!(!t.is_enabled());
    }

    #[test]
    fn export_to_closed_port_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        crate::transport::test_support::write_tls_dir(dir.path(), "test CA");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let t = Telemetry::init_with_tls_dir(
            "svc",
            None,
            &format!("hatos.otel=127.0.0.1:{port} hatos.instance=t"),
            Some([1u8; 16]),
            dir.path(),
        );
        assert!(t.is_enabled());
        // Wall-clock limits are loose because debug builds run under a loaded `just check`:
        // a blocking export would cost seconds (2 s connect timeout), not milliseconds.
        let now = monotonic_ns();
        let all = Instant::now();
        let mut slowest = Duration::ZERO;
        for i in 0..10_000u32 {
            let start = Instant::now();
            t.span("x", Flow::Key, i, true, now, now + 1_000_000, &[]);
            t.latency_ms("h", "key", 1.0);
            slowest = slowest.max(start.elapsed());
        }
        assert!(
            all.elapsed() < Duration::from_secs(5),
            "10000 calls took {:?}",
            all.elapsed()
        );
        assert!(
            slowest < Duration::from_millis(250),
            "slowest call took {slowest:?}"
        );
        let start = Instant::now();
        t.shutdown(Duration::from_secs(5));
        assert!(start.elapsed() < Duration::from_secs(7));
    }
}
