use std::{
    fs, io,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::Path,
    process::{Child, Command},
    thread,
    time::Duration,
};

mod smp;

unsafe extern "C" {
    fn mount(
        source: *const std::ffi::c_char,
        target: *const std::ffi::c_char,
        filesystem: *const std::ffi::c_char,
        flags: usize,
        data: *const std::ffi::c_void,
    ) -> i32;
    fn chown(path: *const std::ffi::c_char, uid: u32, gid: u32) -> i32;
}

const BUS_ADDRESS: &str = "unix:path=/run/dbus/system_bus_socket";

#[derive(Default)]
struct Children(Vec<Child>);

impl Children {
    fn start(&mut self, command: &mut Command) -> io::Result<usize> {
        let child = command.spawn().map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("{}: {error}", command.get_program().display()),
            )
        })?;
        self.0.push(child);
        Ok(self.0.len() - 1)
    }

    fn wait_ready(
        &mut self,
        child: usize,
        name: &str,
        mut ready: impl FnMut() -> io::Result<bool>,
    ) -> io::Result<()> {
        for _ in 0..40 {
            if let Some(status) = self.0[child].try_wait()? {
                return Err(io::Error::other(format!("{name} exited with {status}")));
            }
            if ready()? {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("{name} did not become ready"),
        ))
    }
}

impl Drop for Children {
    fn drop(&mut self) {
        for mut child in self.0.drain(..).rev() {
            if matches!(child.try_wait(), Ok(None)) && child.kill().is_ok() {
                let _ = child.wait();
            }
        }
    }
}

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--cpus")) {
        let expected = thread::available_parallelism().expect("CPU affinity").get();
        let seen = smp::measure(expected).expect("pthread probe");
        println!("CPUs available: {expected}, distinct APIC IDs observed: {seen}");
        std::process::exit(i32::from(seen != expected));
    }
    if let Err(error) = run_desktop() {
        eprintln!("HATOS COSMIC startup ended: {error}");
    }
    eprintln!("HATOS COSMIC serial recovery console");
    let error = Command::new("/bin/hatos-console").exec();
    eprintln!("HATOS recovery console failed: {error}");
    std::process::exit(1);
}

