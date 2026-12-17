//! HATOS userland observability.
//!
//! [`init`] installs a `tracing` subscriber with a journal layer (one line per
//! event on stderr, which the service manager sends to the journal), an
//! OpenTelemetry layer that does nothing unless `hatos.otel=` enables export,
//! and a panic hook. Every journal line carries the standard fields
//! `service`, `commit`, `board`, `kernel`, `run` and `boot_id`.
//!
//! Never put typed text, file names or file contents in events. Wrap such
//! values in [`Private`].

mod error_event;
mod panic_hook;

use std::fmt::{self, Write as _};
use std::io::Write as _;
use std::time::Duration;

use hatos_otel::Telemetry;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;

pub use error_event::{Private, report_error, source_chain};
pub use panic_hook::install_panic_hook;

/// Fields stamped on every journal line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standard {
    /// Service name given to [`init`].
    pub service: &'static str,
    /// Git description of the build.
    pub commit: &'static str,
    /// `hatos.board=` or `unknown`.
    pub board: String,
    /// `hatos.kernel=` or `unknown`.
    pub kernel: String,
    /// `hatos.run=` or `unknown`.
    pub run: String,
    /// `hatos.boot_id=` or the kernel boot id or `unknown`.
    pub boot_id: String,
}

impl Standard {
    /// Build from `/proc/cmdline` text; `boot_fallback` is used without `hatos.boot_id=`.
    #[must_use]
    pub fn from_cmdline(service: &'static str, cmdline: &str, boot_fallback: &str) -> Self {
        let mut standard = Self {
            service,
            commit: hatos_otel::COMMIT,
            board: "unknown".to_owned(),
            kernel: "unknown".to_owned(),
            run: "unknown".to_owned(),
            boot_id: boot_fallback.trim().to_owned(),
        };
        for word in cmdline.split_whitespace() {
            if let Some(v) = word.strip_prefix("hatos.board=") {
                v.clone_into(&mut standard.board);
            } else if let Some(v) = word.strip_prefix("hatos.kernel=") {
                v.clone_into(&mut standard.kernel);
            } else if let Some(v) = word.strip_prefix("hatos.run=") {
                v.clone_into(&mut standard.run);
            } else if let Some(v) = word.strip_prefix("hatos.boot_id=") {
                v.clone_into(&mut standard.boot_id);
            }
        }
        if standard.boot_id.is_empty() {
            "unknown".clone_into(&mut standard.boot_id);
        }
        standard
    }
}

/// Collects event fields as `key=value` text.
struct LineVisitor {
    message: Option<String>,
    fields: String,
}

impl Visit for LineVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_owned());
        } else {
            let _ = write!(self.fields, " {}={value:?}", field.name());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            let _ = write!(self.fields, " {}={value:?}", field.name());
        }
    }
}

/// Writes each event as one line: `LEVEL target: message service=.. key=value`.
pub struct JournalLayer<M> {
    standard: Standard,
    writer: M,
}

impl<M> JournalLayer<M> {
    /// Layer writing to `writer` with `standard` fields on every line.
    pub fn new(standard: Standard, writer: M) -> Self {
        Self { standard, writer }
    }
}

impl<S, M> Layer<S> for JournalLayer<M>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    M: for<'a> MakeWriter<'a> + 'static,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let mut visitor = LineVisitor {
            message: None,
            fields: String::new(),
        };
        event.record(&mut visitor);
        let s = &self.standard;
        let line = format!(
            "{} {}: {} service={:?} commit={:?} board={:?} kernel={:?} run={:?} boot_id={:?}{}\n",
            meta.level(),
            meta.target(),
            visitor.message.unwrap_or_default(),
            s.service,
            s.commit,
            s.board,
            s.kernel,
            s.run,
            s.boot_id,
            visitor.fields,
        );
        // A failed journal write must never fail the program.
        let _ = self.writer.make_writer().write_all(line.as_bytes());
    }
}

