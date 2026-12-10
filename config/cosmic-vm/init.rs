use std::{
    fs,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::Path,
    process::Command,
    thread,
    time::Duration,
};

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

fn main() {
    if !Path::new("/proc/cmdline").is_file() {
        fs::create_dir_all("/proc").expect("create proc mount point");
        // SAFETY: The mount arguments are static C strings and proc takes no options.
        assert_eq!(
            unsafe {
                mount(
                    c"proc".as_ptr(),
                    c"/proc".as_ptr(),
                    c"proc".as_ptr(),
                    0,
                    std::ptr::null(),
                )
            },
            0,
            "mount procfs"
        );
    }
    fs::create_dir_all("/run/udev/data").expect("create udev database");
    for (minor, class) in [
        (64, "E:ID_INPUT_KEY=1\nE:ID_INPUT_KEYBOARD=1"),
        (65, "E:ID_INPUT_MOUSE=1"),
    ] {
        fs::write(
            format!("/run/udev/data/c13:{minor}"),
            format!("I:1\nE:ID_INPUT=1\n{class}\nE:ID_SEAT=seat0\nG:seat\nQ:seat\nV:1\n"),
        )
        .expect("classify input");
    }
    for (path, uid) in [
        (c"/run/cosmic-greeter", 1000),
        (c"/run/user/1001", 1001),
        (c"/home/cosmic", 1001),
    ] {
        let name = path.to_str().unwrap();
        fs::create_dir_all(name).expect("create session directory");
        fs::set_permissions(name, fs::Permissions::from_mode(0o700))
            .expect("set session directory mode");
        // SAFETY: The paths are static, NUL terminated strings.
        assert_eq!(unsafe { chown(path.as_ptr(), uid, uid) }, 0);
    }
    let mut seat = Command::new("/usr/bin/seatd")
        .args(["-g", "seat", "-l", "debug"])
        .env("SEATD_VTBOUND", "0")
        .spawn()
        .expect("launch seatd");
    for _ in 0..40 {
        if Path::new("/run/seatd.sock").exists() {
            break;
        }
        assert!(seat.try_wait().expect("poll seatd").is_none());
        thread::sleep(Duration::from_millis(50));
    }
    fs::create_dir_all("/run/dbus").expect("create D-Bus runtime directory");
    // SAFETY: Static C string and the image's messagebus account IDs.
    assert_eq!(unsafe { chown(c"/run/dbus".as_ptr(), 102, 103) }, 0);
    let mut bus = Command::new("/usr/bin/dbus-daemon")
        .args(["--system", "--nofork", "--nopidfile"])
        .uid(102)
        .gid(103)
        .spawn()
        .expect("launch the system bus");
    for _ in 0..20 {
        if Path::new("/run/dbus/system_bus_socket").exists() || bus.try_wait().unwrap().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    if Path::new("/run/dbus/system_bus_socket").exists() {
        fs::set_permissions(
            "/run/dbus/system_bus_socket",
            fs::Permissions::from_mode(0o666),
        )
        .expect("allow local clients to connect under the D-Bus policy");
    }
    start_session_service();
    let mut greeter_daemon = Command::new("/usr/bin/cosmic-greeter-daemon")
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            "unix:path=/run/dbus/system_bus_socket",
        )
        .env("RUST_LOG", "warn,zbus::connection=trace")
        .spawn()
        .expect("launch the COSMIC account daemon");
    let mut accounts_ready = false;
    for _ in 0..8 {
        assert!(
            greeter_daemon
                .try_wait()
                .expect("poll account daemon")
                .is_none()
        );
        let response = Command::new("/usr/bin/dbus-send")
            .args([
                "--system",
                "--print-reply",
                "--reply-timeout=20000",
                "--dest=com.system76.CosmicGreeter",
                "/com/system76/CosmicGreeter",
                "com.system76.CosmicGreeter.GetUserData",
            ])
            .env(
                "DBUS_SYSTEM_BUS_ADDRESS",
                "unix:path=/run/dbus/system_bus_socket",
            )
            .output()
            .expect("query the account daemon");
        if response.status.success() {
            let users = String::from_utf8_lossy(&response.stdout);
            println!(
                "HATOS COSMIC accounts ready; guest user listed: {}",
                users.contains("uid:1001") && !users.contains("uid:1000")
            );
            accounts_ready = true;
            break;
        }
        println!(
            "HATOS COSMIC account query pending: {}",
            String::from_utf8_lossy(&response.stderr).trim()
        );
        thread::sleep(Duration::from_millis(250));
    }
    assert!(
        accounts_ready,
        "COSMIC account daemon did not answer GetUserData"
    );
    let error = Command::new("/usr/sbin/greetd")
        .args(["-c", "/etc/greetd/config.toml"])
        .env("PATH", "/usr/bin:/usr/sbin:/bin:/sbin")
        .exec();
    println!("HATOS greetd probe result: {error}");
}

fn start_session_service() {
    const ADDRESS: &str = "unix:path=/run/dbus/system_bus_socket";
    fs::create_dir_all("/run/hatos-cosmic").expect("create desktop session registry");
    fs::set_permissions("/run/hatos-cosmic", fs::Permissions::from_mode(0o700))
        .expect("protect desktop session registry");
    let mut service = Command::new("/usr/bin/hatos-cosmic-session-service")
        .env("DBUS_SYSTEM_BUS_ADDRESS", ADDRESS)
        .spawn()
        .expect("launch COSMIC session service");
    for _ in 0..10 {
        assert!(service.try_wait().expect("poll session service").is_none());
        let result = Command::new("/usr/bin/dbus-send")
            .args([
                "--system",
                "--print-reply",
                "--reply-timeout=5000",
                "--dest=org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus.NameHasOwner",
                "string:org.freedesktop.login1",
            ])
            .env("DBUS_SYSTEM_BUS_ADDRESS", ADDRESS)
            .output()
            .expect("check ownership of the session service D-Bus name");
        if result.status.success()
            && String::from_utf8_lossy(&result.stdout).contains("boolean true")
        {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!("COSMIC session service did not register with the system bus");
}