fn run_desktop() -> io::Result<()> {
    prepare_devices_and_directories()?;
    if let Ok(output) = Command::new("/usr/bin/nproc").output()
        && output.status.success()
    {
        println!(
            "HATOS COSMIC nproc={}",
            String::from_utf8_lossy(&output.stdout).trim()
        );
    }
    let mut children = Children::default();
    let seat = children.start(
        Command::new("/usr/bin/seatd")
            .args(["-g", "seat", "-l", "debug"])
            .env("SEATD_VTBOUND", "0"),
    )?;
    children.wait_ready(seat, "seatd", || Ok(Path::new("/run/seatd.sock").exists()))?;
    let bus = children.start(
        Command::new("/usr/bin/dbus-daemon")
            .args(["--system", "--nofork", "--nopidfile"])
            .uid(102)
            .gid(103),
    )?;
    children.wait_ready(bus, "system bus", || {
        Ok(Path::new("/run/dbus/system_bus_socket").exists())
    })?;
    fs::set_permissions(
        "/run/dbus/system_bus_socket",
        fs::Permissions::from_mode(0o666),
    )?;

    let session = children.start(
        Command::new("/usr/bin/hatos-cosmic-session-service")
            .env("DBUS_SYSTEM_BUS_ADDRESS", BUS_ADDRESS),
    )?;
    children.wait_ready(session, "COSMIC session service", || {
        let response = dbus_request(&[
            "--dest=org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus.NameHasOwner",
            "string:org.freedesktop.login1",
        ])?;
        Ok(response.status.success()
            && String::from_utf8_lossy(&response.stdout).contains("boolean true"))
    })?;

    let accounts = children.start(
        Command::new("/usr/bin/cosmic-greeter-daemon").env("DBUS_SYSTEM_BUS_ADDRESS", BUS_ADDRESS),
    )?;
    children.wait_ready(accounts, "COSMIC account daemon", || {
        let response = dbus_request(&[
            "--dest=com.system76.CosmicGreeter",
            "/com/system76/CosmicGreeter",
            "com.system76.CosmicGreeter.GetUserData",
        ])?;
        if response.status.success() {
            let users = String::from_utf8_lossy(&response.stdout);
            println!(
                "HATOS COSMIC accounts ready; guest user listed: {}",
                users.contains("uid:1001") && !users.contains("uid:1000")
            );
        }
        Ok(response.status.success())
    })?;
    let greeter = children.start(
        Command::new("/usr/sbin/greetd")
            .args(["-c", "/etc/greetd/config.toml"])
            .env("PATH", "/usr/bin:/usr/sbin:/bin:/sbin"),
    )?;
    loop {
        if let Some(status) = children.0[session].try_wait()? {
            return Err(io::Error::other(format!(
                "COSMIC session service exited with {status}"
            )));
        }
        if let Some(status) = children.0[greeter].try_wait()? {
            return Err(io::Error::other(format!("greetd exited with {status}")));
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn dbus_request(arguments: &[&str]) -> io::Result<std::process::Output> {
    Command::new("/usr/bin/dbus-send")
        .args(["--system", "--print-reply", "--reply-timeout=5000"])
        .args(arguments)
        .env("DBUS_SYSTEM_BUS_ADDRESS", BUS_ADDRESS)
        .output()
}

fn prepare_devices_and_directories() -> io::Result<()> {
    if !Path::new("/proc/cmdline").is_file() {
        fs::create_dir_all("/proc")?;
        // SAFETY: The mount strings are fixed and proc takes no options.
        if unsafe {
            mount(
                c"proc".as_ptr(),
                c"/proc".as_ptr(),
                c"proc".as_ptr(),
                0,
                std::ptr::null(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    fs::create_dir_all("/run/udev/data")?;
    // HATOS: classify input devices from /proc instead of assuming QEMU's two
    // devices at event0 and event1. Real hardware has extra input devices.
    // The native Rust kernel has no such file; fall back to its fixed PS/2 layout.
    let devices = fs::read_to_string("/proc/bus/input/devices")
        .unwrap_or_else(|_| "H: Handlers=kbd event0\n\nB: REL=3\nH: Handlers=event1\n".to_owned());
    for (event, class) in input_classes(&devices) {
        fs::write(
            format!("/run/udev/data/c13:{}", 64 + event),
            format!("I:1\nE:ID_INPUT=1\n{class}\nE:ID_SEAT=seat0\nG:seat\nQ:seat\nV:1\n"),
        )?;
    }
    let _ = Command::new("/bin/sh")
        .arg("-c")
        .arg("for ev in /dev/input/event*; do /bin/busybox cat \"$ev\" >/dev/null 2>&1 & done")
        .spawn();
    for (path, uid, gid, mode) in [
        (c"/run/cosmic-greeter", 1000, 1000, 0o700),
        (c"/run/user/1001", 1001, 1001, 0o700),
        (c"/home/cosmic", 1001, 1001, 0o700),
        (c"/run/dbus", 102, 103, 0o755),
        (c"/run/hatos-cosmic", 0, 0, 0o700),
    ] {
        let name = path.to_str().unwrap();
        fs::create_dir_all(name)?;
        fs::set_permissions(name, fs::Permissions::from_mode(mode))?;
        // SAFETY: These paths are fixed NUL-terminated strings.
        if unsafe { chown(path.as_ptr(), uid, gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    grant_device_access("/dev/input", "event", 104, 0o660)?;
    for name in ["card0", "renderD128"] {
        let path = format!("/dev/dri/{name}");
        if Path::new(&path).exists() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o660))?;
            let path = std::ffi::CString::new(path).unwrap();
            // SAFETY: The CString is NUL-terminated and names an existing device.
            if unsafe { chown(path.as_ptr(), 0, 27) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

fn grant_device_access(directory: &str, prefix: &str, gid: u32, mode: u32) -> io::Result<()> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(prefix) {
            continue;
        }
        let path = entry.path();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode))?;
        let path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: The CString is NUL-terminated and names an existing device.
        if unsafe { chown(path.as_ptr(), 0, gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Returns each input event number with its udev classification, from
/// `/proc/bus/input/devices` text. A handler list can start right after
/// `Handlers=`, as in `H: Handlers=event1`, so split on `=` as well.
fn input_classes(devices: &str) -> Vec<(u32, &'static str)> {
    devices
        .split("\n\n")
        .filter_map(|block| {
            let words = || block.split(|c: char| c.is_whitespace() || c == '=');
            let event = words().find_map(|word| word.strip_prefix("event")?.parse().ok())?;
            let class = if words().any(|word| word == "kbd") {
                "E:ID_INPUT_KEY=1\nE:ID_INPUT_KEYBOARD=1"
            } else if block.contains("REL=") {
                "E:ID_INPUT_MOUSE=1"
            } else {
                return None;
            };
            Some((event, class))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::input_classes;

    const KEYBOARD: &str = "E:ID_INPUT_KEY=1\nE:ID_INPUT_KEYBOARD=1";
    const MOUSE: &str = "E:ID_INPUT_MOUSE=1";

    #[test]
    fn rust_kernel_fallback_tags_keyboard_and_pointer() {
        let devices = "H: Handlers=kbd event0\n\nB: REL=3\nH: Handlers=event1\n";
        assert_eq!(input_classes(devices), [(0, KEYBOARD), (1, MOUSE)]);
    }

    #[test]
    fn linux_handler_lists_in_either_order() {
        let devices = "I: Bus=0003\nH: Handlers=sysrq kbd leds event3\nB: EV=120013\n\n\
                       I: Bus=0003\nH: Handlers=event4 mouse0\nB: REL=103\n\n\
                       I: Bus=0019\nH: Handlers=event5\nB: EV=3\n";
        assert_eq!(input_classes(devices), [(3, KEYBOARD), (4, MOUSE)]);
    }
}
