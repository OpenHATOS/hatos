//! `hatos-obsd`: kernel event drainer service (see the library docs).

use std::time::Duration;

use hatos_obs::Standard;
use hatos_obsd::{Drainer, Paths, ship::OtlpSink};

/// How often the ring and the panic-target file are polled.
const POLL: Duration = Duration::from_millis(500);
const SERVICE: &str = "hatos-obsd";

fn main() {
    let _guard = hatos_obs::init(SERVICE);
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    let sink = OtlpSink::new(
        hatos_otel::LOCAL_RECEIVER,
        Standard::from_cmdline(SERVICE, &cmdline, &boot),
    );
    let mut drainer = Drainer::open(Paths::default(), sink);
    // Readiness is signalled before the replay is shipped, so a slow
    // collector never holds up the units ordered after this one.
    drainer.start(|| {
        if let Err(error) = hatos_service::ready() {
            hatos_obs::report_error("ready", &error);
        }
    });
    loop {
        std::thread::sleep(POLL);
        drainer.tick();
    }
}
