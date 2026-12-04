//! Recording API: finished spans and latency histograms.

use crate::ids::{Flow, SessionId, root_span_id, trace_id};
use opentelemetry::metrics::{Histogram, MeterProvider as _};
use opentelemetry::trace::{
    Span as _, SpanContext, SpanId, TraceContextExt as _, TraceFlags, TraceId, TraceState,
    Tracer as _,
};
use opentelemetry::{Context, KeyValue};
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::trace::{IdGenerator, SdkTracer, SdkTracerProvider};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

fn rand_bytes<const N: usize>() -> [u8; N] {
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
