//! The same static musl PID 1 runs on Linux and HATOS. No guest test dependencies.
use std::{
    ffi::{c_char, c_int, c_ulong, c_void},
    fs::{self, File},
    io::Read,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

unsafe extern "C" {
    fn mount(
        src: *const c_char,
        dst: *const c_char,
        kind: *const c_char,
        flags: c_ulong,
        data: *const c_void,
    ) -> c_int;
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    fn signal(sig: c_int, handler: extern "C" fn(c_int)) -> usize;
    fn raise(sig: c_int) -> c_int;
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
}

fn record(name: &str, passed: bool) {
    println!("ABI {name} {}", if passed { "ok" } else { "gap" });
}

static SEEN: AtomicBool = AtomicBool::new(false);

extern "C" fn received(_: c_int) {
    SEEN.store(true, Ordering::Relaxed);
}

fn virtual_filesystems() {
    for (kind, path) in [
        (c"proc", c"/proc"),
        (c"sysfs", c"/sys"),
        (c"devtmpfs", c"/dev"),
    ] {
        // SAFETY: The mount names are static C strings and no options are supplied.
        let result = unsafe {
            mount(
                kind.as_ptr(),
                path.as_ptr(),
                kind.as_ptr(),
                0,
                std::ptr::null(),
            )
        };
        assert_eq!(result, 0, "mount {path:?}");
    }
    record(
        "procfs",
        fs::read_to_string("/proc/self/status").is_ok_and(|data| {
            data.lines().any(|line| {
                line.strip_prefix("Pid:")
                    .is_some_and(|pid| pid.trim() == "1")
            })
        }),
    );
    record(
        "sysfs",
        fs::read_to_string("/sys/devices/system/cpu/online")
            .is_ok_and(|s| s.trim() == "0" || s.starts_with("0-")),
    );
    let mut bytes = [1; 32];
    record(
        "devfs",
        File::open("/dev/zero")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .is_ok()
            && bytes == [0; 32],
    );
    let mut size = [0u16; 4];
    record(
        "ioctl",
        File::open("/dev/console").is_ok_and(|f| {
            // SAFETY: TIOCGWINSZ writes four u16 fields to a live buffer.
            unsafe { ioctl(f.as_raw_fd(), 0x5413, size.as_mut_ptr()) == 0 }
        }),
    );
    let flags = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let sse2 = std::arch::x86_64::__cpuid(1).edx & (1 << 26) != 0;
    record(
        "cpu",
        sse2 && flags.split_ascii_whitespace().any(|f| f == "sse2"),
    );
}

fn stock(id: &str, program: &str, args: &[&str], stdout: &[u8]) {
    let result = Command::new(program)
        .args(args)
        .env_clear()
        .env("LC_ALL", "C")
        .output();
    match result {
        Ok(child) => {
            eprintln!(
                "{id} status={} stdout={:?} stderr={:?}",
                child.status,
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            record(
                id,
                child.status.success() && child.stdout == stdout && child.stderr.is_empty(),
            );
        }
        Err(error) => {
            eprintln!("{id} execution failed: {error}");
            record(id, false);
        }
    }
}

fn main() {
    println!("ABI BEGIN");
    virtual_filesystems();
    record(
        "errno",
        File::open("/absent").is_err_and(|e| e.raw_os_error() == Some(2)),
    );
    // SAFETY: A process-local SIGUSR1 handler with C ABI only sets an atomic flag.
    let delivered = unsafe { signal(10, received) != usize::MAX && raise(10) == 0 };
    record("signals", delivered && SEEN.load(Ordering::Relaxed));
    record(
        "threads",
        std::thread::Builder::new()
            .spawn(|| 42)
            .is_ok_and(|t| t.join().is_ok_and(|value| value == 42)),
    );
    // SAFETY: AF_NETLINK, SOCK_RAW, NETLINK_ROUTE have no pointer arguments.
    let fd = unsafe { socket(16, 3, 0) };
    if fd >= 0 {
        // SAFETY: Successful socket returned one newly owned descriptor.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
    } else {
        eprintln!("route socket: {}", std::io::Error::last_os_error());
    }
    record("netlink", fd >= 0);
    stock("static", "/coreutils", &["uname", "-m"], b"x86_64\n");
    stock("compare", "/diffutils", &["cmp", "/left", "/right"], b"");
    stock("dynamic", "/true", &[], b"");
    println!("ABI END");
    loop {
        std::thread::park();
    }
}
