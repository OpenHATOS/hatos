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

fn execute(line: &str, pid1: bool) -> io::Result<()> {
    let mut words = line.split_whitespace();
    let Some(command) = words.next() else {
        return Ok(());
    };
    match command {
        "help" => println!(
            "help uname cpuinfo meminfo pid pwd cd ls cat echo reboot poweroff\nAbsolute/relative executable paths are supported. No pipes or quoting yet."
        ),
        "uname" => cat("/proc/version")?,
        "cpuinfo" => cat("/proc/cpuinfo")?,
        "meminfo" => cat("/proc/meminfo")?,
        "pid" => println!("PID {}", std::process::id()),
        "pwd" => println!("{}", std::env::current_dir()?.display()),
        "cd" => std::env::set_current_dir(words.next().unwrap_or("/"))?,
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
            let status = Command::new(command).args(words).status()?;
            if !status.success() {
                return Err(io::Error::other(format!("{command}: {status}")));
            }
        }
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    if let Some(line) = std::env::args()
        .nth(1)
        .filter(|arg| arg == "--command")
        .and_then(|_| std::env::args().nth(2))
    {
        if let Err(error) = execute(&line, false) {
            eprintln!("{error}");
            return std::process::ExitCode::FAILURE;
        }
        return std::process::ExitCode::SUCCESS;
    }
    let pid1 = std::process::id() == 1;
    if pid1 && let Err(error) = platform::mount_virtual_filesystems() {
        eprintln!("mount: {error}");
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
                if let Err(error) = execute(&line, pid1) {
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
