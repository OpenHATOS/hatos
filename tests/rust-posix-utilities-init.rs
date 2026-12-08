//! Minimal static AArch64 guest PID 1 fixture that runs `/bin/brush /bin/h90-posix-check.sh`.

use std::io::{self, Write};
use std::process::Command;

fn main() {
    println!("H90-PID1-START");
    let _ = io::stdout().flush();
    match Command::new("/bin/brush")
        .arg("/bin/h90-posix-check.sh")
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/tmp")
        .status()
    {
        Ok(status) => {
            if !status.success() {
                eprintln!("H90-POSIX-SMOKE-FAIL:status:{status}");
                std::process::exit(1);
            }
        }
        Err(err) => {
            eprintln!("H90-POSIX-SMOKE-FAIL:spawn:{err}");
            std::process::exit(1);
        }
    }
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}