/// Counts `error` events into OpenTelemetry when export is enabled.
///
/// Records a sample in histogram `hatos.error` with `kind` `panic` or `error`.
/// Does nothing when telemetry is disabled. `hatos-otel` has no counter API,
/// so the sample is a zero-millisecond histogram entry; its count is the signal.
pub struct OtelLayer {
    enabled: bool,
    record: Box<dyn Fn(&'static str) + Send + Sync>,
}

impl OtelLayer {
    /// Layer reporting through `telemetry`.
    #[must_use]
    pub fn new(telemetry: Telemetry) -> Self {
        let enabled = telemetry.is_enabled();
        Self::with_recorder(enabled, move |kind| {
            telemetry.latency_ms("hatos.error", kind, 0.0);
        })
    }

    /// Layer calling `record(kind)` for each error event when `enabled`.
    #[must_use]
    pub fn with_recorder(
        enabled: bool,
        record: impl Fn(&'static str) + Send + Sync + 'static,
    ) -> Self {
        Self {
            enabled,
            record: Box::new(record),
        }
    }
}

struct KindVisitor(&'static str);

impl Visit for KindVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "kind" && value == "panic" {
            self.0 = "panic";
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn fmt::Debug) {}
}

impl<S: Subscriber> Layer<S> for OtelLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if !self.enabled || *event.metadata().level() != Level::ERROR {
            return;
        }
        let mut kind = KindVisitor("error");
        event.record(&mut kind);
        (self.record)(kind.0);
    }
}

/// Keeps telemetry alive; dropping it flushes the exporters.
pub struct Guard {
    telemetry: Telemetry,
}

impl Guard {
    /// Whether OpenTelemetry export is running.
    #[must_use]
    pub fn telemetry_enabled(&self) -> bool {
        self.telemetry.is_enabled()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.telemetry.shutdown(Duration::from_secs(2));
    }
}

fn build(service: &'static str, cmdline: &str) -> Telemetry {
    Telemetry::init(service, cmdline, None)
}

/// Like [`init`] with an explicit kernel command line and boot id fallback,
/// instead of reading `/proc`. `init` calls this; tests use it directly.
#[must_use]
pub fn init_with(service: &'static str, cmdline: &str, boot_fallback: &str) -> Guard {
    let telemetry = build(service, cmdline);
    let _ = tracing_subscriber::registry()
        .with(JournalLayer::new(
            Standard::from_cmdline(service, cmdline, boot_fallback),
            std::io::stderr,
        ))
        .with(OtelLayer::new(telemetry.clone()))
        .try_init();
    install_panic_hook(service);
    Guard { telemetry }
}

