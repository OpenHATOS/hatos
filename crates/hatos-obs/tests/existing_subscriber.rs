//! Runs in its own process: it installs a global subscriber before `init_with`.

use std::io::Write;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn init_keeps_an_existing_subscriber() {
    let capture = Capture::default();
    let writer = capture.clone();
    tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .init();

    // `try_init` fails inside `init_with`; it must not panic and must keep
    // the subscriber installed above.
    let guard = hatos_obs::init_with("test-svc", "rdinit=/init", "boot-1");
    assert!(!guard.telemetry_enabled());
    hatos_obs::report_error("existing", &std::io::Error::other("disk gone"));

    let text = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(
        text.contains("kind=\"error\""),
        "existing subscriber lost the event: {text}"
    );
    assert!(text.contains("disk gone"), "{text}");
    // The hatos-obs journal layer would add `service=test-svc`; it is not installed.
    assert!(!text.contains("service=test-svc"), "{text}");

    // The panic hook is installed even so: a caught panic reaches the existing
    // subscriber as a `panic` event naming the service.
    let _ = std::panic::catch_unwind(|| panic!("hook check"));
    let text = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("kind=\"panic\""), "{text}");
    assert!(text.contains("panic_service=\"test-svc\""), "{text}");
}
