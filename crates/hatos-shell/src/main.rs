use std::{
    fs,
    io::{self, BufRead, Write},
    path::PathBuf,
    process::Command,
};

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
        fn reboot(command: c_int) -> c_int;
    }
    pub fn mount_virtual_filesystems() -> io::Result<()> {
        for (kind, target) in [(c"proc", c"/proc"), (c"sysfs", c"/sys")] {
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
        Ok(())
    }
    pub fn restart(poweroff: bool) -> io::Error {
        // SAFETY: Linux reboot takes one integer command; no pointers or memory invariants.
        unsafe {
            reboot(if poweroff { 0x4321_fedc } else { 0x0123_4567 });
        }
        io::Error::last_os_error()
    }
}

fn cat(path: &str) -> io::Result<()> {
    print!("{}", fs::read_to_string(path)?);
    Ok(())
}

fn resolve_xdg_dirs() -> hatos_xdg::BaseDirs {
    let uid = hatos_xdg::current_uid();
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(hatos_xdg::default_guest_home);
    hatos_xdg::BaseDirs::resolve_guest(&home, uid, |key| std::env::var_os(key))
}

fn execute(line: &str, pid1: bool, dirs: &hatos_xdg::BaseDirs) -> io::Result<()> {
    let mut words = line.split_whitespace();
    let Some(command) = words.next() else {
        return Ok(());
    };
    match command {
        "help" => println!(
            "help uname cpuinfo meminfo pid pwd cd ls cat echo env reboot poweroff\nAbsolute/relative executable paths are supported. No pipes or quoting yet."
        ),
        "uname" => cat("/proc/version")?,
        "cpuinfo" => cat("/proc/cpuinfo")?,
        "meminfo" => cat("/proc/meminfo")?,
        "pid" => println!("PID {}", std::process::id()),
        "pwd" => println!("{}", std::env::current_dir()?.display()),
        "cd" => std::env::set_current_dir(words.next().unwrap_or("/"))?,
        "env" => {
            for (key, value) in dirs.env_pairs() {
                println!("{key}={}", value.to_string_lossy());
            }
        }
        // Reviewed (Aikido path traversal): the interactive shell lists whatever
        // path its operator types, like any shell; there is no privilege boundary.
        "ls" => {
            let mut paths = fs::read_dir(words.next().unwrap_or("."))?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<io::Result<Vec<PathBuf>>>()?;
            paths.sort();
            for path in paths {
                println!("{}", path.display());
            }
        }
        "cat" => cat(words
            .next()
            .ok_or_else(|| io::Error::other("usage: cat PATH"))?)?,
        "echo" => println!("{}", words.collect::<Vec<_>>().join(" ")),
        "reboot" | "poweroff" if pid1 => return Err(platform::restart(command == "poweroff")),
        "reboot" | "poweroff" => eprintln!("Only available when running as guest PID 1"),
        "exit" if pid1 => println!("PID 1 must stay alive; use reboot or poweroff."),
        _ => {
            let mut child = Command::new(command);
            child.args(words);
            dirs.apply_to_command(&mut child);
            let status = child.status()?;
            if !status.success() {
                return Err(io::Error::other(format!("{command}: {status}")));
            }
        }
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    let dirs = resolve_xdg_dirs();
    if let Some(line) = std::env::args()
        .nth(1)
        .filter(|arg| arg == "--command")
        .and_then(|_| std::env::args().nth(2))
    {
        if let Err(error) = execute(&line, false, &dirs) {
            eprintln!("{error}");
            return std::process::ExitCode::FAILURE;
        }
        return std::process::ExitCode::SUCCESS;
    }
    let pid1 = std::process::id() == 1;
    if pid1 {
        if let Err(error) = platform::mount_virtual_filesystems() {
            eprintln!("mount: {error}");
        }
        if let Some(runtime) = &dirs.runtime_dir
            && let Err(error) = hatos_xdg::ensure_runtime_dir(runtime)
        {
            eprintln!("runtime dir: {error}");
        }
    }
    println!(
        "\nHATOS QEMU READY — Rust shell\nFirst userspace process: PID {}\nType help for commands.",
        std::process::id()
    );
    let stdin = io::stdin();
    let mut input = stdin.lock();
    loop {
        print!("hatos> ");
        let _ = io::stdout().flush();
        let mut line = String::new();
        match input.read_line(&mut line) {
            Ok(0) if !pid1 => break,
            Ok(0) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Ok(_) => {
                if line.trim() == "exit" && !pid1 {
                    break;
                }
                if let Err(error) = execute(&line, pid1, &dirs) {
                    eprintln!("{error}");
                }
            }
            Err(error) => {
                eprintln!("console: {error}");
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn spawned_commands_receive_resolved_xdg_environment() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().join("run");
        let marker = dir.path().join("env.txt");
        let dirs = hatos_xdg::BaseDirs::resolve_guest(Path::new("/root"), 0, |key| match key {
            "XDG_RUNTIME_DIR" => Some(runtime.as_os_str().to_os_string()),
            _ => None,
        });
        let script = dir.path().join("check.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s|%s\\n' \"$XDG_RUNTIME_DIR\" \"$XDG_CONFIG_DIRS\" > '{}'\n",
                marker.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }
        execute(script.to_str().unwrap(), false, &dirs).unwrap();
        assert_eq!(
            fs::read_to_string(marker).unwrap().trim(),
            format!("{}|/etc/xdg", runtime.display())
        );
    }
}
