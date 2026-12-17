//! Panic hook that records panics as `error` events.

use std::backtrace::Backtrace;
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

/// Emit the `panic` event for `info`.
fn record(service: &'static str, info: &PanicHookInfo<'_>) {
    let msg = payload_message(info);
    let loc = info
        .location()
        .map_or_else(|| "unknown".to_owned(), ToString::to_string);
    let thread = std::thread::current();
    let backtrace = Backtrace::force_capture().to_string();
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
            record(service, info);
            previous(info);
        }));
    });
}
