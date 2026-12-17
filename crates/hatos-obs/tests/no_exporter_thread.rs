//! Runs alone in its own process so thread counts are not disturbed by other tests.

fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

#[test]
fn init_without_endpoint_starts_no_exporter_thread() {
    let before = threads();
    let guard = hatos_obs::init_with("test-svc", "rdinit=/init hatos.board=qemu", "boot-1");
    assert!(!guard.telemetry_enabled());
    assert_eq!(threads(), before, "disabled init must not spawn threads");
    drop(guard);

    // The counter is meaningful: it sees a thread when one is started. Real
    // export needs the mTLS certificates in /etc/hatos/syslog, absent on hosts.
    let before = threads();
    let (stop, parked) = std::sync::mpsc::channel::<()>();
    let handle = std::thread::spawn(move || {
        let _ = parked.recv();
    });
    assert!(threads() > before, "thread counter must see a new thread");
    drop(stop);
    handle.join().unwrap();
}
