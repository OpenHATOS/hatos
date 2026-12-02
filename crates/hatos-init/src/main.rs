mod services;
#[expect(
    unsafe_code,
    reason = "Small Linux libc boundary for PID 1 boot operations"
)]
mod platform {
    use std::{
        ffi::{c_char, c_int, c_ulong, c_void},
        io,
    };
    unsafe extern "C" {
        fn mount(
            source: *const c_char,
            target: *const c_char,
            kind: *const c_char,
            flags: c_ulong,
            data: *const c_void,
        ) -> c_int;
    }
    pub fn mount_virtual_filesystems() -> io::Result<()> {
        for (kind, target) in [
            (c"proc", c"/proc"),
            (c"sysfs", c"/sys"),
            (c"devtmpfs", c"/dev"),
        ] {
            // SAFETY: All strings are static, NUL-terminated; flags and data are empty.
            if unsafe {
                mount(
                    kind.as_ptr(),
                    target.as_ptr(),
                    kind.as_ptr(),
                    0,
                    std::ptr::null(),
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        // Bound the RAM-backed runtime filesystem so usage has a meaningful capacity.
        // SAFETY: All arguments are static C strings; mount reads the size option.
        if unsafe {
            mount(
                c"tmpfs".as_ptr(),
                c"/run".as_ptr(),
                c"tmpfs".as_ptr(),
                0,
                c"size=64m,mode=0755".as_ptr().cast(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        std::fs::create_dir_all("/dev/pts")?;
        // SAFETY: The devpts source, mount path, filesystem type, and option are static C strings.
        if unsafe {
            mount(
                c"devpts".as_ptr(),
                c"/dev/pts".as_ptr(),
                c"devpts".as_ptr(),
                0,
                c"mode=0620,ptmxmode=0666".as_ptr().cast(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn main() {
    if let Err(error) = platform::mount_virtual_filesystems() {
        eprintln!("mount: {error}");
    }
    let gui = std::fs::read_to_string("/proc/cmdline")
        .unwrap_or_default()
        .split_whitespace()
        .any(|arg| arg == "hatos.gui=1");
    services::run(gui);
}
