//! `hatos-mount [FSTAB]`: mount the fstab, enable swap, keep `/data` current.

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use hatos_mount::{DEFAULT_FSTAB, DEFAULT_LAYOUT, LinuxPlatform, run};

fn main() -> ExitCode {
    let explicit = std::env::args_os().nth(1).map(PathBuf::from);
    let code = run(
        explicit.as_deref(),
        Path::new(DEFAULT_FSTAB),
        Path::new(DEFAULT_LAYOUT),
        &mut LinuxPlatform::new(),
        &mut std::io::stdout(),
    );
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
