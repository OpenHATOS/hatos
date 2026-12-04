//! `hatos-mount [FSTAB]`: mount the fstab, enable swap, keep `/data` current.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use hatos_mount::{DEFAULT_FSTAB, DEFAULT_LAYOUT, LinuxPlatform, fstab_arg, run};

fn main() -> ExitCode {
    // HATOS: a second operand is refused before anything is mounted.
    let explicit: Option<PathBuf> = match fstab_arg(std::env::args_os().skip(1)) {
        Ok(path) => path,
        Err(usage) => {
            eprintln!("HATOS mount: {usage}");
            return ExitCode::from(2);
        }
    };
    let code = run(
        explicit.as_deref(),
        Path::new(DEFAULT_FSTAB),
        Path::new(DEFAULT_LAYOUT),
        &mut LinuxPlatform::new(),
        &mut std::io::stdout(),
    );
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
