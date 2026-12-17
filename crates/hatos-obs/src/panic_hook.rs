//! Panic hook that records panics as `error` events.

use std::backtrace::Backtrace;
use std::io::Write as _;
use std::panic::{self, PanicHookInfo};
use std::sync::Once;

static INSTALLED: Once = Once::new();

fn payload_message(info: &PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Longest backtrace kept in an event.
const MAX_BACKTRACE: usize = 4096;

/// Cut `text` to at most `max` bytes on a char boundary, adding `...truncated`.
pub(crate) fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...truncated", &text[..end])
}

/// Emit the `panic` event for `info`.
fn record(service: &'static str, info: &PanicHookInfo<'_>) {
    let msg = payload_message(info);
    let loc = info
        .location()
        .map_or_else(|| "unknown".to_owned(), ToString::to_string);
    let thread = std::thread::current();
    let backtrace = truncate(&Backtrace::force_capture().to_string(), MAX_BACKTRACE);
    tracing::error!(
        kind = "panic",
        panic_service = service,
        msg = msg.as_str(),
        loc = loc.as_str(),
        thread = thread.name().unwrap_or("unnamed"),
        backtrace = backtrace.as_str(),
        "panic"
    );
}

/// Record every panic as an `error` event of kind `panic`, then run the
/// previous hook. Only the first call in a process installs the hook.
pub fn install_panic_hook(service: &'static str) {
    INSTALLED.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            // Minimal line first, with no allocation and ignoring errors, so a
            // failure while building the event still leaves a trace. A panic
            // inside `record` cannot be caught here: Rust aborts the process
            // on a panic raised while a panic hook runs, and the previous hook
            // is then skipped.
            let _ = writeln!(std::io::stderr(), "HATOS panic in {service}");
            record(service, info);
            previous(info);
        }));
    });
}