/// Set up journal and OpenTelemetry layers and the panic hook for `service`.
///
/// Reads `/proc/cmdline`. Safe to call when another subscriber is already
/// installed: the existing one is kept. Hold the returned [`Guard`] until the
/// program exits.
#[must_use]
pub fn init(service: &'static str) -> Guard {
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    init_with(service, &cmdline, &boot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Sink {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    fn capture(f: impl FnOnce()) -> String {
        let sink = Sink::default();
        let standard = Standard::from_cmdline(
            "test-svc",
            "hatos.board=pi3 hatos.kernel=rust hatos.run=smoke",
            "boot-1\n",
        );
        let layer = JournalLayer::new(standard, {
            let sink = sink.clone();
            move || sink.clone()
        });
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, f);
        sink.text()
    }

    #[derive(Debug)]
    struct Outer(std::io::Error);
    impl fmt::Display for Outer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("outer failed")
        }
    }
    impl std::error::Error for Outer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    #[test]
    fn panic_hook_emits_event_with_location() {
        install_panic_hook("test-svc");
        let out = capture(|| {
            let result = std::panic::catch_unwind(|| panic!("boom here"));
            assert!(result.is_err());
        });
        assert!(out.contains("kind=\"panic\""), "{out}");
        assert!(out.contains("msg=\"boom here\""), "{out}");
        assert!(out.contains("loc=\"crates/hatos-obs/src/lib.rs:"), "{out}");
        assert!(out.contains("thread="), "{out}");
        assert!(out.contains("backtrace="), "{out}");
        assert!(out.contains("service=\"test-svc\""), "{out}");
        assert!(out.contains("board=\"pi3\""), "{out}");
        assert!(out.contains("boot_id=\"boot-1\""), "{out}");
        assert_eq!(out.lines().count(), 1, "one line per event: {out}");
    }

    #[test]
    fn panic_hook_handles_string_and_opaque_payloads() {
        install_panic_hook("test-svc");
        let out = capture(|| {
            let _ = std::panic::catch_unwind(|| panic!("{}", String::from("owned msg")));
            let _ = std::panic::catch_unwind(|| std::panic::panic_any(7_u32));
        });
        assert!(out.contains("msg=\"owned msg\""), "{out}");
        assert!(out.contains("non-string panic payload"), "{out}");
    }

    #[test]
    fn report_error_includes_source_chain() {
        let err = Outer(std::io::Error::other("disk gone"));
        let out = capture(|| report_error("store", &err));
        assert!(out.starts_with("ERROR "), "{out}");
        assert!(out.contains("source=\"store\""), "{out}");
        assert!(out.contains("outer failed <- disk gone"), "{out}");
        assert!(out.contains("commit="), "{out}");
    }

    #[test]
    fn report_error_never_includes_display_of_paths_marked_private() {
        #[derive(Debug)]
        struct Open {
            path: Private<std::path::PathBuf>,
        }
        impl fmt::Display for Open {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "cannot open {}", self.path)
            }
        }
        impl std::error::Error for Open {}
        let err = Open {
            path: Private("/home/user/secret-notes.txt".into()),
        };
        let out = capture(|| report_error("files", &err));
        assert!(out.contains("cannot open <private>"), "{out}");
        assert!(!out.contains("secret-notes"), "{out}");
        assert_eq!(format!("{:?}", err.path), "<private>");
        assert_eq!(source_chain(&Private(1)), "<private>");
    }

    #[test]
    fn otel_layer_records_error_kinds_only_when_enabled() {
        let run = |enabled: bool| {
            let seen = Arc::new(Mutex::new(Vec::<&'static str>::new()));
            let sink = seen.clone();
            let layer = OtelLayer::with_recorder(enabled, move |k| sink.lock().unwrap().push(k));
            tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
                tracing::error!(kind = "panic", "p");
                tracing::error!(kind = "error", "e");
                tracing::error!("no kind");
                tracing::warn!(kind = "panic", "not an error event");
                tracing::info!("y");
            });
            let guard = seen.lock().unwrap();
            guard.to_vec()
        };
        assert_eq!(run(true), ["panic", "error", "error"]);
        assert_eq!(run(false), Vec::<&str>::new());
    }

    #[test]
    fn otel_layer_new_with_disabled_telemetry_is_quiet() {
        let layer = OtelLayer::new(Telemetry::disabled());
        assert!(!layer.enabled);
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
            tracing::error!(kind = "panic", "x");
        });
    }

    #[test]
    fn disabled_startup_builds_disabled_telemetry() {
        assert!(!build("test-svc", "rdinit=/init").is_enabled());
    }

    #[test]
    fn truncate_marks_cut_text_at_char_boundary() {
        assert_eq!(panic_hook::truncate("short", 10), "short");
        let cut = panic_hook::truncate("aaaa\u{e9}bbbb", 5);
        assert_eq!(cut, "aaaa...truncated");
        assert!(panic_hook::truncate(&"x".repeat(9000), 4096).ends_with("...truncated"));
    }

    #[test]
    fn standard_defaults_and_boot_id_override() {
        let s = Standard::from_cmdline("svc", "hatos.boot_id=abc", "");
        assert_eq!((s.board.as_str(), s.boot_id.as_str()), ("unknown", "abc"));
        let s = Standard::from_cmdline("svc", "", "");
        assert_eq!(s.boot_id, "unknown");
    }

    #[test]
    fn journal_line_has_level_target_and_fields() {
        let out = capture(|| tracing::warn!(count = 3_u32, name = "x", "hello"));
        assert!(out.starts_with("WARN hatos_obs::tests: hello "), "{out}");
        assert!(out.contains("count=3"), "{out}");
        assert!(out.contains("name=\"x\""), "{out}");
    }
}
